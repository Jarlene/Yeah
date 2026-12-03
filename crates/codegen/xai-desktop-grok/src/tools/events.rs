//! Tool lifecycle events and their TUI representation.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Started,
    DeliveredUnverified,
    Verified,
    Denied,
    Failed,
}

impl EventStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::DeliveredUnverified => "delivered_unverified",
            Self::Verified => "verified",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolEvent {
    pub tool: String,
    pub target: Option<String>,
    pub status: EventStatus,
    pub disposition: Option<String>,
}

impl ToolEvent {
    pub fn render(&self) -> String {
        let target = self.target.as_deref().unwrap_or("-");
        let disposition = self.disposition.as_deref().unwrap_or("-");
        format!(
            "{}  target={}  status={}  disposition={}",
            self.tool,
            target,
            self.status.label(),
            disposition
        )
    }
}

/// Unknown event payloads fall back to a text block instead of panicking.
pub fn render_unknown(raw: &str) -> String {
    format!("desktop event: {raw}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-074: the TUI block carries command/target/status/disposition and an
    // unknown structure falls back to plain text.
    #[test]
    fn it_074_tui_block_renders_command_target_status_and_disposition() {
        let event = ToolEvent {
            tool: "desktop_click".to_owned(),
            target: Some("@snap:e1".to_owned()),
            status: EventStatus::DeliveredUnverified,
            disposition: Some("not_delivered/safe".to_owned()),
        };
        let rendered = event.render();
        assert!(rendered.contains("desktop_click"));
        assert!(rendered.contains("@snap:e1"));
        assert!(rendered.contains("delivered_unverified"));
        assert!(rendered.contains("not_delivered/safe"));

        let fallback = render_unknown("{not json");
        assert!(fallback.contains("desktop event"));
        assert!(fallback.contains("{not json"));
    }
}
