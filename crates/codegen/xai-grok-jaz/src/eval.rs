//! Host-side transport for the isolated CPython worker (TASK-006).
//!
//! The protocol is one UTF-8 JSON frame per line (`MAX_FRAME = 256 KiB`):
//! parent → worker `eval`/`cancel`/`reset`/`host_response`; worker → parent
//! `ready`/`result`/`host_request`/`fault`.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use xai_tty_utils::{ProcessGroup, global_process_scope};

use crate::isolation::isolated_python_command;
use crate::python_policy::{JazPolicy, validate_source};
use crate::python_runtime::{ProcessProber, automatic_candidates, discover, python_override};
use crate::python_worker::WORKER_SCRIPT;
use crate::{Error, Evaluation};

pub(crate) const MAX_FRAME: usize = 256 * 1024;
pub(crate) const CANCEL_GRACE: Duration = Duration::from_millis(500);

/// Host-side view of a request coming from the worker.
pub(crate) enum HostRequest {
    Finish(Value),
    Tool { name: String, arguments: Value },
    Invoke { task: String, inputs: Value },
}

#[async_trait]
pub(crate) trait Callback {
    async fn request(&mut self, request: HostRequest) -> Result<Value, Error>;
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ParentFrame {
    Eval {
        code_id: String,
        source: String,
        timeout_ms: u64,
        policy: Value,
    },
    Cancel {
        code_id: String,
        detail: CancelDetail,
    },
    Inspect {
        code_id: String,
        name: String,
    },
    Reset,
    HostResponse {
        id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<WorkerErrorPayload>,
    },
}

#[derive(Serialize)]
struct CancelDetail {
    reason: &'static str,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct WorkerErrorPayload {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub detail: Value,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WorkerFrame {
    Ready {
        #[allow(dead_code)]
        python: Option<String>,
        #[allow(dead_code)]
        capabilities: Option<Vec<String>>,
    },
    Result {
        code_id: String,
        value: Value,
        value_type: String,
        output: Vec<String>,
        error: Option<WorkerErrorPayload>,
        #[serde(default)]
        finished: bool,
    },
    HostRequest {
        id: String,
        request: WorkerRequest,
    },
    Fault {
        error: WorkerErrorPayload,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WorkerRequest {
    Invoke { task: String, inputs: Value },
}

pub(crate) struct Repl {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
    group: Arc<ProcessGroup>,
    variables: BTreeMap<String, Value>,
    policy: JazPolicy,
    next_code_id: u64,
    _scratch: tempfile::TempDir,
}

/// Keep only the tail of worker stderr so a crash report stays actionable.
const STDERR_TAIL_BYTES: usize = 4096;

impl Repl {
    pub(crate) async fn start() -> Result<Self, Error> {
        Self::start_with_policy(JazPolicy::default()).await
    }

    pub(crate) async fn start_with_policy(policy: JazPolicy) -> Result<Self, Error> {
        let override_env = python_override();
        let interpreter = discover(
            override_env.as_deref(),
            &automatic_candidates(),
            &ProcessProber,
        )
        .map_err(|failure| {
            Error::Worker(format!(
                "Jaz Python interpreter unavailable: {}",
                failure.message
            ))
        })?;
        let scratch = tempfile::Builder::new()
            .prefix("grok-jaz-py-")
            .tempdir()
            .map_err(worker_error)?;
        let script_path = scratch.path().join("worker.py");
        std::fs::write(&script_path, WORKER_SCRIPT).map_err(worker_error)?;
        let read_roots: Vec<std::path::PathBuf> = policy
            .allowed_read_paths
            .iter()
            .map(|pattern| sandbox_root(pattern))
            .collect();
        let write_roots: Vec<std::path::PathBuf> = policy
            .allowed_write_paths
            .iter()
            .map(|pattern| sandbox_root(pattern))
            .collect();
        let mut command = isolated_python_command(
            &interpreter.path,
            scratch.path(),
            &read_roots,
            &write_roots,
            &script_path,
        )
        .map_err(Error::Worker)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, group) = global_process_scope()
            .spawn(command)
            .map_err(worker_error)?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| Error::Worker("No worker stdin".into()))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| Error::Worker("No worker stdout".into()))?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_task = child.stderr.take().map(|pipe| {
            let stderr = Arc::clone(&stderr);
            tokio::spawn(async move {
                let mut pipe = pipe;
                let mut chunk = [0u8; 1024];
                while let Ok(read) = pipe.read(&mut chunk).await {
                    if read == 0 {
                        break;
                    }
                    let Ok(mut tail) = stderr.lock() else {
                        return;
                    };
                    tail.extend_from_slice(&chunk[..read]);
                    let excess = tail.len().saturating_sub(STDERR_TAIL_BYTES);
                    if excess > 0 {
                        tail.drain(..excess);
                    }
                }
            })
        });
        let mut repl = Self {
            child,
            input,
            output: BufReader::new(output),
            stderr,
            stderr_task,
            group,
            variables: BTreeMap::new(),
            policy,
            next_code_id: 0,
            _scratch: scratch,
        };
        match repl.receive().await? {
            WorkerFrame::Ready { .. } => Ok(repl),
            WorkerFrame::Fault { error } => Err(repl.worker_fault(error).await),
            _ => Err(repl
                .worker_fault_text("Unexpected Python startup frame".into())
                .await),
        }
    }

    pub(crate) fn variables(&self) -> &BTreeMap<String, Value> {
        &self.variables
    }

    pub(crate) async fn evaluate(
        &mut self,
        source: &str,
        callback: &mut (dyn Callback + Send),
    ) -> Result<Evaluation, Error> {
        let verdict = validate_source(source, &self.policy, self.policy.exec_timeout())
            .map_err(|error| Error::Evaluation(error.to_string()))?;
        let evaluation = self.eval_raw(source, verdict.timeout_ms, callback).await?;
        // Keep the host-side variable table in sync with the worker so
        // `/jaz vars` and the model's `variables` field reflect the cell.
        // A refresh failure must never mask the cell's own result.
        let _ = self.refresh_variables_raw().await;
        Ok(evaluation)
    }

    /// Evaluate a host-generated binding cell without the user-cell policy
    /// check. The source is built from validated names and escaped literals,
    /// so assigning reserved names like `jaz_last` or `prev` is intentional.
    pub(crate) async fn evaluate_binding(
        &mut self,
        source: &str,
        callback: &mut (dyn Callback + Send),
    ) -> Result<Evaluation, Error> {
        let timeout_ms = self.policy.exec_timeout_ms;
        let evaluation = self.eval_raw(source, timeout_ms, callback).await?;
        let _ = self.refresh_variables_raw().await;
        Ok(evaluation)
    }

    /// Send one validated cell to the worker and wait for its terminal frame.
    async fn eval_raw(
        &mut self,
        source: &str,
        timeout_ms: u64,
        callback: &mut (dyn Callback + Send),
    ) -> Result<Evaluation, Error> {
        self.next_code_id += 1;
        let code_id = format!("c{}", self.next_code_id);
        let policy_value = serde_json::to_value(&self.policy).unwrap_or(Value::Null);
        self.send(&ParentFrame::Eval {
            code_id: code_id.clone(),
            source: source.to_owned(),
            timeout_ms,
            policy: policy_value,
        })
        .await?;
        let mut host_failure = None;
        loop {
            match self.receive().await? {
                WorkerFrame::HostRequest { id, request } => {
                    let WorkerRequest::Invoke { task, inputs } = request;
                    let reply = callback.request(HostRequest::Invoke { task, inputs }).await;
                    let frame = match reply {
                        Ok(value) => ParentFrame::HostResponse {
                            id,
                            ok: true,
                            value: Some(value),
                            error: None,
                        },
                        Err(error) => {
                            let message = error.to_string().replace(['\n', '\r'], " ");
                            let payload = WorkerErrorPayload {
                                code: "SubTurnFailed".into(),
                                message,
                                detail: Value::Null,
                            };
                            host_failure.get_or_insert(error);
                            ParentFrame::HostResponse {
                                id,
                                ok: false,
                                value: None,
                                error: Some(payload),
                            }
                        }
                    };
                    self.send(&frame).await?;
                }
                WorkerFrame::Result {
                    code_id: returned,
                    value,
                    value_type,
                    output,
                    error,
                    finished,
                } => {
                    if returned != code_id {
                        continue;
                    }
                    if !finished {
                        continue;
                    }
                    if let Some(error) = host_failure {
                        return Err(error);
                    }
                    if let Some(error) = error {
                        return Err(map_worker_error(error));
                    }
                    return Ok(Evaluation {
                        value: decode_value(value, &value_type),
                        output,
                    });
                }
                WorkerFrame::Fault { error } => {
                    return Err(self.worker_fault(error).await);
                }
                WorkerFrame::Ready { .. } => {
                    return Err(Error::Worker("Unexpected Python ready frame".into()));
                }
            }
        }
    }

    /// Read a live variable without evaluating user code.
    pub(crate) async fn inspect(&mut self, name: &str) -> Result<Evaluation, Error> {
        self.next_code_id += 1;
        let code_id = format!("i{}", self.next_code_id);
        self.send(&ParentFrame::Inspect {
            code_id: code_id.clone(),
            name: name.to_owned(),
        })
        .await?;
        loop {
            match self.receive().await? {
                WorkerFrame::Result {
                    code_id: returned,
                    value,
                    value_type,
                    output,
                    error,
                    finished,
                } if returned == code_id && finished => {
                    if let Some(error) = error {
                        return Err(map_worker_error(error));
                    }
                    return Ok(Evaluation {
                        value: decode_value(value, &value_type),
                        output,
                    });
                }
                WorkerFrame::Result { .. } => continue,
                WorkerFrame::Fault { error } => return Err(self.worker_fault(error).await),
                _ => {
                    return Err(Error::Worker(
                        "Unexpected frame while inspecting a variable".into(),
                    ));
                }
            }
        }
    }

    /// Ask the worker for its current variables (name → type name) without
    /// re-entering `evaluate` (which would refresh recursively).
    async fn refresh_variables_raw(&mut self) -> Result<(), Error> {
        let timeout_ms = self.policy.exec_timeout_ms;
        let value = self
            .eval_raw(
                "_jaz_vars()",
                timeout_ms,
                &mut NoopCallback { finish: None },
            )
            .await?;
        if let Value::Object(map) = value.value {
            self.variables = map
                .into_iter()
                .map(|(name, ty)| {
                    (
                        name,
                        Value::String(ty.as_str().unwrap_or_default().to_owned()),
                    )
                })
                .collect();
        }
        Ok(())
    }

    /// Ask the worker for its current variables (name → type name).
    #[allow(dead_code)]
    pub(crate) async fn refresh_variables(&mut self) -> Result<(), Error> {
        self.refresh_variables_raw().await
    }

    async fn send(&mut self, frame: &ParentFrame) -> Result<(), Error> {
        let mut bytes = serde_json::to_vec(frame).map_err(worker_error)?;
        if bytes.len() >= MAX_FRAME {
            return Err(Error::Worker(
                "Jaz request exceeds the protocol limit".into(),
            ));
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).await.map_err(worker_error)
    }

    async fn receive(&mut self) -> Result<WorkerFrame, Error> {
        let mut bytes = Vec::new();
        (&mut self.output)
            .take(MAX_FRAME as u64)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(worker_error)?;
        if bytes.last() != Some(&b'\n') {
            return Err(self
                .worker_fault_text(
                    "Isolated Python worker exited or emitted an invalid frame".into(),
                )
                .await);
        }
        serde_json::from_slice(&bytes).map_err(worker_error)
    }

    async fn worker_fault(&mut self, error: WorkerErrorPayload) -> Error {
        let detail = self.stderr_tail().await;
        if detail.is_empty() {
            Error::Worker(format!("{}: {}", error.code, error.message))
        } else {
            Error::Worker(format!(
                "{}: {}\nJaz worker stderr:\n{detail}",
                error.code, error.message
            ))
        }
    }

    async fn worker_fault_text(&mut self, message: String) -> Error {
        let detail = self.stderr_tail().await;
        if detail.is_empty() {
            Error::Worker(message)
        } else {
            Error::Worker(format!("{message}\nJaz worker stderr:\n{detail}"))
        }
    }

    async fn stderr_tail(&mut self) -> String {
        if let Some(task) = self.stderr_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(250), task).await;
        }
        let bytes = match self.stderr.lock() {
            Ok(tail) => tail.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }
}

struct NoopCallback {
    finish: Option<Value>,
}

#[async_trait]
impl Callback for NoopCallback {
    async fn request(&mut self, request: HostRequest) -> Result<Value, Error> {
        match request {
            HostRequest::Finish(value) => {
                self.finish = Some(value);
                Ok(Value::Null)
            }
            HostRequest::Invoke { .. } => {
                Err(Error::Evaluation("invoke is not allowed here".into()))
            }
            HostRequest::Tool { .. } => Err(Error::Evaluation("tools are disabled in Jaz".into())),
        }
    }
}

fn map_worker_error(error: WorkerErrorPayload) -> Error {
    match error.code.as_str() {
        "PolicyDenied" => Error::Evaluation(format!("PolicyDenied: {}", error.message)),
        "MemoryLimit" => Error::Limit("memory"),
        "Timeout" => Error::TimedOut,
        "Cancelled" => Error::Cancelled,
        _ => Error::Evaluation(format!("{}: {}", error.code, error.message)),
    }
}

fn decode_value(value: Value, value_type: &str) -> Value {
    match (value_type, &value) {
        ("int", Value::Object(map)) => {
            if let Some(digits) = map.get("$bigint").and_then(Value::as_str) {
                return digits
                    .parse::<i128>()
                    .ok()
                    .and_then(|number| i64::try_from(number).ok())
                    .map(Value::from)
                    .unwrap_or_else(|| Value::String(digits.to_owned()));
            }
            value
        }
        ("float", Value::Object(map)) => {
            if let Some(special) = map.get("$float").and_then(Value::as_str) {
                let parsed = match special {
                    "NaN" => Some(f64::NAN),
                    "Infinity" => Some(f64::INFINITY),
                    "-Infinity" => Some(f64::NEG_INFINITY),
                    _ => None,
                };
                if let Some(parsed) = parsed {
                    return Value::String(format!("{parsed}"));
                }
            }
            value
        }
        _ => value,
    }
}

impl Drop for Repl {
    fn drop(&mut self) {
        let _ = self.group.kill();
        let _ = self.child.start_kill();
    }
}

/// Translate a policy glob (`/tmp/jaz/*`) into the directory root granted to
/// the OS sandbox. A bare directory keeps its own root.
fn sandbox_root(pattern: &str) -> std::path::PathBuf {
    let trimmed = pattern.trim_end_matches('*').trim_end_matches('/');
    if trimmed.is_empty() {
        std::path::PathBuf::from(pattern)
    } else {
        std::path::PathBuf::from(trimmed)
    }
}

fn worker_error(error: impl std::fmt::Display) -> Error {
    Error::Worker(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bigint_and_special_floats_per_type_table() {
        assert_eq!(
            decode_value(serde_json::json!({"$bigint": "42"}), "int"),
            serde_json::json!(42)
        );
        assert_eq!(
            decode_value(
                serde_json::json!({"$bigint": "123456789012345678901234567890"}),
                "int"
            ),
            serde_json::json!("123456789012345678901234567890")
        );
        assert_eq!(
            decode_value(serde_json::json!({"$float": "NaN"}), "float"),
            serde_json::json!("NaN")
        );
        assert_eq!(
            decode_value(serde_json::json!(7), "int"),
            serde_json::json!(7)
        );
    }

    #[tokio::test]
    async fn python_worker_evaluates_cells_end_to_end_when_host_has_cpython() {
        let mut repl = match Repl::start().await {
            Ok(repl) => repl,
            Err(Error::Worker(message)) if message.contains("Python interpreter unavailable") => {
                eprintln!("no CPython >= 3.12 on host; skipping worker e2e: {message}");
                return;
            }
            Err(error) => panic!("unexpected worker start error: {error}"),
        };
        let value = repl
            .evaluate("x = 1 + 1\nx", &mut NoopCallback { finish: None })
            .await
            .unwrap();
        assert_eq!(value.value, serde_json::json!(2));
        let blocked = repl
            .evaluate("import os", &mut NoopCallback { finish: None })
            .await
            .unwrap_err();
        assert!(
            blocked.to_string().contains("ImportDenied")
                || blocked.to_string().contains("PolicyDenied"),
            "{blocked}"
        );
        let rejected = repl
            .evaluate("open('/etc/passwd')", &mut NoopCallback { finish: None })
            .await
            .unwrap_err();
        assert!(
            rejected.to_string().contains("PathDenied")
                || rejected.to_string().to_lowercase().contains("policy"),
            "{rejected}"
        );
    }
}

#[cfg(test)]
mod inspect_tests {
    use super::*;
    use crate::python_policy::JazPolicy;
    use crate::python_runtime::{ProcessProber, automatic_candidates, discover};

    #[tokio::test]
    async fn inspect_reads_live_variable_without_user_code_when_host_has_cpython() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping inspect e2e");
            return;
        }
        let mut repl = Repl::start_with_policy(JazPolicy::default()).await.unwrap();
        let mut callback = NoopCallback { finish: None };
        repl.evaluate("seed = 7\nlabel = 'ok'", &mut callback)
            .await
            .unwrap();
        let inspected = repl.inspect("seed").await.unwrap();
        assert_eq!(inspected.value, serde_json::json!(7));
        assert_eq!(
            repl.inspect("label").await.unwrap().value,
            serde_json::json!("ok")
        );
        let missing = repl.inspect("missing").await.unwrap_err();
        assert!(missing.to_string().contains("NameError"), "{missing}");
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;
    use crate::python_policy::JazPolicy;
    use crate::python_runtime::{ProcessProber, automatic_candidates, discover};

    #[tokio::test]
    async fn cell_timeout_is_enforced_and_maps_to_timed_out() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping timeout e2e");
            return;
        }
        let policy = JazPolicy::default().with_timeout(Duration::from_millis(300));
        let mut repl = Repl::start_with_policy(policy).await.unwrap();
        let mut callback = NoopCallback { finish: None };
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            repl.evaluate("while True:\n    pass", &mut callback),
        )
        .await
        .expect("timeout must fire before host budget")
        .unwrap_err();
        assert_eq!(error, Error::TimedOut);
        // The worker stays alive for the next cell after an interrupted one.
        let value = repl
            .evaluate("1 + 1", &mut callback)
            .await
            .expect("worker survives a timed-out cell");
        assert_eq!(value.value, serde_json::json!(2));
    }
}

#[cfg(test)]
mod policy_wiring_tests {
    use super::*;
    use crate::python_policy::JazPolicy;
    use crate::python_runtime::{ProcessProber, automatic_candidates, discover};

    #[test]
    fn sandbox_root_strips_glob_suffix_for_sandbox_grant() {
        assert_eq!(
            sandbox_root("/tmp/jaz/*"),
            std::path::PathBuf::from("/tmp/jaz")
        );
        assert_eq!(
            sandbox_root("/tmp/jaz"),
            std::path::PathBuf::from("/tmp/jaz")
        );
    }

    #[tokio::test]
    async fn host_generated_bindings_can_assign_reserved_names() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping binding e2e");
            return;
        }
        let mut repl = Repl::start_with_policy(JazPolicy::default()).await.unwrap();
        let mut callback = NoopCallback { finish: None };
        repl.evaluate_binding("jaz_last = 42\nanswer = jaz_last", &mut callback)
            .await
            .unwrap();
        assert_eq!(
            repl.variables().get("jaz_last"),
            Some(&serde_json::json!("int"))
        );
        assert_eq!(
            repl.variables().get("answer"),
            Some(&serde_json::json!("int"))
        );
        let rejected = repl
            .evaluate("jaz_last = 1", &mut callback)
            .await
            .unwrap_err();
        assert!(rejected.to_string().contains("InputRebind"), "{rejected}");
    }

    #[tokio::test]
    async fn glob_import_pattern_and_read_root_reach_worker_guard() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping policy wiring e2e");
            return;
        }
        let policy = JazPolicy {
            allowed_imports: vec!["json.*".into()],
            ..JazPolicy::default()
        };
        let mut repl = Repl::start_with_policy(policy).await.unwrap();
        let mut callback = NoopCallback { finish: None };
        let value = repl
            .evaluate("import json.decoder\njson.decoder.__name__", &mut callback)
            .await
            .unwrap();
        assert_eq!(value.value, serde_json::json!("json.decoder"));
        let blocked = repl
            .evaluate("import math", &mut callback)
            .await
            .unwrap_err();
        assert!(
            blocked.to_string().contains("ImportDenied")
                || blocked.to_string().contains("PolicyDenied"),
            "{blocked}"
        );
    }

    #[tokio::test]
    async fn allowed_read_path_is_granted_in_sandbox_and_denied_otherwise() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping read-root e2e");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dunce::canonicalize(dir.path()).unwrap();
        let file = dir_path.join("data.txt");
        std::fs::write(&file, "ok").unwrap();
        let granted = JazPolicy {
            allowed_read_paths: vec![format!("{}/*", dir_path.to_string_lossy())],
            ..JazPolicy::default()
        };
        let mut repl = Repl::start_with_policy(granted).await.unwrap();
        let mut callback = NoopCallback { finish: None };
        let path = file.to_string_lossy().replace('\\', "\\");
        let value = repl
            .evaluate(&format!("open({path:?}).read()"), &mut callback)
            .await
            .unwrap();
        assert_eq!(value.value, serde_json::json!("ok"));
        let mut denied = Repl::start_with_policy(JazPolicy::default()).await.unwrap();
        let error = denied
            .evaluate(&format!("open({path:?}).read()"), &mut callback)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("PathDenied"), "{error}");
    }
}

#[cfg(test)]
mod override_tests {
    use super::*;
    use crate::python_policy::JazPolicy;

    #[tokio::test]
    async fn invalid_jaz_python_override_fails_without_fallback() {
        // SAFETY: this test owns the process environment for its duration.
        unsafe { std::env::set_var("JAZ_PYTHON", "/nonexistent/jaz-python") };
        let error = Repl::start_with_policy(JazPolicy::default())
            .await
            .err()
            .expect("an invalid JAZ_PYTHON must not fall back to auto-discovery");
        unsafe { std::env::remove_var("JAZ_PYTHON") };
        assert!(
            error.to_string().contains("JAZ_PYTHON")
                || error.to_string().contains("does not exist"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod session_policy_tests {
    use super::*;
    use crate::NoopHost;
    use crate::python_policy::JazPolicy;
    use crate::python_runtime::{ProcessProber, automatic_candidates, discover};
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn session_with_policy_reaches_the_real_worker() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping session policy e2e");
            return;
        }
        let policy = JazPolicy {
            allowed_imports: vec!["json.*".into()],
            ..JazPolicy::default()
        };
        let mut session = crate::Session::default().with_policy(policy);
        assert_eq!(session.policy().allowed_imports, vec!["json.*".to_owned()]);
        let host = Arc::new(NoopHost);
        let value = session
            .eval(
                "import json.decoder\njson.decoder.__name__",
                host.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(value.value, serde_json::json!("json.decoder"));
        let blocked = session
            .eval("import math", host, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            blocked.to_string().contains("ImportDenied")
                || blocked.to_string().contains("PolicyDenied"),
            "{blocked}"
        );
    }

    struct OneCellHost;

    #[async_trait::async_trait]
    impl crate::Host for OneCellHost {
        async fn complete(&self, _messages: &[crate::Message]) -> Result<String, String> {
            Ok("finish(42)".into())
        }
    }

    #[tokio::test]
    async fn session_host_bindings_assign_reserved_names_through_real_worker() {
        if discover(None, &automatic_candidates(), &ProcessProber).is_err() {
            eprintln!("no CPython >= 3.12 on host; skipping session binding e2e");
            return;
        }
        let mut session = crate::Session::default().with_policy(JazPolicy::default());
        let host = Arc::new(OneCellHost);
        let value = session
            .prompt_capture(
                "Return 42",
                crate::ValueType::Integer,
                Some("answer"),
                host.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(value, serde_json::json!(42));
        assert_eq!(
            session.variables().get("jaz_last"),
            Some(&serde_json::json!("int"))
        );
        assert_eq!(
            session.variables().get("answer"),
            Some(&serde_json::json!("int"))
        );
        session
            .bind_data(
                "prev",
                &serde_json::json!("snapshot"),
                host,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            session.variables().get("prev"),
            Some(&serde_json::json!("str"))
        );
    }
}
