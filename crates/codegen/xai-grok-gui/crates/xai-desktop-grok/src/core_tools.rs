//! The 15 resident desktop tools.

use crate::envelope_map::{map_envelope, ToolResult};
use crate::families::{desktop_access_kind, desktop_tool_kind, DesktopAccessKind, DesktopToolKind};
use serde::Serialize;
use xai_desktop_core::envelope::Envelope;
use xai_desktop_core::policy::ToolPolicy;
use xai_desktop_core::registry::{self, ListContext, Registry, CORE_TOOL_NAMES};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoreTool {
    pub name: &'static str,
    pub kind: DesktopToolKind,
    pub access: DesktopAccessKind,
    pub family: &'static str,
    pub summary: &'static str,
}

pub fn core_tools() -> Vec<CoreTool> {
    CORE_TOOL_NAMES
        .iter()
        .map(|name| {
            let spec = Registry::get(name).expect("core tool exists in registry");
            CoreTool {
                name: spec.name,
                kind: desktop_tool_kind(spec),
                access: desktop_access_kind(spec.access),
                family: spec.family,
                summary: spec.summary,
            }
        })
        .collect()
}

pub fn core_names() -> Vec<&'static str> {
    CORE_TOOL_NAMES.to_vec()
}

pub fn get(name: &str) -> Option<CoreTool> {
    if !CORE_TOOL_NAMES.contains(&name) {
        return None;
    }
    core_tools().into_iter().find(|tool| tool.name == name)
}

pub fn should_list(ctx: &ListContext, policy: &dyn ToolPolicy) -> Vec<CoreTool> {
    core_tools()
        .into_iter()
        .filter(|tool| {
            Registry::get(tool.name).is_some_and(|spec| registry::should_list(spec, ctx, policy))
        })
        .collect()
}

pub fn envelope_to_result(envelope: Envelope) -> ToolResult {
    map_envelope(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::policy::AllowAll;
    use xai_desktop_core::registry::Platform;

    #[test]
    fn exactly_fifteen_and_matches_contract_order() {
        let tools = core_tools();
        assert_eq!(tools.len(), 15);
        let names: Vec<_> = tools.iter().map(|tool| tool.name).collect();
        assert_eq!(names, CORE_TOOL_NAMES.to_vec());
        assert_eq!(core_names(), CORE_TOOL_NAMES.to_vec());
    }

    #[test]
    fn every_core_tool_has_a_non_reserved_kind() {
        for tool in core_tools() {
            assert_ne!(tool.kind, DesktopToolKind::Reserved);
            assert!(Registry::get(tool.name).is_some());
            assert!(!tool.summary.is_empty());
        }
    }

    #[test]
    fn get_rejects_non_core_tools() {
        assert!(get("desktop_snapshot").is_some());
        assert!(get("desktop_scroll").is_none());
        assert!(get("desktop_key_down").is_none());
    }

    #[test]
    fn should_list_hides_action_tools_on_wayland() {
        let ctx = ListContext::new(Platform::LinuxWayland);
        let listed = should_list(&ctx, &AllowAll);
        assert!(listed.iter().any(|tool| tool.name == "desktop_snapshot"));
        assert!(!listed.iter().any(|tool| tool.name == "desktop_click"));
    }

    #[test]
    fn envelope_mapping_is_shared_with_core_tools() {
        let envelope = Envelope::success(
            "snapshot",
            serde_json::json!({"snapshot_id":"snap_1"}),
            Default::default(),
        );
        let result = envelope_to_result(envelope);
        assert!(!result.is_error);
        assert_eq!(result.data.unwrap()["snapshot_id"], "snap_1");
    }
}
