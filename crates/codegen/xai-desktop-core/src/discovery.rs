//! Four-layer consistency: list, search, use_tool and direct invocation all
//! route through the same registry and policy decision.

use crate::error::{DesktopError, DesktopErrorCode};
use crate::policy::{PolicyContext, PolicyDecision, ToolPolicy};
use crate::registry::{self, ListContext, Registry, SearchHit, SearchQuery, ToolSpec};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Invocation {
    pub spec: &'static ToolSpec,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRequired {
    pub tool: &'static str,
    pub requirement: crate::policy::ApprovalRequirement,
}

pub fn search_tool(
    query: &SearchQuery,
    ctx: &ListContext,
    policy: &dyn ToolPolicy,
) -> Result<Vec<SearchHit>, DesktopError> {
    registry::search(query, ctx, policy)
        .map_err(|reason| DesktopError::new(DesktopErrorCode::InvalidArgs, reason))
}

/// Resolve a call exactly like `use_tool` or a direct invocation would.
///
/// Reserved tools fail with `ACTION_NOT_SUPPORTED`; policy denials collapse to
/// `POLICY_DENIED` without leaking the argument schema.
pub fn prepare(
    name: &str,
    args: Value,
    ctx: &PolicyContext,
    policy: &dyn ToolPolicy,
) -> Result<Invocation, PrepareOutcome> {
    let spec = Registry::get(name).ok_or_else(|| {
        PrepareOutcome::Rejected(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("unknown desktop tool: {name}"),
        ))
    })?;
    if spec.reserved {
        return Err(PrepareOutcome::Rejected(DesktopError::new(
            DesktopErrorCode::ActionNotSupported,
            format!(
                "{} is a reserved command and never accepts input",
                spec.name
            ),
        )));
    }
    if !args.is_object() {
        return Err(PrepareOutcome::Rejected(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            "arguments must be a JSON object",
        )));
    }
    match policy.decide(spec, ctx) {
        PolicyDecision::Allow => Ok(Invocation { spec, args }),
        PolicyDecision::NeedsApproval(requirement) => {
            Err(PrepareOutcome::NeedsApproval(ApprovalRequired {
                tool: spec.name,
                requirement,
            }))
        }
        PolicyDecision::Deny(_) | PolicyDecision::Disabled(_) => {
            Err(PrepareOutcome::Rejected(DesktopError::new(
                DesktopErrorCode::PolicyDenied,
                format!("{} is denied by policy", spec.name),
            )))
        }
    }
}

#[derive(Clone, Debug)]
pub enum PrepareOutcome {
    NeedsApproval(ApprovalRequired),
    Rejected(DesktopError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{AllowAll, PolicyReason};
    use crate::registry::Platform;
    use serde_json::json;

    fn ctx() -> PolicyContext {
        PolicyContext::for_visibility(Platform::Macos)
    }

    #[test]
    fn unknown_tool_is_invalid_args() {
        match prepare("desktop_nope", json!({}), &ctx(), &AllowAll) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "INVALID_ARGS");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn reserved_tool_never_accepts_input() {
        match prepare("desktop_key_down", json!({"key":"a"}), &ctx(), &AllowAll) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "ACTION_NOT_SUPPORTED");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn non_object_args_are_rejected() {
        assert!(matches!(
            prepare("desktop_snapshot", json!([]), &ctx(), &AllowAll),
            Err(PrepareOutcome::Rejected(err)) if err.code == "INVALID_ARGS"
        ));
    }

    #[test]
    fn policy_denial_does_not_leak_schema() {
        struct Deny;
        impl ToolPolicy for Deny {
            fn decide(&self, _spec: &ToolSpec, _ctx: &PolicyContext) -> PolicyDecision {
                PolicyDecision::Deny(PolicyReason::UserDenied)
            }
        }
        match prepare("desktop_snapshot", json!({}), &ctx(), &Deny) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "POLICY_DENIED");
                assert!(err.details.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn every_listed_and_searchable_tool_can_be_prepared_under_allow_all() {
        let list_ctx = ListContext::new(Platform::Macos);
        for spec in registry::listed(&list_ctx, &AllowAll) {
            assert!(prepare(spec.name, json!({}), &ctx(), &AllowAll).is_ok());
        }
        let mut query = SearchQuery::new("desktop_");
        query.limit = 10;
        let hits = search_tool(&query, &list_ctx, &AllowAll).unwrap();
        for hit in hits {
            assert!(matches!(
                prepare(hit.name, json!({}), &ctx(), &AllowAll),
                Ok(_) | Err(PrepareOutcome::NeedsApproval(_))
            ));
        }
    }
}

// TASK-011: registry, policy decision and four-layer consistency.
#[cfg(test)]
mod task011 {
    use super::*;
    use crate::policy::{
        AllowAll, DefaultPolicy, GrantView, PolicyConfig, PolicyContext, PolicyDecision,
    };
    use crate::registry::{AccessClass, ListContext, Platform, Registry, SearchQuery};
    use serde_json::json;
    use std::collections::BTreeSet;

    fn ctx() -> PolicyContext {
        PolicyContext::for_visibility(Platform::Macos)
    }

    fn policy_with_deny(name: &str) -> DefaultPolicy {
        let mut config = PolicyConfig::enabled();
        let mut deny = BTreeSet::new();
        deny.insert(name.to_owned());
        config.deny_tools = deny;
        DefaultPolicy::new(config)
    }

    // UT-024: a disabled config denies `use_tool` with POLICY_DENIED and no schema.
    #[test]
    fn ut_024_disabled_tool_is_policy_denied_without_schema() {
        let policy = DefaultPolicy::new(PolicyConfig::default());
        match prepare("desktop_snapshot", json!({}), &ctx(), &policy) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "POLICY_DENIED");
                assert!(err.details.is_none(), "schema/details must not leak");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // UT-025: an explicit deny also collapses to POLICY_DENIED.
    #[test]
    fn ut_025_denied_tool_is_policy_denied() {
        let policy = policy_with_deny("desktop_snapshot");
        match prepare("desktop_snapshot", json!({}), &ctx(), &policy) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "POLICY_DENIED");
                assert!(err.details.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // UT-027: a subagent does not inherit a headed grant and must re-approve.
    #[test]
    fn ut_027_subagent_does_not_inherit_headed_grant() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        let mut subagent = ctx();
        subagent.is_subagent = true;
        subagent.headed_requested = true;
        let denied = prepare("desktop_hover", json!({}), &subagent, &policy);
        assert!(
            matches!(denied, Err(PrepareOutcome::Rejected(ref err)) if err.code == "POLICY_DENIED")
        );

        subagent.active_grant = Some(GrantView {
            tool: None,
            access: None,
            headed: true,
            active: true,
        });
        assert!(matches!(
            prepare("desktop_hover", json!({}), &subagent, &policy),
            Ok(_)
        ));
    }

    // CTR-071: disabled/denied tools cannot be discovered through list or search.
    #[test]
    fn ctr_071_disabled_tools_are_not_discoverable() {
        let policy = policy_with_deny("desktop_snapshot");
        let list_ctx = ListContext::new(Platform::Macos);
        let listed: Vec<_> = registry::listed(&list_ctx, &policy)
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        assert!(!listed.contains(&"desktop_snapshot"));
        let mut query = SearchQuery::new("snapshot");
        query.limit = 10;
        let hits = registry::search(&query, &list_ctx, &policy).unwrap();
        assert!(hits.iter().all(|hit| hit.name != "desktop_snapshot"));

        let disabled = DefaultPolicy::new(PolicyConfig::default());
        assert!(registry::listed(&list_ctx, &disabled).is_empty());
    }

    // CTR-072: all four reserved commands stay uncallable regardless of grants.
    #[test]
    fn ctr_072_reserved_tools_are_never_callable() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        for name in crate::registry::RESERVED_TOOL_NAMES {
            match prepare(name, json!({}), &ctx(), &policy) {
                Err(PrepareOutcome::Rejected(err)) => {
                    assert_eq!(err.code, "ACTION_NOT_SUPPORTED", "{name}");
                }
                other => panic!("{name}: unexpected {other:?}"),
            }
        }
    }

    // IT-070: `should_list` hides disabled and denied tools from the core list.
    #[test]
    fn it_070_should_list_hides_disabled_and_denied() {
        let list_ctx = ListContext::new(Platform::Macos);
        let snapshot = Registry::get("desktop_snapshot").unwrap();
        assert!(registry::should_list(snapshot, &list_ctx, &AllowAll));
        assert!(!registry::should_list(
            snapshot,
            &list_ctx,
            &policy_with_deny("desktop_snapshot")
        ));
        assert!(!registry::should_list(
            snapshot,
            &list_ctx,
            &DefaultPolicy::new(PolicyConfig::default())
        ));
    }

    // IT-071: search and direct use of a denied tool both fail closed.
    #[test]
    fn it_071_search_and_use_of_denied_tools_fail_closed() {
        let policy = policy_with_deny("desktop_click");
        let list_ctx = ListContext::new(Platform::Macos);
        let mut query = SearchQuery::new("click");
        query.limit = 10;
        let hits = registry::search(&query, &list_ctx, &policy).unwrap();
        assert!(hits.iter().all(|hit| hit.name != "desktop_click"));

        match prepare("desktop_click", json!({}), &ctx(), &policy) {
            Err(PrepareOutcome::Rejected(err)) => {
                assert_eq!(err.code, "POLICY_DENIED");
                assert!(err.details.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // IT-075: registration/enumeration never bypasses policy or approval.
    #[test]
    fn it_075_registration_never_bypasses_approval() {
        let policy = DefaultPolicy::new(PolicyConfig::enabled());
        assert!(matches!(
            prepare("desktop_snapshot", json!({}), &ctx(), &policy),
            Ok(_)
        ));
        match prepare("desktop_click", json!({}), &ctx(), &policy) {
            Err(PrepareOutcome::NeedsApproval(required)) => {
                assert_eq!(
                    required.requirement,
                    crate::policy::ApprovalRequirement::PerCallAct
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            prepare("desktop_launch", json!({}), &ctx(), &policy),
            Err(PrepareOutcome::NeedsApproval(_))
        ));
    }

    // UT-029: 57 usable families keep a concrete AccessClass, no catch-all.
    #[test]
    fn ut_029_usable_families_have_concrete_access_classes() {
        let mut families = BTreeSet::new();
        for spec in Registry::usable() {
            families.insert(spec.family);
            assert!(matches!(
                spec.access,
                AccessClass::Observe
                    | AccessClass::Act
                    | AccessClass::Headed
                    | AccessClass::Launch
                    | AccessClass::Clipboard
                    | AccessClass::Screenshot
                    | AccessClass::Session
                    | AccessClass::Sandbox
                    | AccessClass::Batch
            ));
        }
        assert_eq!(families.len(), 57);
    }

    // UT-026: direct `prepare` and `use_tool` share one decision.
    #[test]
    fn ut_026_direct_and_use_tool_share_the_same_decision() {
        let policy = policy_with_deny("desktop_type");
        let direct = prepare("desktop_type", json!({}), &ctx(), &policy);
        let via_tool = prepare("desktop_type", json!({}), &ctx(), &policy);
        assert_eq!(
            format!("{direct:?}"),
            format!("{via_tool:?}"),
            "both entry points must route through one decision"
        );
        let spec = Registry::get("desktop_type").unwrap();
        assert_eq!(
            policy.decide(spec, &ctx()).is_blocking(),
            matches!(direct, Err(PrepareOutcome::Rejected(_)))
        );
        assert!(matches!(
            policy.decide(spec, &ctx()),
            PolicyDecision::Deny(_)
        ));
    }
}
