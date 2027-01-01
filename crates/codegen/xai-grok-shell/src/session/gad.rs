//! Goal-aware execution. Only the session driver owns mutable graph state.
mod context;
mod isolation;
pub(super) use isolation::check_command as isolated_check_command;
pub(crate) mod state;
#[cfg(test)]
mod tests;
mod verify;
mod workspace;

use super::smat::integration::Integration;
pub(crate) use super::smat::root_tools;
use futures::{StreamExt, stream::FuturesUnordered};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use state::{Attempt, Limits, Run, RunStatus};
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use xai_grok_tools::{
    implementations::grok_build::{
        gad::{GadClient, GadControlInput, GadRequest},
        task::{
            backend::{ChannelBackend, SubagentBackend},
            types::{
                SubagentOwner, SubagentRequest, SubagentResult, SubagentRuntimeOverrides,
                SubagentValidateTypeOutcome,
            },
        },
    },
    types::{ToolInput, output::ToolOutput, tool::ToolKind},
};
use xai_tool_types::{SubagentCapabilityMode, SubagentIsolationMode};

pub(crate) const USAGE: &str =
    "Usage: /gad start [--read-only | --isolated] <goal> | status | graph | stop | resume <run-id>";

// One mailbox query may accompany file reads. Never race an inbox acknowledgement
// against a second control operation, or dispatch writes with a control call.
pub(crate) fn query_with_reads<'a>(
    calls: impl IntoIterator<Item = (&'a str, &'a Value, bool)>,
) -> bool {
    let mut query = false;
    for (name, args, read_only) in calls {
        match name {
            "gad_control"
                if !query
                    && matches!(
                        serde_json::from_value::<GadControlInput>(args.clone()),
                        Ok(GadControlInput::List {} | GadControlInput::Inbox { .. })
                    ) =>
            {
                query = true
            }
            "list_dir" | "read_file" | "grep" if read_only => {}
            _ => return false,
        }
    }
    query
}

pub(crate) const ARGUMENT_HINT: &str = r#"Call gad_control alone except for one list or inbox alongside read_file, list_dir or grep. Always set "op" explicitly. Use list for real node IDs and inbox for unread messages. Wait only for independent peers using the latest seen_signal_seq from inbox. Messages never replace local evidence or transfer files.
For [GAD evidence E1] use "evidence_steps":["E1"] only. Put explanations in reason, description or summary. Cite your own current IDs, never a peer's. After edits, prior IDs are history only. Re-read relevant files if needed. Verify requires at least one successful current result.
Examples:
{"op":"list"}
{"op":"send","target":"N2","body":"Which API fields are ready?"}
{"op":"inbox"}
{"op":"wait","reason":"Awaiting API details","timeout_s":60,"seen_signal_seq":0}"#;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) enabled: bool,
    #[serde(flatten)]
    pub(crate) limits: Limits,
}

#[derive(Default)]
struct View {
    cancel: Option<CancellationToken>,
    writable: bool,
    summary: String,
    graph: String,
    children: HashMap<String, Activation>,
}

pub(crate) struct Host {
    limits: Limits,
    view: Mutex<View>,
}

#[derive(Clone)]
pub(crate) struct Activation {
    pub(crate) client: GadClient,
    pub(crate) root: PathBuf,
    checkout: Option<Arc<tempfile::TempDir>>,
    check_snapshot: Option<String>,
    sid: String,
    owner: SubagentOwner,
    command: Option<String>,
    cancel: CancellationToken,
    ending: Arc<AtomicBool>,
    notification: Arc<AtomicBool>,
    checked: Arc<AtomicBool>,
    truncated: Arc<AtomicBool>,
    events: mpsc::Sender<Event>,
}

struct Evidence {
    read_path: Option<PathBuf>,
    invocation: String,
    tool: String,
    detail: String,
    ok: bool,
}

type Receipt = oneshot::Sender<Result<String, String>>;
enum Event {
    Control(String, GadRequest),
    Model(String, Receipt),
    Usage(String, u64),
    Reserve(String, String, bool, Receipt),
    Record(String, Evidence, Receipt),
}

impl Activation {
    // Preserve the typed stop reason before SubagentResult flattens errors into text.
    pub(crate) fn record_turn_outcome(&self, result: &super::commands::PromptTurnResult) {
        let truncated = match result {
            Ok(turn) => turn.stop_reason == agent_client_protocol::StopReason::MaxTokens,
            Err(error) => crate::sampling::error::is_max_tokens_turn_error(error),
        };
        self.truncated.store(truncated, Ordering::Release);
    }

    pub(crate) fn matches(&self, run_id: &str, node_id: &str, generation: u64, role: &str) -> bool {
        matches!(&self.owner, SubagentOwner::Gad {run_id:r,node_id:n,generation:g,role:t}
            if r==run_id && n==node_id && *g==generation && t==role)
            && !self.cancel.is_cancelled()
    }

    pub(crate) fn ending(&self) -> bool {
        self.ending.load(Ordering::Acquire)
    }

    pub(crate) fn take_notification(&self) -> bool {
        self.notification.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn check_command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    pub(crate) fn allows(&self, input: &ToolInput) -> bool {
        use super::smat::contained;
        if self.ending() || self.cancel.is_cancelled() {
            return false;
        }
        let allowed = &self.client.allowed;
        let (kind, path) = match input {
            ToolInput::GadControl(_) => {
                return matches!(&self.owner, SubagentOwner::Gad{role,..} if role=="worker");
            }
            ToolInput::ReadFile(p) => (ToolKind::Read, p.path.as_str()),
            ToolInput::ListDir(p) => (ToolKind::List, p.target_directory.as_str()),
            ToolInput::Grep(p) => (ToolKind::Search, p.path.as_deref().unwrap_or(".")),
            ToolInput::SearchReplace(p) => (ToolKind::Edit, p.file_path.as_str()),
            ToolInput::Write(p) => (ToolKind::Write, p.file_path.as_str()),
            ToolInput::Bash(p) => {
                return allowed.contains(&ToolKind::Execute)
                    && !p.is_background
                    && p.timeout != Some(0)
                    && p.block_until_ms != Some(0)
                    && self.command.as_ref().is_none_or(|cmd| cmd == &p.command);
            }
            _ => return false,
        };
        allowed.contains(&kind) && contained(&self.root, Path::new(path))
    }

    async fn send(&self, make: impl FnOnce(String, Receipt) -> Event) -> Result<String, String> {
        let (tx, rx) = oneshot::channel();
        tokio::select! {
            _=self.cancel.cancelled()=>Err("GAD cancelled".into()),
            result=async{
                self.events.send(make(self.sid.clone(),tx)).await.map_err(|_|"GAD stopped")?;
                rx.await.map_err(|_|"GAD stopped")?
            }=>result,
        }
    }
    pub(crate) async fn model_call(&self) -> Result<String, String> {
        self.send(Event::Model).await
    }
    pub(crate) async fn usage(&self, tokens: u64) {
        let _ = self
            .events
            .send(Event::Usage(self.sid.clone(), tokens))
            .await;
    }
    pub(crate) async fn reserve(&self, invocation: &str, mutation: bool) -> Result<String, String> {
        self.send(|sid, tx| Event::Reserve(sid, invocation.into(), mutation, tx))
            .await
    }
    pub(crate) async fn record(
        &self,
        invocation: &str,
        tool: &str,
        args: &Value,
        output: Option<&ToolOutput>,
    ) -> Result<String, String> {
        let (ok, mut detail) = match output {
            Some(ToolOutput::Bash(b)) => {
                let passed = b.exit_code == 0
                    && !b.timed_out
                    && b.signal.is_none()
                    && self
                        .command
                        .as_ref()
                        .is_none_or(|cmd| cmd == &b.command && !b.truncated);
                if self.command.is_some() {
                    self.checked.store(passed, Ordering::Release);
                }
                (
                    passed,
                    format!(
                        "command={} exit={} timeout={} signal={:?} truncated={}\n{}",
                        b.command,
                        b.exit_code,
                        b.timed_out,
                        b.signal,
                        b.truncated,
                        b.output_for_prompt
                    ),
                )
            }
            Some(ToolOutput::BackgroundTaskStarted(_)) => {
                (false, "unexpected background execution".into())
            }
            Some(o) => {
                let path = ["target_file", "file_path", "path", "target_directory"]
                    .iter()
                    .find_map(|k| args.get(*k)?.as_str())
                    .unwrap_or(".");
                (!o.is_error(), format!("{path}\n{}", o.to_prompt_format()))
            }
            None => (false, "tool invocation failed".into()),
        };
        detail = xai_grok_otel::redact_common::redact_to_owned(&detail);
        if detail.len() > 4096 {
            detail.truncate(detail.floor_char_boundary(4096));
            detail.push_str("… [excerpt]");
        }
        let read_path = match output {
            Some(ToolOutput::ReadFile(
                xai_grok_tools::types::output::ReadFileOutput::FileContent(file),
            )) => file
                .absolute_path
                .strip_prefix(&self.root)
                .ok()
                .map(Path::to_owned),
            Some(ToolOutput::ReadFile(_)) if ok => args
                .get("target_file")
                .and_then(Value::as_str)
                .map(Path::new)
                .map(|path| path.strip_prefix(&self.root).unwrap_or(path).to_owned()),
            _ => None,
        };
        self.send(|sid, tx| {
            Event::Record(
                sid,
                Evidence {
                    read_path,
                    invocation: invocation.into(),
                    tool: tool.into(),
                    detail,
                    ok,
                },
                tx,
            )
        })
        .await
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    version: u32,
    #[serde(default)]
    isolated: bool,
    run: Run,
    cwd: PathBuf,
    tools: Vec<ToolKind>,
    snapshot: String,
    in_flight: Vec<String>,
    models: usize,
    calls: usize,
}

fn read_only(kind: &ToolKind) -> bool {
    matches!(kind, ToolKind::Read | ToolKind::List | ToolKind::Search)
}

fn input_files(goal: &str, cwd: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for token in super::prompt_parser::collect_file_references(goal) {
        let Some(reference) = xai_grok_workspace::file_system::FileReference::parse(&token) else {
            continue;
        };
        let path = reference.path.strip_prefix(cwd).unwrap_or(&reference.path);
        if super::smat::contained(cwd, path)
            && cwd.join(path).is_file()
            && !files.contains(&path.to_owned())
        {
            files.push(path.to_owned());
        }
    }
    files
}

impl Host {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            view: Mutex::default(),
        }
    }
    pub(crate) fn busy(&self) -> bool {
        self.view.lock().cancel.is_some()
    }
    pub(crate) fn writable(&self) -> bool {
        self.view.lock().writable
    }
    pub(crate) fn stop(&self) {
        if let Some(c) = &self.view.lock().cancel {
            c.cancel();
        }
    }
    pub(crate) fn activation(&self, sid: &str) -> Option<Activation> {
        self.view.lock().children.get(sid).cloned()
    }
    pub(crate) fn inspect(&self, input: &str) -> String {
        let v = self.view.lock();
        if v.summary.is_empty() {
            "No GAD run in this session.".into()
        } else if input == "graph" {
            v.graph.clone()
        } else {
            v.summary.clone()
        }
    }

    pub(crate) async fn launch(
        self: &Arc<Self>,
        input: &str,
        parent: String,
        dir: PathBuf,
        cwd: PathBuf,
        backend: ChannelBackend,
        mut tools: Vec<ToolKind>,
    ) -> Result<(String, Driver), String> {
        self.limits.validate()?;
        if self.busy() {
            return Err("GAD already running".into());
        }
        let cwd = dunce::canonicalize(cwd).map_err(|e| e.to_string())?;
        let resume = input.strip_prefix("resume ");
        let id = match resume {
            Some(id) => Uuid::parse_str(id.trim())
                .map_err(|_| "Invalid GAD run ID")?
                .to_string(),
            None => Uuid::now_v7().to_string(),
        };
        let mut goal = input.strip_prefix("start ").unwrap_or_default().trim();
        let mut isolated = false;
        if let Some((flag, g)) = goal.split_once(char::is_whitespace) {
            match flag {
                "--read-only" => tools.retain(read_only),
                "--isolated" => isolated = true,
                _ => {}
            }
            if matches!(flag, "--read-only" | "--isolated") {
                goal = g.trim();
            }
        }
        if resume.is_none() && (goal.is_empty() || goal.starts_with("--")) {
            return Err(USAGE.into());
        }
        if !matches!(
            backend.validate_type("general-purpose", &parent).await,
            SubagentValidateTypeOutcome::Ok
        ) {
            return Err("GAD requires the general-purpose subagent".into());
        }
        let root = dir.join("gad");
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("Unsafe GAD directory".into());
        }
        // Snapshot walks the canonical cwd. Exclude our own writes even when
        // the session directory uses an alias such as /var on macOS.
        let root = dunce::canonicalize(root).map_err(|e| e.to_string())?;
        let path = root.join(&id);
        if resume.is_none() {
            std::fs::create_dir(&path).map_err(|e| e.to_string())?;
        }
        if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("Unsafe GAD run directory".into());
        }
        let lock_path = path.join("run.lock");
        let lock = if resume.is_none() {
            File::create_new(lock_path).map_err(|e| e.to_string())?
        } else {
            xai_grok_feedback::open_regular_nofollow(&lock_path).map_err(|e| e.to_string())?
        };
        lock.try_lock()
            .map_err(|e| format!("Cannot lock GAD run: {e}"))?;
        let snapshot = workspace::snapshot(&cwd, &root).await?;
        let mut data = if resume.is_some() {
            let file = xai_grok_feedback::open_regular_nofollow(&path.join("state.json"))
                .map_err(|e| e.to_string())?;
            let mut saved: Checkpoint = serde_json::from_reader(std::io::BufReader::new(file))
                .map_err(|e| e.to_string())?;
            if saved.version != if saved.isolated { 2 } else { 1 }
                || saved.run.run_id != id
                || saved.cwd != cwd
                || saved.run.root_session_id != parent
                || saved.run.limits != self.limits
            {
                return Err("GAD session, workspace, ID, version or limits changed".into());
            }
            if !saved.in_flight.is_empty() {
                return Err(format!(
                    "Unconfirmed GAD mutation(s) {:?}. Inspect the workspace before starting a new run. No commands replayed.",
                    saved.in_flight
                ));
            }
            saved.tools.retain(|k| tools.contains(k));
            saved.run.resume()?;
            if saved.snapshot != snapshot {
                if saved.isolated {
                    return Err("Isolated GAD baseline changed. Start a new run.".into());
                }
                saved.run.invalidate(
                    "Workspace changed during interruption; recheck current inputs".into(),
                );
                saved.snapshot = snapshot;
                saved.run.resume()?;
            }
            saved
        } else {
            let mut run = Run::new(id.clone(), parent, goal.into(), self.limits)?;
            run.inputs = input_files(goal, &cwd);
            Checkpoint {
                version: if isolated { 2 } else { 1 },
                isolated,
                run,
                cwd,
                tools,
                snapshot,
                in_flight: Vec::new(),
                models: 0,
                calls: 0,
            }
        };
        if !data.tools.iter().any(read_only) {
            return Err("GAD requires local read tools".into());
        }
        if data.run.planning("R") && !data.tools.contains(&ToolKind::Read) {
            return Err("GAD needs read_file access to plan referenced files".into());
        }
        let integration = if data.isolated {
            if !data
                .tools
                .iter()
                .any(|k| matches!(k, ToolKind::Edit | ToolKind::Write))
                || !data.tools.contains(&ToolKind::Execute)
            {
                return Err(
                    "Isolated GAD requires editing and foreground check permissions".into(),
                );
            }
            let store = Integration::open_with_inputs(
                &path,
                &data.cwd,
                resume.is_some(),
                data.run.inputs.clone(),
            )
            .await?;
            data.run
                .open_branch(store.baseline().await?, resume.is_some())?;
            Some(store)
        } else {
            if data.run.nodes.values().any(|n| n.branch.is_some()) {
                return Err("Inconsistent GAD isolation checkpoint".into());
            }
            None
        };
        let cancel = CancellationToken::new();
        {
            let mut v = self.view.lock();
            if v.cancel.is_some() {
                return Err("GAD already running".into());
            }
            v.cancel = Some(cancel.clone());
            v.writable = data.tools.iter().any(|k| !read_only(k));
        }
        let driver = Driver {
            integration,
            host: self.clone(),
            data,
            path,
            cancel,
            backend: Arc::new(backend),
            _lock: lock,
        };
        driver.persist().await?;
        let access = if driver.data.isolated {
            "isolated edits · root checks on private copy · patch only"
        } else if self.writable() {
            "root writes visible immediately"
        } else {
            "read only"
        };
        Ok((
            format!(
                "GAD {id} started · {access} · max {} active",
                self.limits.max_active
            ),
            driver,
        ))
    }
}

pub(crate) struct Driver {
    integration: Option<Integration>,
    host: Arc<Host>,
    data: Checkpoint,
    path: PathBuf,
    cancel: CancellationToken,
    backend: Arc<ChannelBackend>,
    _lock: File,
}

// Poll both channels even when a worker is waiting on a control receipt.
async fn drive(
    backend: Arc<ChannelBackend>,
    request: SubagentRequest,
    mut rx: mpsc::Receiver<GadRequest>,
    events: mpsc::Sender<Event>,
) -> (String, Result<SubagentResult, String>) {
    let sid = request.id.clone();
    let task = backend.spawn(request, None);
    tokio::pin!(task);
    loop {
        tokio::select! {
            result=&mut task=>return(sid,result.map_err(|e|e.to_string())),
            Some(call)=rx.recv()=>{
                if events.send(Event::Control(sid.clone(),call)).await.is_err(){
                    return (sid,Err("GAD stopped".into()));
                }
            }
        }
    }
}

impl Driver {
    fn update_view(&self) -> String {
        let r = &self.data.run;
        let summary = format!(
            "{}\n{} model calls · {} tools",
            r.summary(),
            self.data.models,
            self.data.calls
        );
        let graph = r.graph().to_string();
        let mut view = self.host.view.lock();
        view.summary = summary.clone();
        view.graph = graph;
        summary
    }
    async fn persist(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.data).map_err(|e| e.to_string())?;
        super::storage::write_bytes_atomic_async(&self.path.join("state.json"), bytes)
            .await
            .map_err(|e| format!("Cannot save GAD checkpoint: {e}"))?;
        self.update_view();
        Ok(())
    }

    async fn prepare(
        &mut self,
        mut a: Attempt,
        events: mpsc::Sender<Event>,
    ) -> Result<(SubagentRequest, mpsc::Receiver<GadRequest>), String> {
        let sid = Uuid::now_v7().to_string();
        let checkout = if let Some(store) = &self.integration {
            let run = &mut self.data.run;
            run.stage(store, &a.id).await?;
            a.prompt = run.prompt(&a.id).ok_or("Missing isolated GAD context")?;
            let key = format!("{}-{}", a.id, a.generation);
            Some(Arc::new(store.checkout(&key, run.tip(&a.id)?).await?))
        } else {
            None
        };
        let root = checkout
            .as_ref()
            .map_or_else(|| self.data.cwd.clone(), |dir| dir.path().to_owned());
        let mut check_snapshot = None;
        let r = &self.data.run;
        let mut allowed = self.data.tools.clone();
        let planning = r.planning(&a.id);
        match a.role.as_str() {
            "check"
                if a.id == "R" && a.command.is_some() && allowed.contains(&ToolKind::Execute) =>
            {
                if checkout.is_some()
                    && let Some(command) = &mut a.command
                {
                    *command = isolation::check_command(&root, command)?;
                    check_snapshot = Some(workspace::snapshot(&root, &self.path).await?);
                }
                allowed = vec![ToolKind::Execute]
            }
            "verifier" => allowed.clear(),
            "worker" => {
                if planning {
                    allowed.retain(read_only);
                } else if checkout.is_some() {
                    allowed.retain(|k| *k != ToolKind::Execute);
                } else if a.id != "R" {
                    allowed.retain(read_only);
                }
            }
            _ => return Err("GAD cannot grant requested node capabilities".into()),
        }
        let mode = match (
            allowed
                .iter()
                .any(|k| matches!(k, ToolKind::Edit | ToolKind::Write)),
            allowed.contains(&ToolKind::Execute),
        ) {
            (true, true) => SubagentCapabilityMode::All,
            (true, false) => SubagentCapabilityMode::ReadWrite,
            (false, true) => SubagentCapabilityMode::Execute,
            (false, false) => SubagentCapabilityMode::ReadOnly,
        };
        let (tx, rx) = mpsc::channel(8);
        let owner = SubagentOwner::Gad {
            run_id: r.run_id.clone(),
            node_id: a.id.clone(),
            generation: a.generation,
            role: a.role.clone(),
        };
        let request = SubagentRequest {
            id: sid.clone(),
            prompt: format!(
                "{}\nAvailable workspace capabilities: {allowed:?}.",
                a.prompt
            ),
            description: format!(
                "GAD {} · {} · {}",
                a.id,
                if planning { "planner" } else { &a.role },
                a.generation
            ),
            subagent_type: "general-purpose".into(),
            parent_session_id: r.root_session_id.clone(),
            parent_prompt_id: None,
            resume_from: None,
            cwd: Some(root.to_str().ok_or("Non UTF-8 GAD workspace")?.to_owned()),
            runtime_overrides: SubagentRuntimeOverrides {
                capability_mode: Some(mode),
                isolation: Some(SubagentIsolationMode::None),
                ..Default::default()
            },
            run_in_background: false,
            surface_completion: false,
            await_to_completion: true,
            fork_context: false,
            owner: owner.clone(),
            cancel_token: self.cancel.child_token(),
            spawn_root: Default::default(),
            tool_call_id: None,
        };
        self.host.view.lock().children.insert(
            sid.clone(),
            Activation {
                client: GadClient::new(tx, allowed),
                root,
                checkout,
                check_snapshot,
                sid,
                owner,
                command: a.command,
                cancel: request.cancel_token.clone(),
                ending: Arc::default(),
                notification: Arc::new(AtomicBool::new(
                    a.role == "worker" && r.nodes.get(&a.id).is_some_and(|n| n.mail.has_unread()),
                )),
                checked: Arc::default(),
                truncated: Arc::default(),
                events,
            },
        );
        Ok((request, rx))
    }

    async fn snapshot(&self) -> Result<String, String> {
        workspace::snapshot(
            &self.data.cwd,
            self.path.parent().ok_or("Missing GAD directory")?,
        )
        .await
    }

    async fn event(&mut self, event: Event) -> Result<(), String> {
        let sid = match &event {
            Event::Model(s, _)
            | Event::Control(s, _)
            | Event::Usage(s, _)
            | Event::Reserve(s, ..)
            | Event::Record(s, ..) => s,
        };
        let Some(active) = self.host.activation(sid) else {
            return Ok(());
        };
        let SubagentOwner::Gad {
            node_id: id,
            generation,
            role,
            ..
        } = &active.owner
        else {
            return Err("Invalid activation".into());
        };
        if let Event::Usage(_, n) = event {
            self.data.run.used = self.data.run.used.saturating_add(n);
            return Ok(());
        }
        if self.cancel.is_cancelled() || self.data.run.status != RunStatus::Running {
            return Ok(());
        }
        match event {
            Event::Control(_, call) => {
                let before = self.data.run.revision;
                let allowed = role == "worker";
                let result = if !allowed {
                    Err("Inactive GAD worker".into())
                } else if call.op == "verify"
                    && call
                        .args
                        .get("checks")
                        .and_then(Value::as_array)
                        .is_some_and(|checks| !checks.is_empty())
                    && !active.client.allowed.contains(&ToolKind::Execute)
                    && !(self.data.isolated
                        && id == "R"
                        && self.data.tools.contains(&ToolKind::Execute))
                {
                    if id == "R" {
                        Err("No command permission. Never claim skipped checks as passed. For research, cite read evidence.".into())
                    } else {
                        Err(format!(
                            "{id} cannot run checks. Only R may request commands after integration. No checks ran. For work verifiable by inspection, omit checks and cite current evidence. If acceptance requires command output, use block with evidence_steps and ask R to move that check to root verification."
                        ))
                    }
                } else {
                    self.data
                        .run
                        .apply(id, *generation, &call.call_id, &call.op, call.args)
                };
                if result.is_ok() && self.data.run.nodes.get(id).is_some_and(|n| n.ending) {
                    active.ending.store(true, Ordering::Release);
                }
                self.persist().await?;
                if self.data.run.revision != before
                    && matches!(call.op.as_str(), "send" | "wake")
                    && let Ok(receipt) = &result
                    && let Some(target) = receipt.get("target").and_then(Value::as_str)
                    && let Some(node) = self.data.run.nodes.get(target)
                    && let Some(peer) = self.host.view.lock().children.values().find(|p| {
                        p.matches(&self.data.run.run_id, target, node.generation, "worker")
                    })
                {
                    peer.notification.store(true, Ordering::Release);
                }
                let _ = call.reply.send(result);
            }
            Event::Model(_, tx) => {
                // Reserve the last model call for root review.
                if self.data.models >= 2000
                    || (self.data.models == 1999 && !(id == "R" && role == "verifier"))
                {
                    self.data
                        .run
                        .stop(RunStatus::Partial, "Model call budget exhausted".into());
                    let _ = tx.send(Err("GAD model budget exhausted".into()));
                } else {
                    self.data.models += 1;
                    self.persist().await?;
                    let _ = tx.send(Ok(String::new()));
                }
            }
            Event::Reserve(sid, invocation, mutation, tx) => {
                // Temporarily disable the tool cap but keep counting reservations.
                // if self.data.calls >= 1000 || (self.data.calls == 999 && role != "check") {
                //     self.data.run.stop(RunStatus::Partial, "Tool call budget exhausted".into());
                //     let _ = tx.send(Err("GAD tool budget exhausted".into()));
                //     return Ok(());
                // }
                self.data.calls = self.data.calls.saturating_add(1);
                if mutation {
                    self.data.in_flight.push(format!("{sid}/{invocation}"));
                }
                self.persist().await?;
                let _ = tx.send(Ok(String::new()));
            }
            Event::Record(sid, e, tx) => {
                let mut detail = e.detail;
                let receipt = format!("{sid}/{}", e.invocation);
                if let Some(index) = self.data.in_flight.iter().position(|i| i == &receipt) {
                    self.data.in_flight.swap_remove(index);
                    if let Some(store) = &self.integration {
                        if role == "worker" {
                            let tree = store.capture(&active.root).await?;
                            self.data.run.advance(id, tree)?;
                        }
                    } else {
                        let current = self.snapshot().await?;
                        // Explicit edits require checks even for a gitignored output.
                        if current != self.data.snapshot
                            || (e.ok && matches!(e.tool.as_str(), "write" | "search_replace"))
                        {
                            if role == "check" {
                                self.data.run.invalidate(
                                    "Check changed its inputs. Inspect changes before resuming."
                                        .into(),
                                );
                                self.persist().await?;
                                let _ =
                                    tx.send(Err("Workspace changed during verification".into()));
                                return Ok(());
                            }
                            self.data.snapshot = current;
                            self.data.run.require_check();
                        }
                    }
                }
                let snapshot = if self.data.isolated {
                    self.data.run.tip(id)?
                } else {
                    &self.data.snapshot
                };
                detail.insert_str(0, &format!("snapshot={snapshot} "));
                let result =
                    self.data
                        .run
                        .record(id, *generation, &e.invocation, &e.tool, detail, e.ok);
                if let (Ok(key), Some(path)) = (&result, e.read_path)
                    && let Some(record) = self.data.run.evidence.get_mut(key)
                {
                    record.input = self.data.run.inputs.iter().position(|p| *p == path);
                }
                self.persist().await?;
                let _ = tx.send(result);
            }
            Event::Usage(..) => unreachable!(),
        }
        Ok(())
    }

    async fn finished(
        &mut self,
        sid: String,
        result: Result<SubagentResult, String>,
    ) -> Result<(), String> {
        let Some(active) = self.host.view.lock().children.remove(&sid) else {
            return Ok(());
        };
        let SubagentOwner::Gad {
            node_id,
            generation,
            role,
            ..
        } = active.owner
        else {
            return Err("Invalid activation".into());
        };
        if self.data.run.status != RunStatus::Running {
            return Ok(());
        }
        let prefix = format!("{sid}/");
        if self.data.in_flight.iter().any(|i| i.starts_with(&prefix)) {
            self.data.run.stop(
                RunStatus::Interrupted,
                "Unconfirmed write. Inspect the workspace. Automatic replay disabled.".into(),
            );
        } else if self.snapshot().await? != self.data.snapshot {
            if self.data.isolated {
                self.data.run.stop(
                    RunStatus::Partial,
                    "Isolated GAD baseline changed. No patch exported.".into(),
                );
            } else {
                self.data.run.invalidate(
                    "Workspace changed outside the recorded tool results. Recheck inputs on resume."
                        .into(),
                );
            }
        } else if let Some(before) = active.check_snapshot
            && workspace::snapshot(&active.root, &self.path).await? != before
        {
            self.data.run.stop(
                RunStatus::Partial,
                "Check changed its isolated inputs. No patch exported.".into(),
            );
        } else if let (Some(store), Some(dir)) = (&self.integration, &active.checkout)
            && role == "worker"
            && store.capture(dir.path()).await? != self.data.run.tip(&node_id)?
        {
            self.data.run.stop(
                RunStatus::Partial,
                "Unrecorded change in isolated workspace.".into(),
            );
        } else if role != "check"
            && !active.ending.load(Ordering::Acquire)
            && !self.cancel.is_cancelled()
            && result
                .as_ref()
                .is_ok_and(|res| !res.cancelled && !res.backgrounded)
            && active.truncated.load(Ordering::Acquire)
        {
            self.data.run.truncated(&node_id, generation)?;
        } else {
            let (mut ok, summary) = match result {
                Ok(res) => (
                    res.success && !res.cancelled && !res.backgrounded,
                    res.error.unwrap_or_else(|| res.output.to_string()),
                ),
                Err(e) => (false, e),
            };
            if role == "check" {
                ok &= active.checked.load(Ordering::Acquire);
            }
            self.data.run.complete(&node_id, generation, ok, summary)?;
        }
        self.persist().await
    }

    async fn execute(&mut self) -> Result<(), String> {
        let (tx, mut rx) = mpsc::channel(64);
        let mut tasks = FuturesUnordered::new();
        loop {
            if self.cancel.is_cancelled() {
                self.data
                    .run
                    .stop(RunStatus::Cancelled, "Stopped by user".into());
            }
            self.data.run.tick();
            while !self.cancel.is_cancelled()
                && let Some(a) = self.data.run.dispatch()
            {
                let (req, calls) = match self.prepare(a, tx.clone()).await {
                    Ok(prepared) => prepared,
                    Err(e) if self.data.isolated => {
                        self.data.run.stop(RunStatus::Partial, e);
                        break;
                    }
                    Err(e) => return Err(e),
                };
                self.persist().await?;
                tasks.push(drive(self.backend.clone(), req, calls, tx.clone()));
            }
            if self.data.run.status != RunStatus::Running {
                break;
            }
            tokio::select! {
                biased;
                _=self.cancel.cancelled()=>{},
                _=super::smat::wake_timer(self.data.run.next_wake())=>{},
                Some(event)=rx.recv()=>self.event(event).await?,
                Some((sid,result))=tasks.next()=>{
                    while let Ok(event)=rx.try_recv(){self.event(event).await?;}
                    self.finished(sid,result).await?;
                }
            }
        }
        self.cancel.cancel();
        if self.data.run.status == RunStatus::Succeeded
            && let Some(store) = &self.integration
        {
            let tree = self.data.run.tip("R")?;
            let result = if self.snapshot().await? == self.data.snapshot {
                store.finish_tree(tree).await
            } else {
                Err("Isolated GAD baseline changed. No patch exported.".to_owned())
            };
            match result {
                Ok(path) => {
                    self.data.run.reason = format!(
                        "Verified tree {tree} · candidate patch {} · original workspace unchanged",
                        path.display()
                    )
                }
                Err(e) => {
                    self.data.run.status = RunStatus::Partial;
                    self.data.run.reason = e;
                }
            }
        }
        self.persist().await?;
        if !tasks.is_empty() {
            let _ = tokio::time::timeout(Duration::from_secs(20), async {
                while !tasks.is_empty() {
                    tokio::select! {
                        Some(event)=rx.recv()=>drop(event),
                        _=tasks.next()=>{}
                    }
                }
            })
            .await;
        }
        Ok(())
    }

    pub(crate) async fn run(mut self) -> String {
        if let Err(e) = self.execute().await {
            self.cancel.cancel();
            self.data.run.status = RunStatus::Failed;
            self.data.run.reason = e;
            let _ = self.persist().await;
        }
        self.update_view()
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.cancel.cancel();
        let mut v = self.host.view.lock();
        v.children.clear();
        v.cancel = None;
        v.writable = false;
    }
}
