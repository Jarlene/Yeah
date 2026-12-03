//! Thin runner around the vendored `agent-desktop` v1.4.0 CLI.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;
use xai_desktop_platform::traits::PlatformError;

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

/// Resolve the vendored helper: explicit override, then the pinned release
/// build inside the workspace, then `PATH`.
pub fn default_helper() -> PathBuf {
    if let Some(path) = std::env::var_os("GROK_AGENT_DESKTOP_BIN") {
        return PathBuf::from(path);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vendored = manifest.join("../../../third_party/agent-desktop/target/release/agent-desktop");
    if vendored.exists() {
        return vendored;
    }
    PathBuf::from("agent-desktop")
}

#[derive(Clone, Debug)]
pub struct Helper {
    path: PathBuf,
}

impl Default for Helper {
    fn default() -> Self {
        Self::new(default_helper())
    }
}

impl Helper {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    #[allow(clippy::disallowed_methods)] // child is waited to completion before returning
    pub fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<CommandOutput, PlatformError> {
        let mut command = Command::new(&self.path);
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                PlatformError::NotSupported("agent-desktop binary not installed")
            } else {
                PlatformError::Internal(format!("spawn helper: {error}"))
            }
        })?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input.as_bytes())
                .map_err(|error| PlatformError::Internal(format!("write helper stdin: {error}")))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| PlatformError::Internal(format!("wait helper: {error}")))?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Run a command that must return a v2.7 success envelope and return its
    /// `data` object. A JSON `ok:false` envelope is mapped to a structured
    /// error instead of being treated as success.
    pub fn data(&self, args: &[&str], stdin: Option<&str>) -> Result<Value, PlatformError> {
        let output = self.run(args, stdin)?;
        let envelope: Value = serde_json::from_str(output.stdout.trim()).map_err(|error| {
            PlatformError::Internal(format!(
                "helper {} did not return JSON ({error}): {}",
                args.first().copied().unwrap_or("<none>"),
                truncate(&output.stdout)
            ))
        })?;
        if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(envelope.get("data").cloned().unwrap_or(Value::Null));
        }
        Err(map_error(&envelope, &output))
    }
}

/// Map the upstream error code to the platform error model. Permission denials
/// keep their code and the upstream guidance.
pub fn map_error(envelope: &Value, output: &CommandOutput) -> PlatformError {
    let error = envelope.get("error");
    let code = error
        .and_then(|value| value.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = error
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .or_else(|| {
            error
                .and_then(|value| value.get("suggestion"))
                .and_then(Value::as_str)
        })
        .unwrap_or("agent-desktop reported an error");
    match code {
        "PERM_DENIED" => {
            PlatformError::PermissionDenied("agent-desktop lacks the required macOS TCC permission")
        }
        "ACTION_NOT_SUPPORTED" | "PLATFORM_NOT_SUPPORTED" => {
            PlatformError::NotSupported("agent-desktop does not support this action")
        }
        "APP_NOT_FOUND" => PlatformError::AppNotFound(message.to_owned()),
        "WINDOW_NOT_FOUND" => PlatformError::WindowNotFound(message.to_owned()),
        "ELEMENT_NOT_FOUND" | "STALE_REF" => PlatformError::ElementNotFound(message.to_owned()),
        "APP_UNRESPONSIVE" => PlatformError::Unresponsive(message.to_owned()),
        "TIMEOUT" => PlatformError::Timeout("agent-desktop timed out"),
        other if !other.is_empty() => {
            PlatformError::Internal(format!("{other}: {message} [exit {}]", output.status))
        }
        _ => PlatformError::Internal(format!(
            "agent-desktop exit {}: {}",
            output.status,
            truncate(&output.stderr)
        )),
    }
}

fn truncate(raw: &str) -> String {
    raw.chars().take(400).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn output(status: i32) -> CommandOutput {
        CommandOutput {
            status,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[test]
    fn permission_denial_is_not_internal() {
        let envelope = json!({
            "ok": false,
            "error": {"code": "PERM_DENIED", "message": "Enable Accessibility"}
        });
        assert!(matches!(
            map_error(&envelope, &output(1)),
            PlatformError::PermissionDenied(_)
        ));
    }

    #[test]
    fn stale_ref_maps_to_element_not_found() {
        let envelope = json!({
            "ok": false,
            "error": {"code": "STALE_REF", "message": "refresh the snapshot"}
        });
        assert!(matches!(
            map_error(&envelope, &output(1)),
            PlatformError::ElementNotFound(_)
        ));
    }
}
