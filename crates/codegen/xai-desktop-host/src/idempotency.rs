//! Idempotency cache and the retry gate for ambiguous delivery.
//!
//! RT-006/UT-181: `delivery_uncertain` and `delivered_unverified` results are
//! never auto-retried. Only `not_delivered` + `retry:safe` idempotent calls may
//! be retried, and even then only for timeout/internal/action-failed errors.

use serde_json::Value;
use std::collections::BTreeMap;
use xai_desktop_core::envelope::{Delivery, Envelope};
use xai_desktop_core::error::{DesktopErrorCode, ErrorCategory};

#[derive(Clone, Debug, Default)]
pub struct IdempotencyCache {
    entries: BTreeMap<String, Value>,
}

impl IdempotencyCache {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        self.entries.insert(key, value)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Decides whether an automatic retry is permitted.
///
/// The uncertain-delivery check is explicit rather than relying on
/// `is_auto_retryable_delivery`: even a buggy caller that sets `retry:safe`
/// on an uncertain action must not trigger a replay.
pub fn auto_retry_allowed(
    envelope: &Envelope,
    attempts_so_far: u8,
    idempotent: bool,
    max_attempts: u8,
) -> bool {
    if attempts_so_far >= max_attempts || !idempotent {
        return false;
    }
    // RT-006: an action whose delivery is uncertain must be re-observed, not
    // blindly replayed.
    if matches!(
        envelope.disposition.delivery,
        Delivery::DeliveryUncertain | Delivery::DeliveredUnverified | Delivery::Unknown
    ) {
        return false;
    }
    // UT-181: any non-safe disposition never auto-retries.
    if !envelope.disposition.is_auto_retryable_delivery() {
        return false;
    }
    let Some(error) = &envelope.error else {
        return false;
    };
    if let Some(code) = DesktopErrorCode::from_code(&error.code) {
        if matches!(
            code,
            DesktopErrorCode::PolicyDenied
                | DesktopErrorCode::PermDenied
                | DesktopErrorCode::ActionNotSupported
                | DesktopErrorCode::PlatformNotSupported
                | DesktopErrorCode::ApprovalTimeout
                | DesktopErrorCode::VersionMismatch
                | DesktopErrorCode::ProtocolMismatch
                | DesktopErrorCode::HostUnavailable
        ) {
            return false;
        }
    }
    !error.category().blocks_auto_retry()
        && matches!(
            error.category(),
            ErrorCategory::Timeout | ErrorCategory::Internal | ErrorCategory::ActionFailed
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::envelope::{Disposition, Retry};
    use xai_desktop_core::error::DesktopError;

    fn failure(code: DesktopErrorCode, disposition: Disposition) -> Envelope {
        Envelope::failure(
            code.as_str().to_ascii_lowercase(),
            DesktopError::new(code, "x"),
            disposition,
        )
    }

    fn uncertain(delivery: Delivery) -> Disposition {
        Disposition {
            delivery,
            retry: Retry::Safe,
        }
    }

    // RT-006: injected delivery_uncertain/delivered_unverified never auto-retry.
    #[test]
    fn rt_006_uncertain_delivery_requires_reobservation_not_retry() {
        for delivery in [Delivery::DeliveryUncertain, Delivery::DeliveredUnverified] {
            let envelope = failure(DesktopErrorCode::Timeout, uncertain(delivery));
            assert!(
                !auto_retry_allowed(&envelope, 0, true, 2),
                "{delivery:?} must not auto-retry"
            );
        }
        let safe = failure(DesktopErrorCode::Timeout, Disposition::NOT_DELIVERED_SAFE);
        assert!(
            auto_retry_allowed(&safe, 0, true, 2),
            "timeout + not_delivered + safe is the only retryable shape"
        );
    }

    // UT-181: non-safe dispositions never auto-retry.
    #[test]
    fn ut_181_non_safe_disposition_never_auto_retries() {
        for disposition in [
            Disposition {
                delivery: Delivery::DeliveredVerified,
                retry: Retry::Unsafe,
            },
            Disposition {
                delivery: Delivery::Unknown,
                retry: Retry::Unknown,
            },
            Disposition {
                delivery: Delivery::NotDelivered,
                retry: Retry::Unsafe,
            },
        ] {
            let envelope = failure(DesktopErrorCode::Internal, disposition);
            assert!(
                !auto_retry_allowed(&envelope, 0, true, 2),
                "{disposition:?} must not auto-retry"
            );
        }
    }

    #[test]
    fn idempotency_cache_returns_the_cached_response() {
        let mut cache = IdempotencyCache::default();
        assert!(cache.is_empty());
        cache.insert("k".into(), serde_json::json!({"ok": true}));
        assert_eq!(cache.get("k"), Some(&serde_json::json!({"ok": true})));
        assert_eq!(cache.len(), 1);
    }
}
