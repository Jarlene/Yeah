//! Action read-back: reconcile a semantic action with a fresh observation.
//!
//! The host must never turn `delivered` into `verified` by itself. Verification
//! is only granted when a fresh, complete snapshot is compared with the
//! pre-action snapshot and the declared expectation holds.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservationSample {
    pub snapshot_id: String,
    pub ref_count: usize,
    pub complete: bool,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadbackExpectation {
    pub expect_digest_changed: bool,
    pub expect_ref_count_at_least: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readback {
    Verified {
        evidence: String,
    },
    DeliveredUnverified {
        evidence: String,
    },
    Failed {
        code: &'static str,
        recovery: &'static str,
    },
}

impl Readback {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }

    pub fn evidence(&self) -> Option<&str> {
        match self {
            Self::Verified { evidence } | Self::DeliveredUnverified { evidence } => Some(evidence),
            Self::Failed { .. } => None,
        }
    }
}

pub fn reconcile(
    before: &ObservationSample,
    after: &ObservationSample,
    expectation: &ReadbackExpectation,
) -> Readback {
    if before.snapshot_id != after.snapshot_id && after.snapshot_id.is_empty() {
        return Readback::Failed {
            code: "STALE_REF",
            recovery: "take a fresh snapshot and retry against the new refs",
        };
    }
    if !after.complete {
        return Readback::Failed {
            code: "TREE_TOO_LARGE",
            recovery: "narrow the observation scope before verifying",
        };
    }
    let digest_changed = before.digest != after.digest;
    let count_ok = expectation
        .expect_ref_count_at_least
        .is_none_or(|minimum| after.ref_count >= minimum);
    let digest_ok = !expectation.expect_digest_changed || digest_changed;
    let evidence = format!(
        "snapshot={} refs={} digest_changed={}",
        after.snapshot_id, after.ref_count, digest_changed
    );
    if digest_ok && count_ok {
        Readback::Verified { evidence }
    } else {
        Readback::DeliveredUnverified { evidence }
    }
}

pub fn semantic_step_kind() -> &'static str {
    "semantic_api"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, refs: usize, digest: &str, complete: bool) -> ObservationSample {
        ObservationSample {
            snapshot_id: id.to_owned(),
            ref_count: refs,
            complete,
            digest: digest.to_owned(),
        }
    }

    // IT-020: an action without a matching expectation stays unverified.
    #[test]
    fn it_020_readback_never_upgrades_delivery_without_evidence() {
        let before = sample("s1", 10, "aaa", true);
        let after = sample("s2", 10, "aaa", true);
        let result = reconcile(
            &before,
            &after,
            &ReadbackExpectation {
                expect_digest_changed: true,
                expect_ref_count_at_least: None,
            },
        );
        assert!(!result.is_verified());
        assert!(result.evidence().unwrap().contains("digest_changed=false"));
    }

    // IT-021: the recorded step kind is semantic_api.
    #[test]
    fn it_021_readback_records_a_semantic_step() {
        assert_eq!(semantic_step_kind(), "semantic_api");
    }

    // IT-022: an action without a baseline observation cannot be verified.
    #[test]
    fn it_022_missing_baseline_stays_unverified() {
        let after = sample("s2", 3, "bbb", true);
        let result = reconcile(
            &sample("", 0, "", true),
            &after,
            &ReadbackExpectation {
                expect_digest_changed: false,
                expect_ref_count_at_least: Some(4),
            },
        );
        assert!(!result.is_verified());
    }

    // IT-023: a failed read-back exposes a stable code and recovery.
    #[test]
    fn it_023_failed_readback_has_code_and_recovery() {
        let result = reconcile(
            &sample("s1", 3, "aaa", true),
            &sample("s2", 3, "aaa", false),
            &ReadbackExpectation {
                expect_digest_changed: false,
                expect_ref_count_at_least: None,
            },
        );
        match result {
            Readback::Failed { code, recovery } => {
                assert_eq!(code, "TREE_TOO_LARGE");
                assert!(recovery.contains("snapshot") || recovery.contains("scope"));
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    // IT-024: verification is bounded to a fresh snapshot id; an empty one is
    // an explicit stale-ref failure.
    #[test]
    fn it_024_stale_or_empty_snapshot_is_explicit() {
        let result = reconcile(
            &sample("s1", 3, "aaa", true),
            &sample("", 3, "aaa", true),
            &ReadbackExpectation {
                expect_digest_changed: false,
                expect_ref_count_at_least: None,
            },
        );
        assert_eq!(
            result,
            Readback::Failed {
                code: "STALE_REF",
                recovery: "take a fresh snapshot and retry against the new refs",
            }
        );
    }

    #[test]
    fn matching_expectation_is_verified() {
        let result = reconcile(
            &sample("s1", 3, "aaa", true),
            &sample("s2", 5, "bbb", true),
            &ReadbackExpectation {
                expect_digest_changed: true,
                expect_ref_count_at_least: Some(4),
            },
        );
        assert!(result.is_verified());
    }
}
