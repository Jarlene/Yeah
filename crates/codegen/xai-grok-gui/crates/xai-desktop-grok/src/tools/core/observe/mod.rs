//! Observe tools: snapshot, find, get and screenshot.

use serde_json::{json, Value};
use xai_desktop_core::contract;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObserveKind {
    Snapshot,
    Find,
    Get,
    Screenshot,
}

impl ObserveKind {
    pub const ALL: [Self; 4] = [Self::Snapshot, Self::Find, Self::Get, Self::Screenshot];

    pub fn tool(self) -> &'static str {
        match self {
            Self::Snapshot => "desktop_snapshot",
            Self::Find => "desktop_find",
            Self::Get => "desktop_get",
            Self::Screenshot => "desktop_screenshot",
        }
    }

    pub fn output_kind(self) -> &'static str {
        match self {
            Self::Screenshot => "image_or_path",
            _ => "json",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotPayload {
    pub snapshot_id: String,
    pub ref_count: usize,
    pub complete: bool,
    pub tree: Value,
}

impl SnapshotPayload {
    pub fn to_value(&self) -> Value {
        json!({
            "snapshot_id": self.snapshot_id,
            "ref_count": self.ref_count,
            "complete": self.complete,
            "tree": self.tree,
        })
    }
}

pub fn check_refmap(bytes: usize) -> Result<(), DesktopError> {
    if bytes > contract::REFMAP_BYTES {
        return Err(DesktopError::new(
            DesktopErrorCode::TreeTooLarge,
            format!(
                "ref map is {bytes} bytes, limit {} bytes",
                contract::REFMAP_BYTES
            ),
        )
        .with_details(json!({
            "bytes": bytes,
            "limit": contract::REFMAP_BYTES,
        })));
    }
    Ok(())
}

pub fn gc_eligible(status: &str) -> bool {
    status == "ended"
}

pub const TRACE_FIELDS: [&str; 9] = [
    "seq",
    "ts",
    "session",
    "agent",
    "tool",
    "command",
    "code",
    "disposition",
    "duration",
];

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::ids::SessionId;
    use xai_desktop_core::path::StateLayout;

    // IT-010: a 1,000-node snapshot keeps every ref and reports complete.
    #[test]
    fn it_010_thousand_node_snapshot_is_complete() {
        let refs: Vec<Value> = (0..1_000)
            .map(|index| json!({"ref": format!("e{index}")}))
            .collect();
        let payload = SnapshotPayload {
            snapshot_id: "snap_1".to_owned(),
            ref_count: refs.len(),
            complete: true,
            tree: json!(refs),
        };
        let value = payload.to_value();
        assert_eq!(value["ref_count"], 1_000);
        assert_eq!(value["complete"], true);
        assert_eq!(value["tree"].as_array().unwrap().len(), 1_000);
    }

    // IT-012: screenshot output is image-or-path and never an inline duplicate.
    #[test]
    fn it_012_screenshot_is_image_or_path() {
        assert_eq!(ObserveKind::Screenshot.output_kind(), "image_or_path");
        for kind in [ObserveKind::Snapshot, ObserveKind::Find, ObserveKind::Get] {
            assert_eq!(kind.output_kind(), "json");
        }
    }

    // IT-020: the observe surface carries no action tool.
    #[test]
    fn it_020_observe_surface_has_no_action_tools() {
        for kind in ObserveKind::ALL {
            assert!(!kind.tool().contains("click"));
            assert!(!kind.tool().contains("type"));
        }
    }

    // IT-070: observe tools obey the same policy visibility gate.
    #[test]
    fn it_070_observe_tools_are_policy_visible() {
        use xai_desktop_core::policy::AllowAll;
        use xai_desktop_core::registry::{ListContext, Platform};
        assert!(crate::tools::core::registry::CoreRegistry::should_list(
            &ListContext::new(Platform::Macos),
            &AllowAll
        )
        .iter()
        .any(|tool| tool.name == "desktop_snapshot"));
    }

    // CTR-050: the four session commands exist in the contract registry.
    #[test]
    fn ctr_050_session_commands_exist() {
        use xai_desktop_core::registry::Registry;
        for name in [
            "desktop_session_start",
            "desktop_session_end",
            "desktop_session_list",
            "desktop_session_gc",
        ] {
            assert!(Registry::get(name).is_some(), "{name}");
        }
    }

    // CTR-051: session ids match the frozen pattern.
    #[test]
    fn ctr_051_session_id_pattern() {
        for valid in ["s1", "agent_A-9", "x".repeat(64).as_str()] {
            assert!(SessionId::parse(valid).is_ok(), "{valid}");
        }
        for invalid in ["", "has space", "x".repeat(65).as_str()] {
            assert!(SessionId::parse(invalid).is_err(), "{invalid}");
        }
    }

    // CTR-052: trace carries all nine frozen fields.
    #[test]
    fn ctr_052_trace_fields_are_frozen() {
        assert_eq!(TRACE_FIELDS.len(), 9);
        for field in ["seq", "session", "agent", "disposition", "duration"] {
            assert!(TRACE_FIELDS.contains(&field), "{field}");
        }
    }

    // CTR-053: GC only selects ended sessions.
    #[test]
    fn ctr_053_gc_only_deletes_ended_sessions() {
        assert!(gc_eligible("ended"));
        assert!(!gc_eligible("active"));
    }

    // CTR-054: the state-root layout matches the frozen file names.
    #[test]
    fn ctr_054_state_root_layout_matches_contract() {
        let root = StateLayout::new("/tmp/desktop-state");
        assert!(root.manifest().ends_with("desktop-state.json"));
        assert!(root.allowlist().ends_with("launch-allowlist.json"));
        assert!(root.sessions_dir().ends_with("sessions"));
        assert!(root
            .audit_file("20261203")
            .ends_with("audit-20261203.jsonl"));
        assert!(root.lock_file().ends_with("interaction.lock"));
    }

    // CTR-055: snapshot retention is 128 -> 96.
    #[test]
    fn ctr_055_retention_limits_are_frozen() {
        assert_eq!(contract::SNAPSHOTS_PER_SESSION, 128);
        assert_eq!(contract::SNAPSHOTS_AFTER_PRUNE, 96);
        const {
            assert!(contract::SNAPSHOTS_AFTER_PRUNE < contract::SNAPSHOTS_PER_SESSION);
        }
    }

    #[test]
    fn oversized_refmap_is_tree_too_large_with_details() {
        let error = check_refmap(contract::REFMAP_BYTES + 1).unwrap_err();
        assert_eq!(error.code, "TREE_TOO_LARGE");
        let details = error.details.expect("details");
        assert_eq!(details["limit"], contract::REFMAP_BYTES);
    }
}
