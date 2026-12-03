//! Desktop tool-call block for the scrollback TUI (TASK-043, IT-074).
//!
//! The block is intentionally render-only: it never calls the desktop host.
//! It carries the command, resolved target, status and disposition emitted by
//! the tool lifecycle event so a user can see whether an action was verified,
//! merely delivered, denied, or failed.

use ratatui::text::{Line, Span};

use crate::scrollback::block::BlockContent;
use crate::scrollback::types::{
    AccentStyle, BlockBackground, BlockContext, BlockLine, BlockOutput, DisplayMode,
};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopStatus {
    Started,
    DeliveredUnverified,
    Verified,
    Denied,
    Failed,
}

impl DesktopStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::DeliveredUnverified => "delivered_unverified",
            Self::Verified => "verified",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }

    fn is_bad(self) -> bool {
        matches!(self, Self::Denied | Self::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopToolBlock {
    pub command: String,
    pub target: Option<String>,
    pub status: DesktopStatus,
    pub disposition: Option<String>,
    pub detail: Option<String>,
}

impl DesktopToolBlock {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            target: None,
            status: DesktopStatus::Started,
            disposition: None,
            detail: None,
        }
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    pub fn with_status(mut self, status: DesktopStatus) -> Self {
        self.status = status;
        self
    }

    pub fn with_disposition(mut self, disposition: impl Into<String>) -> Self {
        self.disposition = Some(disposition.into());
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Stable, colour-free rendering used by the TUI fixture snapshot. The
    /// `-` placeholders keep the column shape when a field is absent so a
    /// snapshot diff points at the field that changed.
    pub fn fixture_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "{}  target={}  status={}  disposition={}",
            self.command,
            self.target.as_deref().unwrap_or("-"),
            self.status.label(),
            self.disposition.as_deref().unwrap_or("-")
        )];
        if let Some(detail) = &self.detail {
            lines.push(format!("  {detail}"));
        }
        lines
    }
}

impl BlockContent for DesktopToolBlock {
    fn output(&self, ctx: &BlockContext) -> BlockOutput {
        let theme = Theme::current();
        let mut lines = Vec::new();
        let header_style = if self.status.is_bad() {
            theme.fg(theme.accent_error)
        } else {
            theme.primary()
        };
        let muted = theme.muted();
        let mut spans = vec![Span::styled(self.command.clone(), header_style)];
        spans.push(Span::styled(
            format!(
                "  target={}  status={}",
                self.target.as_deref().unwrap_or("-"),
                self.status.label()
            ),
            muted,
        ));
        if let Some(disposition) = &self.disposition {
            spans.push(Span::styled(format!("  disposition={disposition}"), muted));
        }
        lines.push(BlockLine::styled(Line::from(spans)));
        if ctx.mode != DisplayMode::Collapsed
            && let Some(detail) = &self.detail
        {
            lines.push(BlockLine::text(format!("  {detail}")));
        }
        BlockOutput { lines }
    }

    fn accent(&self, ctx: &BlockContext) -> Option<AccentStyle> {
        if ctx.mode == DisplayMode::Collapsed {
            return None;
        }
        let theme = Theme::current();
        if self.status.is_bad() {
            Some(AccentStyle::static_color(theme.accent_error))
        } else if matches!(self.status, DesktopStatus::Started) {
            Some(AccentStyle::animated(theme.accent_running))
        } else {
            Some(AccentStyle::static_color(theme.accent_tool))
        }
    }

    fn background(&self, _ctx: &BlockContext) -> BlockBackground {
        BlockBackground::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> DesktopToolBlock {
        DesktopToolBlock::new("desktop_click")
            .with_target("@snap:e1")
            .with_status(DesktopStatus::DeliveredUnverified)
            .with_disposition("not_delivered_safe")
            .with_detail("element moved between snapshot and click")
    }

    // IT-074: the TUI block carries command/target/status/disposition and the
    // failure detail, and denies/failures are visually distinct.
    #[test]
    fn it_074_desktop_block_renders_command_target_status_and_disposition() {
        let lines = block().fixture_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "desktop_click  target=@snap:e1  status=delivered_unverified  disposition=not_delivered_safe"
        );
        assert!(lines[1].contains("element moved"));

        let failed = DesktopToolBlock::new("desktop_type")
            .with_status(DesktopStatus::Denied)
            .with_disposition("not_delivered");
        assert_eq!(
            failed.fixture_lines()[0],
            "desktop_type  target=-  status=denied  disposition=not_delivered"
        );
        assert!(failed.status.is_bad());
        assert!(!block().status.is_bad());
    }

    // TuiFixture snapshot: the full four-field row plus detail is stable.
    #[test]
    fn tui_fixture_desktop_block_snapshot() {
        let snapshot = block().fixture_lines().join("\n");
        assert_eq!(
            snapshot,
            "desktop_click  target=@snap:e1  status=delivered_unverified  disposition=not_delivered_safe\n  element moved between snapshot and click"
        );
    }
}
