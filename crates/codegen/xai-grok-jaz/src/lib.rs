//! Jaz's model→code→observation loop with a Rhai REPL and explicit host capabilities.

mod eval;
mod runtime;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    pub value: Value,
    pub output: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Event {
    InvokeStarted {
        depth: usize,
    },
    ModelStarted {
        depth: usize,
    },
    CodeStarted {
        depth: usize,
        source: String,
    },
    CodeFinished {
        depth: usize,
        evaluation: Option<Evaluation>,
        error: Option<String>,
    },
    InvokeFinished {
        depth: usize,
    },
}

/// A session's model, authorized tool adapter, and optional event observer.
/// Dropping either async request cancels its wait. Implementations should propagate
/// cancellation to ongoing host work, especially operations with side effects.
#[async_trait]
pub trait Host: Send + Sync + 'static {
    async fn complete(&self, messages: &[Message]) -> Result<String, String>;

    fn tools(&self) -> Vec<ToolSpec> {
        Vec::new()
    }

    async fn call_tool(&self, name: &str, _arguments: Value) -> Result<Value, String> {
        Err(format!("tool `{name}` is unavailable"))
    }

    fn event(&self, _event: Event) {}
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub model_calls: usize,
    pub iterations: usize,
    /// Maximum nested depth, counting the root invocation as depth zero.
    pub depth: usize,
    pub tool_calls: usize,
    pub operations_per_cell: u64,
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            model_calls: 24,
            iterations: 12,
            depth: 3,
            tool_calls: 24,
            operations_per_cell: 500_000,
            timeout: Duration::from_secs(180),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum ValueType {
    #[default]
    Any,
    Null,
    Boolean,
    Integer,
    Number,
    String,
    Array,
    Object,
}

impl ValueType {
    fn accepts(self, value: &Value) -> bool {
        match self {
            Self::Any => true,
            Self::Null => value.is_null(),
            Self::Boolean => value.is_boolean(),
            Self::Integer => value.is_i64() || value.is_u64(),
            Self::Number => value.is_number(),
            Self::String => value.is_string(),
            Self::Array => value.is_array(),
            Self::Object => value.is_object(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Any => "any JSON value",
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Jaz run cancelled")]
    Cancelled,
    #[error("Jaz run timed out")]
    TimedOut,
    #[error("Jaz model call budget exhausted")]
    ModelBudget,
    #[error("Jaz tool call budget exhausted")]
    ToolBudget,
    #[error("Jaz reached its iteration limit before finishing")]
    IterationLimit,
    #[error("Jaz nested invocation depth limit reached")]
    DepthLimit,
    #[error("Jaz model request failed: {0}")]
    Model(String),
    #[error("{0}")]
    Evaluation(String),
    #[error("Jaz {0} limit exceeded")]
    Limit(&'static str),
    #[error("Jaz worker ended unexpectedly: {0}")]
    Worker(String),
}

#[derive(Clone, Default)]
struct Namespace {
    values: BTreeMap<String, Value>,
    constants: BTreeSet<String>,
    functions: Vec<String>,
}

#[derive(Clone, Default)]
struct State {
    namespace: Namespace,
    history: Vec<Message>,
}

/// Reusable conversation and namespace for one Grok Jaz session.
#[derive(Default)]
pub struct Session {
    state: State,
    limits: Limits,
}

impl Session {
    pub fn with_limits(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    pub fn variables(&self) -> &BTreeMap<String, Value> {
        &self.state.namespace.values
    }

    pub fn clear_history(&mut self) {
        self.state.history.clear();
    }

    pub fn clear(&mut self) {
        self.state = State::default();
    }

    pub async fn prompt(
        &mut self,
        task: &str,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Value, Error> {
        self.prompt_typed(task, ValueType::Any, host, cancel).await
    }

    pub async fn prompt_typed(
        &mut self,
        task: &str,
        expected: ValueType,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Value, Error> {
        if task.len() > runtime::MAX_CELL_BYTES {
            return Err(Error::Limit("prompt size"));
        }
        let task = task.to_owned();
        self.run(host, cancel, move |runner, state| {
            runner.prompt(state, &task, expected, 0)
        })
        .await
    }

    pub async fn eval(
        &mut self,
        source: &str,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Evaluation, Error> {
        if source.len() > runtime::MAX_CELL_BYTES {
            return Err(Error::Limit("code cell size"));
        }
        let source = source.to_owned();
        self.run(host, cancel, move |runner, state| {
            runner.eval_user(state, &source)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &mut self,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
        operation: impl FnOnce(&Rc<runtime::Runner>, &mut State) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let limits = self.limits;
        let mut state = self.state.clone();
        let cancel = cancel.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let handle = tokio::runtime::Handle::current();
        let (state, result) = tokio::task::spawn_blocking(move || {
            let runner = Rc::new(runtime::Runner::new(host, handle, cancel, limits));
            let result = operation(&runner, &mut state);
            (state, result)
        })
        .await
        .map_err(|error| Error::Worker(error.to_string()))?;
        self.state = state;
        result
    }
}

#[cfg(test)]
mod tests;
