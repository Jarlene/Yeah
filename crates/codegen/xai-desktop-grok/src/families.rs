//! grok taxonomy extensions: ToolKind / ToolNamespace / AccessKind / ToolFilter.

use serde::{Deserialize, Serialize};
use xai_desktop_core::ids::ToolName;
use xai_desktop_core::registry::{AccessClass, CommandGroup, HeadedPolicy, Platform, ToolSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopToolKind {
    Observe,
    Act,
    Launch,
    Window,
    Session,
    Sandbox,
    Batch,
    Utility,
    Reserved,
}

/// Only the variants this integration needs are modelled; the real grok enum
/// keeps its existing variants and adds `Desktop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Execute,
    Mcp,
    Other,
    Desktop(DesktopToolKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolNamespace {
    GrokBuild,
    Mcp,
    Desktop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopAccessKind {
    Observe,
    Act,
    Headed,
    Launch,
    Clipboard,
    Screenshot,
    Session,
    Sandbox,
    Batch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccessKind {
    Read,
    Edit,
    Bash,
    McpTool,
    Tool(String),
    Desktop(DesktopAccessKind),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopFilter {
    Any,
    Access(DesktopAccessKind),
    Tool(ToolName),
    Group(CommandGroup),
    Core,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolFilter {
    Any,
    Read,
    Edit,
    Bash,
    Mcp,
    Desktop(DesktopFilter),
}

pub fn desktop_tool_kind(spec: &ToolSpec) -> DesktopToolKind {
    if spec.reserved {
        return DesktopToolKind::Reserved;
    }
    match spec.family {
        "launch" | "close-app" => return DesktopToolKind::Launch,
        "session" => return DesktopToolKind::Session,
        "skills" => return DesktopToolKind::Utility,
        _ => {}
    }
    match spec.group {
        CommandGroup::AppWindow => DesktopToolKind::Window,
        CommandGroup::Observation | CommandGroup::System => DesktopToolKind::Observe,
        CommandGroup::Interaction
        | CommandGroup::Scroll
        | CommandGroup::Keyboard
        | CommandGroup::Mouse => DesktopToolKind::Act,
        CommandGroup::Notifications | CommandGroup::Clipboard | CommandGroup::Wait => {
            DesktopToolKind::Utility
        }
        CommandGroup::Sandbox => DesktopToolKind::Sandbox,
        CommandGroup::Batch => DesktopToolKind::Batch,
    }
}

pub fn desktop_access_kind(access: AccessClass) -> DesktopAccessKind {
    match access {
        AccessClass::Observe => DesktopAccessKind::Observe,
        AccessClass::Act => DesktopAccessKind::Act,
        AccessClass::Headed => DesktopAccessKind::Headed,
        AccessClass::Launch => DesktopAccessKind::Launch,
        AccessClass::Clipboard => DesktopAccessKind::Clipboard,
        AccessClass::Screenshot => DesktopAccessKind::Screenshot,
        AccessClass::Session => DesktopAccessKind::Session,
        AccessClass::Sandbox => DesktopAccessKind::Sandbox,
        AccessClass::Batch => DesktopAccessKind::Batch,
    }
}

pub fn tool_kind(spec: &ToolSpec) -> ToolKind {
    ToolKind::Desktop(desktop_tool_kind(spec))
}

pub fn tool_namespace(_spec: &ToolSpec) -> ToolNamespace {
    ToolNamespace::Desktop
}

pub fn access_kind(spec: &ToolSpec) -> AccessKind {
    AccessKind::Desktop(desktop_access_kind(spec.access))
}

impl DesktopFilter {
    pub fn matches(&self, spec: &ToolSpec) -> bool {
        match self {
            Self::Any => true,
            Self::Access(want) => desktop_access_kind(spec.access) == *want,
            Self::Tool(name) => spec.name == name.as_str(),
            Self::Group(group) => spec.group == *group,
            Self::Core => spec.core,
        }
    }
}

impl ToolFilter {
    pub fn matches(&self, spec: &ToolSpec) -> bool {
        match self {
            Self::Any => true,
            Self::Read | Self::Edit | Self::Bash | Self::Mcp => false,
            Self::Desktop(filter) => filter.matches(spec),
        }
    }
}

/// Tools that may ever require headed mode (Always or Conditional).
pub fn headed_capable(spec: &ToolSpec) -> bool {
    spec.access == AccessClass::Headed || spec.headed != HeadedPolicy::Never
}

pub fn platform_of_tool(spec: &ToolSpec, platform: Platform) -> bool {
    spec.platforms.contains(platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::registry::Registry;

    #[test]
    fn every_spec_maps_to_desktop_namespace_and_kind() {
        for spec in Registry::all() {
            assert_eq!(tool_namespace(spec), ToolNamespace::Desktop);
            assert!(matches!(tool_kind(spec), ToolKind::Desktop(_)));
        }
    }

    #[test]
    fn reserved_tools_get_reserved_kind() {
        let reserved: Vec<_> = Registry::all()
            .iter()
            .filter(|spec| spec.reserved)
            .collect();
        assert_eq!(reserved.len(), 4);
        for spec in reserved {
            assert_eq!(desktop_tool_kind(spec), DesktopToolKind::Reserved);
        }
    }

    #[test]
    fn family_overrides_beat_group_defaults() {
        let launch = Registry::get("desktop_launch").unwrap();
        assert_eq!(desktop_tool_kind(launch), DesktopToolKind::Launch);
        let start = Registry::get("desktop_session_start").unwrap();
        assert_eq!(desktop_tool_kind(start), DesktopToolKind::Session);
        let skill = Registry::get("desktop_skills_get").unwrap();
        assert_eq!(desktop_tool_kind(skill), DesktopToolKind::Utility);
    }

    #[test]
    fn access_classes_map_one_to_one() {
        assert_eq!(
            desktop_access_kind(AccessClass::Observe),
            DesktopAccessKind::Observe
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Act),
            DesktopAccessKind::Act
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Headed),
            DesktopAccessKind::Headed
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Launch),
            DesktopAccessKind::Launch
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Clipboard),
            DesktopAccessKind::Clipboard
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Screenshot),
            DesktopAccessKind::Screenshot
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Session),
            DesktopAccessKind::Session
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Sandbox),
            DesktopAccessKind::Sandbox
        );
        assert_eq!(
            desktop_access_kind(AccessClass::Batch),
            DesktopAccessKind::Batch
        );
    }

    #[test]
    fn core_filter_matches_exactly_fifteen() {
        let filter = ToolFilter::Desktop(DesktopFilter::Core);
        let matched: Vec<_> = Registry::all()
            .iter()
            .filter(|spec| filter.matches(spec))
            .collect();
        assert_eq!(matched.len(), 15);
        assert!(matched.iter().all(|spec| spec.core));
    }

    #[test]
    fn tool_filter_by_name_and_group() {
        let name = ToolName::parse("desktop_click").unwrap();
        let filter = ToolFilter::Desktop(DesktopFilter::Tool(name));
        assert_eq!(
            Registry::all()
                .iter()
                .filter(|spec| filter.matches(spec))
                .count(),
            1
        );
        let group = ToolFilter::Desktop(DesktopFilter::Group(CommandGroup::Keyboard));
        let count = Registry::all()
            .iter()
            .filter(|spec| group.matches(spec))
            .count();
        assert_eq!(count, 3);
    }

    #[test]
    fn headed_filter_matches_conditional_and_always() {
        let filter = ToolFilter::Desktop(DesktopFilter::Access(DesktopAccessKind::Headed));
        for spec in Registry::all() {
            if spec.access == AccessClass::Headed {
                assert!(filter.matches(spec));
            }
        }
        let capable = Registry::all()
            .iter()
            .filter(|spec| headed_capable(spec))
            .count();
        assert!(capable > 0);
    }
}
