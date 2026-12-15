//! Registration and policy enforcement for the 15 core tools.

use crate::core_tools::{self, CoreTool};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::policy::ToolPolicy;
use xai_desktop_core::registry::{self, ListContext, Registry};

pub struct CoreRegistry;

impl CoreRegistry {
    pub fn frozen() -> Vec<CoreTool> {
        core_tools::core_tools()
    }

    pub fn should_list(ctx: &ListContext, policy: &dyn ToolPolicy) -> Vec<CoreTool> {
        core_tools::should_list(ctx, policy)
    }

    /// Direct invocation of a hidden core tool is a policy error and never
    /// returns a schema.
    pub fn direct(
        name: &str,
        ctx: &ListContext,
        policy: &dyn ToolPolicy,
    ) -> Result<&'static xai_desktop_core::registry::ToolSpec, DesktopError> {
        let spec = Registry::get(name).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("{name} is not a registered desktop tool"),
            )
        })?;
        if !spec.core || !registry::should_list(spec, ctx, policy) {
            return Err(DesktopError::new(
                DesktopErrorCode::PolicyDenied,
                format!("{name} is hidden by policy"),
            ));
        }
        Ok(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::families::tool_kind;
    use xai_desktop_core::policy::{DefaultPolicy, PolicyConfig};
    use xai_desktop_core::registry::Platform;

    // IT-004: registration yields the frozen 15 with stable kind/namespace.
    #[test]
    fn it_004_core_registration_is_the_frozen_fifteen() {
        let tools = CoreRegistry::frozen();
        assert_eq!(tools.len(), 15);
        for tool in &tools {
            let spec = Registry::get(tool.name).expect("registered");
            assert!(matches!(
                tool_kind(spec),
                crate::families::ToolKind::Desktop(_)
            ));
            assert_eq!(
                crate::families::tool_namespace(spec),
                crate::families::ToolNamespace::Desktop
            );
        }
    }

    // IT-070: a denied tool is not listed and direct invocation is denied.
    #[test]
    fn it_070_denied_core_tool_is_hidden_and_direct_call_fails() {
        let mut config = PolicyConfig::enabled();
        config.deny_tools.insert("desktop_click".to_owned());
        let policy = DefaultPolicy::new(config);
        let ctx = ListContext::new(Platform::Macos);
        let listed = CoreRegistry::should_list(&ctx, &policy);
        assert!(listed.iter().all(|tool| tool.name != "desktop_click"));
        assert_eq!(
            CoreRegistry::direct("desktop_click", &ctx, &policy)
                .unwrap_err()
                .code,
            "POLICY_DENIED"
        );
    }

    // CTR-070: the core list matches the registry's core flag exactly.
    #[test]
    fn ctr_070_core_flag_matches_the_core_list() {
        let names: Vec<_> = CoreRegistry::frozen()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        let registry: Vec<_> = Registry::core().map(|spec| spec.name).collect();
        assert_eq!(names, registry);
    }
}
