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
