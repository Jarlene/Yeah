use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use xai_js_repl::Repl;

use crate::{
    bridge::{Bridge, HELPERS},
    cell::{self, Outcome},
    *,
};

const MAX_SOURCE: usize = 256 * 1024;
pub(crate) const MAX_RESULT: usize = 32 * 1024;

pub fn validate_data_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.len()>120 || name.starts_with("__") ||
        !name.bytes().enumerate().all(|(i,c)| c.is_ascii_alphabetic()||c==b'_'||c==b'$'||i>0&&c.is_ascii_digit()) ||
        "break case catch class const continue debugger default delete do else export extends finally for function if import in instanceof new return super switch this throw try typeof var void while with yield enum await implements interface let package private protected public static null true false undefined NaN Infinity arguments eval task invoke ainvoke invoke_parallel gather tool subagent rlm print console finish jaz_last jaz _ JSON Object Array String Number Error Promise globalThis require process".split_whitespace().any(|k|k==name) {
        return Err(Error::Evaluation(format!("Invalid or reserved JavaScript binding: {name}")));
    }
    Ok(())
}

pub(crate) fn check_data(v: &Value) -> Result<(), Error> {
    match v {
        Value::Number(n)
            if n.as_f64()
                .is_none_or(|x| x.abs() >= 9_007_199_254_740_992.0 && x.fract() == 0.0) =>
        {
            Err(Error::Evaluation(
                "Unsafe JavaScript integer; pass a decimal string".into(),
            ))
        }
        Value::Object(m) => m.values().try_for_each(check_data),
        Value::Array(a) => a.iter().try_for_each(check_data),
        _ => Ok(()),
    }
}

// JSON.parse preserves "__proto__" as a data key. Never interpolate unquoted user text.
fn literal(v: &Value) -> Result<String, Error> {
    check_data(v)?;
    let text = v.to_string();
    if text.len() > MAX_SOURCE {
        return Err(Error::Limit("input size"));
    }
    Ok(format!("__parse({})", Value::String(text)))
}

fn brief(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.push_str("… [preview truncated]");
    }
    text
}

impl From<xai_js_repl::Error> for Error {
    fn from(e: xai_js_repl::Error) -> Self {
        match e {
            xai_js_repl::Error::Worker(s) => Self::Worker(s),
            xai_js_repl::Error::Cancelled => Self::Cancelled,
            xai_js_repl::Error::Evaluation(s) => Self::Evaluation(s),
        }
    }
}

pub(crate) struct Tree {
    pub host: Arc<dyn Host>,
    pub limits: Limits,
    pub cancel: CancellationToken,
    pub scope: Value,
    pub live: Semaphore,
    calls: AtomicUsize,
    tools: AtomicUsize,
    pub failure: Mutex<Option<Error>>,
    next_cell: AtomicUsize,
    sampling: Semaphore,
}

impl Tree {
    fn new(
        host: Arc<dyn Host>,
        limits: Limits,
        cancel: CancellationToken,
        scope: Value,
    ) -> Arc<Self> {
        Arc::new(Self {
            host,
            limits,
            cancel: cancel.child_token(),
            scope,
            live: Semaphore::new(16),
            sampling: Semaphore::new(MAX_PARALLEL_INVOKES),
            calls: AtomicUsize::new(0),
            tools: AtomicUsize::new(0),
            next_cell: AtomicUsize::new(0),
            failure: Mutex::new(None),
        })
    }

    pub fn reserve(&self, depth: usize, model: bool) -> Result<usize, Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(err) = self.failure.lock().unwrap().clone() {
            return Err(err);
        }
        let counter = if model { &self.calls } else { &self.tools };
        let id = counter.fetch_add(1, Ordering::Relaxed);
        let result = if model {
            if id >= self.limits.model_calls {
                Err(Error::ModelBudget)
            } else {
                self.host.reserve_model(depth)
            }
        } else if id >= self.limits.tool_calls {
            Err(Error::ToolBudget)
        } else {
            self.host.reserve_tool(depth)
        };
        if let Err(e) = &result {
            self.failure
                .lock()
                .unwrap()
                .get_or_insert_with(|| e.clone());
        }
        result.map(|()| id)
    }

    async fn bounded<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        let _cancel = self.cancel.clone().drop_guard();
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>Err(Error::Cancelled),
            result=tokio::time::timeout(self.limits.timeout,work)=>result.map_err(|_|Error::TimedOut)?
        }
    }
}

pub async fn invoke_with_host(
    inputs: Value,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
) -> Result<Value, Error> {
    invoke_with_driver(inputs, host, cancel, drive_locally).await
}

/// Run an independent SDK realm under the embedding agent's scheduler.
pub async fn invoke_with_driver(
    inputs: Value,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
    drive: impl AsyncFnOnce(&mut Turn<'_>) -> Result<Value, Error>,
) -> Result<Value, Error> {
    run_sdk(
        inputs,
        host,
        cancel,
        Limits::default(),
        ValueType::Any,
        json!({}),
        drive,
    )
    .await
}

pub(crate) async fn run_sdk(
    inputs: Value,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
    limits: Limits,
    expected: ValueType,
    scope: Value,
    drive: impl AsyncFnOnce(&mut Turn<'_>) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let tree = Tree::new(host, limits, cancel, scope);
    let mut session = Session::with_limits(limits);
    let mut bridge = Bridge::root(tree.clone(), true);
    tree.bounded(session.run_with_driver(&mut bridge, inputs, expected, drive))
        .await
}

/// A single invocation. Each step samples once, executes at most one
/// complete cell and records its observation before returning to the driver.
pub struct Turn<'a> {
    session: &'a mut Session,
    bridge: &'a mut Bridge,
    system: String,
    expected: ValueType,
    remaining: usize,
}

impl Turn<'_> {
    pub async fn step(&mut self) -> Result<Option<Value>, Error> {
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::IterationLimit)?;
        let b = &mut *self.bridge;
        let depth = b.depth;
        let tree = b.tree.clone();
        let mut messages = vec![Message {
            role: Role::System,
            content: self.system.clone(),
        }];
        messages.extend_from_slice(&self.session.messages);
        let reply = {
            let _slot = tree
                .sampling
                .acquire()
                .await
                .map_err(|_| Error::Cancelled)?;
            tree.reserve(depth, true)?;
            tree.host.event(Event::ModelStarted { depth });
            tree.host
                .complete_cell_at_depth(&messages, depth)
                .await
                .map_err(Error::Model)?
        };
        let source = match reply {
            ModelReply::Code(code) => code,
            ModelReply::Truncated(prefix) => {
                if b.sdk {
                    return Err(Error::Model(
                        "The model output was cut off at its token limit".into(),
                    ));
                }
                tree.host.event(Event::ModelOutputTruncated { depth });
                if !prefix.is_empty() {
                    self.session.push(Role::Assistant, prefix)
                }
                self.session.push(Role::User,"The model output was cut off at its token limit. Nothing ran. Send a smaller complete script.".into());
                return Ok(None);
            }
        };
        let (evaluation, _, finished) = self.session.step(b, &source, self.expected).await?;
        Ok(finished.then_some(evaluation.value))
    }
}

// Standalone SDK callers and isolated JS children have no SessionActor.
pub(crate) async fn drive_locally(turn: &mut Turn<'_>) -> Result<Value, Error> {
    loop {
        if let Some(value) = turn.step().await? {
            return Ok(value);
        }
    }
}

struct Checkpoint {
    realm: Arc<xai_js_repl::Snapshot>,
    messages: Vec<Message>,
    history: Vec<Value>,
    last: Option<Value>,
}

/// A console keeps one realm. A child invocation always owns a fresh session.
#[derive(Default)]
pub struct Session {
    limits: Limits,
    repl: Option<Repl>,
    last_result: Option<Value>,
    history: Vec<Value>,
    messages: Vec<Message>,
    interrupted: bool,
    checkpoint: Option<Checkpoint>,
}

impl Session {
    pub fn with_limits(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    pub fn variables(&self) -> &BTreeMap<String, Value> {
        static EMPTY: BTreeMap<String, Value> = BTreeMap::new();
        self.repl.as_ref().map_or(&EMPTY, Repl::variables)
    }
    pub fn last_result(&self) -> Option<&Value> {
        self.last_result.as_ref()
    }
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.messages.clear();
    }
    pub fn clear(&mut self) {
        *self = Self::with_limits(self.limits);
    }

    /// Replace this session's checkpoint. External effects and budgets are never restored.
    pub async fn snapshot(&mut self) -> Result<(), Error> {
        let realm = self
            .repl
            .as_ref()
            .filter(|_| !self.interrupted)
            .ok_or_else(|| Error::Evaluation("No live Jaz session".into()))?
            .snapshot()
            .await?;
        self.checkpoint = Some(Checkpoint {
            realm: Arc::new(realm),
            messages: self.messages.clone(),
            history: self.history.clone(),
            last: self.last_result.clone(),
        });
        Ok(())
    }

    pub async fn restore(&mut self) -> Result<(), Error> {
        let saved = self
            .checkpoint
            .as_ref()
            .filter(|_| !self.interrupted)
            .ok_or_else(|| Error::Evaluation("No Jaz checkpoint".into()))?;
        self.interrupted = true;
        self.repl
            .as_mut()
            .unwrap()
            .restore(saved.realm.clone())
            .await?;
        self.messages.clone_from(&saved.messages);
        self.history.clone_from(&saved.history);
        self.last_result.clone_from(&saved.last);
        self.interrupted = false;
        Ok(())
    }

    async fn init(&mut self, b: &Bridge, inputs: &Value) -> Result<(), Error> {
        let data = inputs
            .as_object()
            .ok_or_else(|| Error::Evaluation("Expected an object of named inputs".into()))?;
        if self.interrupted {
            self.clear();
            b.tree.host.event(Event::ReplRestarted { depth: b.depth });
        }
        if self.repl.is_none() {
            let mut code = format!("{}\n{}\n", cell::PRELUDE, HELPERS);
            if !b.sdk {
                code.push_str("let task, jaz_last;\n");
            }
            let empty = serde_json::Map::new();
            let scope = if b.sdk {
                b.tree
                    .scope
                    .as_object()
                    .ok_or_else(|| Error::Evaluation("Expected scope object".into()))?
            } else {
                &empty
            };
            for (name, value) in scope.iter().chain(data) {
                if name != "task" {
                    validate_data_name(name)?;
                }
                if scope.contains_key(name) && data.contains_key(name) {
                    return Err(Error::Evaluation(format!(
                        "Input conflicts with scope: {name}"
                    )));
                }
                if name == "task" && !b.sdk {
                    continue;
                }
                code.push_str(&format!("const {name}={};\n", literal(value)?));
            }
            if code.len() > 2 * MAX_SOURCE {
                return Err(Error::Limit("input size"));
            }
            self.repl = Some(Repl::start(&code).await?);
        }
        if !b.sdk
            && let Some(task) = data.get("task")
        {
            self.bind("task", task, true).await?;
        }
        Ok(())
    }

    async fn bind(&mut self, name: &str, v: &Value, exists: bool) -> Result<(), Error> {
        let source = format!(
            "{}{name}={};void 0;",
            if exists { "" } else { "let " },
            literal(v)?
        );
        self.repl.as_mut().unwrap().eval(&source).await?;
        Ok(())
    }

    pub async fn bind_data(
        &mut self,
        name: &str,
        value: &Value,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        validate_data_name(name)?;
        let tree = Tree::new(host, self.limits, cancel, json!({}));
        tree.bounded(async {
            self.init(&Bridge::root(tree.clone(), false), &json!({}))
                .await?;
            self.bind(name, value, self.variables().contains_key(name))
                .await
        })
        .await
    }

    pub async fn eval(
        &mut self,
        source: &str,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Evaluation, Error> {
        let tree = Tree::new(host, self.limits, cancel, json!({}));
        let mut b = Bridge::root(tree.clone(), false);
        tree.bounded(async {
            self.init(&b, &json!({})).await?;
            let (evaluation, error, _) = self.step(&mut b, source, ValueType::Any).await?;
            if let Some(e) = error {
                return Err(Error::Evaluation(e));
            }
            Ok(evaluation)
        })
        .await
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
        self.prompt_capture(task, expected, None, host, cancel)
            .await
    }

    pub async fn prompt_capture(
        &mut self,
        task: &str,
        expected: ValueType,
        name: Option<&str>,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
    ) -> Result<Value, Error> {
        self.prompt_capture_with_driver(task, expected, name, host, cancel, drive_locally)
            .await
    }

    /// Keep capture, cancellation and binding updates inside the REPL boundary.
    pub async fn prompt_capture_with_driver(
        &mut self,
        task: &str,
        expected: ValueType,
        name: Option<&str>,
        host: Arc<dyn Host>,
        cancel: CancellationToken,
        drive: impl AsyncFnOnce(&mut Turn<'_>) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        if let Some(name) = name {
            validate_data_name(name)?
        }
        let tree = Tree::new(host, self.limits, cancel, json!({}));
        let mut b = Bridge::root(tree.clone(), false);
        tree.bounded(async {
            let value = self
                .run_with_driver(&mut b, json!({"task":task}), expected, drive)
                .await?;
            let mut code = String::new();
            if let Some(name) = name {
                let decl = if self.variables().contains_key(name) {
                    ""
                } else {
                    "let "
                };
                code.push_str(&format!("{decl}{name}={};", literal(&value)?));
            }
            code.push_str(&format!("jaz_last={};void 0;", literal(&value)?));
            self.repl.as_mut().unwrap().eval(&code).await?;
            self.last_result = Some(value.clone());
            Ok(value)
        })
        .await
    }

    pub(crate) async fn run(
        &mut self,
        b: &mut Bridge,
        inputs: Value,
        expected: ValueType,
    ) -> Result<Value, Error> {
        self.run_with_driver(b, inputs, expected, drive_locally)
            .await
    }

    async fn run_with_driver(
        &mut self,
        b: &mut Bridge,
        inputs: Value,
        expected: ValueType,
        drive: impl AsyncFnOnce(&mut Turn<'_>) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let depth = b.depth;
        b.tree.host.event(Event::InvokeStarted { depth });
        let result = async {
            self.init(b, &inputs).await?;
            let system = b.instructions(expected)?;
            self.push_inputs(inputs);
            let remaining = self.limits.iterations;
            drive(&mut Turn {
                session: self,
                bridge: b,
                system,
                expected,
                remaining,
            })
            .await
        }
        .await;
        b.tree.host.event(Event::InvokeFinished { depth });
        result
    }

    fn push_inputs(&mut self, inputs: Value) {
        let input = inputs
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| format!("{k} = {}", brief(v.to_string(), 8192)))
            .collect::<Vec<_>>()
            .join("\n");
        self.push(
            Role::User,
            format!(
                "Named inputs:\n{input}\nAvailable bindings: {:?}",
                self.variables()
            ),
        );
    }

    fn push(&mut self, role: Role, text: String) {
        self.messages.push(Message {
            role,
            content: brief(text, 32768),
        });
        while self.messages.len() > 64
            || self.messages.iter().map(|m| m.content.len()).sum::<usize>() > 128 * 1024
        {
            self.messages.remove(0);
        }
    }

    async fn step(
        &mut self,
        b: &mut Bridge,
        source: &str,
        expected: ValueType,
    ) -> Result<(Evaluation, Option<String>, bool), Error> {
        if source.len() > MAX_SOURCE {
            return Err(Error::Limit("code cell size"));
        }
        let source = cell::javascript_source(source);
        let tree = b.tree.clone();
        let depth = b.depth;
        let cell_id = tree.next_cell.fetch_add(1, Ordering::Relaxed);
        b.cell_id = cell_id;
        b.effects.clear();
        tree.host.event(Event::CodeStarted {
            depth,
            cell_id,
            source: source.to_owned(),
        });
        // Dropping an in-flight future (e.g. Ctrl+C in the UI) must invalidate this realm.
        self.interrupted = true;
        let repl = self.repl.as_mut().unwrap();
        let history = literal(&json!(self.history))?;
        repl.eval(&format!("__history__=__freezeHistory({history});void 0;"))
            .await?;
        let result = cell::execute(repl, source, b.sdk, b, tree.cancel.clone()).await;
        self.interrupted = matches!(
            result,
            Err(xai_js_repl::Error::Worker(_) | xai_js_repl::Error::Cancelled)
        );
        let fatal = |e: Error| {
            tree.host.event(Event::CodeFinished {
                depth,
                cell_id,
                evaluation: None,
                error: Some(e.to_string()),
                finished: true,
            });
            e
        };
        if let Some(e) = tree.failure.lock().unwrap().clone() {
            return Err(fatal(e));
        }
        let mut error = None;
        let mut finished = false;
        let mut evaluation = Evaluation {
            output: vec![],
            value: Value::Null,
        };
        match result {
            Ok(Outcome::Continue(v)) => {
                evaluation.output = v.output;
                evaluation.value = v.value;
            }
            Ok(Outcome::Return(mut v)) => {
                let validation = if !expected.accepts(&v) {
                    Err(format!(
                        "Expected {}, got {}",
                        expected.name(),
                        brief(v.to_string(), 128)
                    ))
                } else if v.to_string().len() > MAX_RESULT {
                    Err("Return exceeds 32 KiB".into())
                } else {
                    check_data(&v)
                        .map_err(|e| e.to_string())
                        .and_then(|_| b.validate(&mut v))
                        .and_then(|_| tree.host.validate_return(&v, depth))
                };
                match validation {
                    Ok(()) => {
                        finished = true;
                        evaluation.value = v
                    }
                    Err(e) => error = Some(e),
                }
            }
            Ok(Outcome::Raise(e)) => {
                tree.host.event(Event::CodeFinished {
                    depth,
                    cell_id,
                    evaluation: None,
                    error: Some(e.clone()),
                    finished: true,
                });
                return Err(Error::Evaluation(e));
            }
            Err(xai_js_repl::Error::Evaluation(e)) if e == xai_js_repl::ENGINE_LIMIT => {
                self.interrupted = true;
                return Err(fatal(Error::Limit("engine resource")));
            }
            Err(xai_js_repl::Error::Evaluation(e)) => error = Some(e),
            Err(e) => return Err(fatal(e.into())),
        }
        if let Some(message) = &mut error
            && !b.effects.is_empty()
        {
            message.push_str(&format!(
                "\nHost operations are not rolled back: {}. Check before retrying.",
                b.effects.join(", ")
            ));
        }
        let observation = error.clone().unwrap_or_else(|| {
            let mut output = evaluation.output.clone();
            if !finished && !evaluation.value.is_null() {
                output.push(evaluation.value.to_string())
            }
            output.join("\n")
        });
        self.history.push(json!({"llm_response":brief(source.to_owned(),8192),"repl_output":brief(observation.clone(),8192),"repl_exception":error.as_ref().map(|e|brief(e.clone(),2048))}));
        while self.history.len() > 32
            || self
                .history
                .iter()
                .map(|e| e.to_string().len())
                .sum::<usize>()
                > 64 * 1024
        {
            self.history.remove(0);
        }
        self.push(Role::Assistant, source.to_owned());
        self.push(
            Role::User,
            if finished {
                format!("Returned: {}", evaluation.value)
            } else {
                observation
            },
        );
        tree.host.event(Event::CodeFinished {
            depth,
            cell_id,
            evaluation: Some(evaluation.clone()),
            error: error.clone(),
            finished,
        });
        Ok((evaluation, error, finished))
    }
}
