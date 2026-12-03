//! Registration, listing and search over the desktop tool catalog.

pub mod app_window;
pub mod core;
pub mod events;
pub mod input;
pub mod observation;
pub mod registry;
pub mod runtime;
pub mod utility;

use crate::families::{
    access_kind, desktop_tool_kind, tool_kind, tool_namespace, DesktopAccessKind, DesktopToolKind,
    ToolKind, ToolNamespace,
};
use serde::Serialize;
use std::collections::BTreeMap;
use xai_desktop_core::ids::ToolName;
use xai_desktop_core::policy::ToolPolicy;
use xai_desktop_core::registry as core_registry;
use xai_desktop_core::registry::{ListContext, Registry, SearchHit, SearchQuery, ToolSpec};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RegisteredTool {
    pub name: String,
    pub kind: DesktopToolKind,
    pub namespace: ToolNamespace,
    pub access: DesktopAccessKind,
    pub family: String,
    pub core: bool,
    pub reserved: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ToolCatalog {
    tools: BTreeMap<String, RegisteredTool>,
}

impl ToolCatalog {
    pub fn register_all() -> Self {
        let mut catalog = Self::default();
        for spec in Registry::all() {
            catalog.insert(spec);
        }
        catalog
    }

    pub fn insert(&mut self, spec: &ToolSpec) {
        let registered = RegisteredTool {
            name: spec.name.to_owned(),
            kind: desktop_tool_kind(spec),
            namespace: tool_namespace(spec),
            access: match access_kind(spec) {
                crate::families::AccessKind::Desktop(access) => access,
                _ => DesktopAccessKind::Observe,
            },
            family: spec.family.to_owned(),
            core: spec.core,
            reserved: spec.reserved,
        };
        self.tools.insert(spec.name.to_owned(), registered);
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredTool> {
        self.tools.get(name)
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn core(&self) -> Vec<&RegisteredTool> {
        let mut tools: Vec<_> = self.tools.values().filter(|tool| tool.core).collect();
        tools.sort_by_key(|tool| tool.name.as_str());
        tools
    }

    pub fn usable(&self) -> Vec<&RegisteredTool> {
        let mut tools: Vec<_> = self.tools.values().filter(|tool| !tool.reserved).collect();
        tools.sort_by_key(|tool| tool.name.as_str());
        tools
    }

    pub fn reserved(&self) -> Vec<&RegisteredTool> {
        let mut tools: Vec<_> = self.tools.values().filter(|tool| tool.reserved).collect();
        tools.sort_by_key(|tool| tool.name.as_str());
        tools
    }

    pub fn list(&self, ctx: &ListContext, policy: &dyn ToolPolicy) -> Vec<&RegisteredTool> {
        core_registry::listed(ctx, policy)
            .into_iter()
            .filter_map(|spec| self.tools.get(spec.name))
            .collect()
    }

    pub fn search(
        &self,
        query: &SearchQuery,
        ctx: &ListContext,
        policy: &dyn ToolPolicy,
    ) -> Result<Vec<SearchHit>, xai_desktop_core::error::DesktopError> {
        core_registry::search(query, ctx, policy).map_err(|message| {
            xai_desktop_core::error::DesktopError::new(
                xai_desktop_core::error::DesktopErrorCode::InvalidArgs,
                message,
            )
        })
    }

    pub fn kinds(&self) -> BTreeMap<DesktopToolKind, usize> {
        let mut counts = BTreeMap::new();
        for tool in self.tools.values() {
            *counts.entry(tool.kind).or_insert(0) += 1;
        }
        counts
    }
}

pub fn register_all() -> ToolCatalog {
    ToolCatalog::register_all()
}

pub fn should_list(spec: &ToolSpec, ctx: &ListContext, policy: &dyn ToolPolicy) -> bool {
    core_registry::should_list(spec, ctx, policy)
}

pub fn tool_kind_for(name: &str) -> Option<ToolKind> {
    Registry::get(name).map(tool_kind)
}

pub fn tool_namespace_for(name: &str) -> Option<ToolNamespace> {
    Registry::get(name).map(tool_namespace)
}

pub fn tool_name(name: &str) -> Option<ToolName> {
    ToolName::parse(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::policy::AllowAll;
    use xai_desktop_core::registry::Platform;

    #[test]
    fn registers_all_seventy_without_duplicates() {
        let catalog = ToolCatalog::register_all();
        assert_eq!(catalog.len(), 70);
        assert_eq!(catalog.usable().len(), 66);
        assert_eq!(catalog.core().len(), 15);
        assert_eq!(catalog.reserved().len(), 4);
        for tool in catalog.usable() {
            assert!(!tool.reserved);
            assert_eq!(tool.namespace, ToolNamespace::Desktop);
            assert_ne!(tool.kind, DesktopToolKind::Reserved);
        }
    }

    #[test]
    fn every_registered_name_is_a_valid_tool_name() {
        let catalog = ToolCatalog::register_all();
        for tool in catalog.tools.values() {
            let parsed = ToolName::parse(&tool.name).expect(&tool.name);
            assert_eq!(parsed.as_str(), tool.name);
        }
    }

    #[test]
    fn list_and_search_respect_platform_and_policy() {
        let catalog = ToolCatalog::register_all();
        let mac = ListContext::new(Platform::Macos);
        let listed = catalog.list(&mac, &AllowAll);
        assert_eq!(listed.len(), 15);
        assert!(listed.iter().all(|tool| tool.core));
        assert!(listed.iter().all(|tool| !tool.reserved));

        let wayland = ListContext::new(Platform::LinuxWayland);
        let listed = catalog.list(&wayland, &AllowAll);
        assert!(listed.iter().all(|tool| tool.name != "desktop_click"));

        let mut query = SearchQuery::new("screenshot");
        query.limit = 5;
        let hits = catalog.search(&query, &mac, &AllowAll).unwrap();
        assert!(hits.iter().any(|hit| hit.name == "desktop_screenshot"));
    }

    #[test]
    fn kind_counts_cover_every_tool() {
        let catalog = ToolCatalog::register_all();
        let total: usize = catalog.kinds().values().sum();
        assert_eq!(total, 70);
        assert_eq!(*catalog.kinds().get(&DesktopToolKind::Reserved).unwrap(), 4);
    }

    #[test]
    fn lookup_helpers_agree_with_registry() {
        assert!(matches!(
            tool_kind_for("desktop_click"),
            Some(ToolKind::Desktop(DesktopToolKind::Act))
        ));
        assert_eq!(
            tool_namespace_for("desktop_click"),
            Some(ToolNamespace::Desktop)
        );
        assert!(tool_name("desktop_click").is_some());
        assert!(tool_name("click").is_none());
    }

    #[test]
    fn should_list_hides_reserved_tools() {
        let ctx = ListContext::new(Platform::Macos);
        let reserved = Registry::get("desktop_key_down").unwrap();
        assert!(!should_list(reserved, &ctx, &AllowAll));
    }
}
