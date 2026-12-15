//! Structured action errors and the fail-closed retry gate.

use xai_desktop_platform::traits::PlatformError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionError {
    pub code: &'static str,
    pub message: String,
    pub recovery: &'static str,
    pub requires_fresh_snapshot: bool,
    pub retry_allowed: bool,
}

pub fn classify(error: &PlatformError) -> ActionError {
    match error {
        PlatformError::PermissionDenied(reason) => ActionError {
            code: "PERM_DENIED",
            message: (*reason).to_owned(),
            recovery: "grant Accessibility and Screen Recording to the launching app",
            requires_fresh_snapshot: false,
            retry_allowed: false,
        },
        PlatformError::NotSupported(reason) => ActionError {
            code: "ACTION_NOT_SUPPORTED",
            message: (*reason).to_owned(),
            recovery: "use a supported semantic action on this platform",
            requires_fresh_snapshot: false,
            retry_allowed: false,
        },
        PlatformError::AppNotFound(app) => ActionError {
            code: "APP_NOT_FOUND",
            message: app.clone(),
            recovery: "launch the app first and list windows again",
            requires_fresh_snapshot: false,
            retry_allowed: false,
        },
        PlatformError::WindowNotFound(window) => ActionError {
            code: "WINDOW_NOT_FOUND",
            message: window.clone(),
            recovery: "take a fresh snapshot and use an existing window id",
            requires_fresh_snapshot: true,
            retry_allowed: false,
        },
        PlatformError::ElementNotFound(reference) => ActionError {
            code: "ELEMENT_NOT_FOUND",
            message: reference.clone(),
            recovery: "take a fresh snapshot before retrying the action",
            requires_fresh_snapshot: true,
            retry_allowed: false,
        },
        PlatformError::Unresponsive(app) => ActionError {
            code: "APP_UNRESPONSIVE",
            message: app.clone(),
            recovery: "wait for the app to become responsive",
            requires_fresh_snapshot: false,
            retry_allowed: false,
        },
        PlatformError::Timeout(what) => ActionError {
            code: "TIMEOUT",
            message: (*what).to_owned(),
            recovery: "retry only after re-observing the target",
            requires_fresh_snapshot: true,
            retry_allowed: false,
        },
        PlatformError::Internal(detail) => ActionError {
            code: "INTERNAL",
            message: detail.clone(),
            recovery: "inspect the host log and retry with a fresh session",
            requires_fresh_snapshot: false,
            retry_allowed: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RT-002: a non-safe action error is never retried automatically.
    #[test]
    fn rt_002_action_errors_never_retry_automatically() {
        for error in [
            PlatformError::PermissionDenied("denied"),
            PlatformError::ElementNotFound("stale".into()),
            PlatformError::Timeout("observe"),
            PlatformError::Unresponsive("TextEdit".into()),
        ] {
            assert!(!classify(&error).retry_allowed, "{error:?}");
        }
    }

    // IT-023: every failure has a stable code, message and recovery.
    #[test]
    fn it_023_action_error_is_structured() {
        let classified = classify(&PlatformError::Internal("boom".into()));
        assert_eq!(classified.code, "INTERNAL");
        assert!(classified.message.contains("boom"));
        assert!(!classified.recovery.is_empty());
    }

    // IT-024: stale elements demand a fresh snapshot and are bounded.
    #[test]
    fn it_024_stale_element_requires_a_fresh_snapshot() {
        let classified = classify(&PlatformError::ElementNotFound("@s:e1".into()));
        assert_eq!(classified.code, "ELEMENT_NOT_FOUND");
        assert!(classified.requires_fresh_snapshot);
        assert!(classified.recovery.contains("fresh snapshot"));
    }
}
