//! Scrollback presentation for the native desktop tool.

use agent_client_protocol as acp;
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::time::Instant;
use xai_grok_tools::desktop::TOOL_NAME;
use xai_grok_tools::tool_taxonomy::TOOL_META_KEY;

use crate::scrollback::block::BlockContent;
use crate::scrollback::types::{AccentStyle, BlockContext, BlockLine, BlockOutput, DisplayMode};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopStatus {
    Started,
    Completed,
    DeliveredUnverified,
    Verified,
    Denied,
    Failed,
    Unconfirmed,
}

impl DesktopStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Started => "running",
            Self::Completed => "completed",
            Self::DeliveredUnverified => "delivered, unverified",
            Self::Verified => "verified",
            Self::Denied => "denied",
            Self::Failed => "failed",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DesktopToolBlock {
    command: Option<String>,
    status: DesktopStatus,
    pub started_at: Option<Instant>,
    elapsed_ms: Option<i64>,
}

impl DesktopToolBlock {
    pub fn from_tool_call(tc: &acp::ToolCall) -> Option<Self> {
        if !is_desktop_tool_call(tc) {
            return None;
        }
        let envelope = tc
            .raw_output
            .as_ref()
            .filter(|value| value.get("type").and_then(Value::as_str) == Some("Desktop"))
            .and_then(|value| value.get("envelope"));
        let command = tc
            .raw_input
            .as_ref()
            .and_then(|value| value.pointer("/argv/0"))
            .or_else(|| envelope.and_then(|value| value.get("command")))
            .and_then(Value::as_str)
            .and_then(display_command);
        let status = match tc.status {
            acp::ToolCallStatus::Completed => match envelope
                .and_then(|value| value.pointer("/data/disposition/delivery"))
                .and_then(Value::as_str)
            {
                Some("delivered_verified") => DesktopStatus::Verified,
                Some("delivered_unverified") => DesktopStatus::DeliveredUnverified,
                _ => DesktopStatus::Completed,
            },
            acp::ToolCallStatus::Failed => match envelope
                .and_then(|value| value.pointer("/error/code"))
                .and_then(Value::as_str)
            {
                Some("POLICY_DENIED" | "PERM_DENIED" | "PERMISSION_DENIED") => {
                    DesktopStatus::Denied
                }
                _ => DesktopStatus::Failed,
            },
            _ => DesktopStatus::Started,
        };
        Some(Self {
            command,
            status,
            started_at: None,
            elapsed_ms: None,
        })
    }

    pub fn header_text(&self) -> String {
        let command = self
            .command
            .as_deref()
            .map_or_else(String::new, |command| format!(" · {command}"));
        format!("Computer use{command} · {}", self.status.label())
    }

    pub fn is_success(&self) -> bool {
        !matches!(self.status, DesktopStatus::Denied | DesktopStatus::Failed)
    }

    pub fn finish(&mut self) {
        if self.status == DesktopStatus::Started {
            self.status = DesktopStatus::Unconfirmed;
        }
        if self.elapsed_ms.is_none() {
            self.elapsed_ms = self.elapsed_ms();
        }
    }

    pub fn elapsed_ms(&self) -> Option<i64> {
        self.elapsed_ms.or_else(|| {
            self.started_at
                .map(|start| start.elapsed().as_millis() as i64)
        })
    }
}

fn is_desktop_tool_call(tc: &acp::ToolCall) -> bool {
    let canonical = tc.meta.as_ref().and_then(|meta| meta.get(TOOL_META_KEY));
    if canonical
        .and_then(|value| value.get("namespace"))
        .and_then(Value::as_str)
        .is_some_and(|namespace| namespace != "desktop")
        || tc
            .meta
            .as_ref()
            .is_some_and(|meta| meta.contains_key("x.ai/mcp_tool"))
    {
        return false;
    }
    if let Some(kind) = canonical
        .and_then(|value| value.get("kind"))
        .and_then(Value::as_str)
    {
        return kind == "desktop";
    }
    let name = canonical
        .and_then(|value| value.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(&tc.title);
    tc.kind == acp::ToolKind::Other && name == TOOL_NAME
}

/// The renderer stores only a known command family. Arguments and result data
/// can contain desktop text, application names, screenshots, or credentials.
fn display_command(command: &str) -> Option<String> {
    match command {
        "help" | "--help" | "-h" => return Some("help".to_owned()),
        "--version" | "-V" => return Some("version".to_owned()),
        "sandbox" | "session" | "skills" => return Some(command.to_owned()),
        _ => {}
    }
    let name = format!("desktop_{}", command.replace('-', "_"));
    xai_grok_tools::computer::spec_for(&name)
        .is_some_and(|spec| spec.family == command)
        .then(|| command.to_owned())
}

impl BlockContent for DesktopToolBlock {
    fn output(&self, _ctx: &BlockContext) -> BlockOutput {
        let theme = Theme::current();
        let style = if self.is_success() {
            theme.primary()
        } else {
            theme.fg(theme.accent_error)
        };
        BlockOutput {
            lines: vec![BlockLine::styled(Line::from(Span::styled(
                self.header_text(),
                style,
            )))],
        }
    }

    fn accent(&self, ctx: &BlockContext) -> Option<AccentStyle> {
        if ctx.mode == DisplayMode::Collapsed {
            return None;
        }
        let theme = Theme::current();
        if !self.is_success() {
            Some(AccentStyle::static_color(theme.accent_error))
        } else if self.status == DesktopStatus::Started {
            Some(AccentStyle::animated(theme.accent_running))
        } else {
            Some(AccentStyle::static_color(theme.accent_tool))
        }
    }

    fn is_foldable(&self) -> bool {
        false
    }
}
