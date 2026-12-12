//! Tool visibility and execution policy.

use crate::registry::{AccessClass, HeadedPolicy, Platform, ToolSpec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisabledReason {
    ConfigDisabled,
    PlatformUnsupported,
    FeatureOff,
    SessionNotActive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyReason {
    UserDenied,
    EnterpriseDenied,
    Reserved,
    HeadedNotGranted,
    AppNotAllowed,
    SubagentHeadedDenied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalRequirement {
    PerCallAct,
    PerCallHeaded,
    PerCallLaunch,
    PerCallClipboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyDecision {
    Allow,
    NeedsApproval(ApprovalRequirement),
    Deny(PolicyReason),
    Disabled(DisabledReason),
}

impl PolicyDecision {
    pub fn is_blocking(self) -> bool {
        matches!(self, Self::Deny(_) | Self::Disabled(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantView {
    pub tool: Option<String>,
    pub access: Option<AccessClass>,
    pub headed: bool,
    pub active: bool,
}

impl GrantView {
    pub fn allows(&self, spec: &ToolSpec, headed: bool) -> bool {
        if !self.active {
            return false;
        }
        let tool_ok = self.tool.as_deref().is_none_or(|tool| tool == spec.name);
        let access_ok = self.access.is_none_or(|access| access == spec.access);
        let headed_ok = !headed || self.headed;
        tool_ok && access_ok && headed_ok
    }
}

#[derive(Clone, Debug)]
pub struct PolicyContext {
    pub platform: Platform,
    pub target_app: Option<String>,
    pub headed_requested: bool,
    pub active_grant: Option<GrantView>,
    pub is_subagent: bool,
}

impl PolicyContext {
    pub fn for_visibility(platform: Platform) -> Self {
        Self {
            platform,
            target_app: None,
            headed_requested: false,
            active_grant: None,
            is_subagent: false,
        }
    }
}

pub trait ToolPolicy: Send + Sync {
    fn decide(&self, spec: &ToolSpec, ctx: &PolicyContext) -> PolicyDecision;
}

/// Test/policy default that allows every usable tool.
pub struct AllowAll;

impl ToolPolicy for AllowAll {
    fn decide(&self, spec: &ToolSpec, ctx: &PolicyContext) -> PolicyDecision {
        if spec.reserved {
            PolicyDecision::Deny(PolicyReason::Reserved)
        } else if !spec.platforms.contains(ctx.platform) {
            PolicyDecision::Disabled(DisabledReason::PlatformUnsupported)
        } else {
            PolicyDecision::Allow
        }
    }
}

pub struct DenyAll;

impl ToolPolicy for DenyAll {
    fn decide(&self, _spec: &ToolSpec, _ctx: &PolicyContext) -> PolicyDecision {
        PolicyDecision::Deny(PolicyReason::UserDenied)
    }
}

#[derive(Clone, Debug, Default)]
pub struct PolicyConfig {
    pub enabled: bool,
    pub deny_tools: BTreeSet<String>,
    pub allow_apps: Option<BTreeSet<String>>,
    pub enterprise_deny: BTreeSet<String>,
}

impl PolicyConfig {
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }
}

pub struct DefaultPolicy {
    pub config: PolicyConfig,
}

impl DefaultPolicy {
    pub fn new(config: PolicyConfig) -> Self {
        Self { config }
    }
}

impl ToolPolicy for DefaultPolicy {
    fn decide(&self, spec: &ToolSpec, ctx: &PolicyContext) -> PolicyDecision {
        base_decision(spec, ctx, &self.config)
    }
}

fn base_decision(spec: &ToolSpec, ctx: &PolicyContext, config: &PolicyConfig) -> PolicyDecision {
    if spec.reserved {
        return PolicyDecision::Deny(PolicyReason::Reserved);
    }
    if !config.enabled {
        return PolicyDecision::Disabled(DisabledReason::ConfigDisabled);
    }
    if !spec.platforms.contains(ctx.platform) {
        return PolicyDecision::Disabled(DisabledReason::PlatformUnsupported);
    }
    if config.deny_tools.contains(spec.name) {
        return PolicyDecision::Deny(PolicyReason::UserDenied);
    }
    if config.enterprise_deny.contains(spec.name) {
        return PolicyDecision::Deny(PolicyReason::EnterpriseDenied);
    }
    if spec.access == AccessClass::Launch {
        if let (Some(allow), Some(app)) = (&config.allow_apps, &ctx.target_app) {
            if !allow.contains(app) {
                return PolicyDecision::Deny(PolicyReason::AppNotAllowed);
            }
        }
    }

    let headed_required = matches!(spec.headed, HeadedPolicy::Always)
        || (matches!(spec.headed, HeadedPolicy::Conditional) && ctx.headed_requested)
        || spec.access == AccessClass::Headed;

    if headed_required {
        if ctx.is_subagent && !ctx.active_grant.as_ref().is_some_and(|g| g.headed) {
            return PolicyDecision::Deny(PolicyReason::SubagentHeadedDenied);
        }
        if ctx
            .active_grant
            .as_ref()
            .is_some_and(|g| g.allows(spec, true))
        {
            return PolicyDecision::Allow;
        }
        return PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallHeaded);
    }

    if ctx
        .active_grant
        .as_ref()
        .is_some_and(|g| g.allows(spec, false))
    {
        return PolicyDecision::Allow;
    }

    match spec.access {
        AccessClass::Observe | AccessClass::Session => PolicyDecision::Allow,
        AccessClass::Screenshot => PolicyDecision::Allow,
        AccessClass::Act => PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallAct),
        AccessClass::Launch => PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallLaunch),
        AccessClass::Clipboard => {
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallClipboard)
        }
        AccessClass::Sandbox => PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallAct),
        AccessClass::Batch => PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallAct),
        AccessClass::Headed => PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallHeaded),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registry;

    fn ctx() -> PolicyContext {
        PolicyContext::for_visibility(Platform::Macos)
    }

    #[test]
    fn reserved_tools_are_always_denied() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        for name in [
            "desktop_key_down",
            "desktop_key_up",
            "desktop_mouse_down",
            "desktop_mouse_up",
        ] {
            let spec = Registry::get(name).unwrap();
            assert_eq!(
                policy.decide(spec, &ctx()),
                PolicyDecision::Deny(PolicyReason::Reserved)
            );
        }
    }

    #[test]
    fn observe_and_session_are_allowed_without_approval() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        for name in [
            "desktop_snapshot",
            "desktop_status",
            "desktop_session_start",
        ] {
            assert_eq!(
                policy.decide(Registry::get(name).unwrap(), &ctx()),
                PolicyDecision::Allow
            );
        }
    }

    #[test]
    fn actions_need_per_call_approval() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        assert_eq!(
            policy.decide(Registry::get("desktop_click").unwrap(), &ctx()),
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallAct)
        );
        assert_eq!(
            policy.decide(Registry::get("desktop_launch").unwrap(), &ctx()),
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallLaunch)
        );
    }

    #[test]
    fn headed_requires_approval_and_subagents_never_inherit_it() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        let mut context = ctx();
        context.headed_requested = true;
        let drag = Registry::get("desktop_drag").unwrap();
        assert_eq!(
            policy.decide(drag, &context),
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallHeaded)
        );

        context.is_subagent = true;
        assert_eq!(
            policy.decide(drag, &context),
            PolicyDecision::Deny(PolicyReason::SubagentHeadedDenied)
        );
    }

    #[test]
    fn active_grants_unlock_matching_calls_only() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        let mut context = ctx();
        context.active_grant = Some(GrantView {
            tool: Some("desktop_click".into()),
            access: None,
            headed: false,
            active: true,
        });
        assert_eq!(
            policy.decide(Registry::get("desktop_click").unwrap(), &context),
            PolicyDecision::Allow
        );
        assert_eq!(
            policy.decide(Registry::get("desktop_double_click").unwrap(), &context),
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallAct)
        );
    }

    #[test]
    fn launch_allowlist_is_enforced() {
        let mut config = PolicyConfig::enabled();
        config.allow_apps = Some(["TextEdit".to_owned()].into_iter().collect());
        let policy = DefaultPolicy::new(config);
        let mut context = ctx();
        context.target_app = Some("Terminal".into());
        assert_eq!(
            policy.decide(Registry::get("desktop_launch").unwrap(), &context),
            PolicyDecision::Deny(PolicyReason::AppNotAllowed)
        );
        context.target_app = Some("TextEdit".into());
        assert_eq!(
            policy.decide(Registry::get("desktop_launch").unwrap(), &context),
            PolicyDecision::NeedsApproval(ApprovalRequirement::PerCallLaunch)
        );
    }

    #[test]
    fn disabled_and_enterprise_denials_are_distinct() {
        let mut config = PolicyConfig::enabled();
        config.deny_tools.insert("desktop_type".into());
        config
            .enterprise_deny
            .insert("desktop_clipboard_get".into());
        let policy = DefaultPolicy::new(config);
        assert_eq!(
            policy.decide(Registry::get("desktop_type").unwrap(), &ctx()),
            PolicyDecision::Deny(PolicyReason::UserDenied)
        );
        assert_eq!(
            policy.decide(Registry::get("desktop_clipboard_get").unwrap(), &ctx()),
            PolicyDecision::Deny(PolicyReason::EnterpriseDenied)
        );
        let off = DefaultPolicy::new(PolicyConfig::default());
        assert_eq!(
            off.decide(Registry::get("desktop_snapshot").unwrap(), &ctx()),
            PolicyDecision::Disabled(DisabledReason::ConfigDisabled)
        );
    }

    #[test]
    fn wayland_actions_are_disabled_but_observation_survives() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        let wayland = PolicyContext::for_visibility(Platform::LinuxWayland);
        assert_eq!(
            policy.decide(Registry::get("desktop_click").unwrap(), &wayland),
            PolicyDecision::Disabled(DisabledReason::PlatformUnsupported)
        );
        assert_eq!(
            policy.decide(Registry::get("desktop_snapshot").unwrap(), &wayland),
            PolicyDecision::Allow
        );
    }
}
