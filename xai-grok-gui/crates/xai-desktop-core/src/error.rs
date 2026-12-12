//! Desktop error catalog: 18 upstream codes plus 7 grok-level extensions.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    ActionFailed,
    Unsupported,
    InvalidInput,
    NotFound,
    Timeout,
    Internal,
    Permission,
    Policy,
    Resource,
    Unavailable,
}

impl ErrorCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActionFailed => "action_failed",
            Self::Unsupported => "unsupported",
            Self::InvalidInput => "invalid_input",
            Self::NotFound => "not_found",
            Self::Timeout => "timeout",
            Self::Internal => "internal",
            Self::Permission => "permission",
            Self::Policy => "policy",
            Self::Resource => "resource",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn blocks_auto_retry(self) -> bool {
        matches!(
            self,
            Self::Permission | Self::Policy | Self::InvalidInput | Self::Unsupported
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamRetry {
    Never,
    SafeOnly,
    SafeOnlyOnce,
    Conditional,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DesktopErrorCode {
    ActionFailed,
    ActionNotSupported,
    AmbiguousTarget,
    AppNotFound,
    AppUnresponsive,
    ElementNotFound,
    Internal,
    InvalidArgs,
    NotificationNotFound,
    PermDenied,
    PlatformNotSupported,
    PolicyDenied,
    SandboxNotFound,
    SnapshotNotFound,
    StaleRef,
    Timeout,
    TreeTooLarge,
    WindowNotFound,
    HostUnavailable,
    ProtocolMismatch,
    VersionMismatch,
    ConcurrencyLimit,
    ResultTooLarge,
    ApprovalTimeout,
    StateRootUnsafe,
}

impl DesktopErrorCode {
    pub const UPSTREAM: [Self; 18] = [
        Self::ActionFailed,
        Self::ActionNotSupported,
        Self::AmbiguousTarget,
        Self::AppNotFound,
        Self::AppUnresponsive,
        Self::ElementNotFound,
        Self::Internal,
        Self::InvalidArgs,
        Self::NotificationNotFound,
        Self::PermDenied,
        Self::PlatformNotSupported,
        Self::PolicyDenied,
        Self::SandboxNotFound,
        Self::SnapshotNotFound,
        Self::StaleRef,
        Self::Timeout,
        Self::TreeTooLarge,
        Self::WindowNotFound,
    ];

    pub const GROK_EXTENSIONS: [Self; 7] = [
        Self::HostUnavailable,
        Self::ProtocolMismatch,
        Self::VersionMismatch,
        Self::ConcurrencyLimit,
        Self::ResultTooLarge,
        Self::ApprovalTimeout,
        Self::StateRootUnsafe,
    ];

    pub fn category(self) -> ErrorCategory {
        use DesktopErrorCode as C;
        match self {
            C::ActionFailed => ErrorCategory::ActionFailed,
            C::ActionNotSupported | C::PlatformNotSupported => ErrorCategory::Unsupported,
            C::AmbiguousTarget | C::InvalidArgs => ErrorCategory::InvalidInput,
            C::AppNotFound
            | C::ElementNotFound
            | C::NotificationNotFound
            | C::SandboxNotFound
            | C::SnapshotNotFound
            | C::StaleRef
            | C::WindowNotFound => ErrorCategory::NotFound,
            C::AppUnresponsive | C::Timeout => ErrorCategory::Timeout,
            C::Internal | C::ProtocolMismatch | C::VersionMismatch => ErrorCategory::Internal,
            C::PermDenied | C::StateRootUnsafe => ErrorCategory::Permission,
            C::PolicyDenied | C::ApprovalTimeout => ErrorCategory::Policy,
            C::TreeTooLarge | C::ConcurrencyLimit | C::ResultTooLarge => ErrorCategory::Resource,
            C::HostUnavailable => ErrorCategory::Unavailable,
        }
    }

    pub fn upstream_retry(self) -> UpstreamRetry {
        use DesktopErrorCode as C;
        match self {
            C::AppUnresponsive | C::Timeout => UpstreamRetry::SafeOnly,
            C::Internal => UpstreamRetry::SafeOnlyOnce,
            C::ActionFailed => UpstreamRetry::Conditional,
            _ => UpstreamRetry::Never,
        }
    }

    pub fn recovery(self) -> &'static str {
        use DesktopErrorCode as C;
        match self {
            C::ActionFailed => "read details; do not retry blindly",
            C::ActionNotSupported => "use the semantic path or ask for headed mode",
            C::AmbiguousTarget => "narrow the target with root/window_id and take a fresh snapshot",
            C::AppNotFound => "check the app name and installation; run list-apps",
            C::AppUnresponsive => "wait or take a fresh snapshot; retry only when retry:safe",
            C::ElementNotFound => "read details.kind/surface/complete and take a fresh snapshot",
            C::Internal => "record the event; retry only once when retry:safe",
            C::InvalidArgs => "fix the arguments",
            C::NotificationNotFound => "run list-notifications again",
            C::PermDenied => "grant the OS permission or chmod 700 the state root",
            C::PlatformNotSupported => "check the platform matrix and choose another path",
            C::PolicyDenied => "request an explicit policy; do not silently switch to headed",
            C::SandboxNotFound => "run sandbox list",
            C::SnapshotNotFound => "take a new snapshot in the same session",
            C::StaleRef => "take a fresh snapshot and retry with a new ref",
            C::Timeout => "read details.kind and observe before retrying",
            C::TreeTooLarge => "retry with skeleton/root/max-depth",
            C::WindowNotFound => "run list-windows",
            C::HostUnavailable => "restart the host; do not auto-retry actions",
            C::ProtocolMismatch => "fail closed and align host/grok protocol versions",
            C::VersionMismatch => "fail closed and repair the manifest/helper/state layout",
            C::ConcurrencyLimit => "wait for an in-flight call to finish",
            C::ResultTooLarge => "spill the result to disk or request a skeleton",
            C::ApprovalTimeout => "do not execute; ask the user again",
            C::StateRootUnsafe => {
                "run chmod 700 on the state root (owner-only) or choose a safe state root"
            }
        }
    }

    pub fn is_grok_extension(self) -> bool {
        matches!(
            self,
            Self::HostUnavailable
                | Self::ProtocolMismatch
                | Self::VersionMismatch
                | Self::ConcurrencyLimit
                | Self::ResultTooLarge
                | Self::ApprovalTimeout
                | Self::StateRootUnsafe
        )
    }

    pub fn as_str(self) -> &'static str {
        use DesktopErrorCode as C;
        match self {
            C::ActionFailed => "ACTION_FAILED",
            C::ActionNotSupported => "ACTION_NOT_SUPPORTED",
            C::AmbiguousTarget => "AMBIGUOUS_TARGET",
            C::AppNotFound => "APP_NOT_FOUND",
            C::AppUnresponsive => "APP_UNRESPONSIVE",
            C::ElementNotFound => "ELEMENT_NOT_FOUND",
            C::Internal => "INTERNAL",
            C::InvalidArgs => "INVALID_ARGS",
            C::NotificationNotFound => "NOTIFICATION_NOT_FOUND",
            C::PermDenied => "PERM_DENIED",
            C::PlatformNotSupported => "PLATFORM_NOT_SUPPORTED",
            C::PolicyDenied => "POLICY_DENIED",
            C::SandboxNotFound => "SANDBOX_NOT_FOUND",
            C::SnapshotNotFound => "SNAPSHOT_NOT_FOUND",
            C::StaleRef => "STALE_REF",
            C::Timeout => "TIMEOUT",
            C::TreeTooLarge => "TREE_TOO_LARGE",
            C::WindowNotFound => "WINDOW_NOT_FOUND",
            C::HostUnavailable => "HOST_UNAVAILABLE",
            C::ProtocolMismatch => "PROTOCOL_MISMATCH",
            C::VersionMismatch => "VERSION_MISMATCH",
            C::ConcurrencyLimit => "CONCURRENCY_LIMIT",
            C::ResultTooLarge => "RESULT_TOO_LARGE",
            C::ApprovalTimeout => "APPROVAL_TIMEOUT",
            C::StateRootUnsafe => "STATE_ROOT_UNSAFE",
        }
    }
}

impl fmt::Display for DesktopErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
    #[serde(default)]
    pub requires_fresh_snapshot: bool,
    /// Unknown error fields from a newer producer are preserved (CTR-034).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, Value>,
}

impl DesktopError {
    pub fn new(code: DesktopErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.as_str().to_owned(),
            message: message.into(),
            details: None,
            recovery: Some(code.recovery().to_owned()),
            requires_fresh_snapshot: false,
            extra: BTreeMap::new(),
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn fresh_snapshot(mut self) -> Self {
        self.requires_fresh_snapshot = true;
        self
    }

    /// Unknown codes degrade to an internal, non-retryable error while keeping
    /// the original code and fields intact.
    pub fn category(&self) -> ErrorCategory {
        DesktopErrorCode::from_code(&self.code)
            .map(DesktopErrorCode::category)
            .unwrap_or(ErrorCategory::Internal)
    }

    pub fn retryable(&self) -> bool {
        if DesktopErrorCode::from_code(&self.code).is_none() {
            return false;
        }
        matches!(
            self.category(),
            ErrorCategory::Timeout | ErrorCategory::Internal
        ) && !matches!(
            self.code.as_str(),
            "POLICY_DENIED" | "PERM_DENIED" | "ACTION_NOT_SUPPORTED" | "PLATFORM_NOT_SUPPORTED"
        )
    }

    /// Preserve unknown fields by returning a normalized JSON view.
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "details": self.details,
            "recovery": self.recovery,
            "requires_fresh_snapshot": self.requires_fresh_snapshot,
        })
    }
}

impl DesktopErrorCode {
    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "ACTION_FAILED" => Self::ActionFailed,
            "ACTION_NOT_SUPPORTED" => Self::ActionNotSupported,
            "AMBIGUOUS_TARGET" => Self::AmbiguousTarget,
            "APP_NOT_FOUND" => Self::AppNotFound,
            "APP_UNRESPONSIVE" => Self::AppUnresponsive,
            "ELEMENT_NOT_FOUND" => Self::ElementNotFound,
            "INTERNAL" => Self::Internal,
            "INVALID_ARGS" => Self::InvalidArgs,
            "NOTIFICATION_NOT_FOUND" => Self::NotificationNotFound,
            "PERM_DENIED" => Self::PermDenied,
            "PLATFORM_NOT_SUPPORTED" => Self::PlatformNotSupported,
            "POLICY_DENIED" => Self::PolicyDenied,
            "SANDBOX_NOT_FOUND" => Self::SandboxNotFound,
            "SNAPSHOT_NOT_FOUND" => Self::SnapshotNotFound,
            "STALE_REF" => Self::StaleRef,
            "TIMEOUT" => Self::Timeout,
            "TREE_TOO_LARGE" => Self::TreeTooLarge,
            "WINDOW_NOT_FOUND" => Self::WindowNotFound,
            "HOST_UNAVAILABLE" => Self::HostUnavailable,
            "PROTOCOL_MISMATCH" => Self::ProtocolMismatch,
            "VERSION_MISMATCH" => Self::VersionMismatch,
            "CONCURRENCY_LIMIT" => Self::ConcurrencyLimit,
            "RESULT_TOO_LARGE" => Self::ResultTooLarge,
            "APPROVAL_TIMEOUT" => Self::ApprovalTimeout,
            "STATE_ROOT_UNSAFE" => Self::StateRootUnsafe,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_catalog_has_exactly_eighteen_unique_codes() {
        let mut codes: Vec<_> = DesktopErrorCode::UPSTREAM
            .iter()
            .map(|c| c.as_str())
            .collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 18);
        for code in DesktopErrorCode::UPSTREAM {
            assert!(!code.is_grok_extension());
            assert_eq!(DesktopErrorCode::from_code(code.as_str()), Some(code));
        }
    }

    #[test]
    fn grok_extensions_are_separate_from_upstream() {
        assert_eq!(DesktopErrorCode::GROK_EXTENSIONS.len(), 7);
        for code in DesktopErrorCode::GROK_EXTENSIONS {
            assert!(code.is_grok_extension());
            assert!(!DesktopErrorCode::UPSTREAM.contains(&code));
        }
    }

    #[test]
    fn categories_and_retry_rules_match_contract() {
        assert_eq!(
            DesktopErrorCode::PolicyDenied.category(),
            ErrorCategory::Policy
        );
        assert!(DesktopErrorCode::PolicyDenied
            .category()
            .blocks_auto_retry());
        assert_eq!(
            DesktopErrorCode::Timeout.upstream_retry(),
            UpstreamRetry::SafeOnly
        );
        assert_eq!(
            DesktopErrorCode::Internal.upstream_retry(),
            UpstreamRetry::SafeOnlyOnce
        );
        assert_eq!(
            DesktopErrorCode::InvalidArgs.upstream_retry(),
            UpstreamRetry::Never
        );
    }

    #[test]
    fn unknown_error_code_is_internal_and_not_retryable() {
        let err = DesktopError {
            code: "BRAND_NEW".into(),
            message: "m".into(),
            details: Some(json!({"x": 1})),
            recovery: None,
            requires_fresh_snapshot: false,
            extra: BTreeMap::new(),
        };
        assert_eq!(err.category(), ErrorCategory::Internal);
        assert!(!err.retryable());
        assert_eq!(err.to_json()["code"], "BRAND_NEW");
        assert_eq!(err.to_json()["details"]["x"], 1);
    }

    #[test]
    fn fresh_snapshot_flag_survives_serialization() {
        let err = DesktopError::new(DesktopErrorCode::StaleRef, "stale").fresh_snapshot();
        let text = serde_json::to_string(&err).unwrap();
        assert!(text.contains("\"requires_fresh_snapshot\":true"));
    }
}
