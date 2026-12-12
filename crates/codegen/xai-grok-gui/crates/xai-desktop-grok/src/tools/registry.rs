//! Tool registry facade used by the runtime.

use crate::tools::{RegisteredTool, ToolCatalog};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::policy::ToolPolicy;
use xai_desktop_core::registry::{self, ListContext, Registry, SearchHit, SearchQuery};

pub struct ToolRegistry {
    catalog: ToolCatalog,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::frozen()
    }
}

impl ToolRegistry {
    pub fn frozen() -> Self {
        Self {
            catalog: ToolCatalog::register_all(),
        }
    }

    pub fn should_list(&self, ctx: &ListContext, policy: &dyn ToolPolicy) -> Vec<&RegisteredTool> {
        self.catalog.list(ctx, policy)
    }

    pub fn core(&self) -> Vec<&RegisteredTool> {
        self.catalog.core()
    }

    pub fn search(
        &self,
        query: &SearchQuery,
        ctx: &ListContext,
        policy: &dyn ToolPolicy,
    ) -> Result<Vec<SearchHit>, DesktopError> {
        self.catalog.search(query, ctx, policy)
    }

    /// Direct invocation goes through the same policy gate as discovery. A
    /// denied tool never leaks its schema (IT-070, IT-075).
    pub fn direct(
        &self,
        name: &str,
        ctx: &ListContext,
        policy: &dyn ToolPolicy,
    ) -> Result<&'static xai_desktop_core::registry::ToolSpec, DesktopError> {
        let spec = Registry::get(name).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("unknown desktop tool: {name}"),
            )
        })?;
        if !registry::should_list(spec, ctx, policy) {
            return Err(DesktopError::new(
                DesktopErrorCode::PolicyDenied,
                format!("{name} is disabled or denied by policy"),
            ));
        }
        Ok(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use xai_desktop_core::policy::{DefaultPolicy, PolicyConfig};
    use xai_desktop_core::registry::Platform;

    // IT-004: after registration should_list returns exactly the frozen 15.
    #[test]
    fn it_004_registered_catalog_lists_the_fifteen_core_tools() {
        let registry = ToolRegistry::frozen();
        let listed = registry.should_list(
            &ListContext::new(Platform::Macos),
            &xai_desktop_core::policy::AllowAll,
        );
        assert_eq!(listed.len(), 15);
        let expected: BTreeSet<_> = Registry::core().map(|spec| spec.name).collect();
        let actual: BTreeSet<_> = listed.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(actual, expected);
    }

    // IT-070: a disabled tool is not listed and cannot be invoked directly.
    #[test]
    fn it_070_disabled_tool_is_hidden_and_direct_call_is_denied() {
        let registry = ToolRegistry::frozen();
        let mut config = PolicyConfig::enabled();
        config.deny_tools.insert("desktop_click".to_owned());
        let policy = DefaultPolicy::new(config);
        let ctx = ListContext::new(Platform::Macos);
        let listed = registry.should_list(&ctx, &policy);
        assert!(listed.iter().all(|tool| tool.name != "desktop_click"));
        let error = registry.direct("desktop_click", &ctx, &policy).unwrap_err();
        assert_eq!(error.code, "POLICY_DENIED");
    }

    // CTR-070: the core set is exactly the frozen fifteen.
    #[test]
    fn ctr_070_core_set_is_the_frozen_fifteen() {
        let registry = ToolRegistry::frozen();
        assert_eq!(registry.core().len(), 15);
        assert_eq!(
            registry.core().first().map(|tool| tool.name.as_str()),
            Some("desktop_click")
        );
    }
}
