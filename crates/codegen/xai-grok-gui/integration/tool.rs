//! Native Grok tool for the desktop commands linked into the Grok executable.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use xai_grok_permission_rules::types::DesktopAccessKind;
use xai_tool_runtime::{ContentBlock, ListToolsContext, Tool, ToolCallContext, ToolError};

use crate::registry::types::register_tool_pack;
use crate::types::resources::Terminal;
use crate::types::tool::{ToolKind, ToolNamespace};
use crate::types::tool_metadata::{ToolMetadata, resolve_cwd, shared_resources};
use crate::util::base64_images::{ExtractedImage, IMAGE_CONTENT_PLACEHOLDER};

pub const TOOL_NAME: &str = "computer_use";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_STDOUT_BYTES: u64 = 12 * 1024 * 1024;
const MAX_STDERR_BYTES: u64 = 64 * 1024;
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const DESCRIPTION: &str = concat!(
    "Observe and operate local desktop apps through Agent Desktop. ",
    "Pass the command and its arguments as argv tokens, starting with the command. ",
    r#"Start with ["status"], ["skills", "get", "desktop"], or ["snapshot", "--app", "APP", "-i"]. "#,
    "Use snapshot-qualified refs to act and take a fresh snapshot to verify changes. ",
    r#"Pass ["COMMAND", "--help"] for command options. "#,
    "Use stdin for text when passing --stdin to a command that supports it. ",
    "Put global flags after the command and pass --session on each call that uses a desktop session. ",
    "Use --headed only when physical input is needed.",
);

static ENABLED: OnceLock<()> = OnceLock::new();

/// Register the tool only in a Grok binary with the linked desktop entry point.
pub fn enable() {
    ENABLED.get_or_init(|| register_tool_pack(|registry| registry.register::<DesktopTool>()));
}

pub fn available() -> bool {
    ENABLED.get().is_some()
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesktopInput {
    /// Desktop command and its literal argument tokens. Put the command first.
    pub argv: Vec<String>,
    /// Text written to the command's stdin when using its --stdin option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
}

impl DesktopInput {
    fn validate(&self) -> Result<(), ToolError> {
        match self.argv.first().map(String::as_str) {
            Some("--help" | "-h" | "--version" | "-V") if self.argv.len() == 1 => {}
            Some(command)
                if command.starts_with(|c: char| c.is_ascii_lowercase()) && command != "mcp" => {}
            _ => {
                return Err(ToolError::invalid_arguments(
                    "Start argv with a desktop command or use [\"--help\"].",
                ));
            }
        }
        let bytes = self.argv.iter().map(|arg| arg.len() + 1).sum::<usize>();
        if bytes > MAX_INPUT_BYTES
            || self
                .stdin
                .as_ref()
                .is_some_and(|s| s.len() > MAX_INPUT_BYTES)
        {
            return Err(ToolError::invalid_arguments("Desktop input exceeds 1 MiB."));
        }
        Ok(())
    }

    pub fn access_kind(&self) -> DesktopAccessKind {
        use DesktopAccessKind::*;
        let command = self.argv.first().map(String::as_str).unwrap_or_default();
        let has_flag = |flag| {
            self.argv
                .iter()
                .skip(1)
                .take_while(|arg| arg.as_str() != "--")
                .any(|arg| arg.split_once('=').map_or(arg.as_str(), |(name, _)| name) == flag)
        };
        match command {
            "sandbox" => Sandbox,
            "batch" => Batch,
            _ if has_flag("--headed") => Headed,
            "screenshot" => Screenshot,
            _ if has_flag("--screenshot") || has_flag("--screenshots") => Screenshot,
            "clipboard-get" | "clipboard-set" | "clipboard-clear" => Clipboard,
            "launch" | "close-app" | "open-system-surface" => Launch,
            "permissions" if has_flag("--guide") => Launch,
            "permissions" if has_flag("--request") => Act,
            _ if has_flag("--trace") => Act,
            "session" => Session,
            "snapshot" | "find" | "get" | "is" | "list-apps" | "list-windows" | "list-displays"
            | "list-surfaces" | "list-notifications" | "status" | "permissions" | "version"
            | "skills" | "wait" | "help" | "--help" | "-h" | "--version" | "-V" => Observe,
            _ => Act,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopOutput {
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    envelope: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl DesktopOutput {
    fn from_process(exit_code: Option<i32>, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        let envelope = serde_json::from_slice::<Value>(&stdout)
            .ok()
            .filter(|value| {
                value.get("ok").and_then(Value::as_bool).is_some()
                    && value.get("command").and_then(Value::as_str).is_some()
                    && value.get("version").and_then(Value::as_str).is_some()
            });
        let text = envelope.is_none().then(|| {
            String::from_utf8_lossy(if stdout.is_empty() && exit_code != Some(0) {
                &stderr
            } else {
                &stdout
            })
            .into_owned()
        });
        Self {
            exit_code,
            envelope,
            text,
        }
    }

    pub fn is_error(&self) -> bool {
        self.exit_code != Some(0)
            || self
                .envelope
                .as_ref()
                .and_then(|value| value.get("ok"))
                .and_then(Value::as_bool)
                == Some(false)
    }

    fn screenshot_data(&self) -> Option<&str> {
        let envelope = self.envelope.as_ref()?;
        if envelope.get("command").and_then(Value::as_str) == Some("screenshot")
            && envelope.get("ok").and_then(Value::as_bool) == Some(true)
            && envelope.pointer("/data/format").and_then(Value::as_str) == Some("png")
        {
            envelope
                .pointer("/data/data")
                .and_then(Value::as_str)
                .filter(|data| *data != IMAGE_CONTENT_PLACEHOLDER)
        } else {
            None
        }
    }

    pub fn take_image(&mut self) -> Option<ExtractedImage> {
        self.screenshot_data()?;
        let data = self.envelope.as_mut()?.pointer_mut("/data/data")?;
        let image = std::mem::replace(data, Value::String(IMAGE_CONTENT_PLACEHOLDER.into()));
        let Value::String(data) = image else {
            return None;
        };
        Some(ExtractedImage {
            data,
            mime_type: "image/png".into(),
        })
    }

    pub fn to_prompt_format(&self) -> String {
        match &self.envelope {
            Some(envelope) if self.screenshot_data().is_some() => {
                let mut envelope = envelope.clone();
                if let Some(data) = envelope.pointer_mut("/data/data") {
                    *data = Value::String(IMAGE_CONTENT_PLACEHOLDER.into());
                }
                envelope.to_string()
            }
            Some(envelope) => envelope.to_string(),
            None => self.text.clone().unwrap_or_default(),
        }
    }
}

impl xai_tool_runtime::ToolOutput for DesktopOutput {
    fn model_output(&self) -> Vec<ContentBlock> {
        let mut blocks = vec![ContentBlock::Text {
            text: self.to_prompt_format(),
        }];
        if let Some(data) = self.screenshot_data() {
            blocks.push(ContentBlock::Image {
                data: data.to_owned(),
                mime_type: "image/png".into(),
                media_id: None,
                filename: None,
                path: None,
                metadata: Default::default(),
            });
        }
        blocks
    }
}

#[derive(Debug, Default)]
pub struct DesktopTool;

impl ToolMetadata for DesktopTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Desktop
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::Desktop
    }

    fn description_template(&self) -> &str {
        DESCRIPTION
    }
}

impl Tool for DesktopTool {
    type Args = DesktopInput;
    type Output = DesktopOutput;

    fn id(&self) -> xai_tool_runtime::ToolId {
        xai_tool_runtime::ToolId::new(TOOL_NAME).expect("valid desktop tool id")
    }

    fn description(&self, _ctx: &ListToolsContext) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(TOOL_NAME, DESCRIPTION)
    }

    fn capabilities(&self) -> xai_tool_runtime::ToolCapabilities {
        xai_tool_runtime::ToolCapabilities {
            max_concurrency: Some(1),
            max_frame_bytes: Some(16 * 1024 * 1024),
            timeout_ms: Some(COMMAND_TIMEOUT.as_millis() as u64 + 1000),
            tool_scope: Some(xai_tool_runtime::ToolScope::Write),
            ..Default::default()
        }
    }

    async fn run(
        &self,
        ctx: ToolCallContext,
        input: DesktopInput,
    ) -> Result<DesktopOutput, ToolError> {
        input.validate()?;
        let resources = shared_resources(&ctx)?;
        let is_local = resources
            .lock()
            .await
            .get::<Terminal>()
            .is_some_and(|terminal| terminal.0.runs_on_host());
        if !is_local {
            return Err(ToolError::permission_denied(
                "Computer Use requires a local Grok workspace.",
            ));
        }
        let executable = std::env::current_exe().map_err(process_error)?;
        let cwd = resolve_cwd(&ctx, &resources).await?;
        match tokio::time::timeout(COMMAND_TIMEOUT, run_command(&executable, &cwd, input)).await {
            Ok(result) => result.map_err(process_error),
            Err(_) => Err(ToolError::timeout(
                self.id(),
                "Desktop command exceeded its time limit.",
            )),
        }
    }
}

async fn run_command(
    executable: &Path,
    cwd: &Path,
    input: DesktopInput,
) -> io::Result<DesktopOutput> {
    // Drop kills the direct command on cancellation or timeout. Platform helpers may
    // intentionally outlive it, for example to own the Linux clipboard selection.
    #[allow(clippy::disallowed_methods)]
    let mut child = tokio::process::Command::new(executable)
        .arg("desktop")
        .args(input.argv)
        .current_dir(cwd)
        .stdin(if input.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing stderr pipe"))?;
    let stdin = child.stdin.take();
    let (stdout, stderr, status, ()) = tokio::try_join!(
        read_limited(stdout, MAX_STDOUT_BYTES),
        read_limited(stderr, MAX_STDERR_BYTES),
        child.wait(),
        write_stdin(stdin, input.stdin),
    )?;
    Ok(DesktopOutput::from_process(status.code(), stdout, stderr))
}

async fn write_stdin(
    stdin: Option<tokio::process::ChildStdin>,
    input: Option<String>,
) -> io::Result<()> {
    if let (Some(mut pipe), Some(input)) = (stdin, input)
        && let Err(error) = pipe.write_all(input.as_bytes()).await
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error);
    }
    Ok(())
}

async fn read_limited(reader: impl AsyncRead + Unpin, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other(
            "desktop command output exceeded its size limit",
        ));
    }
    Ok(bytes)
}

fn process_error(error: io::Error) -> ToolError {
    ToolError::custom("desktop_process_error", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_tool_runtime::ToolOutput as _;

    fn input(argv: &[&str]) -> DesktopInput {
        DesktopInput {
            argv: argv.iter().map(|arg| (*arg).into()).collect(),
            stdin: None,
        }
    }

    #[test]
    fn argv_starts_with_a_native_command() {
        assert!(input(&["status"]).validate().is_ok());
        assert!(input(&["--help"]).validate().is_ok());
        assert!(input(&["click", "@s123:e1", "--headed"]).validate().is_ok());
        assert!(input(&["type", "@s123:e1", "mcp"]).validate().is_ok());
        assert!(input(&["mcp"]).validate().is_err());
        assert!(input(&["--headed", "mcp"]).validate().is_err());
    }

    #[test]
    fn commands_use_dedicated_desktop_permissions() {
        use DesktopAccessKind::*;
        assert_eq!(input(&["snapshot"]).access_kind(), Observe);
        assert_eq!(input(&["click", "@s123:e1"]).access_kind(), Act);
        assert_eq!(
            input(&["click", "@s123:e1", "--headed"]).access_kind(),
            Headed
        );
        assert_eq!(input(&["screenshot"]).access_kind(), Screenshot);
        assert_eq!(input(&["screenshot", "--headed"]).access_kind(), Headed);
        assert_eq!(
            input(&["snapshot", "--screenshot", "debug.html"]).access_kind(),
            Screenshot
        );
        assert_eq!(
            input(&["snapshot", "--screenshot=debug.html"]).access_kind(),
            Screenshot
        );
        assert_eq!(
            input(&["session", "start", "--screenshots"]).access_kind(),
            Screenshot
        );
        assert_eq!(input(&["permissions"]).access_kind(), Observe);
        assert_eq!(input(&["permissions", "--guide"]).access_kind(), Launch);
        assert_eq!(input(&["permissions", "--request"]).access_kind(), Act);
        assert_eq!(
            input(&["snapshot", "--trace", "trace.jsonl"]).access_kind(),
            Act
        );
        assert_eq!(input(&["type", "--", "--headed"]).access_kind(), Act);
        assert_eq!(input(&["clipboard-get"]).access_kind(), Clipboard);
        assert_eq!(input(&["session", "start"]).access_kind(), Session);
        assert_eq!(input(&["sandbox", "exec"]).access_kind(), Sandbox);
        assert_eq!(input(&["batch"]).access_kind(), Batch);
        assert!(matches!(
            xai_grok_permission_rules::types::AccessKind::from(&crate::types::ToolInput::from(
                input(&["screenshot"])
            )),
            xai_grok_permission_rules::types::AccessKind::Desktop(Screenshot)
        ));
    }

    #[test]
    fn native_failure_retains_the_envelope() {
        let bytes = br#"{ "version":"2.7", "ok":false, "command":"snapshot", "error":{"code":"PERM_DENIED"} }"#.to_vec();
        let output = DesktopOutput::from_process(Some(1), bytes, Vec::new());
        assert!(output.is_error());
        assert!(output.to_prompt_format().contains("PERM_DENIED"));
    }

    #[test]
    fn inline_screenshot_retains_metadata_and_promotes_png_content() {
        let bytes = br#"{ "version":"2.7", "ok":true, "command":"screenshot", "data":{"format":"png","width":40,"data":"iVBORw=="} }"#.to_vec();
        let mut output = DesktopOutput::from_process(Some(0), bytes, Vec::new());
        assert!(!output.is_error());
        assert!(
            matches!(output.model_output().last(), Some(ContentBlock::Image { data, .. }) if data == "iVBORw==")
        );
        assert!(!output.to_prompt_format().contains("iVBORw=="));
        assert!(output.to_prompt_format().contains("\"width\":40"));
        assert_eq!(
            output.take_image().map(|image| image.data).as_deref(),
            Some("iVBORw==")
        );
        assert!(output.take_image().is_none());
    }

    #[tokio::test]
    async fn output_reads_are_bounded() {
        assert!(read_limited(b"small".as_slice(), 5).await.is_ok());
        assert!(read_limited(b"larger".as_slice(), 5).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subprocess_receives_literal_argv_and_stdin() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("mock grok");
        std::fs::write(
            &exe,
            concat!(
                "#!/bin/sh\n",
                "test \"$1\" = desktop && test \"$2\" = type || exit 10\n",
                "test \"$3\" = '$(not-a-command)' && test \"$4\" = --stdin || exit 11\n",
                "cat\n",
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let input = DesktopInput {
            argv: vec!["type".into(), "$(not-a-command)".into(), "--stdin".into()],
            stdin: Some("two lines\n原样传输\n".into()),
        };
        let output = run_command(&exe, dir.path(), input).await.unwrap();
        assert!(!output.is_error());
        assert_eq!(output.to_prompt_format(), "two lines\n原样传输\n");
    }
}
