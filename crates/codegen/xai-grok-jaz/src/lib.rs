//! A JavaScript agent loop for persistent consoles and independent SDK calls.
mod bridge;
mod cell;
mod rlm;
mod runtime;
mod sdk;
use runtime::run_sdk;
pub use runtime::{Session, Turn, invoke_with_driver, invoke_with_host, validate_data_name};
pub use sdk::*;
pub const MAX_PARALLEL_INVOKES: usize = 4;

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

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
    /// No tool arguments or tool results are included in audit metadata.
    ToolCall {
        depth: usize,
        cell_id: usize,
        call_id: usize,
        name: String,
        /// None while awaiting the host, Some(false) on rejection or error.
        succeeded: Option<bool>,
    },
    CodeStarted {
        cell_id: usize,
        depth: usize,
        source: String,
    },
    CodeFinished {
        cell_id: usize,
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

    async fn complete_cell_at_depth(
        &self,
        messages: &[Message],
        _depth: usize,
    ) -> Result<ModelReply, String> {
        self.complete_cell(messages).await
    }

    fn validate_return(&self, _value: &Value, _depth: usize) -> Result<(), String> {
        Ok(())
    }
    fn reserve_model(&self, _depth: usize) -> Result<(), Error> {
        Ok(())
    }
    fn reserve_tool(&self, _depth: usize) -> Result<(), Error> {
        Ok(())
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
            model_calls: 128,
            iterations: 12048,
            depth: 8,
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

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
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
