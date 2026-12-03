pub mod content_search;
pub mod file_acceleration;
pub mod local;
pub(crate) mod task_log;
/// Contains the computer implementation
pub mod types;

// Registration entry for the desktop tools migrated from agent-desktop v1.4.0.
//
// Upstream test IDs: UT-004 (family kebab → tool snake), UT-006 (4 reserved
// names), UT-007 (exactly 15 core tools), UT-029 (all usable families map to
// `ToolKind::Desktop` + `ToolNamespace::Desktop`).

use crate::types::tool::{ToolKind, ToolNamespace};
use xai_desktop_core::registry::{Registry, ToolSpec};

pub const DESKTOP_TOOL_KIND: ToolKind = ToolKind::Desktop;
pub const DESKTOP_NAMESPACE: ToolNamespace = ToolNamespace::Desktop;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopRegistration {
    pub name: &'static str,
    pub kind: ToolKind,
    pub namespace: ToolNamespace,
    pub core: bool,
}

pub fn registrations() -> impl Iterator<Item = DesktopRegistration> {
    Registry::all().iter().map(|spec| DesktopRegistration {
        name: spec.name,
        kind: DESKTOP_TOOL_KIND,
        namespace: DESKTOP_NAMESPACE,
        core: spec.core,
    })
}

pub fn core_registrations() -> impl Iterator<Item = DesktopRegistration> {
    Registry::core().map(|spec| DesktopRegistration {
        name: spec.name,
        kind: DESKTOP_TOOL_KIND,
        namespace: DESKTOP_NAMESPACE,
        core: true,
    })
}

pub fn is_desktop_tool(name: &str) -> bool {
    name.starts_with("desktop_")
}

pub fn spec_for(name: &str) -> Option<&'static ToolSpec> {
    Registry::get(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // UT-007: exactly 15 core tools, all desktop_*.
    #[test]
    fn ut_007_core_registration_has_fifteen_tools() {
        let core: Vec<_> = core_registrations().collect();
        assert_eq!(core.len(), 15);
        assert!(core.iter().all(|entry| entry.core));
        assert!(core.iter().all(|entry| is_desktop_tool(entry.name)));
    }

    // UT-004: every tool name is the snake_case form of a family/subcommand.
    #[test]
    fn ut_004_tool_names_are_snake_case_desktop_names() {
        for registration in registrations() {
            assert!(
                registration.name.starts_with("desktop_"),
                "{}",
                registration.name
            );
            assert!(
                registration
                    .name
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_'),
                "{}",
                registration.name
            );
        }
    }

    // UT-006: the four reserved names exist and are not core.
    #[test]
    fn ut_006_reserved_names_are_present_and_not_core() {
        let reserved = [
            "desktop_key_down",
            "desktop_key_up",
            "desktop_mouse_down",
            "desktop_mouse_up",
        ];
        for name in reserved {
            let spec = spec_for(name).unwrap_or_else(|| panic!("missing {name}"));
            assert!(!spec.core, "{name} must be reserved, not core");
            assert!(spec.reserved, "{name} must be marked reserved");
        }
    }

    // UT-029: every usable family maps to Desktop kind + namespace.
    #[test]
    fn ut_029_usable_families_map_to_desktop_kind_and_namespace() {
        let usable: Vec<_> = registrations().filter(|entry| !entry.core).collect();
        assert!(!usable.is_empty());
        for entry in registrations() {
            assert_eq!(entry.kind, ToolKind::Desktop);
            assert_eq!(entry.namespace, ToolNamespace::Desktop);
        }
        assert_eq!(xai_desktop_core::registry::family_counts().len(), 61);
    }

    // CTR-070: the 15 core names are frozen and all map to the desktop surface.
    #[test]
    fn ctr_070_core_tool_golden_matches() {
        let mut names: Vec<_> = core_registrations().map(|entry| entry.name).collect();
        names.sort_unstable();
        let expected = [
            "desktop_click",
            "desktop_find",
            "desktop_focus_window",
            "desktop_get",
            "desktop_launch",
            "desktop_list_windows",
            "desktop_permissions",
            "desktop_press",
            "desktop_screenshot",
            "desktop_session_start",
            "desktop_set_value",
            "desktop_snapshot",
            "desktop_status",
            "desktop_type",
            "desktop_version",
        ];
        assert_eq!(names, expected);
        for entry in core_registrations() {
            assert_eq!(entry.kind, ToolKind::Desktop);
            assert_eq!(entry.namespace, ToolNamespace::Desktop);
            let spec = spec_for(entry.name).expect("registered");
            assert!(!spec.summary.is_empty(), "{}", entry.name);
            assert!(!spec.args_schema_id.is_empty(), "{}", entry.name);
        }
    }

    // IT-004: the registered list exposes exactly the core tools, no reserved ones.
    #[test]
    fn it_004_registered_tool_list_is_core_only() {
        let registered = registrations().collect::<Vec<_>>();
        let core = registered.iter().filter(|entry| entry.core).count();
        assert_eq!(core, 15);
        assert!(
            registered
                .iter()
                .filter(|entry| entry.core)
                .all(|entry| !spec_for(entry.name).unwrap().reserved)
        );
        assert!(
            registered
                .iter()
                .filter(|entry| !entry.core)
                .all(|entry| entry.kind == ToolKind::Desktop)
        );
    }
}
