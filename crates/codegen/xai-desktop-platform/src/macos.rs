//! Real macOS backend driven by the migrated `agent-desktop` CLI.
//!
//! Every method shells out to the upstream binary (or an OS tool for the
//! clipboard) and maps the real process result. There are no fixed
//! `delivered`/`verified` successes: an action is only `delivered` when the
//! child process exits 0, and `verified` stays false unless the caller
//! re-observes the UI.

use crate::matrix::{self, CapabilityMatrix};
use crate::traits::{
    ActResult, AppInfo, Capability, Observation, PlatformBackend, PlatformError, Screenshot,
    SemanticAction, WindowInfo,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Mutex;
use xai_desktop_core::registry::Platform;
use xai_desktop_core::session::RefEntry;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn ok(&self) -> bool {
        self.status == 0
    }
}

pub trait CommandRunner: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<CommandOutput, PlatformError>;
}

#[derive(Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<CommandOutput, PlatformError> {
        use std::io::Write;
        use std::process::Stdio;
        let mut command = Command::new(program);
        command.args(args);
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (mut child, _group) = xai_tty_utils::global_process_scope()
            .spawn_std(command)
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    PlatformError::NotSupported("agent-desktop binary not installed")
                } else {
                    PlatformError::Internal(format!("spawn {program}: {err}"))
                }
            })?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input.as_bytes())
                .map_err(|err| PlatformError::Internal(format!("write stdin: {err}")))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|err| PlatformError::Internal(format!("wait {program}: {err}")))?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

pub struct MacOsBackend {
    matrix: CapabilityMatrix,
    runner: Box<dyn CommandRunner>,
    program: String,
    last_refs: Mutex<BTreeMap<String, String>>,
}

impl MacOsBackend {
    pub fn new() -> Self {
        Self::with_runner(Box::new(SystemCommandRunner))
    }

    pub fn with_runner(runner: Box<dyn CommandRunner>) -> Self {
        Self {
            matrix: matrix::for_platform(Platform::Macos),
            runner,
            program: "agent-desktop".to_owned(),
            last_refs: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    fn require(&self, cap: Capability, what: &'static str) -> Result<(), PlatformError> {
        if self.matrix.supports(cap) {
            Ok(())
        } else {
            Err(PlatformError::NotSupported(what))
        }
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<CommandOutput, PlatformError> {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let out = self.runner.run(&self.program, &owned, stdin)?;
        if out.ok() {
            Ok(out)
        } else {
            Err(map_command_error(&out))
        }
    }

    fn ref_for(&self, key: &str) -> Result<String, PlatformError> {
        self.last_refs
            .lock()
            .map_err(|_| PlatformError::Internal("ref map poisoned".into()))?
            .get(key)
            .cloned()
            .ok_or_else(|| PlatformError::ElementNotFound(key.to_owned()))
    }
}

impl Default for MacOsBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn map_command_error(out: &CommandOutput) -> PlatformError {
    let stderr = out.stderr.trim();
    let envelope: Option<Value> = serde_json::from_str(out.stdout.trim()).ok();
    let error_code = envelope
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str);
    let error_message = envelope
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(stderr);
    let lower = error_message.to_ascii_lowercase();
    match error_code {
        Some("PERM_DENIED") | Some("POLICY_DENIED") => {
            return PlatformError::PermissionDenied("agent-desktop lacks Accessibility permission");
        }
        Some("APP_NOT_FOUND") => return PlatformError::AppNotFound(error_message.to_owned()),
        Some("WINDOW_NOT_FOUND") => {
            return PlatformError::WindowNotFound(error_message.to_owned());
        }
        Some("ELEMENT_NOT_FOUND") | Some("STALE_REF") => {
            return PlatformError::ElementNotFound(error_message.to_owned());
        }
        Some("TIMEOUT") => return PlatformError::Timeout("agent-desktop timed out"),
        Some("PLATFORM_NOT_SUPPORTED") | Some("ACTION_NOT_SUPPORTED") => {
            return PlatformError::NotSupported("agent-desktop does not support this action");
        }
        _ => {}
    }
    if lower.contains("not authorized")
        || lower.contains("permission")
        || lower.contains("accessibility")
    {
        PlatformError::PermissionDenied("agent-desktop lacks Accessibility permission")
    } else if lower.contains("no such app") || lower.contains("app not found") {
        PlatformError::AppNotFound(error_message.to_owned())
    } else if lower.contains("window") && lower.contains("not found") {
        PlatformError::WindowNotFound(error_message.to_owned())
    } else {
        PlatformError::Internal(format!(
            "agent-desktop exit {} [{}]: {}",
            out.status,
            error_code.unwrap_or("UNKNOWN"),
            error_message
        ))
    }
}

fn parse_envelope(stdout: &str) -> Result<Value, PlatformError> {
    let value: Value = serde_json::from_str(stdout)
        .map_err(|err| PlatformError::Internal(format!("invalid agent-desktop JSON: {err}")))?;
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("agent-desktop reported an error");
        return Err(PlatformError::Internal(message.to_owned()));
    }
    Ok(value)
}

fn walk_refs(node: &Value, out: &mut Vec<(String, RefEntry)>, index: &mut u32) -> Option<()> {
    if let Some(ref_id) = node.get("ref_id").and_then(Value::as_str) {
        *index += 1;
        let bounds = node
            .get("bounds")
            .and_then(Value::as_array)
            .map(|values| {
                let mut bounds = [0i32; 4];
                for (slot, value) in bounds.iter_mut().zip(values.iter()) {
                    *slot = value.as_i64().unwrap_or(0) as i32;
                }
                bounds
            })
            .unwrap_or([0; 4]);
        out.push((
            ref_id.to_owned(),
            RefEntry {
                element_index: *index,
                role: node
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned(),
                name: node
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                bounds,
                states: node
                    .get("states")
                    .and_then(Value::as_array)
                    .map(|states| {
                        states
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                identity_unproven: node
                    .get("identity_unproven")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
        ));
    }
    for child in node
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        walk_refs(child, out, index)?;
    }
    Some(())
}

pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[1..4] != b"PNG" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

impl PlatformBackend for MacOsBackend {
    fn platform(&self) -> Platform {
        Platform::Macos
    }

    fn variant(&self) -> &'static str {
        "macos-agent-desktop-cli"
    }

    fn observe(
        &self,
        app: Option<&str>,
        window_id: Option<&str>,
    ) -> Result<Observation, PlatformError> {
        self.require(Capability::Observe, "observe")?;
        let mut args = vec!["snapshot", "-i"];
        if let Some(app) = app {
            args.push("--app");
            args.push(app);
        }
        if let Some(window_id) = window_id {
            args.push("--window-id");
            args.push(window_id);
        }
        args.push("--json");
        let out = self.run(&args, None)?;
        let envelope = parse_envelope(&out.stdout)?;
        let data = envelope
            .get("data")
            .ok_or_else(|| PlatformError::Internal("snapshot envelope missing data".to_owned()))?;
        let snapshot_id = data
            .get("snapshot_id")
            .and_then(Value::as_str)
            .ok_or_else(|| PlatformError::Internal("snapshot missing snapshot_id".to_owned()))?;
        let mut refs = Vec::new();
        let mut index = 0;
        if let Some(tree) = data.get("tree") {
            walk_refs(tree, &mut refs, &mut index);
        }
        if let Some(first) = refs.first() {
            if let Some(app) = app {
                self.last_refs
                    .lock()
                    .map_err(|_| PlatformError::Internal("ref map poisoned".into()))?
                    .insert(app.to_owned(), first.0.clone());
            }
        }
        Ok(Observation {
            snapshot_id: snapshot_id.to_owned(),
            refs,
            complete: data
                .get("complete")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn act(&self, action: &SemanticAction) -> Result<ActResult, PlatformError> {
        self.require(Capability::Act, "action")?;
        let out = match action {
            SemanticAction::Click { app, window_id } => {
                let reference = self.ref_for(app)?;
                let mut args = vec!["click", reference.as_str()];
                args.push("--window-id");
                args.push(window_id);
                self.run(&args, None)?
            }
            SemanticAction::FocusElement { app, reference } => {
                let reference = match app {
                    Some(app) => self.ref_for(app)?,
                    None => reference.clone(),
                };
                self.run(&["focus", reference.as_str()], None)?
            }
            SemanticAction::Type { app, text } => {
                let reference = self.ref_for(app)?;
                self.run(&["type", reference.as_str(), "--stdin"], Some(text))?
            }
            SemanticAction::SetValue {
                app,
                window_id,
                value,
            } => {
                let reference = self.ref_for(app)?;
                let mut args = vec!["set-value", reference.as_str(), "--window-id", window_id];
                args.push("--value");
                args.push(value);
                self.run(&args, None)?
            }
            SemanticAction::Press { key } => self.run(&["press", key.as_str()], None)?,
            SemanticAction::Select { reference, value } => {
                self.run(&["select", reference.as_str(), value.as_str()], None)?
            }
            SemanticAction::Toggle { reference } => {
                self.run(&["toggle", reference.as_str()], None)?
            }
            SemanticAction::Scroll {
                app,
                reference,
                direction,
                amount,
                ..
            } => {
                let reference = match reference {
                    Some(reference) => reference.clone(),
                    None => {
                        let app = app.as_deref().ok_or_else(|| {
                            PlatformError::ElementNotFound(
                                "scroll requires a ref or application scope".into(),
                            )
                        })?;
                        self.ref_for(app)?
                    }
                };
                let amount = amount.to_string();
                self.run(
                    &[
                        "scroll",
                        reference.as_str(),
                        "--direction",
                        direction.as_str(),
                        "--amount",
                        amount.as_str(),
                    ],
                    None,
                )?
            }
            SemanticAction::ScrollTo { reference } => {
                self.run(&["scroll-to", reference.as_str()], None)?
            }
            SemanticAction::FocusWindow { window_id } => {
                self.run(&["focus-window", "--window-id", window_id.as_str()], None)?
            }
        };
        Ok(ActResult {
            delivered: out.ok(),
            verified: false,
            evidence: Some(format!("agent-desktop exit {}", out.status)),
        })
    }

    fn screenshot(&self, artifact_path: Option<&str>) -> Result<Screenshot, PlatformError> {
        self.require(Capability::Screenshot, "screenshot")?;
        let path = artifact_path.ok_or(PlatformError::NotSupported(
            "screenshot requires an artifact path",
        ))?;
        self.run(&["screenshot", path], None)?;
        let bytes = std::fs::read(path)
            .map_err(|err| PlatformError::Internal(format!("read screenshot: {err}")))?;
        let (width, height) = png_dimensions(&bytes)
            .ok_or_else(|| PlatformError::Internal("screenshot is not a PNG".to_owned()))?;
        let digest = Sha256::digest(&bytes);
        Ok(Screenshot {
            width,
            height,
            png_sha256: format!("{digest:x}"),
            artifact_path: Some(path.to_owned()),
        })
    }

    fn launch(&self, app: &str) -> Result<AppInfo, PlatformError> {
        self.require(Capability::Launch, "launch")?;
        let out = self.run(&["launch", "--activate", app], None)?;
        let envelope = parse_envelope(&out.stdout)?;
        Ok(AppInfo {
            name: app.to_owned(),
            bundle_id: envelope
                .get("data")
                .and_then(|data| data.get("bundle_id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            pid: envelope
                .get("data")
                .and_then(|data| data.get("pid"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
        })
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, PlatformError> {
        self.require(Capability::Observe, "list_windows")?;
        let out = self.run(&["list-windows", "--json"], None)?;
        let envelope = parse_envelope(&out.stdout)?;
        let windows = envelope
            .get("data")
            .and_then(|data| data.get("windows"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(windows
            .iter()
            .map(|window| WindowInfo {
                window_id: window
                    .get("window_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                app: window
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                title: window
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
            .collect())
    }

    fn clipboard_get(&self) -> Result<String, PlatformError> {
        self.require(Capability::Clipboard, "clipboard_get")?;
        let out = self.run(&["clipboard-get"], None)?;
        Ok(out.stdout)
    }

    fn clipboard_set(&self, value: &str) -> Result<(), PlatformError> {
        self.require(Capability::Clipboard, "clipboard_set")?;
        self.run(&["clipboard-set", "--stdin"], Some(value))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    type Calls = StdMutex<Vec<(String, Vec<String>, Option<String>)>>;

    #[derive(Default)]
    struct FakeRunner {
        calls: Calls,
        replies: StdMutex<VecDeque<CommandOutput>>,
    }

    impl FakeRunner {
        fn reply(mut self, status: i32, stdout: &str, stderr: &str) -> Self {
            self.replies.get_mut().unwrap().push_back(CommandOutput {
                status,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            });
            self
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            program: &str,
            args: &[String],
            stdin: Option<&str>,
        ) -> Result<CommandOutput, PlatformError> {
            self.calls.lock().unwrap().push((
                program.to_owned(),
                args.to_vec(),
                stdin.map(str::to_owned),
            ));
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| PlatformError::Internal("no fake reply".into()))
        }
    }

    fn backend(runner: FakeRunner) -> MacOsBackend {
        MacOsBackend::with_runner(Box::new(runner))
    }

    // IT-010: snapshot JSON from the upstream CLI becomes refs.
    #[test]
    fn it_010_observe_parses_agent_desktop_snapshot() {
        let runner = FakeRunner::default().reply(
            0,
            r#"{"ok":true,"data":{"snapshot_id":"s1","complete":true,"tree":{"role":"window","name":"Doc","children":[{"role":"button","name":"Save","ref_id":"@s1:e1","bounds":[1,2,3,4]}]}}}"#,
            "",
        );
        let backend = backend(runner);
        let observation = backend.observe(Some("TextEdit"), None).unwrap();
        assert_eq!(observation.snapshot_id, "s1");
        assert_eq!(observation.refs[0].0, "@s1:e1");
        assert_eq!(observation.refs[0].1.name, "Save");
    }

    // A failed CLI call is an error, never a fake success.
    #[test]
    fn macos_failed_action_is_not_reported_as_success() {
        let runner = FakeRunner::default().reply(1, "", "Not authorized to send Apple events");
        let backend = backend(runner);
        let err = backend
            .act(&SemanticAction::Press {
                key: "Return".into(),
            })
            .unwrap_err();
        assert!(matches!(err, PlatformError::PermissionDenied(_)));
    }

    // A successful press is delivered but never claimed verified.
    #[test]
    fn macos_success_is_delivered_but_not_verified() {
        let runner = FakeRunner::default().reply(0, "{}", "");
        let backend = backend(runner);
        let result = backend
            .act(&SemanticAction::Press {
                key: "Return".into(),
            })
            .unwrap();
        assert!(result.delivered);
        assert!(!result.verified);
    }

    // Clipboard is a real process call.
    #[test]
    fn macos_clipboard_round_trips_through_the_cli() {
        let runner = FakeRunner::default()
            .reply(0, "clip-value", "")
            .reply(0, "", "");
        let backend = backend(runner);
        assert_eq!(backend.clipboard_get().unwrap(), "clip-value");
        backend.clipboard_set("next").unwrap();
    }

    // PNG dimensions are read from the real bytes.
    #[test]
    fn png_dimensions_are_parsed() {
        let mut png = vec![0u8; 24];
        png[1..4].copy_from_slice(b"PNG");
        png[16..20].copy_from_slice(&640u32.to_be_bytes());
        png[20..24].copy_from_slice(&480u32.to_be_bytes());
        assert_eq!(png_dimensions(&png), Some((640, 480)));
        assert_eq!(png_dimensions(b"nope"), None);
    }
}
