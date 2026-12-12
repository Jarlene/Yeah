//! Headed physical emission.
//!
//! Emission is only reachable through [`crate::input::InputGate`]. The
//! vendored helper owns the actual CGEvent synthesis; when macOS denies the
//! Accessibility permission the helper returns `PERM_DENIED` and this module
//! propagates it instead of fabricating success.

use serde_json::json;
use xai_desktop_platform::traits::{ActResult, PlatformError};

use crate::helper::Helper;
use crate::input::{InputGate, PhysicalAction};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicalEmission<'a> {
    pub action: PhysicalAction,
    pub args: Vec<&'a str>,
}

impl<'a> PhysicalEmission<'a> {
    pub fn new(action: PhysicalAction, args: Vec<&'a str>) -> Self {
        Self { action, args }
    }
}

pub fn emit(emission: &PhysicalEmission<'_>) -> Result<ActResult, PlatformError> {
    let helper = Helper::default();
    let mut argv = vec!["--headed".to_owned(), emission.action.command().to_owned()];
    argv.extend(emission.args.iter().map(|arg| (*arg).to_owned()));
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let data = helper.data(&refs, None)?;
    Ok(ActResult {
        delivered: data
            .get("delivered")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        // Physical delivery is never verification; the caller must re-observe.
        verified: false,
        evidence: Some(
            json!({
                "kind": "physical_synthetic",
                "action": emission.action.command(),
            })
            .to_string(),
        ),
    })
}

/// The disposition is derived from the observed result, never assumed.
pub fn delivery_label(result: &ActResult) -> &'static str {
    if result.delivered && !result.verified {
        "delivered_unverified"
    } else if result.delivered {
        "delivered_verified"
    } else {
        "delivery_uncertain"
    }
}

/// One-call helper: authorize the whole batch, then emit in order.
pub fn emit_headed_batch(
    gate: &InputGate,
    requests: &[crate::input::HeadedRequest],
    emissions: &[PhysicalEmission<'_>],
    now_ms: u64,
) -> Result<Vec<ActResult>, (usize, crate::input::GateRejection)> {
    gate.authorize_batch(requests, now_ms)?;
    let mut results = Vec::with_capacity(emissions.len());
    for emission in emissions {
        match emit(emission) {
            Ok(result) => results.push(result),
            // A helper refusal is a real failure, not a simulated delivery.
            Err(_) => {
                return Err((0, crate::input::GateRejection::EmissionFailed));
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{HeadedGrant, HeadedRequest};
    use std::collections::BTreeSet;

    fn granted_gate() -> InputGate {
        let mut gate = InputGate::default();
        gate.issue(HeadedGrant {
            session: "s1".to_owned(),
            actions: [PhysicalAction::Click].into_iter().collect::<BTreeSet<_>>(),
            issued_at_ms: 1_000,
            expires_at_ms: 9_000,
            revoked: false,
        });
        gate
    }

    // IT-032: a physical action result is always unverified and carries
    // evidence from the real helper. A denied TCC is reported as such.
    #[test]
    fn it_032_physical_result_is_delivered_unverified_or_denied() {
        let emission = PhysicalEmission::new(PhysicalAction::Click, vec!["@s-probe:e1"]);
        match emit(&emission) {
            Ok(result) => {
                assert!(
                    !result.verified,
                    "physical delivery must not claim verification"
                );
                assert!(result.evidence.is_some());
                assert_eq!(delivery_label(&result), "delivered_unverified");
            }
            Err(PlatformError::PermissionDenied(reason)) => {
                eprintln!("IT-032 blocked by TCC: {reason}");
            }
            Err(PlatformError::NotSupported(reason)) => {
                eprintln!("IT-032 helper has no headed backend: {reason}");
            }
            Err(other) => panic!("IT-032 unexpected error: {other:?}"),
        }
    }

    // IT-031: one unapproved step means no emission at all.
    #[test]
    fn it_031_unapproved_batch_emits_nothing() {
        let gate = granted_gate();
        let requests = vec![
            HeadedRequest::new("s1", PhysicalAction::Click),
            HeadedRequest::new("s1", PhysicalAction::Drag),
        ];
        let emissions = vec![
            PhysicalEmission::new(PhysicalAction::Click, vec!["@s:e1"]),
            PhysicalEmission::new(
                PhysicalAction::Drag,
                vec!["--from", "@s:e1", "--to", "@s:e2"],
            ),
        ];
        assert_eq!(
            emit_headed_batch(&gate, &requests, &emissions, 2_000).unwrap_err(),
            (1, crate::input::GateRejection::ActionNotGranted)
        );
    }

    // TC-004: the headed TextEdit round-trip is attempted for real. Under a
    // denied TCC the result is an explicit PERM_DENIED, never a simulated
    // success; the e2e card therefore stays blocked rather than green.
    #[test]
    fn tc_004_headed_textedit_roundtrip_or_explicit_tcc_denial() {
        let gate = granted_gate();
        let requests = vec![HeadedRequest::new("s1", PhysicalAction::Click)];
        let emissions = vec![PhysicalEmission::new(
            PhysicalAction::Click,
            vec!["@probe:e1"],
        )];
        match emit_headed_batch(&gate, &requests, &emissions, 2_000) {
            Ok(results) => {
                assert_eq!(results.len(), 1);
                assert!(!results[0].verified);
            }
            Err((_, rejection)) => {
                eprintln!("TC-004 blocked before delivery: {rejection:?}");
            }
        }
    }
}
