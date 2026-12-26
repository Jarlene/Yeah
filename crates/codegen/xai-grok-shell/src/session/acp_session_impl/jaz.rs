//! Connect the Jaz REPL to the active Grok model and permissioned tools.

#[path = "jaz/archive.rs"]
mod archive;
#[path = "jaz/context.rs"]
mod context;
#[path = "jaz/invoke.rs"]
mod invoke;
#[path = "jaz/subagent.rs"]
mod subagent;
#[path = "jaz/trace.rs"]
mod trace;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use futures::StreamExt as _;
use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{
    Evaluation, Event, Host, MAX_PARALLEL_INVOKES, Message, ModelReply, Session, ToolSpec,
    ValueType,
};
use xai_grok_sampler::RequestId;
use xai_grok_sampling_types::{LengthPolicy, SamplingError, StopReason};
use xai_grok_tools::types::tool::ToolKind;

use super::*;
use trace::Trace;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum JazMode {
    #[default]
    Inactive,
    Prompt,
    JavaScript,
}

impl JazMode {
    fn toggle_input(self, input: &str) -> Option<&str> {
        let rest = input.trim_start().strip_prefix('!')?.trim_start();
        // In JavaScript, both `!flag` and `! flag` are unary negation.
        (self != Self::JavaScript || rest.is_empty()).then_some(rest)
    }
}

#[derive(Default)]
pub(crate) struct JazState {
    mode: Cell<JazMode>,
    pub(super) child_sampling_gate: Option<Arc<tokio::sync::Semaphore>>,
    session: Mutex<Session>,
    trace: RefCell<Trace>,
    skip_save: Cell<bool>,
    preview: RefCell<Option<(RequestId, Weak<RefCell<JazCodePreview>>)>>,
}

impl JazState {
    pub(super) fn with_sampling_gate(
        child_sampling_gate: Option<Arc<tokio::sync::Semaphore>>,
    ) -> Self {
        Self {
            child_sampling_gate,
            ..Default::default()
        }
    }

    // The sampler also delivers unrelated background requests. Only the live
    // Jaz root owns a preview. Cancelling the waiting future drops that owner.
    pub(super) fn preview_chunk(&self, id: &RequestId, delta: &str) -> Option<String> {
        let slot = self.preview.borrow();
        let (current, preview) = slot.as_ref()?;
        if current != id {
            return None;
        }
        let chunk = preview.upgrade()?.borrow_mut().push(delta);
        (!chunk.is_empty()).then_some(chunk)
    }
}

pub(super) enum JazTurn {
    Input,
    Command(String),
    Skill,
}

pub(super) fn is_execution(input: &str) -> bool {
    matches!(
        JazCommand::parse(input),
        JazCommand::Code(_) | JazCommand::Invoke(_) | JazCommand::Prompt(_)
    )
}

#[derive(Debug, PartialEq, Eq)]
enum JazCommand<'a> {
    Open,
    Exit,
    JavaScriptMode,
    PromptMode,
    Variables,
    Clear,
    Reset,
    Steps,
    Load(&'a str),
    Save(bool),
    Inspect(&'a str),
    Help,
    Code(&'a str),
    Invoke(&'a str),
    Prompt(&'a str),
}

impl<'a> JazCommand<'a> {
    fn parse(input: &'a str) -> Self {
        match input.trim() {
            "" => Self::Open,
            "exit" => Self::Exit,
            "js" | "javascript" => Self::JavaScriptMode,
            "prompt" => Self::PromptMode,
            "vars" => Self::Variables,
            "clear" => Self::Clear,
            "reset" => Self::Reset,
            "steps" => Self::Steps,
            "load" => Self::Load(""),
            "save on" => Self::Save(true),
            "save off" => Self::Save(false),
            "help" | "code" | "rust" | "invoke" => Self::Help,
            input if input.starts_with('?') => Self::Inspect(input[1..].trim()),
            input => match input.split_once(char::is_whitespace) {
                Some(("code", code)) => Self::Code(code.trim_start()),
                Some(("invoke", input)) => Self::Invoke(input.trim_start()),
                Some(("load", id)) => Self::Load(id.trim()),
                _ => Self::Prompt(input),
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PromptCapture<'a> {
    task: &'a str,
    name: Option<&'a str>,
    expected: ValueType,
}

impl<'a> PromptCapture<'a> {
    fn parse(input: &'a str) -> Result<Self, String> {
        let task_only = Self {
            task: input,
            name: None,
            expected: ValueType::Any,
        };
        let Some((binding, task)) = input.split_once("<-") else {
            return Ok(task_only);
        };
        let (name, ty) = binding.split_once(':').unwrap_or((binding, "any"));
        let name = name.trim();
        if !js_identifier(name) {
            return Ok(task_only);
        }
        if name != "jaz_last" {
            xai_grok_jaz::validate_data_name(name).map_err(|error| error.to_string())?;
        }
        let expected = match ty.trim() {
            "any" => ValueType::Any,
            "boolean" | "bool" => ValueType::Boolean,
            "int" => ValueType::Integer,
            "float" | "f64" | "number" => ValueType::Number,
            "string" | "str" | "String" => ValueType::String,
            "list" | "Vec" | "array" => ValueType::Array,
            "dict" | "BTreeMap" | "object" => ValueType::Object,
            "()" | "null" => ValueType::Null,
            other => {
                return Err(format!(
                    "Unsupported Jaz result type `{other}`. Use `/jaz help` for supported types."
                ));
            }
        };
        let task = task.trim();
        if task.is_empty() {
            return Err("Add a task after `<-`.".into());
        }
        Ok(Self {
            task,
            name: Some(name),
            expected,
        })
    }
}

fn js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, '_' | '$'))
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$'))
}

const JAZ_HELP: &str = "**Jaz commands**\n\n\
Send a task, or enter `name: type <- task` to capture a typed result. Types are \
`any`, `boolean`, `int`, `number`, `string`, `array`, `object`, and `null`.\n\n\
- Enter `!` alone to switch between prompt and JavaScript input. You can also use `/jaz js` (or `/jaz javascript`) and `/jaz prompt`.\n\
- `?name` inspects a JavaScript variable. `?_` shows the latest task result, available as `jaz_last` in JavaScript.\n\
- `/jaz code <JavaScript>` runs a JavaScript cell in JillClimb. `/jaz vars` lists variables and types.\n\
- `/jaz invoke <task or JSON object>` runs the Jaz SDK in a fresh realm using the active model and approved tools.\n\
- `invoke_parallel([{task: \"A\", inputs: {}}, {task: \"B\", inputs: {}}])` runs isolated tasks and returns ordered JSON.\n\
- `invoke(\"task\", {}, [])` gives a child no tools. List tool names to allow a subset.\n\
- `subagent({prompt: \"...\"})` runs a foreground Yeah Task when available. Read its `.text` report.\n\
- `rlm(\"question\", context)` queries text in a read-only JavaScript session.\n\
- `/jaz steps` shows the last turn's cells and observations.\n\
- `/jaz load [session-id [turn]]` lists or opens saved Jaz turns.\n\
- `/jaz save on|off` controls saving future Jaz turns in this session.\n\
- `/jaz clear` starts a fresh conversation and keeps live JavaScript variables.\n\
- `/jaz reset` clears the conversation, variables, and last turn.\n\
- `/jaz exit` returns to Grok.";

type HostReply<T> = oneshot::Sender<Result<T, String>>;
type ChildCompletion = (Vec<Message>, HostReply<ModelReply>);

fn model_reply(response: &ConversationResponse) -> Result<ModelReply, String> {
    match response.stop_reason {
        Some(StopReason::Length)
            if response.raw_stop_reason.as_deref() == Some("model_context_window_exceeded") =>
        {
            return Err("Jaz reached the model's context limit. Use /jaz clear to keep the JavaScript variables and start a fresh conversation.".into());
        }
        Some(StopReason::Length) => return Ok(ModelReply::Truncated(response.assistant_text())),
        Some(StopReason::ContentFilter) => {
            return Err("The provider filtered the model response.".into());
        }
        Some(StopReason::ToolCalls) => {
            return Err("Jaz requires JavaScript, not native tool calls.".into());
        }
        _ if !response.tool_calls().is_empty() => {
            return Err("Unexpected native tool call in a Jaz response.".into());
        }
        _ => {}
    }
    Ok(ModelReply::Code(response.assistant_text()))
}

async fn reply_while_open<T>(
    mut reply: HostReply<T>,
    work: impl Future<Output = Result<T, String>>,
) {
    tokio::select! {
        biased;
        () = reply.closed() => {}
        result = work => { let _ = reply.send(result); }
    }
}

enum Request {
    Complete(Vec<Message>, HostReply<ModelReply>),
    Tool(String, Value, HostReply<Value>),
    Event(Event),
}

struct GrokJazHost {
    requests: mpsc::UnboundedSender<Request>,
    children: mpsc::UnboundedSender<ChildCompletion>,
    tools: Vec<ToolSpec>,
}

impl GrokJazHost {
    async fn request<T, R>(
        queue: &mpsc::UnboundedSender<R>,
        build: impl FnOnce(HostReply<T>) -> R,
    ) -> Result<T, String> {
        let (reply, result) = oneshot::channel();
        queue
            .send(build(reply))
            .map_err(|_| "Jaz turn ended".to_owned())?;
        result.await.map_err(|_| "Jaz turn ended".to_owned())?
    }
}

#[async_trait::async_trait]
impl Host for GrokJazHost {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        match self.complete_cell(messages).await? {
            ModelReply::Code(source) => Ok(source),
            ModelReply::Truncated(_) => Err(SamplingError::MaxTokensTruncation.to_string()),
        }
    }

    async fn complete_cell(&self, messages: &[Message]) -> Result<ModelReply, String> {
        self.complete_cell_at_depth(messages, 0).await
    }

    async fn complete_cell_at_depth(
        &self,
        messages: &[Message],
        depth: usize,
    ) -> Result<ModelReply, String> {
        if depth == 0 {
            Self::request(&self.requests, |reply| {
                Request::Complete(messages.to_vec(), reply)
            })
            .await
        } else {
            Self::request(&self.children, |reply| (messages.to_vec(), reply)).await
        }
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.tools.clone()
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Err(format!("Tool `{name}` is unavailable in this Jaz session"));
        }
        if !arguments.is_object() {
            return Err("Jaz tool arguments must be a JSON object".into());
        }
        Self::request(&self.requests, |reply| {
            Request::Tool(name.to_owned(), arguments, reply)
        })
        .await
    }

    fn event(&self, event: Event) {
        let _ = self.requests.send(Request::Event(event));
    }
}

struct JazSampling {
    model: Option<String>,
    conversation_id: String,
    context: context::JazContext,
    rate_limit_retry_threshold: Option<u32>,
}

impl SessionActor {
    pub(super) fn jaz_available(&self) -> bool {
        !self.is_chat_kind && !self.startup_hints.is_subagent
    }

    pub(super) fn jaz_mode_active(&self) -> bool {
        self.jaz.mode.get() != JazMode::Inactive
    }

    pub(super) async fn execute_jaz_command(&self, input: &str) -> PromptTurnResult {
        self.execute_jaz(JazCommand::parse(input)).await
    }

    async fn execute_jaz(&self, command: JazCommand<'_>) -> PromptTurnResult {
        let reply = match command {
            JazCommand::Open => {
                return self.set_jaz_mode(
                    JazMode::Prompt,
                    "**Jaz mode active**\n\nSend a task, use `!` to switch to JavaScript, or type `/jaz help`.",
                ).await;
            }
            JazCommand::Exit => {
                return self
                    .set_jaz_mode(JazMode::Inactive, "**Jaz mode closed**")
                    .await;
            }
            JazCommand::JavaScriptMode => {
                return self
                    .set_jaz_mode(JazMode::JavaScript, "**Jaz JavaScript input mode**")
                    .await;
            }
            JazCommand::PromptMode => {
                return self
                    .set_jaz_mode(JazMode::Prompt, "**Jaz prompt input mode**")
                    .await;
            }
            JazCommand::Variables => {
                let session = self.jaz.session.lock().await;
                let variables = serde_json::to_value(session.variables()).unwrap_or(Value::Null);
                format!("**Jaz variables**\n\n{}", render_value(&variables))
            }
            JazCommand::Clear => {
                self.jaz.session.lock().await.clear_history();
                "Jaz conversation cleared. JavaScript variables are still available.".to_owned()
            }
            JazCommand::Reset => {
                self.jaz.session.lock().await.clear();
                self.jaz.trace.borrow_mut().reset();
                "Jaz variables and history cleared.".to_owned()
            }
            JazCommand::Steps => self.jaz.trace.borrow().last_steps(),
            JazCommand::Load(input) => self.jaz_load(input).await,
            JazCommand::Save(enabled) => {
                self.jaz.skip_save.set(!enabled);
                if enabled {
                    "Jaz will save subsequent turns in this Grok session.".into()
                } else {
                    "Jaz step archives are disabled for subsequent turns in this session.".into()
                }
            }
            JazCommand::Inspect("_") => self.jaz.session.lock().await.last_result().map_or_else(
                || "Jaz has no previous task result.".into(),
                |value| format!("**Jaz last result**\n\n{}", render_value(value)),
            ),
            JazCommand::Inspect(name) => {
                if js_identifier(name)
                    && self.jaz.session.lock().await.variables().contains_key(name)
                {
                    return self.run_jaz(JazCommand::Inspect(name), None).await;
                }
                "No such Jaz variable. Use `/jaz vars` to see the available names.".into()
            }
            JazCommand::Help => JAZ_HELP.into(),
            command => return self.run_jaz(command, None).await,
        };
        self.send_host_turn_slash_command_output(&reply).await;
        ok_end_turn(0, None)
    }

    async fn jaz_load(&self, input: &str) -> String {
        use crate::session::persistence::{
            find_persisted_session_dir_by_id_result, list_summaries,
        };

        if input.is_empty() {
            let summaries = match list_summaries(Some(&self.session_info.cwd)).await {
                Ok(summaries) => summaries,
                Err(error) => return format!("Could not list saved Jaz sessions: {error}"),
            };
            let found = tokio::task::spawn_blocking(move || {
                summaries
                    .into_iter()
                    .filter(|summary| {
                        archive::has_turns(&crate::session::persistence::session_dir(&summary.info))
                            .unwrap_or(false)
                    })
                    .take(12)
                    .map(|summary| summary.info.id.0.to_string())
                    .collect::<Vec<_>>()
            })
            .await;
            return match found {
                Ok(ids) if ids.is_empty() => "No saved Jaz turns in this workspace.".into(),
                Ok(ids) => format!(
                    "**Saved Jaz sessions**\n\nUse `/jaz load <session-id>` to open a session.\n\n{}",
                    code_preview(&ids.join("\n")),
                ),
                Err(error) => format!("Could not list saved Jaz sessions: {error}"),
            };
        }

        let mut words = input.split_whitespace();
        let Some(id) = words.next() else {
            return "Usage: `/jaz load [session-id [turn]]`.".into();
        };
        let turn = match words.next().map(str::parse::<usize>).transpose() {
            Ok(turn) if turn != Some(0) && words.next().is_none() => turn,
            _ => return "Use a positive turn number after the session ID.".into(),
        };
        if id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return "Use a session ID from `/jaz load`.".into();
        }
        let id = id.to_owned();
        let loaded = tokio::task::spawn_blocking(move || {
            find_persisted_session_dir_by_id_result(&id)?
                .map(|directory| archive::load(&directory))
                .transpose()
        })
        .await;
        match loaded {
            Ok(Ok(Some(archive))) if archive.turn_count() > 0 => {
                let count = archive.turn_count();
                let Some(steps) = archive.steps_markdown(turn) else {
                    return format!("Choose a turn from 1 through {count} in the loaded archive.");
                };
                let shown = turn.unwrap_or(count);
                let range = if archive.truncated() {
                    "recent saved turns"
                } else {
                    "saved turns"
                };
                let binding = match self.bind_saved_jaz_turn(&archive.binding(turn)).await {
                    Ok(name) => format!("Snapshot available as `{name}`."),
                    Err(error) => format!("Could not bind the snapshot: {error}"),
                };
                format!("**Jaz archive** · turn {shown} of {count} {range}\n\n{binding}\n\n{steps}")
            }
            Ok(Ok(_)) => "No saved Jaz turns for that session.".into(),
            Ok(Err(error)) => format!("Could not load Jaz archive: {error}"),
            Err(error) => format!("Could not load Jaz archive: {error}"),
        }
    }

    async fn bind_saved_jaz_turn(&self, value: &Value) -> Result<String, String> {
        let mut session = self.jaz.session.lock().await;
        let name = std::iter::once("prev".to_owned())
            .chain((2..=128).map(|index| format!("prev{index}")))
            .find(|name| !session.variables().contains_key(name))
            .ok_or("Every Jaz snapshot variable name is already in use.")?;
        let (requests, _) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost {
            requests,
            children: mpsc::unbounded_channel().0,
            tools: Vec::new(),
        });
        session
            .bind_data(&name, value, host, CancellationToken::new())
            .await
            .map_err(|error| error.to_string())?;
        Ok(name)
    }

    async fn set_jaz_mode(&self, mode: JazMode, message: &str) -> PromptTurnResult {
        self.jaz.mode.set(mode);
        let mut meta = serde_json::Map::new();
        meta.insert(
            crate::session::storage::HOST_TURN_META_KEY.into(),
            Value::Bool(true),
        );
        meta.insert(
            "grokJazActive".into(),
            Value::Bool(mode != JazMode::Inactive),
        );
        self.send_slash_command_output_with_meta(message, Some(meta))
            .await;
        ok_end_turn(0, None)
    }

    pub(super) async fn execute_jaz_turn(
        &self,
        turn: JazTurn,
        blocks: &[acp::ContentBlock],
        skill: Option<String>,
    ) -> PromptTurnResult {
        if let JazTurn::Command(input) = turn {
            return self.execute_jaz_command(&input).await;
        }
        let mut lines = Vec::new();
        for block in blocks {
            match block {
                acp::ContentBlock::Text(text) => lines.push(text.text.as_str()),
                _ => {
                    self.send_host_turn_slash_command_output(
                        "Jaz accepts text input. Use `/jaz exit` to send attachments in Grok.",
                    )
                    .await;
                    return ok_end_turn(0, None);
                }
            }
        }
        let text = lines.join("\n");
        if matches!(turn, JazTurn::Skill) {
            return self.run_jaz(JazCommand::Prompt(&text), skill).await;
        }
        let mut mode = self.jaz.mode.get();
        let mut input = text.as_str();
        if let Some(after_toggle) = mode.toggle_input(&text) {
            mode = match mode {
                JazMode::JavaScript => JazMode::Prompt,
                _ => JazMode::JavaScript,
            };
            self.jaz.mode.set(mode);
            self.send_host_turn_slash_command_output(match mode {
                JazMode::JavaScript => "**Jaz JavaScript input mode**",
                _ => "**Jaz prompt input mode**",
            })
            .await;
            input = after_toggle;
            if input.is_empty() {
                return ok_end_turn(0, None);
            }
        }
        let command = if let Some(name) = input.trim().strip_prefix('?') {
            JazCommand::Inspect(name.trim())
        } else if mode == JazMode::JavaScript {
            JazCommand::Code(input)
        } else {
            JazCommand::Prompt(input)
        };
        self.execute_jaz(command).await
    }

    async fn run_jaz(&self, command: JazCommand<'_>, skill: Option<String>) -> PromptTurnResult {
        let inspect = matches!(command, JazCommand::Inspect(_));
        let manual = !matches!(command, JazCommand::Prompt(_) | JazCommand::Invoke(_));
        let intent = match command {
            JazCommand::Code(text)
            | JazCommand::Prompt(text)
            | JazCommand::Inspect(text)
            | JazCommand::Invoke(text) => text,
            _ => unreachable!("Jaz control commands are routed before evaluation"),
        };
        let capture = if !matches!(command, JazCommand::Prompt(_)) {
            None
        } else {
            match PromptCapture::parse(intent) {
                Ok(capture) => Some(capture),
                Err(error) => {
                    self.send_host_turn_slash_command_output(&error).await;
                    return ok_end_turn(0, None);
                }
            }
        };
        if !inspect {
            self.jaz.trace.borrow_mut().begin(intent, manual);
        }
        let inputs = match command {
            JazCommand::Invoke(input) => Some(invoke::inputs(input)),
            _ => None,
        };
        let task = capture.as_ref().map(|c| c.task).or_else(|| {
            inputs
                .as_ref()?
                .as_ref()
                .ok()
                .map(|v| v["task"].as_str().unwrap_or_default())
        });
        let context = self.jaz_context(task, skill).await;
        let mut task_name = None;
        let bridge = self.tool_bridge_handle();
        let tools = bridge
            .tool_definitions_builtins_only()
            .await
            .into_iter()
            .filter_map(|definition| {
                let tool = definition.function;
                let kind = bridge.tool_kind(&tool.name);
                if kind == Some(ToolKind::Task) {
                    task_name = Some(tool.name);
                    return Some(subagent::spec());
                }
                jaz_tool_allowed(kind).then(|| ToolSpec {
                    name: tool.name,
                    description: clean_preview(tool.description.as_deref().unwrap_or(""), 600),
                    parameters: tool.parameters,
                })
            })
            .collect();
        let (requests, mut pending) = mpsc::unbounded_channel();
        let (children, mut child_calls) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost {
            requests,
            children,
            tools,
        });
        let cancel = CancellationToken::new();
        let _turn_cancel = cancel.clone().drop_guard();
        let config = self.chat_state_handle.get_sampling_config().await;
        let sampling = JazSampling {
            rate_limit_retry_threshold: config.as_ref().and_then(|c| c.rate_limit_retry_threshold),
            model: config.map(|c| c.model),
            context,
            conversation_id: format!("jaz-{}", uuid::Uuid::new_v4()),
        };
        let stream = matches!(command, JazCommand::Prompt(_));
        let drive = async |turn: &mut xai_grok_jaz::Turn<'_>| {
            self.run_agent_loop(async |loop_index| {
                if self.max_turns.is_some_and(|max| loop_index as usize > max) {
                    return Err(xai_grok_jaz::Error::IterationLimit);
                }
                turn.step().await
            })
            .await
        };
        let run = async {
            match command {
                JazCommand::Code(code) | JazCommand::Inspect(code) => self
                    .jaz
                    .session
                    .lock()
                    .await
                    .eval(code, host, cancel)
                    .await
                    .map(render_eval),
                JazCommand::Invoke(_) => {
                    xai_grok_jaz::invoke_with_driver(inputs.unwrap()?, host, cancel, drive)
                        .await
                        .map(|value| format!("**Jaz result**\n\n{}", render_value(&value)))
                }
                JazCommand::Prompt(_) => {
                    let capture = capture.as_ref().expect("prompt capture was parsed");
                    self.jaz
                        .session
                        .lock()
                        .await
                        .prompt_capture_with_driver(
                            capture.task,
                            capture.expected,
                            capture.name,
                            host,
                            cancel,
                            drive,
                        )
                        .await
                        .map(|value| match capture.name {
                            Some(name) => format!(
                                "**Jaz result stored in `{name}`**\n\n{}",
                                render_value(&value)
                            ),
                            None => format!("**Jaz result**\n\n{}", render_value(&value)),
                        })
                }
                _ => unreachable!("Jaz control commands are routed before evaluation"),
            }
        };
        tokio::pin!(run);
        let result = {
            // Only child inference may overlap. Approval and trace events stay on
            // the actor's FIFO, and only the root can stream partial JavaScript.
            let infer = futures::stream::poll_fn(|cx| child_calls.poll_recv(cx))
                .for_each_concurrent(MAX_PARALLEL_INVOKES, |(messages, reply)| {
                    reply_while_open(reply, self.complete_jaz(&sampling, messages, false, false))
                });
            let service = async {
                while let Some(request) = pending.recv().await {
                    match request {
                        Request::Complete(messages, reply) => {
                            reply_while_open(
                                reply,
                                self.complete_jaz(&sampling, messages, true, stream),
                            )
                            .await;
                        }
                        Request::Tool(name, arguments, reply) => {
                            let model = sampling.model.clone();
                            reply_while_open(reply, async {
                                let (name, arguments) = if name == subagent::NAME {
                                    (
                                        task_name.as_deref().ok_or("Native Task unavailable")?,
                                        subagent::arguments(arguments)?,
                                    )
                                } else {
                                    (name.as_str(), arguments)
                                };
                                self.execute_jaz_tool(name, arguments, model, intent).await
                            })
                            .await;
                        }
                        Request::Event(event) if !inspect => {
                            self.render_jaz_event(event, manual).await
                        }
                        Request::Event(_) => {}
                    }
                }
            };
            // A timed-out Jaz cell must be able to end while the host is awaiting
            // inference or tool approval. Dropping the service cancels that wait.
            tokio::select! {
                result = &mut run => result,
                _ = async { tokio::join!(service, infer); } => run.await,
            }
        };
        if !inspect {
            while let Ok(request) = pending.try_recv() {
                if let Request::Event(event) = request {
                    self.render_jaz_event(event, manual).await;
                }
            }
        }
        let response = match result {
            Ok(response) => {
                if !inspect {
                    self.jaz.trace.borrow_mut().finish(Ok(&response));
                }
                response
            }
            Err(error) => {
                let error = error.to_string();
                if !inspect {
                    self.jaz.trace.borrow_mut().finish(Err(&error));
                }
                format!("**Jaz error**\n\n{error}")
            }
        };
        if !inspect && !self.jaz.skip_save.get() {
            self.save_jaz_turn().await;
        }
        self.send_host_turn_slash_command_output(&format!("\n\n{response}"))
            .await;
        ok_end_turn(0, None)
    }

    async fn save_jaz_turn(&self) {
        let Some(turn) = self.jaz.trace.borrow().last().cloned() else {
            return;
        };
        let info = self.session_info.clone();
        let result = tokio::task::spawn_blocking(move || {
            let directory = crate::session::persistence::ensure_owner_only_session_dir(&info)?;
            archive::append(&directory, &turn)
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "could not save Jaz turn"),
            Err(error) => tracing::warn!(%error, "Jaz archive task failed"),
        }
    }

    async fn complete_jaz(
        &self,
        sampling: &JazSampling,
        messages: Vec<Message>,
        root: bool,
        stream: bool,
    ) -> Result<ModelReply, String> {
        let request_id = RequestId::random();
        let request = ConversationRequest {
            items: sampling.context.items(messages, root)?,
            model: sampling.model.clone(),
            // Use the active model's configured budget. Preserve any partial
            // code as feedback for Jaz, never as executable JavaScript.
            length_policy: LengthPolicy::CompletePartial,
            x_grok_conv_id: Some(sampling.conversation_id.clone()),
            x_grok_req_id: Some(format!("xai-jaz-{}", request_id.as_str())),
            x_grok_session_id: Some(self.session_id_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            max_output_tokens: self
                .tool_context
                .clamp_task_model_request(None)
                .map_err(|e| e.to_string())?,
            ..Default::default()
        };
        let preview = stream.then(|| {
            let preview = Rc::new(RefCell::new(JazCodePreview::default()));
            self.jaz
                .preview
                .replace(Some((request_id.clone(), Rc::downgrade(&preview))));
            preview
        });
        let start = std::time::Instant::now();
        let mut budget = self.rate_limit_wait_budget(sampling.rate_limit_retry_threshold);
        let result = self
            .sample_agent_step(
                request,
                &mut budget,
                TurnParkState::Fresh,
                super::sampler_turn::AgentExecutionMode::Jaz { request_id, root },
            )
            .await;
        let (response, metrics) = match result {
            Ok(sample) => sample,
            Err(error)
                if error.kind == xai_grok_sampler::SamplingErrorKind::MaxTokensTruncation =>
            {
                return Ok(ModelReply::Truncated(String::new()));
            }
            Err(error) => return Err(error.message),
        };
        self.record_api_request_time();
        self.signals_handle().record_inference_metrics(*metrics);
        self.record_sampler_call_usage(&response, Some(start.elapsed().as_millis() as u64));
        let reply = model_reply(&response)?;
        if let Some(preview) = preview {
            self.jaz.preview.take();
            let source = response.assistant_text();
            let mut preview = preview.borrow_mut();
            // Completion can win the race with the last queued stream delta.
            let chunk = source
                .get(preview.received..)
                .map(|s| preview.push(s))
                .unwrap_or_default();
            if !chunk.is_empty() {
                self.send_host_turn_slash_command_output(&chunk).await;
            }
        }
        Ok(reply)
    }

    async fn render_jaz_event(&self, event: Event, manual: bool) {
        self.jaz.trace.borrow_mut().observe(&event);
        let message = match event {
            Event::ReplRestarted { depth: 0 } => {
                "\n\n_Jaz restarted the JavaScript REPL after an interrupted cell. The variables were cleared._\n"
                    .to_owned()
            }
            Event::ModelStarted { depth: 0 } => "\n\n**Jaz is writing JavaScript**\n\n".to_owned(),
            Event::ModelOutputTruncated { .. } => {
                "\n\n_Jaz hit the model output limit. Trying a smaller JavaScript cell._\n".to_owned()
            }
            Event::CodeStarted { cell_id, depth, source } if depth > 0 => {
                format!("\n\n**Jaz child [{}]**\n\n{}\n", cell_id + 1, code_preview(&source))
            }
            Event::CodeStarted { .. } => "\n\n_Jaz is running JavaScript._\n".to_owned(),
            Event::CodeFinished {
                cell_id, depth, error: Some(error), ..
            } if !manual || depth > 0 => {
                observation_message(depth, cell_id, &error)
            }
            Event::CodeFinished {
                cell_id,
                depth,
                evaluation: Some(evaluation),
                finished,
                ..
            } if !manual || depth > 0 => {
                let mut output = evaluation.output.join("\n");
                if (!finished || depth > 0) && !evaluation.value.is_null() {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(&evaluation.value.to_string());
                }
                if output.is_empty() {
                    return;
                }
                observation_message(depth, cell_id, &output)
            }
            _ => return,
        };
        self.send_host_turn_slash_command_output(&message).await;
    }
}

fn observation_message(depth: usize, cell_id: usize, output: &str) -> String {
    let child = if depth == 0 {
        String::new()
    } else {
        format!(" [{}]", cell_id + 1)
    };
    format!(
        "\n\n**Jaz observation{child}**\n\n{}\n",
        code_preview(output)
    )
}

#[derive(Default)]
struct JazCodePreview {
    received: usize,
    shown: usize,
    line_start: bool,
    truncated: bool,
}

impl JazCodePreview {
    fn push(&mut self, delta: &str) -> String {
        self.received += delta.len();
        const LIMIT: usize = 32 * 1024;
        let mut chunk = String::new();
        for ch in delta
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        {
            if self.shown == LIMIT {
                if !self.truncated {
                    if self.line_start {
                        chunk.push_str("    ");
                    }
                    chunk.push('…');
                    self.truncated = true;
                }
                break;
            }
            if (self.shown == 0 || self.line_start) && ch != '\n' {
                chunk.push_str("    ");
            }
            chunk.push(ch);
            self.shown += 1;
            self.line_start = ch == '\n';
        }
        chunk
    }
}

fn jaz_tool_allowed(kind: Option<ToolKind>) -> bool {
    matches!(
        kind,
        Some(
            ToolKind::Read
                | ToolKind::Edit
                | ToolKind::Delete
                | ToolKind::ListDir
                | ToolKind::Write
                | ToolKind::Move
                | ToolKind::Search
                | ToolKind::Execute
        )
    )
}

fn render_eval(evaluation: Evaluation) -> String {
    let output = if evaluation.output.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", code_preview(&evaluation.output.join("\n")))
    };
    format!(
        "**Jaz code result**{output}\n\n{}",
        render_value(&evaluation.value)
    )
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => clean_preview(text, 16_384),
        _ => code_preview(&serde_json::to_string_pretty(value).unwrap_or_default()),
    }
}

fn code_preview(text: &str) -> String {
    clean_preview(text, 4096)
        .lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_preview(text: &str, limit: usize) -> String {
    let mut chars = text
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    let mut preview: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "binds a loopback server for the session sampler"]
    fn jaz_agent_loop_isolates_sdk_and_interactive_history() {
        use super::super::length_salvage_tests::*;
        use xai_grok_test_support::MockInferenceServer;
        block_on_session(|| {
            current_thread_local(async {
                let server = MockInferenceServer::start().await.unwrap();
                for response in [
                    length_sse("finish(999)"),
                    stop_sse("finish(7)"),
                    stop_sse("return await ainvoke({x: n})"),
                    stop_sse("return x * 6"),
                    length_sse("return 999"),
                ] {
                    server.enqueue_response("/v1/chat/completions", response);
                }
                let actor = salvage_test_actor(&server).await;
                actor.jaz.skip_save.set(true);
                let before = actor.chat_state_handle.get_conversation().await;
                let context_tokens = actor.chat_state_handle.get_total_tokens().await;
                let last_usage = actor.chat_state_handle.get_last_turn_usage().await;
                actor.execute_jaz_command("compute seven").await.unwrap();
                assert_eq!(
                    actor.jaz.session.lock().await.last_result(),
                    Some(&Value::from(7)),
                    "{}",
                    actor.jaz.trace.borrow().last_steps()
                );
                actor
                    .execute_jaz_command(r#"invoke {"n":7}"#)
                    .await
                    .unwrap();
                let trace = serde_json::to_value(actor.jaz.trace.borrow().last()).unwrap();
                assert_eq!(trace["steps"][0]["outcome"]["value"], 42, "{trace}");
                assert_eq!(trace["steps"][1]["depth"], 1);
                actor.execute_jaz_command("invoke truncated").await.unwrap();
                let trace = serde_json::to_value(actor.jaz.trace.borrow().last()).unwrap();
                assert!(trace["result"]["Err"].is_string(), "{trace}");
                assert_eq!(trace["steps"], serde_json::json!([]));
                assert_eq!(
                    actor.jaz.session.lock().await.last_result(),
                    Some(&Value::from(7))
                );
                assert!(actor.turn_stream_drained.lock().is_empty());
                assert_eq!(
                    actor.chat_state_handle.get_total_tokens().await,
                    context_tokens
                );
                assert_eq!(
                    actor.chat_state_handle.get_last_turn_usage().await,
                    last_usage
                );
                let ledger = actor
                    .chat_state_handle
                    .try_get_session_usage()
                    .await
                    .unwrap();
                assert_eq!(ledger.totals.model_calls, 5);
                let after = actor.chat_state_handle.get_conversation().await;
                assert_eq!(before.len(), after.len());
                assert!(
                    !after
                        .iter()
                        .any(|item| item.text_content().contains("return x * 6"))
                );
            })
        });
    }

    #[test]
    #[ignore = "binds a loopback server for the session sampler"]
    fn jaz_skill_uses_the_native_turn_and_does_not_escape_into_chat() {
        use super::super::length_salvage_tests::*;
        use xai_grok_test_support::MockInferenceServer;
        use xai_grok_tools::implementations::skills::types::SkillInfo;

        block_on_session(|| {
            current_thread_local(async {
                let server = MockInferenceServer::start().await.unwrap();
                server.set_keep_requests(true);
                for reply in ["print(41)", "finish(42)", "ordinary reply"] {
                    server.enqueue_response("/v1/chat/completions", stop_sse(reply));
                }
                let actor = salvage_test_actor(&server).await;
                actor.jaz.skip_save.set(true);
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("SKILL.md");
                std::fs::write(&path, "Only in Jaz for $ARGUMENTS").unwrap();
                actor
                    .tool_bridge_handle()
                    .seed_skill_discovery(
                        Some(dir.path().to_owned()),
                        None,
                        vec![SkillInfo {
                            name: "compute".into(),
                            description: "Test arithmetic".into(),
                            path: path.to_string_lossy().into_owned(),
                            ..Default::default()
                        }],
                        None,
                        Some(256_000),
                        None,
                        Default::default(),
                    )
                    .await;
                let send = async |id: &str, text: &str| {
                    actor
                        .handle_prompt(
                            id,
                            vec![acp::ContentBlock::Text(acp::TextContent::new(
                                text.to_owned(),
                            ))],
                            PromptMode::Agent,
                            None,
                            None,
                            None,
                            None,
                            true,
                            false,
                            None,
                            None,
                            None,
                        )
                        .await
                        .unwrap()
                };
                let before = actor.chat_state_handle.get_conversation().await;
                let index = actor.chat_state_handle.get_prompt_index().await;
                actor.jaz.mode.set(JazMode::JavaScript);
                let result = send("jaz-skill", "/compute sample").await;
                assert!(result.turn_snapshot.is_none());
                assert_eq!(actor.chat_state_handle.get_prompt_index().await, index + 1);
                assert_eq!(*actor.tool_context.prompt_index.lock().await, index);
                assert_eq!(
                    actor.jaz.session.lock().await.last_result(),
                    Some(&Value::from(42))
                );
                assert_eq!(
                    actor.chat_state_handle.get_conversation().await.len(),
                    before.len()
                );
                assert!(actor.turn_stream_drained.lock().is_empty());
                assert!(actor.jaz.mode.get() == JazMode::JavaScript);
                actor.execute_jaz_command("exit").await.unwrap();
                send("ordinary", "Continue in chat").await;
                let requests = server.request_bodies();
                assert_eq!(requests.len(), 3);
                for body in &requests[..2] {
                    assert_eq!(
                        body.to_string().matches("Only in Jaz for sample").count(),
                        1
                    );
                    assert_eq!(body["model"], "test");
                }
                assert!(requests[1].to_string().contains("print(41)"));
                let chat = requests[2].to_string();
                assert!(!chat.contains("Only in Jaz for sample"));
                assert!(!chat.contains("finish(42)"));
            });
        });
    }

    #[tokio::test]
    async fn sdk_binds_only_session_tools_and_awaits_their_result() {
        let (requests, mut pending) = mpsc::unbounded_channel();
        let (children, _calls) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost {
            requests,
            children,
            tools: vec![ToolSpec {
                name: "lookup".into(),
                description: "find a record".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
        });
        assert!(host.call_tool("unlisted", Value::Null).await.is_err());
        assert!(host.call_tool("lookup", Value::Null).await.is_err());
        assert!(
            invoke::run("{invalid", host.clone(), CancellationToken::new())
                .await
                .is_err()
        );
        let service = async {
            let (messages, reply) = loop {
                if let Request::Complete(messages, reply) = pending.recv().await.unwrap() {
                    break (messages, reply);
                }
            };
            assert!(messages.iter().any(|msg| msg.content.contains("lookup")));
            let code = "return tool('lookup', {key:task})";
            assert!(reply.send(Ok(ModelReply::Code(code.into()))).is_ok());
            while let Some(request) = pending.recv().await {
                if let Request::Tool(name, args, reply) = request {
                    assert_eq!(name, "lookup");
                    assert_eq!(args["key"], "abc");
                    reply.send(Ok(Value::from(42))).unwrap();
                    return;
                }
            }
            panic!("missing tool request");
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(invoke::run("abc", host, CancellationToken::new()), service)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), 42);
    }

    #[tokio::test]
    async fn sdk_cancellation_closes_an_inflight_model_request() {
        let (requests, mut pending) = mpsc::unbounded_channel();
        let (children, _calls) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost {
            requests,
            children,
            tools: Vec::new(),
        });
        let cancel = CancellationToken::new();
        let request = invoke::run("wait", host, cancel.clone());
        let stop = async {
            let (_, mut reply) = loop {
                if let Request::Complete(messages, reply) = pending.recv().await.unwrap() {
                    break (messages, reply);
                }
            };
            cancel.cancel();
            reply.closed().await;
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(request, stop)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(xai_grok_jaz::Error::Cancelled));
    }

    #[tokio::test]
    async fn abandoned_requests_never_start_queued_work() {
        let (reply, result) = oneshot::channel::<Result<(), String>>();
        drop(result);
        reply_while_open(reply, async { panic!("abandoned request ran") }).await;
    }

    #[tokio::test]
    async fn child_completions_are_separate_from_root_and_tool_approvals() {
        let (requests, mut pending) = mpsc::unbounded_channel();
        let (children, mut calls) = mpsc::unbounded_channel();
        let host = GrokJazHost {
            requests,
            children,
            tools: Vec::new(),
        };
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                host.complete_cell_at_depth(&[], 0),
                host.complete_cell_at_depth(&[], 1),
                host.complete_cell_at_depth(&[], 2),
                async {
                    let Request::Complete(_, root) = pending.recv().await.unwrap() else {
                        panic!("expected root")
                    };
                    let (_, first) = calls.recv().await.unwrap();
                    let (_, second) = calls.recv().await.unwrap();
                    for (reply, value) in [(second, "child"), (first, "child"), (root, "root")] {
                        assert!(reply.send(Ok(ModelReply::Code(value.into()))).is_ok());
                    }
                },
            )
        })
        .await
        .unwrap();
        assert_eq!(result.0.unwrap(), ModelReply::Code("root".to_owned()));
        assert_eq!(result.1.unwrap(), ModelReply::Code("child".to_owned()));
        assert_eq!(result.2.unwrap(), ModelReply::Code("child".to_owned()));
    }

    #[test]
    fn jaz_capture_accepts_js_names_and_rejects_reserved_bindings() {
        let capture = PromptCapture::parse("$answer: string <- summarize").unwrap();
        assert_eq!(capture.name, Some("$answer"));
        assert_eq!(capture.expected, ValueType::String);
        assert!(PromptCapture::parse("let <- summarize").is_err());
        assert!(PromptCapture::parse("tool <- summarize").is_err());
    }

    #[test]
    fn jaz_js_negation_is_not_a_mode_switch() {
        assert_eq!(JazMode::JavaScript.toggle_input("!flag"), None);
        assert_eq!(JazMode::JavaScript.toggle_input(" ! flag"), None);
        assert_eq!(JazMode::JavaScript.toggle_input(" ! "), Some(""));
        assert_eq!(JazMode::Prompt.toggle_input("!"), Some(""));
        assert_eq!(
            JazMode::Prompt.toggle_input("! let x = 1;"),
            Some("let x = 1;")
        );
    }

    #[test]
    fn streaming_js_preserves_indentation_across_chunks() {
        let mut preview = JazCodePreview::default();
        let source = ["let value = ", "42;\n", "    ", "console.log(value);\u{1b}"]
            .into_iter()
            .map(|delta| preview.push(delta))
            .collect::<String>();
        assert_eq!(source, "    let value = 42;\n        console.log(value);");
    }

    #[test]
    fn jaz_commands_keep_code_layout_and_distinguish_controls_from_prompts() {
        assert_eq!(JazCommand::parse(""), JazCommand::Open);
        assert_eq!(JazCommand::parse("js"), JazCommand::JavaScriptMode);
        assert_eq!(JazCommand::parse("javascript"), JazCommand::JavaScriptMode);
        assert_eq!(JazCommand::parse("rust"), JazCommand::Help);
        assert_eq!(JazCommand::parse("vars"), JazCommand::Variables);
        assert_eq!(JazCommand::parse("exit"), JazCommand::Exit);
        assert_eq!(
            JazCommand::parse("code\nlet x = 1;\nx"),
            JazCommand::Code("let x = 1;\nx")
        );
        assert_eq!(JazCommand::parse("code review"), JazCommand::Code("review"));
        assert_eq!(
            JazCommand::parse("exit safely"),
            JazCommand::Prompt("exit safely")
        );
        assert_eq!(
            JazCommand::parse("review code"),
            JazCommand::Prompt("review code")
        );
    }
}
