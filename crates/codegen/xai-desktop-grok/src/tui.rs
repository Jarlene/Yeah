//! TUI block rendering for desktop tool calls.

use serde::{Deserialize, Serialize};
use xai_desktop_core::envelope::Envelope;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockStatus {
    Pending,
    Running,
    Ok,
    Error,
    Denied,
}

impl BlockStatus {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::Running => "◐",
            Self::Ok => "●",
            Self::Error => "✕",
            Self::Denied => "⊘",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Denied => "denied",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopToolBlock {
    pub tool: String,
    pub status: BlockStatus,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub width: usize,
}

impl DesktopToolBlock {
    pub fn new(tool: impl Into<String>, status: BlockStatus, width: usize) -> Self {
        Self {
            tool: tool.into(),
            status,
            summary: String::new(),
            detail: None,
            width,
        }
    }

    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = summary.into();
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn render(&self) -> String {
        let width = self.width.max(8);
        let mut headline = format!(
            "{} {}  {}",
            self.status.glyph(),
            self.tool,
            self.status.label()
        );
        if !self.summary.is_empty() {
            headline.push_str("  · ");
            headline.push_str(&self.summary);
        }
        let mut lines = vec![truncate(&headline, width)];
        if let Some(detail) = &self.detail {
            for line in detail.lines().take(4) {
                lines.push(truncate(&format!("  └ {line}"), width));
            }
        }
        lines.join("\n")
    }
}

pub fn from_envelope(envelope: &Envelope, width: usize) -> DesktopToolBlock {
    let status = if envelope.ok {
        BlockStatus::Ok
    } else {
        match envelope.error.as_ref().map(|error| error.code.as_str()) {
            Some("POLICY_DENIED") | Some("APPROVAL_TIMEOUT") => BlockStatus::Denied,
            _ => BlockStatus::Error,
        }
    };
    let summary = if envelope.ok {
        envelope
            .data
            .as_ref()
            .and_then(|data| data.get("snapshot_id"))
            .and_then(|value| value.as_str())
            .map(|id| format!("snapshot {id}"))
            .unwrap_or_else(|| envelope.command.clone())
    } else {
        envelope
            .error
            .as_ref()
            .map(|error| format!("{}: {}", error.code, error.message))
            .unwrap_or_else(|| "error".into())
    };
    let detail = envelope.error.as_ref().and_then(|error| {
        error
            .recovery
            .as_ref()
            .map(|recovery| format!("recovery: {recovery}"))
    });
    DesktopToolBlock {
        tool: envelope.command.clone(),
        status,
        summary,
        detail,
        width,
    }
}

pub fn render_envelope(envelope: &Envelope, width: usize) -> String {
    from_envelope(envelope, width).render()
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let keep = width.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xai_desktop_core::envelope::{Disposition, Envelope};
    use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

    #[test]
    fn success_block_has_glyph_tool_and_status() {
        let envelope = Envelope::success(
            "desktop_snapshot",
            json!({"snapshot_id":"snap_1"}),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let text = render_envelope(&envelope, 80);
        assert!(text.contains("●"));
        assert!(text.contains("desktop_snapshot"));
        assert!(text.contains("ok"));
        assert!(text.contains("snap_1"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn error_block_shows_code_and_recovery() {
        let envelope = Envelope::failure(
            "desktop_click",
            DesktopError::new(DesktopErrorCode::StaleRef, "stale").fresh_snapshot(),
            Disposition::UNKNOWN_UNSAFE,
        );
        let text = render_envelope(&envelope, 120);
        assert!(text.contains("✕"));
        assert!(text.contains("STALE_REF"));
        assert!(text.contains("recovery:"));
    }

    #[test]
    fn policy_denial_renders_as_denied() {
        let envelope = Envelope::failure(
            "desktop_click",
            DesktopError::new(DesktopErrorCode::PolicyDenied, "denied"),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let text = render_envelope(&envelope, 80);
        assert!(text.contains("⊘"));
        assert!(text.contains("denied"));
    }

    #[test]
    fn long_lines_are_truncated_to_width() {
        let block = DesktopToolBlock::new("desktop_snapshot", BlockStatus::Ok, 24)
            .with_summary("a very long summary that will not fit");
        let rendered = block.render();
        for line in rendered.lines() {
            assert!(line.chars().count() <= 24, "{line}");
        }
        assert!(rendered.contains('…'));
    }

    #[test]
    fn detail_lines_are_indented_and_capped() {
        let block = DesktopToolBlock::new("desktop_click", BlockStatus::Running, 80)
            .with_detail("one\ntwo\nthree\nfour\nfive");
        let rendered = block.render();
        assert!(rendered.contains("└ one"));
        assert!(!rendered.contains("five"));
        assert_eq!(rendered.lines().count(), 5);
    }
}
