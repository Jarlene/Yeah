//! Static tool registry derived from the machine-readable contract.

use crate::error::{DesktopError, DesktopErrorCode};
use crate::policy::{PolicyContext, PolicyDecision, ToolPolicy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandGroup {
    AppWindow,
    Observation,
    Interaction,
    Scroll,
    Keyboard,
    Mouse,
    Notifications,
    Clipboard,
    Wait,
    System,
    Sandbox,
    Batch,
}

impl CommandGroup {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "app_window" => Self::AppWindow,
            "observation" => Self::Observation,
            "interaction" => Self::Interaction,
            "scroll" => Self::Scroll,
            "keyboard" => Self::Keyboard,
            "mouse" => Self::Mouse,
            "notifications" => Self::Notifications,
            "clipboard" => Self::Clipboard,
            "wait" => Self::Wait,
            "system" => Self::System,
            "sandbox" => Self::Sandbox,
            "batch" => Self::Batch,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessClass {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadedPolicy {
    Never,
    Conditional,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Json,
    ImageOrPath,
    Text,
    SandboxStream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    Macos,
    Windows,
    LinuxX11,
    LinuxWayland,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Windows => "windows",
            Self::LinuxX11 => "linux_x11",
            Self::LinuxWayland => "linux_wayland",
        }
    }

    /// Resolve a Rust target triple (or a short OS name) to a desktop platform.
    ///
    /// Unknown targets are an explicit `PLATFORM_NOT_SUPPORTED` error instead
    /// of silently falling back to an empty backend (UT-009).
    pub fn from_target(target: &str) -> Result<Self, DesktopError> {
        let target = target.trim().to_ascii_lowercase();
        if target.contains("apple-darwin") || target == "macos" || target == "darwin" {
            Ok(Self::Macos)
        } else if target.contains("windows") {
            Ok(Self::Windows)
        } else if target.contains("linux") {
            // Wayland is selected from the live session, not the triple.
            Ok(Self::LinuxX11)
        } else {
            Err(DesktopError::new(
                DesktopErrorCode::PlatformNotSupported,
                format!("unsupported platform target: {target}"),
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlatformMask(pub u8);

impl PlatformMask {
    pub const MACOS: u8 = 1 << 0;
    pub const WINDOWS: u8 = 1 << 1;
    pub const LINUX_X11: u8 = 1 << 2;
    pub const LINUX_WAYLAND: u8 = 1 << 3;

    pub fn contains(self, platform: Platform) -> bool {
        let bit = match platform {
            Platform::Macos => Self::MACOS,
            Platform::Windows => Self::WINDOWS,
            Platform::LinuxX11 => Self::LINUX_X11,
            Platform::LinuxWayland => Self::LINUX_WAYLAND,
        };
        self.0 & bit != 0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    pub family: &'static str,
    pub subcommand: Option<&'static str>,
    pub name: &'static str,
    pub group: CommandGroup,
    pub summary: &'static str,
    pub access: AccessClass,
    pub headed: HeadedPolicy,
    pub reserved: bool,
    pub core: bool,
    pub idempotent: bool,
    pub output: OutputKind,
    pub platforms: PlatformMask,
    pub args_schema_id: &'static str,
    pub risk: RiskLevel,
}

include!("registry_generated.rs");

pub struct Registry;

impl Registry {
    pub fn all() -> &'static [ToolSpec] {
        &TOOL_SPECS
    }

    pub fn get(name: &str) -> Option<&'static ToolSpec> {
        TOOL_SPECS.iter().find(|spec| spec.name == name)
    }

    pub fn core() -> impl Iterator<Item = &'static ToolSpec> {
        TOOL_SPECS.iter().filter(|spec| spec.core)
    }

    pub fn usable() -> impl Iterator<Item = &'static ToolSpec> {
        TOOL_SPECS.iter().filter(|spec| !spec.reserved)
    }

    /// Startup guard: duplicate tool names are a contract violation, not a
    /// last-wins overwrite (UT-008).
    pub fn validate_unique(&self) -> Result<(), String> {
        match find_duplicate(TOOL_SPECS.iter().map(|spec| spec.name)) {
            Some(name) => Err(format!("duplicate tool name: {name}")),
            None => Ok(()),
        }
    }
}

/// Return the first duplicate in `names`, or `None` when all are unique.
pub fn find_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = std::collections::BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            return Some(name);
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct ListContext {
    pub platform: Platform,
    pub enabled: bool,
}

impl ListContext {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            enabled: true,
        }
    }
}

pub fn visible(spec: &ToolSpec, ctx: &ListContext, policy: &dyn ToolPolicy) -> bool {
    if !ctx.enabled || spec.reserved {
        return false;
    }
    if !spec.platforms.contains(ctx.platform) {
        return false;
    }
    !matches!(
        policy.decide(spec, &PolicyContext::for_visibility(ctx.platform)),
        PolicyDecision::Deny(_) | PolicyDecision::Disabled(_)
    )
}

pub fn should_list(spec: &ToolSpec, ctx: &ListContext, policy: &dyn ToolPolicy) -> bool {
    spec.core && visible(spec, ctx, policy)
}

pub fn listed(ctx: &ListContext, policy: &dyn ToolPolicy) -> Vec<&'static ToolSpec> {
    TOOL_SPECS
        .iter()
        .filter(|spec| should_list(spec, ctx, policy))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub group: Option<CommandGroup>,
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            group: None,
            limit: 5,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.text.trim().is_empty() {
            return Err("empty query");
        }
        if self.text.len() > 128 {
            return Err("query too long");
        }
        if self.limit == 0 || self.limit > 10 {
            return Err("limit out of range");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub name: &'static str,
    pub summary: &'static str,
    pub group: CommandGroup,
    pub access: AccessClass,
    pub requires_approval: bool,
    pub score: u16,
}

fn score(spec: &ToolSpec, needle: &str) -> Option<u16> {
    let name = spec.name.to_ascii_lowercase();
    let family = spec.family.to_ascii_lowercase();
    let summary = spec.summary.to_ascii_lowercase();
    if name == needle || family == needle {
        Some(100)
    } else if name.starts_with(needle) || family.starts_with(needle) {
        Some(80)
    } else if name.contains(needle) || family.contains(needle) {
        Some(60)
    } else if summary.contains(needle) {
        Some(40)
    } else {
        None
    }
}

pub fn search(
    query: &SearchQuery,
    ctx: &ListContext,
    policy: &dyn ToolPolicy,
) -> Result<Vec<SearchHit>, &'static str> {
    query.validate()?;
    let needle = query.text.trim().to_ascii_lowercase();
    let mut hits: Vec<SearchHit> = TOOL_SPECS
        .iter()
        .filter(|spec| visible(spec, ctx, policy))
        .filter(|spec| query.group.is_none_or(|group| spec.group == group))
        .filter_map(|spec| {
            score(spec, &needle).map(|score| SearchHit {
                name: spec.name,
                summary: spec.summary,
                group: spec.group,
                access: spec.access,
                requires_approval: matches!(
                    spec.access,
                    AccessClass::Act | AccessClass::Headed | AccessClass::Launch
                ),
                score,
            })
        })
        .collect();
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(b.name)));
    hits.truncate(query.limit);
    Ok(hits)
}

/// Reconstruct the tool name from family + subcommand, mirroring the contract
/// naming rule. Used by the build-time contract check and tests.
pub fn derive_name(family: &str, subcommand: Option<&str>) -> String {
    let mut name = format!("desktop_{}", family.replace('-', "_"));
    if let Some(sub) = subcommand {
        name.push('_');
        name.push_str(&sub.replace('-', "_"));
    }
    name
}

pub fn family_counts() -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for spec in TOOL_SPECS {
        *counts.entry(spec.family).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::AllowAll;

    #[test]
    fn counts_match_contract() {
        assert_eq!(TOOL_NAME_COUNT, 70);
        assert_eq!(Registry::all().len(), 70);
        assert_eq!(FAMILY_COUNT, 61);
        assert_eq!(family_counts().len(), 61);
        assert_eq!(CORE_TOOL_COUNT, 15);
        assert_eq!(Registry::core().count(), 15);
        assert_eq!(RESERVED_FAMILY_COUNT, 4);
        assert_eq!(Registry::usable().count(), 66);
        assert_eq!(RESERVED_TOOL_NAMES.len(), 4);
    }

    #[test]
    fn names_are_unique_and_follow_the_rule() {
        let mut seen = std::collections::BTreeSet::new();
        for spec in Registry::all() {
            assert!(seen.insert(spec.name), "duplicate {}", spec.name);
            assert_eq!(spec.name, derive_name(spec.family, spec.subcommand));
            assert!(spec.name.starts_with("desktop_"));
            assert!(spec
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
        }
    }

    #[test]
    fn core_and_reserved_invariants_hold() {
        for spec in Registry::core() {
            assert!(!spec.reserved, "{} is reserved", spec.name);
            assert!(
                spec.platforms.contains(Platform::Macos),
                "{} must support macOS",
                spec.name
            );
        }
        let reserved: Vec<_> = Registry::all()
            .iter()
            .filter(|spec| spec.reserved)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            reserved,
            vec![
                "desktop_key_down",
                "desktop_key_up",
                "desktop_mouse_down",
                "desktop_mouse_up"
            ]
        );
    }

    #[test]
    fn core_names_are_exactly_the_contract_list() {
        let mut actual: Vec<_> = Registry::core().map(|spec| spec.name).collect();
        actual.sort_unstable();
        let mut expected = CORE_TOOL_NAMES.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn should_list_returns_only_core_and_excludes_reserved() {
        let ctx = ListContext::new(Platform::Macos);
        let listed = listed(&ctx, &AllowAll);
        assert_eq!(listed.len(), 15);
        assert!(listed.iter().all(|spec| spec.core));
        assert!(listed.iter().all(|spec| !spec.reserved));
    }

    #[test]
    fn search_validates_and_filters() {
        let ctx = ListContext::new(Platform::Macos);
        assert!(search(&SearchQuery::new("   "), &ctx, &AllowAll).is_err());
        let mut too_long = SearchQuery::new("x");
        too_long.limit = 11;
        assert!(search(&too_long, &ctx, &AllowAll).is_err());

        let hits = search(&SearchQuery::new("click"), &ctx, &AllowAll).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|hit| !hit.name.contains("reserved")));
        assert_eq!(hits[0].name, "desktop_click");

        let none = search(&SearchQuery::new("mouse_down"), &ctx, &AllowAll).unwrap();
        assert!(none.is_empty(), "reserved tools must never be searchable");
    }

    #[test]
    fn search_group_filter_and_limit() {
        let ctx = ListContext::new(Platform::Macos);
        let mut query = SearchQuery::new("desktop_");
        query.group = Some(CommandGroup::Keyboard);
        query.limit = 10;
        let hits = search(&query, &ctx, &AllowAll).unwrap();
        assert!(hits.iter().all(|hit| hit.group == CommandGroup::Keyboard));
    }

    #[test]
    fn platform_mask_controls_visibility() {
        let wayland = ListContext::new(Platform::LinuxWayland);
        let click = Registry::get("desktop_click").unwrap();
        assert!(!visible(click, &wayland, &AllowAll));
        let screenshot = Registry::get("desktop_screenshot").unwrap();
        assert!(visible(screenshot, &wayland, &AllowAll));
    }
}
