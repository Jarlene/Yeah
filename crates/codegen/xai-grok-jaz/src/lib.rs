//! Jaz's model, code, and observation loop with an isolated CPython REPL.

mod code;
mod eval;
mod invoke;
mod isolation;
mod prompt;
pub mod python_policy;
pub mod python_runtime;
mod python_worker;
mod runtime;
mod value_bindings;

pub use code::extract_python_code;
pub use python_policy::{
    JazPolicy, PolicyError, PolicyErrorCode, PolicyVerdict, default_allowed_attributes,
    validate_source,
};

use std::collections::{BTreeMap, VecDeque};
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

/// Model output for one cell, with length-limited text kept for feedback only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelReply {
    Code(String),
    Truncated(String),
}

#[derive(Clone, Debug)]
pub enum Event {
    InvokeStarted {
        depth: usize,
    },
    ModelStarted {
        depth: usize,
    },
    ModelOutputTruncated {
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
        finished: bool,
    },
    InvokeFinished {
        depth: usize,
    },
    ReplRestarted {
        depth: usize,
    },
}

/// A session's model, authorized tool adapter, and optional event observer.
/// Dropping either async request cancels its wait. Implementations should propagate
/// cancellation to ongoing host work, especially operations with side effects.
#[async_trait]
pub trait Host: Send + Sync + 'static {
    async fn complete(&self, messages: &[Message]) -> Result<String, String>;

    async fn complete_cell(&self, messages: &[Message]) -> Result<ModelReply, String> {
        self.complete(messages).await.map(ModelReply::Code)
    }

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
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            model_calls: 24,
            iterations: 12,
            depth: 3,
            tool_calls: 24,
            timeout: Duration::from_secs(3600),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

#[derive(Default)]
struct State {
    repl: Option<Box<dyn runtime::Evaluator>>,
    history: VecDeque<Message>,
    restart_pending: bool,
}

/// Reusable conversation and namespace for one Grok Jaz session.
pub struct Session {
    state: State,
    last_result: Option<Value>,
    limits: Limits,
    policy: JazPolicy,
    start_repl: runtime::ReplFactory,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            state: State::default(),
            last_result: None,
            limits: Limits::default(),
            policy: JazPolicy::default(),
            start_repl: runtime::start_repl(),
        }
    }
}

impl Session {
    pub fn with_limits(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Use a resolved security snapshot for every worker this session spawns.
    pub fn with_policy(mut self, policy: JazPolicy) -> Self {
        self.policy = policy.clone();
        self.start_repl = runtime::start_repl_with_policy(policy);
        self
    }

    fn start_repl_clone(&self) -> runtime::ReplFactory {
        std::sync::Arc::clone(&self.start_repl)
    }

    pub fn policy(&self) -> &JazPolicy {
        &self.policy
    }

    /// Carry live REPL state from another session (used when a resolved
    /// policy replaces the default session without dropping variables).
    pub fn copy_state_from(&mut self, other: &mut Session) {
        self.state = std::mem::take(&mut other.state);
        self.last_result = other.last_result.take();
    }

    pub fn variables(&self) -> &BTreeMap<String, Value> {
        self.state.variables()
    }

    /// The last successful prompt result, also available as `jaz_last` in
    /// the Rust REPL after a successful console capture.
    pub fn last_result(&self) -> Option<&Value> {
        self.last_result.as_ref()
    }

    pub fn clear_history(&mut self) {
        self.state.history.clear();
    }

    pub fn clear(&mut self) {
        self.state = State::default();
        self.last_result = None;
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
        let result = runtime::Runner::new(
            host,
            cancel,
            self.limits,
            self.start_repl_clone(),
            self.policy.clone(),
        )
        .prompt(&mut self.state, task, expected, 0, None)
        .await?;
        self.last_result = Some(result.clone());
        Ok(result)
    }

    /// Run a console prompt and copy the successful result back into the
    /// Rust namespace. An optional name offers a persistent named capture.
    pub async fn prompt_capture(
        &mut self,
        task: &str,
        expected: ValueType,
        name: Option<&str>,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Value, Error> {
        if task.len() > runtime::MAX_CELL_BYTES {
            return Err(Error::Limit("prompt size"));
        }
        if let Some(name) = name {
            value_bindings::validate_name(name)?;
        }
        let runner = runtime::Runner::new(
            host,
            cancel,
            self.limits,
            self.start_repl_clone(),
            self.policy.clone(),
        );
        let result = runner
            .prompt(&mut self.state, task, expected, 0, None)
            .await?;
        let source = value_bindings::capture_source(&result, expected, name);
        runner.eval_binding(&mut self.state, &source).await?;
        self.last_result = Some(result.clone());
        Ok(result)
    }

    /// Bind host-supplied JSON as typed Rust data without creating a turn
    /// or replacing the latest prompt result.
    pub async fn bind_data(
        &mut self,
        name: &str,
        value: &Value,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        value_bindings::validate_data_name(name)?;
        runtime::check_value_size(value)?;
        let source = value_bindings::data_source(value, name);
        if source.len() > runtime::MAX_CELL_BYTES {
            return Err(Error::Limit("data binding size"));
        }
        runtime::Runner::new(
            host,
            cancel,
            self.limits,
            self.start_repl_clone(),
            self.policy.clone(),
        )
        .eval_binding(&mut self.state, &source)
        .await
    }

    /// Read a live Python variable without evaluating user code.
    pub async fn inspect(
        &mut self,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<Evaluation, Error> {
        if !value_bindings::valid_inspect_name(name) {
            return Err(Error::Evaluation(format!(
                "{name:?} is not a valid Jaz variable name."
            )));
        }
        runtime::Runner::new(
            Arc::new(NoopHost),
            cancel,
            self.limits,
            self.start_repl_clone(),
            self.policy.clone(),
        )
        .inspect_user(&mut self.state, name)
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
        runtime::Runner::new(
            host,
            cancel,
            self.limits,
            self.start_repl_clone(),
            self.policy.clone(),
        )
        .eval_user(&mut self.state, source)
        .await
    }
}

struct NoopHost;

#[async_trait]
impl Host for NoopHost {
    async fn complete(&self, _messages: &[Message]) -> Result<String, String> {
        Err("no model is available while inspecting a Jaz variable".into())
    }
}

#[cfg(test)]
mod tests;
