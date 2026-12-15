//! TASK-072 / CTR-100: full 18+7 error-code and disposition matrix.
//!
//! This is an integration test: it exercises the public contract exactly the
//! way the host and Grok tool layer consume it.

use xai_desktop_core::envelope::{Delivery, Disposition, Envelope, Retry, RetryGate};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode, ErrorCategory, UpstreamRetry};

fn all_codes() -> Vec<DesktopErrorCode> {
    DesktopErrorCode::UPSTREAM
        .iter()
        .chain(DesktopErrorCode::GROK_EXTENSIONS.iter())
        .copied()
        .collect()
}

// CTR-100: exactly 18 upstream codes + 7 Grok extensions, no duplicates.
#[test]
fn ctr_100_upstream_and_extension_counts_are_exact() {
    assert_eq!(DesktopErrorCode::UPSTREAM.len(), 18);
    assert_eq!(DesktopErrorCode::GROK_EXTENSIONS.len(), 7);
    let codes = all_codes();
    assert_eq!(codes.len(), 25);
    let mut unique = codes.clone();
    unique.sort_by_key(|code| code.as_str());
    unique.dedup_by_key(|code| code.as_str());
    assert_eq!(unique.len(), 25, "error code strings must be unique");
}

// UT-032/UT-033: every code maps to a category and is classified upstream vs extension.
#[test]
fn ut_032_ut_033_every_code_has_category_and_origin() {
    for code in DesktopErrorCode::UPSTREAM {
        assert!(!code.is_grok_extension(), "{code:?} must be upstream");
        assert!(!code.category().as_str().is_empty());
        assert!(!code.recovery().is_empty());
    }
    for code in DesktopErrorCode::GROK_EXTENSIONS {
        assert!(
            code.is_grok_extension(),
            "{code:?} must be a Grok extension"
        );
        assert!(!code.category().as_str().is_empty());
    }
}

// UT-032: representative category assignments from the frozen contract.
#[test]
fn ut_032_categories_match_the_frozen_table() {
    use DesktopErrorCode as C;
    let cases = [
        (C::ActionFailed, ErrorCategory::ActionFailed),
        (C::ActionNotSupported, ErrorCategory::Unsupported),
        (C::PlatformNotSupported, ErrorCategory::Unsupported),
        (C::AmbiguousTarget, ErrorCategory::InvalidInput),
        (C::InvalidArgs, ErrorCategory::InvalidInput),
        (C::AppNotFound, ErrorCategory::NotFound),
        (C::WindowNotFound, ErrorCategory::NotFound),
        (C::Timeout, ErrorCategory::Timeout),
        (C::Internal, ErrorCategory::Internal),
        (C::PermDenied, ErrorCategory::Permission),
        (C::PolicyDenied, ErrorCategory::Policy),
        (C::TreeTooLarge, ErrorCategory::Resource),
        (C::HostUnavailable, ErrorCategory::Unavailable),
    ];
    for (code, category) in cases {
        assert_eq!(code.category(), category, "{code:?}");
    }
}

// UT-034/UT-035/UT-036: retry only when disposition is not-delivered+safe and idempotent.
#[test]
fn ut_034_ut_036_retry_gate_respects_delivery_and_idempotency() {
    let gate = RetryGate::default();
    let timeout = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::Timeout, "slow"),
        Disposition::NOT_DELIVERED_SAFE,
    );
    assert!(
        gate.should_retry(&timeout, 0, true),
        "safe+idempotent retries"
    );
    assert!(
        !gate.should_retry(&timeout, 0, false),
        "non-idempotent never retries"
    );
    assert!(!gate.should_retry(&timeout, 2, true), "attempt cap is 2");

    let delivered = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::Timeout, "slow"),
        Disposition {
            delivery: Delivery::DeliveredUnverified,
            retry: Retry::Safe,
        },
    );
    assert!(
        !gate.should_retry(&delivered, 0, true),
        "delivered actions never auto-retry"
    );

    let denied = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::PermDenied, "denied"),
        Disposition::NOT_DELIVERED_SAFE,
    );
    assert!(
        !gate.should_retry(&denied, 0, true),
        "permission denials never retry"
    );
}

// UT-035: unsafe/unknown dispositions never auto-retry.
#[test]
fn ut_035_unsafe_and_unknown_dispositions_never_retry() {
    let gate = RetryGate::default();
    for disposition in [
        Disposition {
            delivery: Delivery::NotDelivered,
            retry: Retry::Unsafe,
        },
        Disposition::UNKNOWN_UNSAFE,
        Disposition {
            delivery: Delivery::Unknown,
            retry: Retry::Unknown,
        },
    ] {
        let env = Envelope::failure(
            "click",
            DesktopError::new(DesktopErrorCode::ActionFailed, "failed"),
            disposition,
        );
        assert!(!gate.should_retry(&env, 0, true));
    }
}

// UT-038: unknown codes stay Internal and keep the original code string.
#[test]
fn ut_038_unknown_code_is_internal_and_preserved() {
    let error = DesktopError {
        code: "FUTURE_CODE".into(),
        message: "from a newer host".into(),
        details: None,
        recovery: None,
        requires_fresh_snapshot: false,
        extra: Default::default(),
    };
    assert_eq!(error.category(), ErrorCategory::Internal);
    let env = Envelope::failure("status", error, Disposition::UNKNOWN_UNSAFE);
    let json = serde_json::to_string(&env).unwrap();
    assert!(json.contains("FUTURE_CODE"));
}

// UT-100: the 5 delivery × 3 retry disposition grid is serializable and stable.
#[test]
fn ut_100_disposition_grid_round_trips() {
    let deliveries = [
        Delivery::NotDelivered,
        Delivery::DeliveryUncertain,
        Delivery::DeliveredUnverified,
        Delivery::DeliveredVerified,
        Delivery::Unknown,
    ];
    let retries = [Retry::Safe, Retry::Unsafe, Retry::Unknown];
    let mut seen = 0;
    for delivery in deliveries {
        for retry in retries {
            let disposition = Disposition { delivery, retry };
            let json = serde_json::to_string(&disposition).unwrap();
            let back: Disposition = serde_json::from_str(&json).unwrap();
            assert_eq!(back, disposition);
            seen += 1;
        }
    }
    assert_eq!(seen, 15);
}

// UT-037: the automatic attempt cap is two.
#[test]
fn ut_037_attempt_cap_is_two() {
    let gate = RetryGate::default();
    let env = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::Timeout, "slow"),
        Disposition::NOT_DELIVERED_SAFE,
    );
    assert!(gate.should_retry(&env, 0, true));
    assert!(gate.should_retry(&env, 1, true));
    assert!(!gate.should_retry(&env, 2, true));
}

// Retry policy metadata for every code is one of the four frozen values.
#[test]
fn every_code_has_a_frozen_retry_policy() {
    for code in all_codes() {
        let policy = code.upstream_retry();
        assert!(matches!(
            policy,
            UpstreamRetry::Never
                | UpstreamRetry::SafeOnly
                | UpstreamRetry::SafeOnlyOnce
                | UpstreamRetry::Conditional
        ));
    }
}

// CTR-101: the full 5x3 disposition grid and the retry gate agree.
#[test]
fn ctr_101_disposition_grid_and_gate_agree() {
    let gate = RetryGate::default();
    let deliveries = [
        Delivery::NotDelivered,
        Delivery::DeliveryUncertain,
        Delivery::DeliveredUnverified,
        Delivery::DeliveredVerified,
        Delivery::Unknown,
    ];
    for delivery in deliveries {
        for retry in [Retry::Safe, Retry::Unsafe, Retry::Unknown] {
            let env = Envelope::failure(
                "click",
                DesktopError::new(DesktopErrorCode::Timeout, "slow"),
                Disposition { delivery, retry },
            );
            let expected = delivery == Delivery::NotDelivered && retry == Retry::Safe;
            assert_eq!(
                gate.should_retry(&env, 0, true),
                expected,
                "{delivery:?}/{retry:?}"
            );
        }
    }
}

// CTR-102: unknown codes downgrade to Internal without panicking.
#[test]
fn ctr_102_unknown_code_downgrades() {
    let error = DesktopError {
        code: "NEWER_HOST_CODE".into(),
        message: "unknown".into(),
        details: None,
        recovery: None,
        requires_fresh_snapshot: false,
        extra: Default::default(),
    };
    assert_eq!(error.category(), ErrorCategory::Internal);
    let env = Envelope::failure("status", error, Disposition::UNKNOWN_UNSAFE);
    assert!(!env.ok);
}

// CTR-103: every error code carries a recovery hint.
#[test]
fn ctr_103_every_code_has_recovery() {
    for code in all_codes() {
        assert!(!code.recovery().is_empty(), "{code:?}");
    }
}

// CTR-104: the seven Grok extensions are complete and never shadow upstream codes.
#[test]
fn ctr_104_extension_codes_are_distinct() {
    assert_eq!(DesktopErrorCode::GROK_EXTENSIONS.len(), 7);
    let upstream: Vec<_> = DesktopErrorCode::UPSTREAM
        .iter()
        .map(|c| c.as_str())
        .collect();
    for code in DesktopErrorCode::GROK_EXTENSIONS {
        assert!(code.is_grok_extension());
        assert!(!upstream.contains(&code.as_str()), "{code:?}");
    }
}

// UT-040: requires_fresh_snapshot survives the envelope round-trip.
#[test]
fn ut_040_fresh_snapshot_is_preserved() {
    let env = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::StaleRef, "stale").fresh_snapshot(),
        Disposition::NOT_DELIVERED_SAFE,
    );
    let json = serde_json::to_string(&env).unwrap();
    assert!(json.contains("\"requires_fresh_snapshot\":true"));
    let back: Envelope = serde_json::from_str(&json).unwrap();
    assert!(back.error.unwrap().requires_fresh_snapshot);
}

// UT-101: the four never-retry classes never auto-retry even when not delivered.
#[test]
fn ut_101_never_retry_classes_do_not_retry() {
    let gate = RetryGate::default();
    for code in [
        DesktopErrorCode::PermDenied,
        DesktopErrorCode::PolicyDenied,
        DesktopErrorCode::ActionNotSupported,
        DesktopErrorCode::InvalidArgs,
    ] {
        assert_eq!(code.upstream_retry(), UpstreamRetry::Never, "{code:?}");
        let env = Envelope::failure(
            "click",
            DesktopError::new(code, "blocked"),
            Disposition::NOT_DELIVERED_SAFE,
        );
        assert!(!gate.should_retry(&env, 0, true), "{code:?}");
    }
}

// TC-011: the acceptance matrix walks all 18 upstream codes through the full
// error → envelope → disposition path, not just a category lookup.
#[test]
fn tc_011_error_matrix_end_to_end() {
    let gate = RetryGate::default();
    for code in DesktopErrorCode::UPSTREAM {
        let error = DesktopError::new(code, format!("{code:?} failure"));
        let envelope = Envelope::failure(
            "desktop_probe",
            error.clone(),
            Disposition::NOT_DELIVERED_SAFE,
        );
        envelope.validate().unwrap();
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["ok"], false, "{code:?}");
        assert_eq!(json["error"]["code"], code.as_str(), "{code:?}");
        assert_eq!(json["disposition"]["delivery"], "not_delivered", "{code:?}");
        assert_eq!(json["disposition"]["retry"], "safe", "{code:?}");
        // Only timeout/internal are retryable, and only with an idempotent call.
        let expected_retry = matches!(
            code.category(),
            ErrorCategory::Timeout | ErrorCategory::Internal | ErrorCategory::ActionFailed
        ) && !matches!(
            code,
            DesktopErrorCode::PolicyDenied
                | DesktopErrorCode::PermDenied
                | DesktopErrorCode::ActionNotSupported
                | DesktopErrorCode::PlatformNotSupported
        );
        assert_eq!(
            gate.should_retry(&envelope, 0, true),
            expected_retry,
            "{code:?}"
        );
        // Even a retryable code must not retry when the call is not idempotent.
        assert!(!gate.should_retry(&envelope, 0, false), "{code:?}");
    }
}
