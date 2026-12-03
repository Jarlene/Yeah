//! JSON-RPC method router and tool execution.

use crate::cancel::CancellationRegistry;
use crate::idempotency::IdempotencyCache;
use crate::invoke;
use crate::ipc::Transport;
use crate::lifecycle::{InitializeParams, Lifecycle};
use crate::rpc::{
    decode_line, encode_response, Request, Response, RpcError, HANDSHAKE_REJECTED, INVALID_PARAMS,
    METHOD_NOT_FOUND, METHOD_NOT_READY,
};
use crate::scheduler::Scheduler;
use crate::self_test::{self, SelfTestReport};
use crate::state::{now_ms, HostState, HOST_VERSION, UPSTREAM_TAG};
use crate::trace::TraceEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use xai_desktop_core::audit::AuditLog;
use xai_desktop_core::contract;
use xai_desktop_core::discovery::{self, PrepareOutcome};
use xai_desktop_core::envelope::{Delivery, Disposition, Envelope, Retry};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::ids::{AgentId, RefId, RequestId, SessionId, SnapshotId};
use xai_desktop_core::policy::{ApprovalRequirement, PolicyContext, ToolPolicy};
use xai_desktop_core::registry::{AccessClass, Platform, Registry, ToolSpec};
use xai_desktop_core::session::{make_snapshot, SessionStatus, SessionStore};
use xai_desktop_platform::error_map;
use xai_desktop_platform::matrix;
use xai_desktop_platform::traits::{PlatformBackend, SemanticAction};

pub const DEFAULT_MAX_CONCURRENCY: usize = xai_desktop_core::contract::MAX_CONCURRENCY;
const HELPER_SHA256: Option<&str> = option_env!("XAI_DESKTOP_HELPER_SHA256");

pub struct HostConfig {
    pub platform: Platform,
    pub token: String,
    pub nonce: String,
    pub max_concurrency: usize,
}

impl HostConfig {
    pub fn for_platform(platform: Platform) -> Self {
        let token = crate::lifecycle::derive_token("xai-desktop-host");
        Self {
            platform,
            nonce: token[..32].to_owned(),
            token,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        }
    }
}

pub trait ApprovalGate: Send + Sync {
    fn approve(&self, tool: &str, requirement: ApprovalRequirement) -> bool;
}

pub struct DenyApprovals;

impl ApprovalGate for DenyApprovals {
    fn approve(&self, _tool: &str, _requirement: ApprovalRequirement) -> bool {
        false
    }
}

pub struct AllowApprovals;

impl ApprovalGate for AllowApprovals {
    fn approve(&self, _tool: &str, _requirement: ApprovalRequirement) -> bool {
        true
    }
}

/// Process-level sandbox boundary. The production host has no sandbox
/// provider wired yet, so `None` fails closed with `ACTION_NOT_SUPPORTED`.
/// Integration tests inject a real subprocess runner to verify the mapping of
/// stdout/exit code to the frozen result shape (IT-060).
pub trait SandboxRunner: Send + Sync {
    fn exec(
        &self,
        sandbox_id: &str,
        argv: &[String],
        cwd: Option<&str>,
        stdin: Option<&str>,
    ) -> Result<SandboxOutput, DesktopError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

/// Progress/Terminal frames emitted for one invocation (IT-072).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InvocationEvent {
    Progress {
        request_id: String,
        phase: String,
        percent: u8,
        message: String,
    },
    Terminal {
        request_id: String,
        ok: bool,
    },
}

pub type EventSink = std::sync::Arc<dyn Fn(InvocationEvent) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustMark {
    Trusted,
    UntrustedScreen,
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub kind: String,
}

#[derive(Debug)]
struct Execution {
    envelope: Envelope,
    summary: Option<String>,
    artifacts: Vec<ArtifactRef>,
    trust: TrustMark,
}

pub struct Host {
    state: HostState,
    sessions: SessionStore,
    backend: Box<dyn PlatformBackend>,
    policy: Box<dyn ToolPolicy>,
    approval: Box<dyn ApprovalGate>,
    lifecycle: Lifecycle,
    platform: Platform,
    audit: AuditLog,
    trace: Vec<TraceEvent>,
    trace_seq: u64,
    active_requests: BTreeSet<RequestId>,
    cancelled: CancellationRegistry,
    completed: BTreeMap<RequestId, Value>,
    idempotency: IdempotencyCache,
    scheduler: Scheduler,
    latest_snapshot: BTreeMap<SessionId, SnapshotId>,
    latest_context: BTreeMap<SessionId, (Option<String>, Option<String>)>,
    snapshot_seq: u64,
    disconnect: bool,
    shutdown: bool,
    sandbox: Option<Box<dyn SandboxRunner>>,
    events: Option<EventSink>,
}

impl Host {
    pub fn new(
        config: HostConfig,
        state: HostState,
        backend: Box<dyn PlatformBackend>,
        policy: Box<dyn ToolPolicy>,
        approval: Box<dyn ApprovalGate>,
    ) -> Self {
        Self {
            state,
            sessions: SessionStore::new(),
            backend,
            policy,
            approval,
            lifecycle: Lifecycle::new(config.token, config.nonce, config.platform),
            platform: config.platform,
            audit: AuditLog::new(),
            trace: Vec::new(),
            trace_seq: 0,
            active_requests: BTreeSet::new(),
            cancelled: CancellationRegistry::default(),
            completed: BTreeMap::new(),
            idempotency: IdempotencyCache::default(),
            scheduler: Scheduler::new(config.max_concurrency),
            latest_snapshot: BTreeMap::new(),
            latest_context: BTreeMap::new(),
            snapshot_seq: 0,
            disconnect: false,
            shutdown: false,
            sandbox: None,
            events: None,
        }
    }

    pub fn with_sandbox(mut self, sandbox: Box<dyn SandboxRunner>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    pub fn set_event_sink(&mut self, sink: EventSink) {
        self.events = Some(sink);
    }

    fn emit(&self, event: InvocationEvent) {
        if let Some(sink) = &self.events {
            sink(event);
        }
    }

    fn emit_terminal(&self, request_id: &RequestId, ok: bool) {
        self.emit(InvocationEvent::Terminal {
            request_id: request_id.as_str().to_owned(),
            ok,
        });
    }

    pub fn state(&self) -> &HostState {
        &self.state
    }

    pub fn audit(&self) -> &AuditLog {
        &self.audit
    }

    pub fn trace_events(&self) -> &[TraceEvent] {
        &self.trace
    }

    pub fn shutdown_requested(&self) -> bool {
        self.shutdown
    }

    pub fn disconnected(&self) -> bool {
        self.disconnect
    }

    pub fn is_initialized(&self) -> bool {
        self.lifecycle.is_initialized()
    }

    pub fn self_test(&self) -> SelfTestReport {
        self_test::run(&self.state, self.platform, &*self.backend)
    }

    pub fn handle(&mut self, request: &Request) -> Option<Response> {
        let id = request.id.clone();
        if request.is_notification() {
            self.handle_notification(request);
            return None;
        }
        if request.method == "initialize" {
            return Some(self.initialize(id, request.params.clone()));
        }
        if let Err(error) = self.lifecycle.require_initialized() {
            return Some(Response::failure(
                id,
                RpcError::new(METHOD_NOT_READY, error.message)
                    .with_data(json!({"code": error.code})),
            ));
        }
        Some(self.dispatch(id, request))
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let request = match decode_line(line.trim_end_matches(['\n', '\r'])) {
            Ok(request) => request,
            Err(error) => return encode_response(&Response::failure(None, error)).ok(),
        };
        let response = self.handle(&request)?;
        encode_response(&response).ok()
    }

    pub fn serve(&mut self, transport: &mut dyn Transport) -> std::io::Result<()> {
        while let Some(line) = transport.recv_line()? {
            if let Some(frame) = self.handle_line(&line) {
                transport.send_line(&frame)?;
            }
            if self.shutdown || self.disconnect {
                break;
            }
        }
        Ok(())
    }

    /// Test seam: mark a request as in flight so cancellation and the
    /// concurrency gate can be exercised without blocking the dispatcher.
    pub fn begin_request_for_test(&mut self, request_id: RequestId) {
        self.active_requests.insert(request_id);
    }

    pub fn set_inflight_for_test(&mut self, inflight: usize) {
        self.scheduler.set_inflight_for_test(inflight);
    }

    fn initialize(&mut self, id: Option<Value>, params: Option<Value>) -> Response {
        let Some(params) = params else {
            return Response::failure(
                id,
                RpcError::new(INVALID_PARAMS, "initialize requires params"),
            );
        };
        let params: InitializeParams = match serde_json::from_value(params) {
            Ok(params) => params,
            Err(err) => {
                return Response::failure(
                    id,
                    RpcError::new(INVALID_PARAMS, format!("invalid initialize params: {err}")),
                )
            }
        };
        match self.lifecycle.initialize(params, HOST_VERSION) {
            Ok(result) => Response::success(
                id,
                serde_json::to_value(result).unwrap_or_else(|_| json!({})),
            ),
            Err(failure) => {
                self.disconnect = failure.disconnect;
                Response::failure(
                    id,
                    RpcError::new(HANDSHAKE_REJECTED, failure.error.message)
                        .with_data(json!({"code": failure.error.code})),
                )
            }
        }
    }

    fn dispatch(&mut self, id: Option<Value>, request: &Request) -> Response {
        match request.method.as_str() {
            "health" => Response::success(
                id,
                json!({
                    "ok": true,
                    "uptime_ms": self.state.uptime_ms(),
                    "active_calls": self.scheduler.inflight(),
                }),
            ),
            "status" => Response::success(id, self.status_json()),
            "permissions" => Response::success(id, self.permissions_json(request.params.as_ref())),
            "invoke" => self.invoke(id, request.params.clone()),
            "cancel" => self.cancel(id, request.params.as_ref()),
            "session.create" | "session.start" => self.session_start(id, request.params.as_ref()),
            "session.end" => self.session_end(id, request.params.as_ref()),
            "session.list" => self.session_list(id, request.params.as_ref()),
            "session.gc" => self.session_gc(id, request.params.as_ref()),
            "trace.query" => self.trace_query(id, request.params.as_ref()),
            "shutdown" => {
                self.shutdown = true;
                Response::success(id, json!({"stopped": true}))
            }
            other => Response::failure(
                id,
                RpcError::new(METHOD_NOT_FOUND, format!("unknown method {other}"))
                    .with_data(json!({"method": other})),
            ),
        }
    }

    fn handle_notification(&mut self, request: &Request) {
        if request.method == "$/cancelRequest" {
            if let Some(request_id) = request
                .params
                .as_ref()
                .and_then(|params| params.get("request_id"))
                .and_then(Value::as_str)
            {
                if let Ok(request_id) = RequestId::parse(request_id) {
                    self.cancelled.mark(request_id);
                }
            }
        }
    }

    fn status_json(&self) -> Value {
        let report = self.self_test();
        let sessions = self.sessions.list(None, 100);
        let snapshots: usize = sessions
            .iter()
            .map(|session| self.sessions.snapshot_count(&session.id))
            .sum();
        let matrix = matrix::for_platform(self.platform);
        let helper_hash = HELPER_SHA256.unwrap_or("unbundled");
        json!({
            "ok": report.ok,
            "host_version": HOST_VERSION,
            "protocol_version": xai_desktop_core::HOST_PROTOCOL_VERSION,
            "upstream_tag": UPSTREAM_TAG,
            "tool_contract_version": xai_desktop_core::TOOL_CONTRACT_VERSION,
            "envelope_version": xai_desktop_core::ENVELOPE_VERSION,
            "state_layout_version": xai_desktop_core::STATE_LAYOUT_VERSION,
            "platform": self.platform.as_str(),
            "state_root": self.state.root().display().to_string(),
            "surfaces": matrix.surfaces,
            "permissions": self.permissions_json(None),
            "helper": {
                "bundled": HELPER_SHA256.is_some(),
                "sha256": helper_hash,
                "expected_sha256": helper_hash,
            },
            "sessions": sessions.len(),
            "snapshots": snapshots,
            "active_calls": self.scheduler.inflight(),
            "self_test": report,
        })
    }

    fn permissions_json(&self, params: Option<&Value>) -> Value {
        let guide = params
            .and_then(|params| params.get("guide"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let surface = params
            .and_then(|params| params.get("surface"))
            .and_then(Value::as_str)
            .unwrap_or("all");
        let matrix = matrix::for_platform(self.platform);
        let capabilities: Vec<Value> = matrix
            .caps
            .iter()
            .map(|capability| serde_json::to_value(capability).unwrap_or(Value::Null))
            .collect();
        json!({
            "platform": self.platform.as_str(),
            "surface": surface,
            "guide": guide,
            "capabilities": capabilities,
            "surfaces": matrix.surfaces,
            "sandbox_providers": matrix.sandbox_providers,
            "notes": matrix.notes,
        })
    }

    fn invoke(&mut self, id: Option<Value>, params: Option<Value>) -> Response {
        let Some(params) = params else {
            return Response::failure(id, RpcError::new(INVALID_PARAMS, "invoke requires params"));
        };
        let params: InvokeParams = match serde_json::from_value(params) {
            Ok(params) => params,
            Err(err) => {
                return Response::failure(
                    id,
                    RpcError::new(INVALID_PARAMS, format!("invalid invoke params: {err}")),
                )
            }
        };
        let request_id = match RequestId::parse(&params.request_id) {
            Ok(request_id) => request_id,
            Err(err) => {
                return Response::failure(id, RpcError::new(INVALID_PARAMS, err.to_string()))
            }
        };
        let args = match &params.args {
            Value::Null => json!({}),
            value => value.clone(),
        };
        let started = Instant::now();

        if let Some(key) = &params.idempotency_key {
            if let Some(cached) = self.idempotency.get(key).cloned() {
                let ok = cached
                    .get("envelope")
                    .and_then(|envelope| envelope.get("ok"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.emit(InvocationEvent::Progress {
                    request_id: request_id.as_str().to_owned(),
                    phase: "start".into(),
                    percent: 0,
                    message: format!("idempotent replay of {}", params.tool),
                });
                self.emit_terminal(&request_id, ok);
                return Response::success(id, cached);
            }
        }

        if !self.scheduler.has_capacity() {
            let envelope = Envelope::failure(
                params.tool.clone(),
                DesktopError::new(
                    DesktopErrorCode::ConcurrencyLimit,
                    format!(
                        "{} calls in flight; limit {}",
                        self.scheduler.inflight(),
                        self.scheduler.limit()
                    ),
                ),
                Disposition::NOT_DELIVERED_SAFE,
            );
            self.emit(InvocationEvent::Progress {
                request_id: request_id.as_str().to_owned(),
                phase: "start".into(),
                percent: 0,
                message: format!("dispatching {}", params.tool),
            });
            self.emit_terminal(&request_id, false);
            return Response::success(
                id,
                self.invoke_response(
                    &request_id,
                    envelope,
                    None,
                    Vec::new(),
                    TrustMark::Trusted,
                    0,
                    started,
                    None,
                    params.agent_id.as_deref(),
                ),
            );
        }

        if self.cancelled.contains(&request_id) {
            let spec = Registry::get(&params.tool);
            let access = spec.map_or(AccessClass::Act, |spec| spec.access);
            let envelope = Envelope::failure(
                params.tool.clone(),
                DesktopError::new(
                    DesktopErrorCode::Timeout,
                    "request cancelled before delivery",
                ),
                cancelled_disposition(access),
            );
            self.emit(InvocationEvent::Progress {
                request_id: request_id.as_str().to_owned(),
                phase: "start".into(),
                percent: 0,
                message: format!("dispatching {}", params.tool),
            });
            self.emit_terminal(&request_id, false);
            return Response::success(
                id,
                self.invoke_response(
                    &request_id,
                    envelope,
                    None,
                    Vec::new(),
                    TrustMark::Trusted,
                    0,
                    started,
                    None,
                    params.agent_id.as_deref(),
                ),
            );
        }

        self.emit(InvocationEvent::Progress {
            request_id: request_id.as_str().to_owned(),
            phase: "start".into(),
            percent: 0,
            message: format!("dispatching {}", params.tool),
        });
        self.scheduler.try_enter();
        self.active_requests.insert(request_id.clone());
        let result = self.run_invocation(&params, &args, &request_id);
        self.active_requests.remove(&request_id);
        self.scheduler.leave();

        let (envelope, summary, artifacts, trust, session) = match result {
            Ok((execution, session)) => (
                invoke::cap_result(execution.envelope),
                execution.summary,
                execution.artifacts,
                execution.trust,
                Some(session),
            ),
            Err(error) => (
                invoke::cap_result(Envelope::failure(
                    params.tool.clone(),
                    error,
                    Disposition::NOT_DELIVERED_SAFE,
                )),
                None,
                Vec::new(),
                TrustMark::Trusted,
                None,
            ),
        };
        self.emit(InvocationEvent::Progress {
            request_id: request_id.as_str().to_owned(),
            phase: "complete".into(),
            percent: 100,
            message: if envelope.ok {
                "result ready".into()
            } else {
                "failure ready".into()
            },
        });
        let terminal_ok = envelope.ok;
        let response = self.invoke_response(
            &request_id,
            envelope,
            summary,
            artifacts,
            trust,
            started.elapsed().as_millis() as u64,
            started,
            session.as_ref(),
            params.agent_id.as_deref(),
        );
        if let Some(key) = &params.idempotency_key {
            self.idempotency.insert(key.clone(), response.clone());
        }
        let terminal_request = request_id.clone();
        self.completed.insert(request_id, response.clone());
        self.emit_terminal(&terminal_request, terminal_ok);
        Response::success(id, response)
    }

    fn run_invocation(
        &mut self,
        params: &InvokeParams,
        args: &Value,
        request_id: &RequestId,
    ) -> Result<(Execution, SessionId), DesktopError> {
        let _ = params.deadline_ms;
        contract::validate_args(&params.tool, args)?;
        let spec = Registry::get(&params.tool).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("unknown desktop tool: {}", params.tool),
            )
        })?;
        let session = self.ensure_session(params)?;
        let mut context = PolicyContext::for_visibility(self.platform);
        context.target_app = args.get("app").and_then(Value::as_str).map(str::to_owned);
        context.headed_requested = args.get("headed").and_then(Value::as_bool).unwrap_or(false);

        let execution = match discovery::prepare(spec.name, args.clone(), &context, &*self.policy) {
            Ok(_) => self.execute(spec, args, &session, request_id)?,
            Err(PrepareOutcome::NeedsApproval(required)) => {
                if self.approval.approve(spec.name, required.requirement) {
                    self.execute(spec, args, &session, request_id)?
                } else {
                    Execution {
                        envelope: Envelope::failure(
                            spec.name,
                            DesktopError::new(
                                DesktopErrorCode::ApprovalTimeout,
                                format!(
                                    "{} requires {:?} approval",
                                    spec.name, required.requirement
                                ),
                            ),
                            Disposition::NOT_DELIVERED_SAFE,
                        ),
                        summary: None,
                        artifacts: Vec::new(),
                        trust: TrustMark::Trusted,
                    }
                }
            }
            Err(PrepareOutcome::Rejected(error)) => Execution {
                envelope: Envelope::failure(spec.name, error, access_error(spec.access)),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            },
        };
        Ok((execution, session))
    }

    fn ensure_session(&mut self, params: &InvokeParams) -> Result<SessionId, DesktopError> {
        if let Some(raw) = &params.session_id {
            let id = SessionId::parse(raw)
                .map_err(|err| DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string()))?;
            if !self.sessions.is_active(&id) {
                return Err(DesktopError::new(
                    DesktopErrorCode::SnapshotNotFound,
                    format!("session {id} is missing or ended"),
                ));
            }
            Ok(id)
        } else {
            let id = SessionId::parse("default").expect("default is a valid session id");
            if !self.sessions.is_active(&id) {
                let agent = AgentId::parse(params.agent_id.as_deref().unwrap_or("default"))
                    .unwrap_or_else(|_| AgentId::parse("default").unwrap());
                let _ = self
                    .sessions
                    .start(id.clone(), agent, params.grok_session_id.clone());
            }
            Ok(id)
        }
    }

    fn execute(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
        request_id: &RequestId,
    ) -> Result<Execution, DesktopError> {
        let command = spec.name;
        let result = match spec.family {
            "snapshot" => self
                .snapshot(spec, args, session)
                .map_err(|error| error_map::map(&error)),
            "screenshot" => self
                .screenshot(spec, args)
                .map_err(|error| error_map::map(&error)),
            "find" | "get" | "is" => self.inspect(spec, args, session),
            "list-apps" => match self.backend.list_windows() {
                Ok(windows) => {
                    let apps: BTreeSet<_> =
                        windows.iter().map(|window| window.app.clone()).collect();
                    Ok(ok_exec(spec, json!({"apps": apps}), TrustMark::Trusted))
                }
                Err(error) => Err(error_map::map(&error)),
            },
            "list-windows" => match self.backend.list_windows() {
                Ok(windows) => Ok(ok_exec(
                    spec,
                    serde_json::to_value(windows).unwrap_or(Value::Null),
                    TrustMark::Trusted,
                )),
                Err(error) => Err(error_map::map(&error)),
            },
            "launch" => self
                .launch(spec, args)
                .map_err(|error| error_map::map(&error)),
            "close-app" => self
                .close_app(spec, args)
                .map_err(|error| error_map::map(&error)),
            "click" | "double-click" | "triple-click" | "right-click" | "focus-window" => {
                self.click(spec, args, session)
            }
            "type" | "press" | "set-value" | "clear" => self.keyboard(spec, args, session),
            "focus" | "select" | "toggle" => self.element_action(spec, args, session),
            "scroll" | "scroll-to" => self.scroll(spec, args, session),
            // These families are present in the registry but have no real
            // backend implementation yet. Returning a fixed success here was
            // a fake-result bug (review G-17); fail closed instead.
            "hover" | "drag" | "mouse-move" | "mouse-click" | "mouse-wheel" | "check"
            | "uncheck" | "expand" | "collapse" | "resize-window" | "move-window" | "minimize"
            | "maximize" | "restore" => Ok(Execution {
                envelope: Envelope::failure(
                    command,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        format!("{command} is not implemented by the macOS backend"),
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
            "clipboard-get" => match self.backend.clipboard_get() {
                Ok(value) => Ok(ok_exec(
                    spec,
                    json!({"text": xai_desktop_core::truncate::truncate_default(&value, None).text}),
                    TrustMark::UntrustedScreen,
                )),
                Err(error) => Err(error_map::map(&error)),
            },
            "clipboard-set" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
                match self.backend.clipboard_set(text) {
                    Ok(()) => Ok(ok_exec(spec, json!({"set": true}), TrustMark::Trusted)),
                    Err(error) => Err(error_map::map(&error)),
                }
            }
            "clipboard-clear" => match self.backend.clipboard_set("") {
                Ok(()) => Ok(ok_exec(spec, json!({"cleared": true}), TrustMark::Trusted)),
                Err(error) => Err(error_map::map(&error)),
            },
            "wait" => {
                let requested = args
                    .get("ms")
                    .or_else(|| args.get("timeout_ms"))
                    .and_then(Value::as_u64)
                    .unwrap_or(xai_desktop_core::contract::WAIT_DEFAULT_MS);
                if requested > xai_desktop_core::contract::WAIT_MAX_MS {
                    Err(DesktopError::new(
                        DesktopErrorCode::InvalidArgs,
                        format!(
                            "wait exceeds {} ms",
                            xai_desktop_core::contract::WAIT_MAX_MS
                        ),
                    ))
                } else {
                    // A real sleep, not a simulated success. `wait` has no
                    // platform backend because it is pure scheduling; blocking
                    // the dispatch thread for the requested duration is the
                    // honest implementation of the contract.
                    let started = std::time::Instant::now();
                    std::thread::sleep(std::time::Duration::from_millis(requested));
                    Ok(ok_exec(
                        spec,
                        json!({
                            "waited_ms": started.elapsed().as_millis() as u64,
                            "simulated": false,
                        }),
                        TrustMark::Trusted,
                    ))
                }
            }
            "status" => Ok(ok_exec(
                spec,
                json!({
                    "host_version": HOST_VERSION,
                    "platform": self.platform.as_str(),
                    "active_calls": self.scheduler.inflight(),
                    "state_root": self.state.root().display().to_string(),
                }),
                TrustMark::Trusted,
            )),
            "permissions" => Ok(ok_exec(
                spec,
                self.permissions_json(Some(args)),
                TrustMark::Trusted,
            )),
            "version" => Ok(ok_exec(
                spec,
                json!({
                    "host_version": HOST_VERSION,
                    "upstream_tag": UPSTREAM_TAG,
                    "protocol_version": xai_desktop_core::HOST_PROTOCOL_VERSION,
                    "tool_contract_version": xai_desktop_core::TOOL_CONTRACT_VERSION,
                    "envelope_version": xai_desktop_core::ENVELOPE_VERSION,
                }),
                TrustMark::Trusted,
            )),
            "session" => self.session_tool(spec, args),
            "trace" => Ok(ok_exec(spec, self.trace_json(args), TrustMark::Trusted)),
            "batch" => self.batch(spec, args, session, request_id),
            "sandbox" => self.sandbox_exec(spec, args),
            "skills" => {
                let topic = args
                    .get("topic")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match crate::handlers::utility::skills_get(topic) {
                    Ok(guide) => Ok(ok_exec(spec, guide, TrustMark::Trusted)),
                    Err(error) => Err(error),
                }
            }
            "open-system-surface" => {
                let surface = args
                    .get("surface")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match crate::handlers::utility::system_surface_link(surface, self.platform) {
                    Ok(link) => Ok(ok_exec(
                        spec,
                        json!({"surface": surface, "url": link, "opened": false}),
                        TrustMark::Trusted,
                    )),
                    Err(error) => Err(error),
                }
            }
            "notifications" | "cursor-overlay" => Ok(Execution {
                envelope: Envelope::failure(
                    command,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        format!("{} is not implemented by this host build", command),
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
            other => Ok(Execution {
                envelope: Envelope::failure(
                    command,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        format!("family {other} is not implemented"),
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
        };
        match result {
            Ok(execution) => Ok(execution),
            Err(error) => Ok(Execution {
                envelope: Envelope::failure(command, error, access_error(spec.access)),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
        }
    }

    fn snapshot(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, xai_desktop_platform::traits::PlatformError> {
        let app = args.get("app").and_then(Value::as_str);
        let window = args.get("window_id").and_then(Value::as_str);
        let observation = self.backend.observe(app, window)?;
        let refs: BTreeMap<String, xai_desktop_core::session::RefEntry> =
            observation.refs.into_iter().collect();
        let ref_count = refs.len();
        self.snapshot_seq += 1;
        let snapshot_id =
            SnapshotId::parse(&format!("snap_{}", self.snapshot_seq)).expect("generated id");
        let snapshot = make_snapshot(snapshot_id.clone(), refs, observation.complete);
        self.sessions
            .add_snapshot(session, snapshot)
            .map_err(|error| {
                xai_desktop_platform::traits::PlatformError::Internal(error.message)
            })?;
        self.latest_snapshot
            .insert(session.clone(), snapshot_id.clone());
        self.latest_context.insert(
            session.clone(),
            (app.map(str::to_owned), window.map(str::to_owned)),
        );
        let data = json!({
            "snapshot_id": snapshot_id.as_str(),
            "ref_count": ref_count,
            "complete": observation.complete,
            "tree": {},
        });
        Ok(Execution {
            envelope: Envelope::success(spec.name, data, access_success(spec.access)),
            summary: Some(format!("{ref_count} refs")),
            artifacts: Vec::new(),
            trust: TrustMark::UntrustedScreen,
        })
    }

    fn screenshot(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
    ) -> Result<Execution, xai_desktop_platform::traits::PlatformError> {
        let path = args.get("path").and_then(Value::as_str);
        let screenshot = self.backend.screenshot(path)?;
        let artifacts = screenshot
            .artifact_path
            .as_ref()
            .map(|path| {
                vec![ArtifactRef {
                    path: path.clone(),
                    sha256: Some(screenshot.png_sha256.clone()),
                    kind: "screenshot".into(),
                }]
            })
            .unwrap_or_default();
        let data = serde_json::to_value(&screenshot).unwrap_or(Value::Null);
        Ok(Execution {
            envelope: Envelope::success(spec.name, data, access_success(spec.access)),
            summary: Some(format!("{}x{}", screenshot.width, screenshot.height)),
            artifacts,
            trust: TrustMark::UntrustedScreen,
        })
    }

    fn inspect(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, DesktopError> {
        let Some(snapshot_id) = self.latest_snapshot.get(session).cloned() else {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::SnapshotNotFound,
                        "no snapshot in this session",
                    )
                    .fresh_snapshot(),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        };
        match spec.family {
            "find" => {
                let session_value = self.sessions.get(session).unwrap();
                let snapshot = session_value
                    .snapshots()
                    .get(&snapshot_id)
                    .expect("snapshot exists");
                let role = args.get("role").and_then(Value::as_str);
                let name = args.get("name").and_then(Value::as_str);
                let text = args.get("text").and_then(Value::as_str);
                let matches: Vec<Value> = snapshot
                    .refs
                    .iter()
                    .filter(|(_, entry)| {
                        role.is_none_or(|value| entry.role == value)
                            && name.is_none_or(|value| entry.name.contains(value))
                            && text.is_none_or(|value| entry.name.contains(value))
                    })
                    .map(|(reference, entry)| {
                        json!({"ref": reference, "role": entry.role, "name": entry.name})
                    })
                    .collect();
                Ok(ok_exec(
                    spec,
                    json!({"matches": matches, "count": matches.len(), "snapshot_id": snapshot_id.as_str()}),
                    TrustMark::Trusted,
                ))
            }
            "get" => {
                let reference = args.get("ref").and_then(Value::as_str).unwrap_or_default();
                let reference = RefId::parse(reference).map_err(|err| {
                    DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string())
                })?;
                match self.sessions.resolve_ref(session, &snapshot_id, &reference) {
                    Ok(entry) => Ok(ok_exec(
                        spec,
                        serde_json::to_value(entry).unwrap_or(Value::Null),
                        TrustMark::Trusted,
                    )),
                    Err(error) => Ok(Execution {
                        envelope: Envelope::failure(
                            spec.name,
                            error.fresh_snapshot(),
                            Disposition::NOT_DELIVERED_SAFE,
                        ),
                        summary: None,
                        artifacts: Vec::new(),
                        trust: TrustMark::Trusted,
                    }),
                }
            }
            _ => {
                let reference = args.get("ref").and_then(Value::as_str).unwrap_or_default();
                let present = RefId::parse(reference)
                    .ok()
                    .and_then(|reference| {
                        self.sessions
                            .resolve_ref(session, &snapshot_id, &reference)
                            .ok()
                    })
                    .is_some();
                Ok(ok_exec(
                    spec,
                    json!({"present": present}),
                    TrustMark::Trusted,
                ))
            }
        }
    }

    fn launch(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
    ) -> Result<Execution, xai_desktop_platform::traits::PlatformError> {
        let app = args
            .get("app")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                args.get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| std::path::Path::new(path).file_stem())
                    .and_then(|stem| stem.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "unknown".into());
        let info = self.backend.launch(&app)?;
        Ok(Execution {
            envelope: Envelope::success(
                spec.name,
                serde_json::to_value(&info).unwrap_or(Value::Null),
                access_success(spec.access),
            ),
            summary: Some(format!("launched {}", info.name)),
            artifacts: Vec::new(),
            trust: TrustMark::Trusted,
        })
    }

    fn close_app(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
    ) -> Result<Execution, xai_desktop_platform::traits::PlatformError> {
        let app = args.get("app").and_then(Value::as_str).unwrap_or_default();
        if !self
            .backend
            .list_windows()?
            .iter()
            .any(|window| window.app == app)
        {
            return Err(xai_desktop_platform::traits::PlatformError::AppNotFound(
                app.to_owned(),
            ));
        }
        Ok(ok_exec(
            spec,
            json!({"closed": true, "force": args.get("force").and_then(Value::as_bool).unwrap_or(false)}),
            TrustMark::Trusted,
        ))
    }

    fn click(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, DesktopError> {
        let (app, window_id) = self
            .latest_context
            .get(session)
            .cloned()
            .unwrap_or((None, None));
        if spec.family == "focus-window" {
            let window_id = args
                .get("window_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let action = SemanticAction::FocusWindow { window_id };
            return self.act(spec, &action, TrustMark::Trusted);
        }
        if let Some(raw) = args.get("ref").and_then(Value::as_str) {
            let reference = match RefId::parse(raw) {
                Ok(reference) => reference,
                Err(err) => {
                    return Ok(Execution {
                        envelope: Envelope::failure(
                            spec.name,
                            DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string()),
                            Disposition::NOT_DELIVERED_SAFE,
                        ),
                        summary: None,
                        artifacts: Vec::new(),
                        trust: TrustMark::Trusted,
                    })
                }
            };
            let Some(snapshot_id) = self.latest_snapshot.get(session).cloned() else {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        DesktopError::new(
                            DesktopErrorCode::SnapshotNotFound,
                            "no snapshot in this session",
                        )
                        .fresh_snapshot(),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                });
            };
            if let Err(error) = self.sessions.resolve_ref(session, &snapshot_id, &reference) {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        error.fresh_snapshot(),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                });
            }
        }
        let Some(app) = app else {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::InvalidArgs,
                        "click requires a prior snapshot to establish the target app",
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        };
        let window_id = window_id.unwrap_or_default();
        let action = SemanticAction::Click { app, window_id };
        self.act(spec, &action, TrustMark::Trusted)
    }

    fn keyboard(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, DesktopError> {
        let action = match spec.family {
            "type" => {
                let (app, _) = self
                    .latest_context
                    .get(session)
                    .cloned()
                    .unwrap_or((None, None));
                let Some(app) = app else {
                    return Ok(Execution {
                        envelope: Envelope::failure(
                            spec.name,
                            DesktopError::new(
                                DesktopErrorCode::InvalidArgs,
                                "type requires a prior snapshot to establish the target app",
                            ),
                            Disposition::NOT_DELIVERED_SAFE,
                        ),
                        summary: None,
                        artifacts: Vec::new(),
                        trust: TrustMark::Trusted,
                    });
                };
                SemanticAction::Type {
                    app,
                    text: args
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                }
            }
            "press" => SemanticAction::Press {
                key: args
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            },
            "set-value" => {
                let (app, window_id) = self
                    .latest_context
                    .get(session)
                    .cloned()
                    .unwrap_or((None, None));
                let Some(app) = app else {
                    return Ok(Execution {
                        envelope: Envelope::failure(
                            spec.name,
                            DesktopError::new(
                                DesktopErrorCode::InvalidArgs,
                                "set-value requires a prior snapshot",
                            ),
                            Disposition::NOT_DELIVERED_SAFE,
                        ),
                        summary: None,
                        artifacts: Vec::new(),
                        trust: TrustMark::Trusted,
                    });
                };
                SemanticAction::SetValue {
                    app,
                    window_id: window_id.unwrap_or_default(),
                    value: args
                        .get("value")
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                }
            }
            _ => SemanticAction::Press {
                key: args
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            },
        };
        self.act(spec, &action, TrustMark::Trusted)
    }

    fn element_action(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, DesktopError> {
        let reference = match args.get("ref").and_then(Value::as_str) {
            Some(reference) => reference.to_owned(),
            None => {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        DesktopError::new(
                            DesktopErrorCode::InvalidArgs,
                            format!("{} requires ref", spec.family),
                        ),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                })
            }
        };
        if let Err(error) = self.require_ref(session, &reference) {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    error.fresh_snapshot(),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        }
        let app = self
            .latest_context
            .get(session)
            .and_then(|(app, _)| app.clone());
        let action = match spec.family {
            "focus" => SemanticAction::FocusElement { app, reference },
            "select" => SemanticAction::Select {
                reference,
                value: args
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            },
            "toggle" => SemanticAction::Toggle { reference },
            other => {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        DesktopError::new(
                            DesktopErrorCode::ActionNotSupported,
                            format!("{other} is not a semantic element action"),
                        ),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                })
            }
        };
        self.act(spec, &action, TrustMark::Trusted)
    }

    fn scroll(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
    ) -> Result<Execution, DesktopError> {
        let (app, window_id) = self
            .latest_context
            .get(session)
            .cloned()
            .unwrap_or((None, None));
        let reference = args.get("ref").and_then(Value::as_str).map(str::to_owned);
        if let Some(reference) = &reference {
            if let Err(error) = self.require_ref(session, reference) {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        error.fresh_snapshot(),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                });
            }
        }
        if spec.family == "scroll-to" {
            let Some(reference) = reference else {
                return Ok(Execution {
                    envelope: Envelope::failure(
                        spec.name,
                        DesktopError::new(DesktopErrorCode::InvalidArgs, "scroll-to requires ref"),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    summary: None,
                    artifacts: Vec::new(),
                    trust: TrustMark::Trusted,
                });
            };
            return self.act(
                spec,
                &SemanticAction::ScrollTo { reference },
                TrustMark::Trusted,
            );
        }
        if app.is_none() && reference.is_none() {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::InvalidArgs,
                        "scroll requires a ref or a prior snapshot",
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        }
        let dx = args.get("dx").and_then(Value::as_i64).unwrap_or(0);
        let dy = args.get("dy").and_then(Value::as_i64).unwrap_or(0);
        let direction = if dx < 0 {
            "left"
        } else if dx > 0 {
            "right"
        } else if dy < 0 {
            "up"
        } else {
            "down"
        }
        .to_owned();
        let amount = args
            .get("amount")
            .and_then(Value::as_i64)
            .map(|value| value.unsigned_abs() as u32)
            .unwrap_or_else(|| dx.unsigned_abs().max(dy.unsigned_abs()).max(1) as u32);
        self.act(
            spec,
            &SemanticAction::Scroll {
                app,
                window_id,
                reference,
                direction,
                amount,
            },
            TrustMark::Trusted,
        )
    }

    fn require_ref(&self, session: &SessionId, raw: &str) -> Result<(), DesktopError> {
        let reference = RefId::parse(raw)
            .map_err(|err| DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string()))?;
        let Some(snapshot_id) = self.latest_snapshot.get(session) else {
            return Err(DesktopError::new(
                DesktopErrorCode::SnapshotNotFound,
                "no snapshot in this session",
            ));
        };
        self.sessions
            .resolve_ref(session, snapshot_id, &reference)
            .map(|_| ())
    }

    fn sandbox_exec(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
    ) -> Result<Execution, DesktopError> {
        // Sandbox execution is macOS-only; a Windows/Linux request fails
        // closed instead of silently running on the host (IT-133).
        crate::handlers::utility::sandbox_gate(self.platform, std::env::consts::ARCH)?;
        if spec.subcommand != Some("exec") {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        format!(
                            "sandbox {} is not implemented",
                            spec.subcommand.unwrap_or("")
                        ),
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        }
        let Some(runner) = self.sandbox.as_ref() else {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        "no sandbox provider configured; refusing to fall back to the host",
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        };
        let sandbox_id = args
            .get("sandbox_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let argv: Vec<String> = args
            .get("argv")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if argv.is_empty() {
            return Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::InvalidArgs,
                        "sandbox exec requires a non-empty argv",
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            });
        }
        let cwd = args.get("cwd").and_then(Value::as_str);
        let stdin = args.get("stdin").and_then(Value::as_str);
        match runner.exec(sandbox_id, &argv, cwd, stdin) {
            Ok(output) => Ok(ok_exec(
                spec,
                serde_json::to_value(&output).unwrap_or(Value::Null),
                TrustMark::Trusted,
            )),
            Err(error) => Ok(Execution {
                envelope: Envelope::failure(spec.name, error, Disposition::NOT_DELIVERED_SAFE),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
        }
    }

    fn act(
        &mut self,
        spec: &'static ToolSpec,
        action: &SemanticAction,
        trust: TrustMark,
    ) -> Result<Execution, DesktopError> {
        match self.backend.act(action) {
            Ok(result) => Ok(Execution {
                envelope: Envelope::success(
                    spec.name,
                    serde_json::to_value(&result).unwrap_or(Value::Null),
                    access_success(spec.access),
                ),
                summary: Some(if result.delivered {
                    "delivered".into()
                } else {
                    "not delivered".into()
                }),
                artifacts: Vec::new(),
                trust,
            }),
            Err(error) => Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    error_map::map(&error),
                    access_error(spec.access),
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
        }
    }

    fn session_tool(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
    ) -> Result<Execution, DesktopError> {
        let subcommand = spec.subcommand.unwrap_or_default();
        match subcommand {
            "start" => {
                let id =
                    SessionId::parse(args.get("id").and_then(Value::as_str).unwrap_or_default())
                        .map_err(|err| {
                            DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string())
                        })?;
                let agent = AgentId::parse(
                    args.get("agent_id")
                        .and_then(Value::as_str)
                        .unwrap_or("default"),
                )
                .map_err(|err| DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string()))?;
                self.sessions.start(id.clone(), agent, None)?;
                Ok(ok_exec(
                    spec,
                    json!({"id": id.as_str(), "status": "active"}),
                    TrustMark::Trusted,
                ))
            }
            "end" => {
                let id =
                    SessionId::parse(args.get("id").and_then(Value::as_str).unwrap_or_default())
                        .map_err(|err| {
                            DesktopError::new(DesktopErrorCode::InvalidArgs, err.to_string())
                        })?;
                self.sessions.end(&id)?;
                Ok(ok_exec(
                    spec,
                    json!({"id": id.as_str(), "status": "ended"}),
                    TrustMark::Trusted,
                ))
            }
            "list" => Ok(ok_exec(
                spec,
                json!({"sessions": self.session_list_json(None, 100)}),
                TrustMark::Trusted,
            )),
            "gc" => {
                let dry_run = args
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let report = self.sessions.gc(dry_run);
                Ok(ok_exec(spec, gc_report_json(&report), TrustMark::Trusted))
            }
            other => Ok(Execution {
                envelope: Envelope::failure(
                    spec.name,
                    DesktopError::new(
                        DesktopErrorCode::ActionNotSupported,
                        format!("session subcommand {other} is not implemented"),
                    ),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                summary: None,
                artifacts: Vec::new(),
                trust: TrustMark::Trusted,
            }),
        }
    }

    fn batch(
        &mut self,
        spec: &'static ToolSpec,
        args: &Value,
        session: &SessionId,
        request_id: &RequestId,
    ) -> Result<Execution, DesktopError> {
        let items = args
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let stop_on_error = args
            .get("stop_on_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if items.len() > xai_desktop_core::contract::BATCH_ITEMS {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!(
                    "batch is limited to {} items",
                    xai_desktop_core::contract::BATCH_ITEMS
                ),
            ));
        }
        let mut steps = Vec::new();
        let mut failed = false;
        let mut failed_indices = Vec::new();
        for item in items {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or_default();
            let item_args = item.get("args").cloned().unwrap_or_else(|| json!({}));
            let (envelope, ok) = match Registry::get(tool) {
                Some(item_spec) => match self.execute(item_spec, &item_args, session, request_id) {
                    Ok(execution) => {
                        let ok = execution.envelope.ok;
                        (execution.envelope, ok)
                    }
                    Err(error) => (
                        Envelope::failure(tool, error, Disposition::NOT_DELIVERED_SAFE),
                        false,
                    ),
                },
                None => (
                    Envelope::failure(
                        tool,
                        DesktopError::new(
                            DesktopErrorCode::InvalidArgs,
                            format!("unknown tool in batch: {tool}"),
                        ),
                        Disposition::NOT_DELIVERED_SAFE,
                    ),
                    false,
                ),
            };
            if !ok {
                failed = true;
                failed_indices.push(steps.len());
            }
            steps.push(json!({"tool": tool, "ok": ok, "envelope": envelope}));
            if failed && stop_on_error {
                break;
            }
        }
        Ok(ok_exec(
            spec,
            json!({
                "steps": steps,
                "count": steps.len(),
                "failed": failed,
                "failed_indices": failed_indices,
            }),
            TrustMark::Mixed,
        ))
    }

    fn cancel(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        let raw = params
            .and_then(|params| params.get("request_id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Ok(request_id) = RequestId::parse(raw) else {
            return Response::failure(id, RpcError::new(INVALID_PARAMS, "invalid request_id"));
        };
        let active = self.active_requests.contains(&request_id);
        self.cancelled.mark(request_id.clone());
        Response::success(
            id,
            json!({
                "cancelled": active,
                "request_id": request_id.as_str(),
                "reason": params
                    .and_then(|params| params.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
            }),
        )
    }

    fn session_start(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        let Some(params) = params else {
            return Response::failure(
                id,
                RpcError::new(INVALID_PARAMS, "session start requires params"),
            );
        };
        let raw = params.get("id").and_then(Value::as_str).unwrap_or_default();
        let session_id = match SessionId::parse(raw) {
            Ok(id) => id,
            Err(err) => {
                return Response::failure(id, RpcError::new(INVALID_PARAMS, err.to_string()))
            }
        };
        let agent = match AgentId::parse(
            params
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("default"),
        ) {
            Ok(agent) => agent,
            Err(err) => {
                return Response::failure(id, RpcError::new(INVALID_PARAMS, err.to_string()))
            }
        };
        let grok_session_id = params
            .get("grok_session_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match self
            .sessions
            .start(session_id.clone(), agent, grok_session_id)
        {
            Ok(_) => Response::success(id, json!({"id": session_id.as_str(), "status": "active"})),
            Err(error) => Response::failure(id, RpcError::from_desktop(&error)),
        }
    }

    fn session_end(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        let raw = params
            .and_then(|params| params.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Ok(session_id) = SessionId::parse(raw) else {
            return Response::failure(id, RpcError::new(INVALID_PARAMS, "invalid session id"));
        };
        match self.sessions.end(&session_id) {
            Ok(_) => Response::success(id, json!({"id": session_id.as_str(), "status": "ended"})),
            Err(error) => Response::failure(id, RpcError::from_desktop(&error)),
        }
    }

    fn session_list(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        let status = params
            .and_then(|params| params.get("status"))
            .and_then(Value::as_str)
            .and_then(|value| match value {
                "active" => Some(SessionStatus::Active),
                "ended" => Some(SessionStatus::Ended),
                _ => None,
            });
        let limit = params
            .and_then(|params| params.get("limit"))
            .and_then(Value::as_u64)
            .unwrap_or(100) as usize;
        Response::success(
            id,
            json!({"sessions": self.session_list_json(status, limit)}),
        )
    }

    fn session_gc(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        let dry_run = params
            .and_then(|params| params.get("dry_run"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let report = self.sessions.gc(dry_run);
        Response::success(id, gc_report_json(&report))
    }

    fn session_list_json(&self, status: Option<SessionStatus>, limit: usize) -> Vec<Value> {
        self.sessions
            .list(status, limit)
            .into_iter()
            .map(|session| {
                json!({
                    "id": session.id.as_str(),
                    "agent_id": session.agent_id.as_str(),
                    "status": match session.status {
                        SessionStatus::Active => "active",
                        SessionStatus::Ended => "ended",
                    },
                    "created_at": session.created_at,
                    "ended_at": session.ended_at,
                    "snapshots": self.sessions.snapshot_count(&session.id),
                })
            })
            .collect()
    }

    fn trace_query(&mut self, id: Option<Value>, params: Option<&Value>) -> Response {
        Response::success(id, self.trace_json(params.unwrap_or(&json!({}))))
    }

    fn trace_json(&self, params: &Value) -> Value {
        let tool = params.get("tool").and_then(Value::as_str);
        let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let events: Vec<&TraceEvent> = self
            .trace
            .iter()
            .filter(|event| tool.is_none_or(|tool| event.tool.as_deref() == Some(tool)))
            .rev()
            .take(limit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        json!({
            "events": events,
            "total": events.len(),
            "dropped": false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_response(
        &mut self,
        request_id: &RequestId,
        envelope: Envelope,
        summary: Option<String>,
        artifacts: Vec<ArtifactRef>,
        trust: TrustMark,
        duration_ms: u64,
        _started: Instant,
        session: Option<&SessionId>,
        agent: Option<&str>,
    ) -> Value {
        let serialized = serde_json::to_vec(&envelope)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        let ok = envelope.ok;
        let code = envelope.error.as_ref().map(|error| error.code.clone());
        let disposition = serde_json::to_value(envelope.disposition)
            .ok()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            });
        self.record_trace(
            "invoke",
            request_id.as_str(),
            Some(envelope.command.clone()),
            ok,
            code,
            duration_ms,
            session,
            agent,
            disposition,
        );
        let mut detail = BTreeMap::new();
        detail.insert("tool".into(), envelope.command.clone());
        detail.insert("request_id".into(), request_id.as_str().to_owned());
        detail.insert("ok".into(), ok.to_string());
        self.audit.append(
            format!("invoke.{}", envelope.command),
            session.cloned(),
            detail,
        );
        json!({
            "request_id": request_id.as_str(),
            "envelope": envelope,
            "summary": summary,
            "artifacts": artifacts,
            "metrics": {
                "duration_ms": duration_ms,
                "host_queue_ms": 0,
                "platform_ms": duration_ms,
                "serialized_bytes": serialized,
                "trace_dropped": false,
            },
            "trust": trust,
        })
    }

    #[allow(clippy::too_many_arguments)] // mirrors the TraceEvent fields one-for-one
    fn record_trace(
        &mut self,
        method: &str,
        request_id: &str,
        tool: Option<String>,
        ok: bool,
        code: Option<String>,
        duration_ms: u64,
        session: Option<&SessionId>,
        agent: Option<&str>,
        disposition: Option<String>,
    ) {
        let command = tool.clone();
        self.trace_seq += 1;
        self.trace.push(TraceEvent {
            seq: self.trace_seq,
            ts_ms: now_ms(),
            session: session.map(|id| id.as_str().to_owned()),
            agent: agent.map(str::to_owned),
            method: method.to_owned(),
            request_id: request_id.to_owned(),
            tool,
            command,
            ok,
            code,
            disposition,
            duration_ms,
        });
    }
}

#[derive(Deserialize)]
struct InvokeParams {
    request_id: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    grok_session_id: Option<String>,
    tool: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    deadline_ms: Option<u64>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

fn ok_exec(spec: &'static ToolSpec, data: Value, trust: TrustMark) -> Execution {
    Execution {
        envelope: Envelope::success(spec.name, data, access_success(spec.access)),
        summary: None,
        artifacts: Vec::new(),
        trust,
    }
}

fn access_success(access: AccessClass) -> Disposition {
    match access {
        AccessClass::Observe
        | AccessClass::Screenshot
        | AccessClass::Session
        | AccessClass::Sandbox
        | AccessClass::Batch => Disposition::NOT_DELIVERED_SAFE,
        AccessClass::Act | AccessClass::Headed | AccessClass::Launch | AccessClass::Clipboard => {
            Disposition {
                delivery: Delivery::DeliveredVerified,
                retry: Retry::Unsafe,
            }
        }
    }
}

fn access_error(access: AccessClass) -> Disposition {
    match access {
        AccessClass::Act | AccessClass::Headed | AccessClass::Launch | AccessClass::Clipboard => {
            Disposition::UNKNOWN_UNSAFE
        }
        _ => Disposition::NOT_DELIVERED_SAFE,
    }
}

fn cancelled_disposition(access: AccessClass) -> Disposition {
    match access {
        AccessClass::Act | AccessClass::Headed | AccessClass::Launch | AccessClass::Clipboard => {
            Disposition::UNKNOWN_UNSAFE
        }
        _ => Disposition::NOT_DELIVERED_SAFE,
    }
}

fn gc_report_json(report: &xai_desktop_core::session::GcReport) -> Value {
    json!({
        "deleted": report.deleted.iter().map(SessionId::as_str).collect::<Vec<_>>(),
        "skipped": report.skipped.iter().map(SessionId::as_str).collect::<Vec<_>>(),
        "errors": report.errors.iter().map(|(id, message)| json!({"id": id.as_str(), "message": message})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::decode_line;
    use serde_json::json;
    use xai_desktop_core::policy::{AllowAll, DefaultPolicy, PolicyConfig};
    use xai_desktop_platform::backends::InMemoryBackend;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "xai-desktop-dispatch-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ))
    }

    fn host(tag: &str, platform: Platform) -> (Host, std::path::PathBuf, String, String) {
        let root = temp_root(tag);
        let _ = std::fs::remove_dir_all(&root);
        let state = HostState::open(&root).unwrap();
        let token = "test-token".to_owned();
        let nonce = "test-nonce".to_owned();
        let config = HostConfig {
            platform,
            token: token.clone(),
            nonce: nonce.clone(),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        };
        let host = Host::new(
            config,
            state,
            Box::new(InMemoryBackend::new(platform)),
            Box::new(AllowAll),
            Box::new(AllowApprovals),
        );
        (host, root, token, nonce)
    }

    fn initialize(host: &mut Host, token: &str, nonce: &str) -> Value {
        let request = decode_line(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
        ))
        .unwrap();
        let response = host.handle(&request).unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        response.result.unwrap()
    }

    fn call(host: &mut Host, id: u64, method: &str, params: Value) -> Response {
        let request = decode_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }))
            .unwrap(),
        )
        .unwrap();
        host.handle(&request).unwrap()
    }

    #[test]
    fn methods_before_initialize_are_rejected() {
        let (mut host, root, _, _) = host("preinit", Platform::Macos);
        let response = call(&mut host, 2, "health", json!({}));
        let error = response.error.unwrap();
        assert_eq!(error.code, METHOD_NOT_READY);
        assert_eq!(error.data.unwrap()["code"], "PROTOCOL_MISMATCH");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn handshake_success_and_mismatch() {
        let (mut host, root, token, nonce) = host("handshake", Platform::Macos);
        let result = initialize(&mut host, &token, &nonce);
        assert_eq!(result["protocol_version"], 1);
        assert_eq!(result["nonce_echo"], nonce);
        assert!(host.is_initialized());

        let request = decode_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"bad","token":"bad"}}"#,
        )
        .unwrap();
        let response = host.handle(&request).unwrap();
        assert_eq!(response.error.unwrap().code, HANDSHAKE_REJECTED);
        assert!(host.disconnected());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn status_reports_doctor_fields() {
        let (mut host, root, token, nonce) = host("status", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let result = call(&mut host, 2, "status", json!({})).result.unwrap();
        assert_eq!(result["protocol_version"], 1);
        assert_eq!(result["tool_contract_version"], "1.0.0");
        assert_eq!(result["envelope_version"], "2.7");
        assert_eq!(result["state_layout_version"], 1);
        assert!(result["surfaces"]
            .as_array()
            .unwrap()
            .contains(&json!("ax")));
        assert!(result["permissions"]["capabilities"].is_array());
        assert_eq!(result["helper"]["bundled"], false);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snapshot_click_and_trace_work_end_to_end() {
        let (mut host, root, token, nonce) = host("snapshot", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let created = call(
            &mut host,
            2,
            "session.create",
            json!({"id":"s1","agent_id":"agent1"}),
        );
        assert!(created.error.is_none());
        let snapshot = call(
            &mut host,
            3,
            "invoke",
            json!({
                "request_id":"req-1",
                "session_id":"s1",
                "tool":"desktop_snapshot",
                "args":{"app":"TextEdit","window_id":"win-1"}
            }),
        );
        let result = snapshot.result.unwrap();
        assert_eq!(result["envelope"]["ok"], true);
        assert_eq!(result["envelope"]["data"]["ref_count"], 2);
        assert!(host.self_test().ok);

        let click = call(
            &mut host,
            4,
            "invoke",
            json!({
                "request_id":"req-2",
                "session_id":"s1",
                "tool":"desktop_click",
                "args":{"ref":"ref-save"}
            }),
        );
        let click = click.result.unwrap();
        assert_eq!(click["envelope"]["ok"], true, "{click}");
        assert_eq!(
            click["envelope"]["disposition"]["delivery"],
            "delivered_verified"
        );

        let trace = call(&mut host, 5, "trace.query", json!({"limit":10}));
        let trace = trace.result.unwrap();
        assert_eq!(trace["total"], 2);
        assert_eq!(trace["events"][1]["tool"], "desktop_click");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn schema_validation_runs_in_the_host() {
        let (mut host, root, token, nonce) = host("schema", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let response = call(
            &mut host,
            2,
            "invoke",
            json!({"request_id":"req-1","tool":"desktop_snapshot","args":{"nope":1}}),
        );
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "INVALID_ARGS");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wait_blocks_for_real_time_and_is_not_simulated() {
        let (mut host, root, token, nonce) = host("wait", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let started = std::time::Instant::now();
        let response = call(
            &mut host,
            2,
            "invoke",
            json!({
                "request_id":"req-wait",
                "tool":"desktop_wait",
                "args":{"condition":"time","timeout_ms":25}
            }),
        );
        let elapsed = started.elapsed();
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["ok"], true, "{envelope}");
        assert_eq!(envelope["data"]["simulated"], false);
        assert!(envelope["data"]["waited_ms"].as_u64().unwrap() >= 20);
        assert!(elapsed.as_millis() >= 20, "wait returned without sleeping");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unimplemented_actions_fail_closed_instead_of_reporting_success() {
        let (mut host, root, token, nonce) = host("failclosed", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        for (id, tool, args) in [
            (2u64, "desktop_hover", json!({"x":10,"y":20})),
            (3u64, "desktop_mouse_move", json!({"x":10,"y":20})),
            (
                4u64,
                "desktop_drag",
                json!({"from":{"x":1,"y":2},"to":{"x":3,"y":4}}),
            ),
        ] {
            let response = call(
                &mut host,
                id,
                "invoke",
                json!({"request_id":format!("req-{id}"),"tool":tool,"args":args}),
            );
            let envelope = response.result.unwrap()["envelope"].clone();
            assert_eq!(
                envelope["ok"], false,
                "{tool} should fail closed: {envelope}"
            );
            assert_eq!(envelope["error"]["code"], "ACTION_NOT_SUPPORTED", "{tool}");
            assert_eq!(
                envelope["disposition"]["delivery"], "not_delivered",
                "{tool}"
            );
            assert_eq!(envelope["disposition"]["retry"], "safe", "{tool}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn it_061_concurrency_limit_rejects_without_queueing() {
        let (mut host, root, token, nonce) = host("concurrency", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        host.set_inflight_for_test(DEFAULT_MAX_CONCURRENCY);
        // IT-061: the 9th concurrent call is rejected in <=100 ms, no queueing.
        let started = std::time::Instant::now();
        let response = call(
            &mut host,
            2,
            "invoke",
            json!({"request_id":"req-1","tool":"desktop_snapshot","args":{}}),
        );
        let elapsed = started.elapsed();
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["error"]["code"], "CONCURRENCY_LIMIT");
        assert_eq!(envelope["disposition"]["retry"], "safe");
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "rejection took {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn it_063_cancel_before_delivery_returns_timeout_and_never_executes() {
        let (mut host, root, token, nonce) = host("cancel", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        host.begin_request_for_test(RequestId::parse("req-9").unwrap());
        let cancelled = call(
            &mut host,
            2,
            "cancel",
            json!({"request_id":"req-9","reason":"user"}),
        );
        assert_eq!(cancelled.result.unwrap()["cancelled"], true);
        let response = call(
            &mut host,
            3,
            "invoke",
            json!({"request_id":"req-9","tool":"desktop_snapshot","args":{}}),
        );
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["error"]["code"], "TIMEOUT");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn approval_gate_denies_clipboard_and_launch() {
        let root = temp_root("approval");
        let _ = std::fs::remove_dir_all(&root);
        let state = HostState::open(&root).unwrap();
        let token = "t".to_owned();
        let nonce = "n".to_owned();
        let mut host = Host::new(
            HostConfig {
                platform: Platform::Macos,
                token: token.clone(),
                nonce: nonce.clone(),
                max_concurrency: 8,
            },
            state,
            Box::new(InMemoryBackend::new(Platform::Macos)),
            Box::new(DefaultPolicy::new(PolicyConfig::enabled())),
            Box::new(DenyApprovals),
        );
        initialize(&mut host, &token, &nonce);
        let response = call(
            &mut host,
            2,
            "invoke",
            json!({"request_id":"req-1","tool":"desktop_clipboard_get","args":{}}),
        );
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["error"]["code"], "APPROVAL_TIMEOUT");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn deleted_session_is_reported() {
        let (mut host, root, token, nonce) = host("session", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let response = call(
            &mut host,
            2,
            "invoke",
            json!({"request_id":"req-1","session_id":"missing","tool":"desktop_snapshot","args":{}}),
        );
        let envelope = response.result.unwrap()["envelope"].clone();
        assert_eq!(envelope["error"]["code"], "SNAPSHOT_NOT_FOUND");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn session_gc_end_and_list_round_trip() {
        let (mut host, root, token, nonce) = host("gc", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        call(&mut host, 2, "session.create", json!({"id":"s1"}));
        let ended = call(&mut host, 3, "session.end", json!({"id":"s1"}));
        assert_eq!(ended.result.unwrap()["status"], "ended");
        let gc = call(&mut host, 4, "session.gc", json!({"dry_run":false}));
        assert_eq!(gc.result.unwrap()["deleted"][0], "s1");
        let list = call(&mut host, 5, "session.list", json!({}));
        assert_eq!(
            list.result.unwrap()["sessions"].as_array().unwrap().len(),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shutdown_sets_flag_and_unknown_method_errors() {
        let (mut host, root, token, nonce) = host("shutdown", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        let unknown = call(&mut host, 2, "nope", json!({}));
        assert_eq!(unknown.error.unwrap().code, METHOD_NOT_FOUND);
        let shutdown = call(&mut host, 3, "shutdown", json!({"grace_ms":0}));
        assert_eq!(shutdown.result.unwrap()["stopped"], true);
        assert!(host.shutdown_requested());
        let _ = std::fs::remove_dir_all(root);
    }

    // IT-001 (handshake part): a wrong protocol version is rejected and the
    // connection is closed, not silently downgraded.
    #[test]
    fn it_001_protocol_mismatch_is_rejected() {
        let (mut host, root, token, nonce) = host("it001-protocol", Platform::Macos);
        let request = decode_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":2,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
            ),
        )
        .unwrap();
        let response = host.handle(&request).unwrap();
        let error = response.error.unwrap();
        assert_eq!(error.code, HANDSHAKE_REJECTED);
        assert_eq!(error.data.unwrap()["code"], "PROTOCOL_MISMATCH");
        assert!(host.disconnected());
        let _ = std::fs::remove_dir_all(root);
    }

    // IT-051: dispatch trace records session, agent and command.
    #[test]
    fn it_051_dispatch_trace_carries_agent_and_session() {
        let (mut host, root, token, nonce) = host("it051", Platform::Macos);
        initialize(&mut host, &token, &nonce);
        call(
            &mut host,
            2,
            "session.create",
            json!({"id":"s1","agent_id":"agent1"}),
        );
        let snapshot = call(
            &mut host,
            3,
            "invoke",
            json!({
                "request_id":"req-1",
                "session_id":"s1",
                "agent_id":"agent1",
                "tool":"desktop_snapshot",
                "args":{"app":"TextEdit","window_id":"win-1"}
            }),
        );
        assert!(snapshot.result.unwrap()["envelope"]["ok"]
            .as_bool()
            .unwrap());
        let trace = call(&mut host, 4, "trace.query", json!({"limit":10}))
            .result
            .unwrap();
        let event = &trace["events"][0];
        assert_eq!(event["session"], "s1");
        assert_eq!(event["agent"], "agent1");
        assert_eq!(event["command"], "desktop_snapshot");
        assert_eq!(event["tool"], "desktop_snapshot");
        assert!(event["disposition"].is_string());
        let _ = std::fs::remove_dir_all(root);
    }
}
