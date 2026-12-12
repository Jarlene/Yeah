//! Upstream envelope v2.7 and the retry gate.

use crate::error::{DesktopError, DesktopErrorCode, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const ENVELOPE_VERSION: &str = "2.7";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    NotDelivered,
    DeliveryUncertain,
    DeliveredUnverified,
    DeliveredVerified,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    Safe,
    Unsafe,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disposition {
    pub delivery: Delivery,
    pub retry: Retry,
}

impl Disposition {
    pub const NOT_DELIVERED_SAFE: Self = Self {
        delivery: Delivery::NotDelivered,
        retry: Retry::Safe,
    };

    pub const UNKNOWN_UNSAFE: Self = Self {
        delivery: Delivery::Unknown,
        retry: Retry::Unsafe,
    };

    pub fn is_auto_retryable_delivery(self) -> bool {
        matches!(self.delivery, Delivery::NotDelivered) && matches!(self.retry, Retry::Safe)
    }
}

impl Default for Disposition {
    fn default() -> Self {
        Self::UNKNOWN_UNSAFE
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub version: String,
    pub ok: bool,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DesktopError>,
    pub disposition: Disposition,
    /// Unknown top-level fields are preserved rather than dropped.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Envelope {
    pub fn success(command: impl Into<String>, data: Value, disposition: Disposition) -> Self {
        Self {
            version: ENVELOPE_VERSION.to_owned(),
            ok: true,
            command: command.into(),
            data: Some(data),
            error: None,
            disposition,
            extra: BTreeMap::new(),
        }
    }

    pub fn failure(
        command: impl Into<String>,
        error: DesktopError,
        disposition: Disposition,
    ) -> Self {
        Self {
            version: ENVELOPE_VERSION.to_owned(),
            ok: false,
            command: command.into(),
            data: None,
            error: Some(error),
            disposition,
            extra: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), EnvelopeViolation> {
        if self.version != ENVELOPE_VERSION {
            return Err(EnvelopeViolation::UnsupportedVersion(self.version.clone()));
        }
        if self.ok && self.error.is_some() {
            return Err(EnvelopeViolation::ErrorOnSuccess);
        }
        if !self.ok && self.error.is_none() {
            return Err(EnvelopeViolation::MissingError);
        }
        if self.ok && self.data.is_none() {
            return Err(EnvelopeViolation::MissingData);
        }
        Ok(())
    }

    pub fn error_category(&self) -> Option<ErrorCategory> {
        self.error.as_ref().map(DesktopError::category)
    }

    pub fn from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvelopeViolation {
    UnsupportedVersion(String),
    MissingError,
    MissingData,
    ErrorOnSuccess,
}

impl std::fmt::Display for EnvelopeViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(v) => write!(f, "unsupported envelope version {v}"),
            Self::MissingError => f.write_str("ok:false requires error"),
            Self::MissingData => f.write_str("ok:true requires data"),
            Self::ErrorOnSuccess => f.write_str("ok:true must not carry error"),
        }
    }
}

impl std::error::Error for EnvelopeViolation {}

/// Retry gate from design §6.4.
#[derive(Clone, Debug)]
pub struct RetryGate {
    pub max_attempts: u8,
}

impl Default for RetryGate {
    fn default() -> Self {
        Self { max_attempts: 2 }
    }
}

impl RetryGate {
    pub fn should_retry(&self, env: &Envelope, attempts_so_far: u8, idempotent: bool) -> bool {
        if attempts_so_far >= self.max_attempts {
            return false;
        }
        if !env.disposition.is_auto_retryable_delivery() {
            return false;
        }
        if !idempotent {
            return false;
        }
        let Some(error) = &env.error else {
            return false;
        };
        let code = DesktopErrorCode::from_code(&error.code);
        if let Some(code) = code {
            if matches!(
                code,
                DesktopErrorCode::PolicyDenied
                    | DesktopErrorCode::PermDenied
                    | DesktopErrorCode::ActionNotSupported
                    | DesktopErrorCode::PlatformNotSupported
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn success_envelope_serializes_v27_shape() {
        let env = Envelope::success(
            "snapshot",
            json!({"snapshot_id":"snap_01","ref_count":42,"complete":true}),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let value = serde_json::to_value(&env).unwrap();
        assert_eq!(value["version"], "2.7");
        assert_eq!(value["ok"], true);
        assert_eq!(value["command"], "snapshot");
        assert_eq!(value["disposition"]["delivery"], "not_delivered");
        assert_eq!(value["disposition"]["retry"], "safe");
        assert!(value.get("error").is_none());
        env.validate().unwrap();
    }

    #[test]
    fn unknown_fields_are_preserved() {
        let raw = r#"{
          "version":"2.7","ok":true,"command":"snapshot","data":{"a":1},
          "disposition":{"delivery":"not_delivered","retry":"safe"},
          "future_field":{"nested":true}
        }"#;
        let env = Envelope::from_json(raw).unwrap();
        assert_eq!(env.extra["future_field"]["nested"], true);
        let text = serde_json::to_string(&env).unwrap();
        assert!(text.contains("\"future_field\":{\"nested\":true}"));
    }

    #[test]
    fn unknown_version_fails_closed_but_round_trips() {
        let raw = r#"{"version":"9.9","ok":true,"command":"x","data":{},
            "disposition":{"delivery":"not_delivered","retry":"safe"}}"#;
        let env = Envelope::from_json(raw).unwrap();
        assert!(matches!(
            env.validate(),
            Err(EnvelopeViolation::UnsupportedVersion(_))
        ));
    }

    #[test]
    fn ok_false_requires_error_and_keeps_fresh_flag() {
        let err = DesktopError::new(DesktopErrorCode::StaleRef, "stale ref").fresh_snapshot();
        let env = Envelope::failure("click", err, Disposition::NOT_DELIVERED_SAFE);
        env.validate().unwrap();
        assert!(env.error.as_ref().unwrap().requires_fresh_snapshot);
    }

    #[test]
    fn retry_gate_allows_idempotent_timeout_only() {
        let gate = RetryGate::default();
        let mut env = Envelope::failure(
            "snapshot",
            DesktopError::new(DesktopErrorCode::Timeout, "timeout"),
            Disposition::NOT_DELIVERED_SAFE,
        );
        assert!(gate.should_retry(&env, 0, true));
        assert!(!gate.should_retry(&env, 2, true));
        assert!(!gate.should_retry(&env, 0, false));

        env.disposition = Disposition::UNKNOWN_UNSAFE;
        assert!(!gate.should_retry(&env, 0, true));
    }

    #[test]
    fn retry_gate_never_retries_permission_or_policy() {
        let gate = RetryGate::default();
        for code in [
            DesktopErrorCode::PolicyDenied,
            DesktopErrorCode::PermDenied,
            DesktopErrorCode::ActionNotSupported,
            DesktopErrorCode::PlatformNotSupported,
        ] {
            let env = Envelope::failure(
                "click",
                DesktopError::new(code, "denied"),
                Disposition::NOT_DELIVERED_SAFE,
            );
            assert!(!gate.should_retry(&env, 0, true), "{code}");
        }
    }

    #[test]
    fn delivered_states_never_retry() {
        let gate = RetryGate::default();
        for delivery in [
            Delivery::DeliveryUncertain,
            Delivery::DeliveredUnverified,
            Delivery::DeliveredVerified,
            Delivery::Unknown,
        ] {
            let env = Envelope::failure(
                "click",
                DesktopError::new(DesktopErrorCode::Timeout, "timeout"),
                Disposition {
                    delivery,
                    retry: Retry::Safe,
                },
            );
            assert!(!gate.should_retry(&env, 0, true), "{delivery:?}");
        }
    }
}
