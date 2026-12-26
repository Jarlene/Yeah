//! The Rust entry points adapt a model and explicitly bound tools to the
//! same Host interface used by the interactive shell.
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Event, Host, Limits, Message, ModelReply, ToolSpec, ValueType, run_sdk,
    validate_data_name,
};
use hooks::Hook;
use llm::BaseLLM;

pub mod llm {
    use super::*;

    #[derive(Clone, Debug, Default)]
    pub struct ModelInfo {
        pub name: Option<String>,
        pub max_input_tokens: Option<usize>,
        pub can_report_cost: bool,
    }

    #[derive(Clone, Debug, Default)]
    pub struct LLMResponse {
        pub content: Option<String>,
        pub prompt_tokens: Option<u64>,
        pub completion_tokens: Option<u64>,
        pub cached_tokens: Option<u64>,
        pub cost_usd: Option<f64>,
        pub extra: Map<String, Value>,
    }

    impl LLMResponse {
        pub fn new(content: impl Into<String>) -> Self {
            Self {
                content: Some(content.into()),
                ..Self::default()
            }
        }
    }

    impl From<String> for LLMResponse {
        fn from(content: String) -> Self {
            Self::new(content)
        }
    }

    impl From<&str> for LLMResponse {
        fn from(content: &str) -> Self {
            Self::new(content)
        }
    }

    #[async_trait]
    pub trait BaseLLM: Send + Sync + 'static {
        async fn query(&self, messages: &[Message]) -> Result<LLMResponse, String>;
        fn model_info(&self) -> ModelInfo {
            ModelInfo::default()
        }
    }

    pub struct MockLLM<F>(F);

    impl<F, R> MockLLM<F>
    where
        F: Fn(&[Message]) -> R,
        R: Into<LLMResponse>,
    {
        pub fn new(reply: F) -> Self {
            Self(reply)
        }
    }

    #[async_trait]
    impl<F, R> BaseLLM for MockLLM<F>
    where
        F: Fn(&[Message]) -> R + Send + Sync + 'static,
        R: Into<LLMResponse>,
    {
        async fn query(&self, messages: &[Message]) -> Result<LLMResponse, String> {
            Ok((self.0)(messages).into())
        }
    }
}

pub mod hooks {
    use super::*;

    /// Local hooks see only the root. Install a shared hook with with_hooks
    /// to observe its descendants and subsequent calls in the same scope.
    pub trait Hook: Send + Sync + 'static {
        fn on_event(&self, _event: &Event) {}
        fn validate_return(&self, _value: &Value) -> Result<(), String> {
            Ok(())
        }
        fn budget(&self) -> Option<&BudgetPool> {
            None
        }
        fn return_type(&self) -> Option<ValueType> {
            None
        }
        fn iterations(&self) -> Option<usize> {
            None
        }
        fn max_depth(&self) -> Option<usize> {
            None
        }
    }

    pub struct ReturnType(ValueType);
    impl ReturnType {
        pub fn new(kind: ValueType) -> Self {
            Self(kind)
        }
    }
    impl Hook for ReturnType {
        fn return_type(&self) -> Option<ValueType> {
            Some(self.0)
        }
        fn validate_return(&self, value: &Value) -> Result<(), String> {
            if self.0.accepts(value) {
                Ok(())
            } else {
                Err(format!("ReturnTypeError: expected {}", self.0.name()))
            }
        }
    }

    pub struct IterationLimit(usize);
    impl IterationLimit {
        pub fn new(iterations: usize) -> Self {
            Self(iterations)
        }
    }
    impl Hook for IterationLimit {
        fn iterations(&self) -> Option<usize> {
            Some(self.0)
        }
    }

    /// One-based, as in Jaz. A depth of one disables all child calls.
    pub struct RecursionLimit(usize);
    impl RecursionLimit {
        pub fn new(depth: usize) -> Self {
            Self(depth)
        }
    }
    impl Hook for RecursionLimit {
        fn max_depth(&self) -> Option<usize> {
            Some(self.0)
        }
    }

    /// The same instance can be shared by several roots and their children.
    pub struct BudgetPool {
        pub(super) models: AtomicUsize,
        pub(super) tools: AtomicUsize,
    }
    impl BudgetPool {
        pub fn new(model_calls: usize, tool_calls: usize) -> Self {
            Self {
                models: model_calls.into(),
                tools: tool_calls.into(),
            }
        }
        pub fn remaining(&self) -> (usize, usize) {
            (
                self.models.load(Ordering::Relaxed),
                self.tools.load(Ordering::Relaxed),
            )
        }
    }
    impl Hook for BudgetPool {
        fn budget(&self) -> Option<&BudgetPool> {
            Some(self)
        }
    }
}

fn reserve(counter: &AtomicUsize, error: Error) -> Result<(), Error> {
    let mut remaining = counter.load(Ordering::Relaxed);
    while remaining > 0 {
        match counter.compare_exchange_weak(
            remaining,
            remaining - 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return Ok(()),
            Err(actual) => remaining = actual,
        }
    }
    Err(error)
}

type ToolFn = dyn Fn(Value) -> BoxFuture<'static, Result<Value, String>> + Send + Sync;
pub struct Tool {
    spec: ToolSpec,
    run: Box<ToolFn>,
}

impl ToolSpec {
    pub fn bind<F, Fut>(self, callback: F) -> Tool
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, String>> + Send + 'static,
    {
        Tool {
            spec: self,
            run: Box::new(move |args| Box::pin(callback(args))),
        }
    }
}

#[derive(Clone, Default)]
pub struct ConfigOverride {
    llm: Option<Arc<dyn BaseLLM>>,
    limits: Option<Limits>,
}

pub struct Config(ConfigOverride);
impl Config {
    pub fn new(model: impl BaseLLM) -> Self {
        Self(ConfigOverride::new().llm(model))
    }
    pub fn limits(mut self, limits: Limits) -> Self {
        self.0.limits = Some(limits);
        self
    }
}

impl From<Config> for ConfigOverride {
    fn from(config: Config) -> Self {
        config.0
    }
}

static DEFAULT: RwLock<ConfigOverride> = RwLock::new(ConfigOverride {
    llm: None,
    limits: None,
});

/// Set process defaults. Scopes already entered keep their original configuration.
pub fn configure(config: Config) {
    *DEFAULT.write().unwrap() = config.into();
}

impl ConfigOverride {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn llm(mut self, model: impl BaseLLM) -> Self {
        self.llm = Some(Arc::new(model));
        self
    }
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = Some(limits);
        self
    }
    pub fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        self.enter().run(f)
    }
    pub async fn run_async<F: Future>(&self, future: F) -> F::Output {
        self.enter().run_async(future).await
    }
    fn enter(&self) -> Scope {
        Scope {
            config: self.clone(),
            ..Scope::default()
        }
    }
}

#[derive(Default, Clone)]
pub struct Scope {
    config: ConfigOverride,
    inputs: Map<String, Value>,
    hooks: Vec<Arc<dyn Hook>>,
}

tokio::task_local! { static CURRENT: Scope; }

fn current() -> Scope {
    CURRENT.try_with(Clone::clone).unwrap_or_else(|_| Scope {
        config: DEFAULT.read().unwrap().clone(),
        ..Scope::default()
    })
}

pub fn scope(values: Value) -> Result<Scope, Error> {
    let Value::Object(inputs) = values else {
        return Err(Error::Evaluation("scope requires a JSON object".into()));
    };
    for name in inputs.keys() {
        validate_data_name(name)?;
    }
    Ok(Scope {
        inputs,
        ..Scope::default()
    })
}

pub fn with_hooks(hooks: Vec<Arc<dyn Hook>>) -> Scope {
    Scope {
        hooks,
        ..Scope::default()
    }
}

impl Scope {
    fn merged(&self) -> Self {
        let mut parent = current();
        if let Some(model) = &self.config.llm {
            parent.config.llm = Some(model.clone());
        }
        parent.config.limits = intersect(parent.config.limits, self.config.limits);
        parent.inputs.extend(self.inputs.clone());
        parent.hooks.extend(self.hooks.iter().cloned());
        parent
    }
    pub fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        CURRENT.sync_scope(self.merged(), f)
    }
    pub async fn run_async<F: Future>(&self, future: F) -> F::Output {
        CURRENT.scope(self.merged(), future).await
    }
}

// A nested override may tighten, but must never expand, the enclosing limits.
fn intersect(parent: Option<Limits>, local: Option<Limits>) -> Option<Limits> {
    match (parent, local) {
        (Some(a), Some(b)) => Some(Limits {
            model_calls: a.model_calls.min(b.model_calls),
            iterations: a.iterations.min(b.iterations),
            depth: a.depth.min(b.depth),
            tool_calls: a.tool_calls.min(b.tool_calls),
            timeout: a.timeout.min(b.timeout),
        }),
        _ => parent.or(local),
    }
}

pub struct Invocation {
    inputs: Value,
    config: ConfigOverride,
    hooks: Vec<Arc<dyn Hook>>,
    tools: Vec<Tool>,
    cancel: CancellationToken,
}

impl Invocation {
    pub fn new(inputs: Value) -> Self {
        Self {
            inputs,
            config: ConfigOverride::default(),
            hooks: Vec::new(),
            tools: Vec::new(),
            cancel: CancellationToken::new(),
        }
    }
    pub fn config(mut self, config: impl Into<ConfigOverride>) -> Self {
        self.config = config.into();
        self
    }
    pub fn hook(mut self, hook: impl Hook) -> Self {
        self.hooks.push(Arc::new(hook));
        self
    }
    pub fn tool(mut self, tool: Tool) -> Self {
        self.tools.push(tool);
        self
    }
    pub fn cancel_token(mut self, token: CancellationToken) -> Self {
        self.cancel = token;
        self
    }
}

struct SdkHost {
    root: Arc<dyn BaseLLM>,
    children: Arc<dyn BaseLLM>,
    tools: Vec<Tool>,
    scoped: Vec<Arc<dyn Hook>>,
    local: Vec<Arc<dyn Hook>>,
    root_iterations: AtomicUsize,
}

impl SdkHost {
    fn active(&self, depth: usize) -> impl Iterator<Item = &Arc<dyn Hook>> {
        self.scoped
            .iter()
            .chain(self.local.iter().filter(move |_| depth == 0))
    }

    fn reserve_pools(
        &self,
        depth: usize,
        counter: fn(&hooks::BudgetPool) -> &AtomicUsize,
        error: Error,
    ) -> Result<(), Error> {
        let pools = || self.active(depth).filter_map(|h| h.budget()).map(counter);
        for (i, pool) in pools().enumerate() {
            if let Err(err) = reserve(pool, error.clone()) {
                // A rejected request never reaches the host. Undo earlier
                // reservations for this request, never executed calls.
                for previous in pools().take(i) {
                    previous.fetch_add(1, Ordering::Relaxed);
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Host for SdkHost {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        Ok(self.root.query(messages).await?.content.unwrap_or_default())
    }
    async fn complete_cell_at_depth(
        &self,
        messages: &[Message],
        depth: usize,
    ) -> Result<ModelReply, String> {
        let model = if depth == 0 {
            &self.root
        } else {
            &self.children
        };
        Ok(ModelReply::Code(
            model.query(messages).await?.content.unwrap_or_default(),
        ))
    }
    fn reserve_model(&self, depth: usize) -> Result<(), Error> {
        if depth == 0 {
            reserve(&self.root_iterations, Error::IterationLimit)?;
        }
        self.reserve_pools(depth, |p| &p.models, Error::ModelBudget)
    }
    fn reserve_tool(&self, depth: usize) -> Result<(), Error> {
        self.reserve_pools(depth, |p| &p.tools, Error::ToolBudget)
    }
    fn validate_return(&self, value: &Value, depth: usize) -> Result<(), String> {
        self.active(depth)
            .try_for_each(|h| h.validate_return(value))
    }
    fn tools(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec.clone()).collect()
    }
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        let tool = self
            .tools
            .iter()
            .find(|t| t.spec.name == name)
            .ok_or_else(|| format!("tool `{name}` is unavailable"))?;
        (tool.run)(arguments).await
    }
    fn event(&self, event: Event) {
        let depth = match &event {
            Event::InvokeStarted { depth }
            | Event::ModelStarted { depth }
            | Event::ModelOutputTruncated { depth }
            | Event::ToolCall { depth, .. }
            | Event::CodeStarted { depth, .. }
            | Event::CodeFinished { depth, .. }
            | Event::InvokeFinished { depth }
            | Event::ReplRestarted { depth } => *depth,
        };
        for hook in self.active(depth) {
            hook.on_event(&event);
        }
    }
}

/// Blocking SDK entry point for callers outside a Tokio runtime.
pub fn invoke(call: Invocation) -> Result<Value, Error> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(Error::Evaluation(
            "use ainvoke(...).await inside Tokio".into(),
        ));
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Error::Worker(err.to_string()))?
        .block_on(ainvoke(call))
}

pub async fn ainvoke(call: Invocation) -> Result<Value, Error> {
    let ambient = current();
    let root = call
        .config
        .llm
        .or_else(|| ambient.config.llm.clone())
        .ok_or_else(|| Error::Model("no Jaz model configured".into()))?;
    let mut names = std::collections::HashSet::new();
    for tool in &call.tools {
        if tool.spec.name.trim().is_empty() || !names.insert(&tool.spec.name) {
            return Err(Error::Evaluation(format!(
                "empty or duplicate tool name: {}",
                tool.spec.name
            )));
        }
    }
    let mut limits = intersect(ambient.config.limits, call.config.limits).unwrap_or_default();
    let mut expected = ValueType::Any;
    for hook in ambient.hooks.iter().chain(&call.hooks) {
        if let Some(depth) = hook.max_depth() {
            limits.depth = limits
                .depth
                .min(depth.checked_sub(1).ok_or(Error::DepthLimit)?);
        }
        if let Some(kind) = hook.return_type() {
            expected = kind;
        }
    }
    for n in ambient.hooks.iter().filter_map(|h| h.iterations()) {
        limits.iterations = limits.iterations.min(n);
    }
    let root_iterations = call
        .hooks
        .iter()
        .filter_map(|h| h.iterations())
        .min()
        .unwrap_or(limits.iterations);
    let host = Arc::new(SdkHost {
        children: ambient.config.llm.unwrap_or_else(|| root.clone()),
        root,
        tools: call.tools,
        scoped: ambient.hooks,
        local: call.hooks,
        root_iterations: root_iterations.into(),
    });
    run_sdk(
        call.inputs,
        host,
        call.cancel,
        limits,
        expected,
        Value::Object(ambient.inputs),
        crate::runtime::drive_locally,
    )
    .await
}
