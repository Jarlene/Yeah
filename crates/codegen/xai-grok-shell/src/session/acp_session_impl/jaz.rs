//! Connect the Jaz REPL to the active Grok model and permissioned tools.

#[path = "jaz/archive.rs"]
mod archive;
#[path = "jaz/contract.rs"]
pub(super) mod contract;
#[path = "jaz/policy.rs"]
pub(super) mod policy;
#[path = "jaz/persist_v2.rs"]
mod persist_v2;
#[path = "jaz/trace.rs"]
mod trace;

use std::cell::{Cell, RefCell};

use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{
    Evaluation, Event, Host, Message, ModelReply, Role, Session, ToolSpec, ValueType,
};
use xai_grok_sampling_types::{LengthPolicy, SamplingError, StopReason};

use super::*;
use trace::Trace;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum JazMode {
    #[default]
    Inactive,
    Prompt,
    Python,
}

pub(crate) struct JazState {
    mode: Cell<JazMode>,
    session: Mutex<Session>,
    trace: RefCell<Trace>,
    skip_save: Cell<bool>,
    policy: RefCell<Option<ResolvedPolicy>>,
}

impl Default for JazState {
    fn default() -> Self {
        Self {
            mode: Cell::new(JazMode::Inactive),
            session: Mutex::new(Session::default()),
            trace: RefCell::new(Trace::default()),
            skip_save: Cell::new(false),
            policy: RefCell::new(None),
        }
    }
}

/// A resolved Jaz security snapshot plus the source it came from.
enum LoadedJaz {
    Snapshot(Value),
    Archive(archive::Archive),
}

pub(crate) struct ResolvedPolicy {
    pub(crate) policy: xai_grok_jaz::JazPolicy,
    pub(crate) digest: String,
}

impl JazState {
    /// Resolve the security policy from the real effective config once. A
    /// conflict is returned as `Err` so the host refuses to start a worker.
    fn resolve_policy(&self, root: Option<&toml::Value>) -> Result<ResolvedPolicy, String> {
        if let Some(policy) = self.policy.borrow().as_ref() {
            return Ok(ResolvedPolicy {
                policy: policy.policy.clone(),
                digest: policy.digest.clone(),
            });
        }
        let cli_values = Value::Object(Default::default());
        let empty = toml::Value::Table(toml::Table::new());
        let root = root.unwrap_or(&empty);
        let resolved = policy::PolicyResolver::resolve_from_toml_value(&cli_values, root)
            .map_err(|error| error.to_string())?;
        let digest = resolved.snapshot_digest.clone();
        *self.policy.borrow_mut() = Some(ResolvedPolicy {
            policy: resolved.clone(),
            digest: digest.clone(),
        });
        Ok(ResolvedPolicy {
            policy: resolved,
            digest,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum JazCommand<'a> {
    Open,
    Exit,
    LegacyRemoved,
    Variables,
    Clear,
    Reset,
    Steps,
    Load(&'a str),
    Save(bool),
    Inspect(&'a str),
    Help,
    Code(&'a str),
    Prompt(&'a str),
}

impl<'a> JazCommand<'a> {
    fn parse(input: &'a str) -> Self {
        let trimmed = input.trim();
        if matches!(
            trimmed.split_whitespace().next(),
            Some("r" | "rust" | "prompt")
        ) {
            return Self::LegacyRemoved;
        }
        match trimmed {
            "" => Self::Open,
            "exit" => Self::Exit,
            "vars" => Self::Variables,
            "clear" => Self::Clear,
            "reset" => Self::Reset,
            "steps" => Self::Steps,
            "load" => Self::Load(""),
            "save on" => Self::Save(true),
            "save off" => Self::Save(false),
            "help" | "code" => Self::Help,
            input if input.starts_with('?') => Self::Inspect(input[1..].trim()),
            input => match input.split_once(char::is_whitespace) {
                Some(("code", code)) => Self::Code(code.trim_start()),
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
        if !rust_identifier(name) {
            return Ok(task_only);
        }
        let expected = match ty.trim() {
            "any" => ValueType::Any,
            "bool" => ValueType::Boolean,
            "int" => ValueType::Integer,
            "float" | "f64" | "number" => ValueType::Number,
            "str" | "String" => ValueType::String,
            "list" | "Vec" | "array" => ValueType::Array,
            "dict" | "BTreeMap" | "object" => ValueType::Object,
            "None" | "null" | "()" => ValueType::Null,
            other => {
                return Err(format!(
                    "Unsupported Jaz result type `{other}`. Use `any`, `bool`, `int`, `float`/`number`, `str`, `list`, `dict`, or `None`."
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

fn rust_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

const JAZ_HELP: &str = "**Jaz commands**\n\n\
Send a task, or enter `name: type <- task` to capture a typed result. Types are \
`any`, `bool`, `int`, `float`/`number`, `str`, `list`, `dict`, and `None`.\n\n\
- `!` switches to Python input.\n\
- `?name` inspects a Python variable. `?_` shows the latest task result, available as `jaz_last` in Python.\n\
- `/jaz code <Python>` runs a Python cell. `/jaz vars` lists variables and types.\n\
- `/jaz steps` shows the last turn's cells and observations.\n\
- `/jaz load [session-id [turn]]` lists or opens saved Jaz turns.\n\
- `/jaz save on|off` controls saving future Jaz turns in this session.\n\
- `/jaz clear` starts a fresh conversation and keeps live Python variables.\n\
- `/jaz reset` clears the conversation, variables, and last turn.\n\
- `/jaz exit` returns to Grok.";

const JAZ_LEGACY_REMOVED: &str = "Jaz prompt/rust subcommands are removed; use /jaz Python mode.";

const JAZ_MODE_ACTIVE: &str =
    "**Jaz mode active**\n\nSend a task, use `!` to switch to Python, or type `/jaz help`.";

/// `grokJazActive` value to send for a mode transition, or `None` when the
/// transition stays on the same side of the Inactive boundary (SDD §3.2:
/// only `Inactive ↔ active` sends the field; `Prompt ↔ Python` does not).
fn grokjaz_meta_for_transition(before: JazMode, after: JazMode) -> Option<bool> {
    let active = |mode: JazMode| mode != JazMode::Inactive;
    (active(before) != active(after)).then(|| active(after))
}

/// A `/jaz` control command run while `Inactive` first activates `Prompt`
/// (`grokJazActive=true`) before executing the task/code command.
fn command_activates_from_inactive(mode: JazMode, command: &JazCommand<'_>) -> bool {
    mode == JazMode::Inactive
        && matches!(
            command,
            JazCommand::Open | JazCommand::Prompt(_) | JazCommand::Code(_)
        )
}

type HostReply<T> = oneshot::Sender<Result<T, String>>;

enum Request {
    Complete(Vec<Message>, HostReply<ModelReply>),
    Tool(String, Value, HostReply<Value>),
    Event(Event),
}

struct GrokJazHost {
    requests: mpsc::UnboundedSender<Request>,
    tools: Vec<ToolSpec>,
}

impl GrokJazHost {
    async fn request<T>(&self, build: impl FnOnce(HostReply<T>) -> Request) -> Result<T, String> {
        let (reply, result) = oneshot::channel();
        self.requests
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
        self.request(|reply| Request::Complete(messages.to_vec(), reply))
            .await
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.tools.clone()
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Err(format!("Tool `{name}` is unavailable in this Jaz session"));
        }
        self.request(|reply| Request::Tool(name.to_owned(), arguments, reply))
            .await
    }

    fn event(&self, event: Event) {
        let _ = self.requests.send(Request::Event(event));
    }
}

struct JazSampling {
    client: xai_grok_sampler::SamplingClient,
    model: Option<String>,
    conversation_id: String,
}

/// Result of applying the `!` / `?` input rules to one Jaz-mode line.
#[derive(Debug, PartialEq, Eq)]
enum JazRoute<'a> {
    /// The mode changed; optionally tell the user, then run `command`.
    Switch {
        mode: JazMode,
        notice: &'static str,
        command: Option<JazCommand<'a>>,
    },
    /// Run `command` without switching input mode.
    Run(JazCommand<'a>),
}

/// SDD §3.2 `!` migration table: `!` → `?` → Python-mode verbatim → prompt.
/// OPEN-01 (`*`/`-`) is frozen out of this iteration, so it is not routed.
fn route_jaz_input<'a>(mode: JazMode, text: &'a str) -> JazRoute<'a> {
    let mut mode = mode;
    let mut input = text;
    if let Some(after_toggle) = text.trim_start().strip_prefix('!') {
        mode = match mode {
            JazMode::Python => JazMode::Prompt,
            _ => JazMode::Python,
        };
        let notice = match mode {
            JazMode::Python => "**Jaz Python input mode**",
            _ => "**Jaz prompt input mode**",
        };
        input = after_toggle.trim_start();
        if input.is_empty() {
            return JazRoute::Switch {
                mode,
                notice,
                command: None,
            };
        }
        let command = if let Some(name) = input.trim_start().strip_prefix('?') {
            JazCommand::Inspect(name.trim())
        } else if mode == JazMode::Python {
            JazCommand::Code(input)
        } else {
            JazCommand::Prompt(input)
        };
        return JazRoute::Switch {
            mode,
            notice,
            command: Some(command),
        };
    }
    if let Some(name) = input.trim().strip_prefix('?') {
        return JazRoute::Run(JazCommand::Inspect(name.trim()));
    }
    if mode == JazMode::Python {
        return JazRoute::Run(JazCommand::Code(input));
    }
    JazRoute::Run(JazCommand::Prompt(input))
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
        if command_activates_from_inactive(self.jaz.mode.get(), &command) {
            self.transition_jaz_mode(JazMode::Prompt, JAZ_MODE_ACTIVE)
                .await;
        }
        let reply = match command {
            JazCommand::Open => {
                return ok_end_turn(0, None);
            }
            JazCommand::Exit => {
                return self
                    .set_jaz_mode(JazMode::Inactive, "**Jaz mode closed**")
                    .await;
            }
            JazCommand::LegacyRemoved => JAZ_LEGACY_REMOVED.into(),
            JazCommand::Variables => {
                let session = self.jaz.session.lock().await;
                let variables = serde_json::to_value(session.variables()).unwrap_or(Value::Null);
                format!("**Jaz variables**\n\n{}", render_value(&variables))
            }
            JazCommand::Clear => {
                self.jaz.session.lock().await.clear_history();
                "Jaz conversation cleared. Python variables are still available.".to_owned()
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
                if rust_identifier(name)
                    && self.jaz.session.lock().await.variables().contains_key(name)
                {
                    return self.run_jaz(JazCommand::Inspect(name)).await;
                }
                "No such Jaz variable. Use `/jaz vars` to see the available names.".into()
            }
            JazCommand::Help => JAZ_HELP.into(),
            command => return self.run_jaz(command).await,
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
            let Some(directory) = find_persisted_session_dir_by_id_result(&id)? else {
                return Ok(None);
            };
            // Prefer a v2 snapshot row when one exists; fall back to the
            // legacy archive listing for older sessions.
            let v2 = persist_v2::load_snapshot(&directory);
            match v2 {
                Ok(snapshot) => Ok(Some(LoadedJaz::Snapshot(snapshot))),
                Err(persist_v2::PersistError::TurnNotLoadable)
                | Err(persist_v2::PersistError::Io(_)) => {
                    archive::load(&directory).map(|archive| Some(LoadedJaz::Archive(archive)))
                }
                Err(error) => Err(std::io::Error::other(error.to_string())),
            }
        })
        .await;
        if let Ok(Ok(Some(LoadedJaz::Snapshot(snapshot)))) = loaded {
            let binding = match self.bind_saved_jaz_turn(&snapshot).await {
                Ok(name) => format!("Snapshot available as `{name}`."),
                Err(error) => format!("Could not bind the snapshot: {error}"),
            };
            return format!("**Jaz archive** · latest saved turn\n\n{binding}");
        }
        let loaded = match loaded {
            Ok(Ok(Some(LoadedJaz::Archive(archive)))) => Ok(Ok(Some(archive))),
            Ok(Ok(Some(LoadedJaz::Snapshot(_)))) => Ok(Ok(None)),
            Ok(Ok(None)) => Ok(Ok(None)),
            Ok(Err(error)) => Ok(Err(error)),
            Err(error) => Err(error),
        };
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
        // The worker reports at most 128 names. Try only names within that capacity.
        let name = std::iter::once("prev".to_owned())
            .chain((2..=128).map(|index| format!("prev{index}")))
            .find(|name| !session.variables().contains_key(name))
            .ok_or("Every Jaz snapshot variable name is already in use.")?;
        let (requests, _) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost {
            requests,
            tools: Vec::new(),
        });
        session
            .bind_data(&name, value, host, CancellationToken::new())
            .await
            .map_err(|error| error.to_string())?;
        Ok(name)
    }

    async fn set_jaz_mode(&self, mode: JazMode, message: &str) -> PromptTurnResult {
        self.transition_jaz_mode(mode, message).await;
        ok_end_turn(0, None)
    }

    /// Apply a `JazMode` change. `grokJazActive` meta is attached only when
    /// the transition crosses the Inactive boundary; otherwise the notice is
    /// sent as a plain host-turn frame.
    async fn transition_jaz_mode(&self, mode: JazMode, message: &str) {
        let before = self.jaz.mode.replace(mode);
        match grokjaz_meta_for_transition(before, mode) {
            Some(active) => {
                let mut meta = serde_json::Map::new();
                meta.insert(
                    crate::session::storage::HOST_TURN_META_KEY.into(),
                    Value::Bool(true),
                );
                meta.insert("grokJazActive".into(), Value::Bool(active));
                self.send_slash_command_output_with_meta(message, Some(meta))
                    .await;
            }
            None => {
                self.send_host_turn_slash_command_output(message).await;
            }
        }
    }

    pub(super) async fn execute_jaz_prompt(
        &self,
        blocks: &[acp::ContentBlock],
    ) -> PromptTurnResult {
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
        let command = match route_jaz_input(self.jaz.mode.get(), &text) {
            JazRoute::Run(command) => command,
            JazRoute::Switch {
                mode,
                notice,
                command,
            } => {
                let changed = self.jaz.mode.replace(mode) != mode;
                if changed {
                    self.send_host_turn_slash_command_output(notice).await;
                }
                match command {
                    Some(command) => command,
                    None => return ok_end_turn(0, None),
                }
            }
        };
        self.execute_jaz(command).await
    }

    /// Resolve the security snapshot once from the real config and bind it to
    /// the Jaz session before a worker is ever started. A config conflict is
    /// surfaced to the user and no worker starts.
    fn ensure_jaz_policy(&self) -> Result<ResolvedPolicy, String> {
        let config = crate::config::load_effective_config().ok();
        let resolved = self.jaz.resolve_policy(config.as_ref())?;
        Ok(resolved)
    }

    async fn run_jaz(&self, command: JazCommand<'_>) -> PromptTurnResult {
        let policy = match self.ensure_jaz_policy() {
            Ok(policy) => policy,
            Err(error) => {
                self.send_host_turn_slash_command_output(&format!(
                    "**Jaz config refused**\n\n{error}"
                ))
                .await;
                return ok_end_turn(0, None);
            }
        };
        let inspect = matches!(command, JazCommand::Inspect(_));
        let manual = !matches!(command, JazCommand::Prompt(_));
        let intent = match command {
            JazCommand::Code(text) | JazCommand::Prompt(text) | JazCommand::Inspect(text) => text,
            _ => unreachable!("Jaz control commands are routed before evaluation"),
        };
        let capture = if manual {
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
        // Jaz is Python-only: the host never offers tools or dispatches tool calls.
        let tools: Vec<ToolSpec> = Vec::new();
        let (requests, mut pending) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost { requests, tools });
        let cancel = CancellationToken::new();
        let _turn_cancel = cancel.clone().drop_guard();
        let mut session = self.jaz.session.lock().await;
        if session.policy().snapshot_digest != policy.digest {
            let mut replaced = xai_grok_jaz::Session::with_limits(xai_grok_jaz::Limits::default())
                .with_policy(policy.policy.clone());
            replaced.copy_state_from(&mut session);
            *session = replaced;
        }
        let run = async {
            match command {
                JazCommand::Code(code) => session.eval(code, host, cancel).await.map(render_eval),
                JazCommand::Inspect(name) => session.inspect(name, cancel).await.map(render_eval),
                JazCommand::Prompt(_) => {
                    let capture = capture.as_ref().expect("prompt capture was parsed");
                    session
                        .prompt_capture(capture.task, capture.expected, capture.name, host, cancel)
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
        let mut sampling = None;
        let result = {
            let service = async {
                while let Some(request) = pending.recv().await {
                    match request {
                        Request::Complete(messages, reply) => {
                            let result = self.complete_jaz(&mut sampling, messages).await;
                            let _ = reply.send(result);
                        }
                        Request::Tool(name, arguments, reply) => {
                            let result =
                                Err(format!("Tool `{name}` is unavailable in this Jaz session"));
                            let _ = reply.send(result);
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
                () = service => run.await,
            }
        };
        if !inspect {
            while let Ok(Request::Event(event)) = pending.try_recv() {
                self.render_jaz_event(event, manual).await;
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
        let session_id = self.session_id_string();
        let round_id = uuid::Uuid::new_v4().to_string();
        let request_id = uuid::Uuid::new_v4().to_string();
        let created_at = persist_v2::now_created_at();
        let record = turn.to_record(&round_id, &session_id, &request_id, &created_at);
        // `save off` keeps failures for diagnostics but skips successes.
        let save_policy = if self.jaz.skip_save.get() {
            contract::SavePolicy::OnlyForced
        } else {
            contract::SavePolicy::Always
        };
        if !save_policy.should_persist(record.status) {
            return;
        }
        let info = self.session_info.clone();
        let result = tokio::task::spawn_blocking(move || {
            let directory = crate::session::persistence::ensure_owner_only_session_dir(&info)?;
            persist_v2::append_turn(&directory, &record, None).map(|_| ())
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
        sampling: &mut Option<JazSampling>,
        messages: Vec<Message>,
    ) -> Result<ModelReply, String> {
        if sampling.is_none() {
            let client = self
                .prepare_chat_completion(false)
                .await
                .map_err(|error| error.to_string())?;
            let model = self
                .chat_state_handle
                .get_sampling_config()
                .await
                .map(|c| c.model);
            *sampling = Some(JazSampling {
                client,
                model,
                conversation_id: format!("jaz-{}", uuid::Uuid::new_v4()),
            });
        }
        let sampling = sampling.as_ref().expect("Jaz sampling client initialized");
        let request = ConversationRequest {
            items: messages
                .into_iter()
                .map(|message| match message.role {
                    Role::System => ConversationItem::system(message.content),
                    Role::User => ConversationItem::user(message.content),
                    Role::Assistant => ConversationItem::assistant(message.content),
                })
                .collect(),
            model: sampling.model.clone(),
            // Use the active model's configured budget. Preserve any partial
            // code as feedback for Jaz, never as executable Rust.
            length_policy: LengthPolicy::CompletePartial,
            x_grok_conv_id: Some(sampling.conversation_id.clone()),
            x_grok_req_id: Some(format!("xai-jaz-{}", uuid::Uuid::new_v4())),
            x_grok_session_id: Some(self.session_id_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            ..Default::default()
        };
        let mut preview = JazCodePreview::default();
        let response = sampling
            .client
            .conversation_collect_with_text_deltas(request, self.inference_idle_timeout, |delta| {
                let chunk = preview.push(delta);
                async move {
                    if !chunk.is_empty() {
                        self.send_host_turn_slash_command_output(&chunk).await;
                    }
                }
            })
            .await;
        let response = match response {
            Ok(response) => response,
            // A reasoning model can reach its limit before emitting visible code.
            Err(SamplingError::MaxTokensTruncation) => {
                return Ok(ModelReply::Truncated(String::new()));
            }
            Err(error) => return Err(error.to_string()),
        };
        let source = response.assistant_text();
        // Some providers can return final text without streaming deltas.
        if preview.shown == 0 {
            let chunk = preview.push(&source);
            if !chunk.is_empty() {
                self.send_host_turn_slash_command_output(&chunk).await;
            }
        }
        match response.stop_reason {
            Some(StopReason::Length)
                if response.raw_stop_reason.as_deref() == Some("model_context_window_exceeded") =>
            {
                Err("Jaz reached the model's context limit. Use /jaz clear to keep the Python variables and start a fresh conversation.".into())
            }
            Some(StopReason::Length) => Ok(ModelReply::Truncated(source)),
            Some(StopReason::ContentFilter) => Err("The provider filtered the model response.".into()),
            _ => Ok(ModelReply::Code(source)),
        }
    }

    async fn render_jaz_event(&self, event: Event, manual: bool) {
        self.jaz.trace.borrow_mut().observe(&event);
        let message = match event {
            Event::ReplRestarted { depth: 0 } => {
                "\n\n_Jaz restarted the Python REPL after an interrupted cell. The variables were cleared._\n"
                    .to_owned()
            }
            Event::ModelStarted { depth: 0 } => "\n\n**Jaz is writing Python**\n\n".to_owned(),
            Event::ModelStarted { .. } => "\n\n**Jaz child is writing Python**\n\n".to_owned(),
            Event::ModelOutputTruncated { .. } => {
                "\n\n_Jaz hit the model output limit. Trying a smaller Python cell._\n".to_owned()
            }
            Event::CodeStarted { .. } => "\n\n_Jaz is running Python._\n".to_owned(),
            Event::CodeFinished {
                error: Some(error), ..
            } if !manual => {
                format!("\n\n**Jaz observation**\n\n{}\n", code_preview(&error))
            }
            Event::CodeFinished {
                depth,
                evaluation: Some(evaluation),
                finished,
                ..
            } if !manual => {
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
                format!("\n\n**Jaz observation**\n\n{}\n", code_preview(&output))
            }
            _ => return,
        };
        self.send_host_turn_slash_command_output(&message).await;
    }
}

#[derive(Default)]
struct JazCodePreview {
    shown: usize,
    line_start: bool,
    truncated: bool,
}

impl JazCodePreview {
    fn push(&mut self, delta: &str) -> String {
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
    fn streaming_rust_preserves_indentation_across_chunks() {
        let mut preview = JazCodePreview::default();
        let source = [
            "let value = ",
            "42;\n",
            "    ",
            "println!(\"{value}\");\u{1b}",
        ]
        .into_iter()
        .map(|delta| preview.push(delta))
        .collect::<String>();
        assert_eq!(
            source,
            "    let value = 42;\n        println!(\"{value}\");"
        );
    }

    #[test]
    fn jaz_commands_keep_code_layout_and_distinguish_controls_from_prompts() {
        assert_eq!(JazCommand::parse(""), JazCommand::Open);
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

    #[test]
    fn legacy_r_rust_prompt_subcommands_are_rejected_by_first_token() {
        for input in [
            "r",
            "rust",
            "prompt",
            "r let x = 1",
            "rust\nlet x = 1",
            "prompt write a poem",
            "  prompt\tx",
        ] {
            assert_eq!(
                JazCommand::parse(input),
                JazCommand::LegacyRemoved,
                "{input:?}"
            );
        }
        // Non-first-token occurrences stay ordinary prompt text.
        assert_eq!(
            JazCommand::parse("analyze rust code"),
            JazCommand::Prompt("analyze rust code")
        );
        assert_eq!(
            JazCommand::parse("write prompt"),
            JazCommand::Prompt("write prompt")
        );
        assert_eq!(
            JazCommand::parse("explain r"),
            JazCommand::Prompt("explain r")
        );
    }

    #[test]
    fn python_commands_and_inspect_entries_parse() {
        assert_eq!(JazCommand::parse("?x"), JazCommand::Inspect("x"));
        assert_eq!(JazCommand::parse("?_"), JazCommand::Inspect("_"));
        assert_eq!(JazCommand::parse("code x = 1"), JazCommand::Code("x = 1"));
        assert_eq!(JazCommand::parse("code"), JazCommand::Help);
        assert_eq!(JazCommand::parse("save on"), JazCommand::Save(true));
        assert_eq!(JazCommand::parse("save off"), JazCommand::Save(false));
        assert_eq!(JazCommand::parse("load abc 2"), JazCommand::Load("abc 2"));
    }

    #[test]
    fn open_01_and_open_02_entries_are_frozen_out() {
        // OPEN-02 `/ inspect` is not a Jaz subcommand: it falls through to task text.
        assert_eq!(JazCommand::parse("inspect"), JazCommand::Prompt("inspect"));
        assert_eq!(
            JazCommand::parse("inspect x"),
            JazCommand::Prompt("inspect x")
        );
        // OPEN-01 `*`/`-` are not routed: they stay plain prompt text in Prompt mode.
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "* 1+1"),
            JazRoute::Run(JazCommand::Prompt("* 1+1"))
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "- help"),
            JazRoute::Run(JazCommand::Prompt("- help"))
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "-"),
            JazRoute::Run(JazCommand::Prompt("-"))
        );
    }

    #[test]
    fn bang_toggles_between_prompt_and_python() {
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "! x = 1"),
            JazRoute::Switch {
                mode: JazMode::Python,
                notice: "**Jaz Python input mode**",
                command: Some(JazCommand::Code("x = 1")),
            }
        );
        assert_eq!(
            route_jaz_input(JazMode::Python, "! tell me a joke"),
            JazRoute::Switch {
                mode: JazMode::Prompt,
                notice: "**Jaz prompt input mode**",
                command: Some(JazCommand::Prompt("tell me a joke")),
            }
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "! ?x"),
            JazRoute::Switch {
                mode: JazMode::Python,
                notice: "**Jaz Python input mode**",
                command: Some(JazCommand::Inspect("x")),
            }
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "!   "),
            JazRoute::Switch {
                mode: JazMode::Python,
                notice: "**Jaz Python input mode**",
                command: None,
            }
        );
        // `!` wins over `*`/`-`: rest is passed verbatim, never re-parsed.
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "! * x"),
            JazRoute::Switch {
                mode: JazMode::Python,
                notice: "**Jaz Python input mode**",
                command: Some(JazCommand::Code("* x")),
            }
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "! rust"),
            JazRoute::Switch {
                mode: JazMode::Python,
                notice: "**Jaz Python input mode**",
                command: Some(JazCommand::Code("rust")),
            }
        );
        assert_eq!(
            route_jaz_input(JazMode::Python, "! r"),
            JazRoute::Switch {
                mode: JazMode::Prompt,
                notice: "**Jaz prompt input mode**",
                command: Some(JazCommand::Prompt("r")),
            }
        );
    }

    #[test]
    fn python_mode_passes_input_verbatim_and_question_mark_inspects() {
        // In Python mode whitespace and `*`/`-` are passed through verbatim.
        assert_eq!(
            route_jaz_input(JazMode::Python, "* x"),
            JazRoute::Run(JazCommand::Code("* x"))
        );
        assert_eq!(
            route_jaz_input(JazMode::Python, "- help"),
            JazRoute::Run(JazCommand::Code("- help"))
        );
        assert_eq!(
            route_jaz_input(JazMode::Python, "  x  "),
            JazRoute::Run(JazCommand::Code("  x  "))
        );
        // `?` is checked before Python-mode verbatim.
        assert_eq!(
            route_jaz_input(JazMode::Python, "?x"),
            JazRoute::Run(JazCommand::Inspect("x"))
        );
        assert_eq!(
            route_jaz_input(JazMode::Prompt, "explain *this*"),
            JazRoute::Run(JazCommand::Prompt("explain *this*"))
        );
    }

    #[test]
    fn prompt_capture_accepts_python_and_legacy_type_names() {
        let capture = PromptCapture::parse("n: int <- add two numbers").unwrap();
        assert_eq!(capture.name, Some("n"));
        assert_eq!(capture.expected, ValueType::Integer);
        assert_eq!(capture.task, "add two numbers");
        for (ty, expected) in [
            ("float", ValueType::Number),
            ("str", ValueType::String),
            ("String", ValueType::String),
            ("list", ValueType::Array),
            ("Vec", ValueType::Array),
            ("dict", ValueType::Object),
            ("BTreeMap", ValueType::Object),
            ("None", ValueType::Null),
            ("()", ValueType::Null),
            ("null", ValueType::Null),
            ("bool", ValueType::Boolean),
            ("any", ValueType::Any),
        ] {
            let input = format!("v: {ty} <- task");
            let capture = PromptCapture::parse(&input).unwrap();
            assert_eq!(capture.expected, expected, "{ty}");
        }
        let error = PromptCapture::parse("v: set <- task").unwrap_err();
        assert!(error.contains("Unsupported Jaz result type `set`"));
        assert!(error.contains("`None`"));
    }

    #[test]
    fn help_is_python_only_and_has_no_rust_entry() {
        assert!(JAZ_HELP.contains("Python"));
        assert!(!JAZ_HELP.contains("Rust"));
        assert!(!JAZ_HELP.contains("/jaz rust"));
        assert!(!JAZ_HELP.contains("/jaz prompt"));
        assert_eq!(
            JAZ_LEGACY_REMOVED,
            "Jaz prompt/rust subcommands are removed; use /jaz Python mode."
        );
    }

    #[test]
    fn resolved_policy_reaches_the_session_and_conflicts_fail() {
        let state = JazState::default();
        let document = "[jaz]\nallowed_imports = [\"json.*\"]\nexec_timeout = 12000\n";
        let root: toml::Value = toml::from_str(document).unwrap();
        let resolved = state.resolve_policy(Some(&root)).unwrap();
        assert_eq!(resolved.policy.allowed_imports, vec!["json.*".to_owned()]);
        assert_eq!(resolved.policy.exec_timeout_ms, 12000);
        // The same document resolves to the cached digest on the next turn.
        let again = state.resolve_policy(Some(&root)).unwrap();
        assert_eq!(again.digest, resolved.digest);
        // A malformed/conflicting value is rejected instead of silently defaulted.
        let bad: toml::Value = toml::from_str("[jaz]\nexec_timeout = \"soon\"").unwrap();
        let fresh = JazState::default();
        assert!(fresh.resolve_policy(Some(&bad)).is_err());
    }

    #[test]
    fn grokjaz_active_meta_only_on_the_inactive_boundary() {
        // Inactive → active sends true; active → Inactive sends false.
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Inactive, JazMode::Prompt),
            Some(true)
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Inactive, JazMode::Python),
            Some(true)
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Prompt, JazMode::Inactive),
            Some(false)
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Python, JazMode::Inactive),
            Some(false)
        );
        // Prompt ↔ Python never re-sends the field.
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Prompt, JazMode::Python),
            None
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Python, JazMode::Prompt),
            None
        );
        // Same-mode transitions are no-ops.
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Inactive, JazMode::Inactive),
            None
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Prompt, JazMode::Prompt),
            None
        );
        assert_eq!(
            grokjaz_meta_for_transition(JazMode::Python, JazMode::Python),
            None
        );
    }

    #[test]
    fn inactive_jaz_task_and_code_activate_prompt_first() {
        for command in [
            JazCommand::Open,
            JazCommand::Prompt("explain this"),
            JazCommand::Code("x = 1"),
        ] {
            assert!(
                command_activates_from_inactive(JazMode::Inactive, &command),
                "{command:?}"
            );
        }
        // Control commands and inspect must not activate Jaz from Inactive.
        for command in [
            JazCommand::Variables,
            JazCommand::Exit,
            JazCommand::Help,
            JazCommand::LegacyRemoved,
            JazCommand::Inspect("x"),
            JazCommand::Load(""),
            JazCommand::Save(true),
        ] {
            assert!(
                !command_activates_from_inactive(JazMode::Inactive, &command),
                "{command:?}"
            );
        }
        // Already-active modes keep their mode (no activation step).
        assert!(!command_activates_from_inactive(
            JazMode::Prompt,
            &JazCommand::Prompt("x")
        ));
        assert!(!command_activates_from_inactive(
            JazMode::Python,
            &JazCommand::Code("x")
        ));
    }

    #[test]
    fn exit_clear_reset_and_open_messages_are_stable() {
        assert!(JAZ_MODE_ACTIVE.contains("**Jaz mode active**"));
        assert!(JAZ_MODE_ACTIVE.contains("`!`"));
        assert!(JAZ_HELP.contains("Jaz conversation cleared") == false);
        assert_eq!(JazCommand::parse("exit"), JazCommand::Exit);
        assert_eq!(JazCommand::parse("clear"), JazCommand::Clear);
        assert_eq!(JazCommand::parse("reset"), JazCommand::Reset);
    }
}
