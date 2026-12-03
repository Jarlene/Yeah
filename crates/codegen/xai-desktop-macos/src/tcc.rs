//! TCC state model shared by the permission and guidance surfaces.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionState {
    Granted,
    Denied,
    Unknown,
}

impl PermissionState {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "granted" | "allowed" | "authorized" => PermissionState::Granted,
            "denied" | "restricted" => PermissionState::Denied,
            _ => PermissionState::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PermissionState::Granted => "granted",
            PermissionState::Denied => "denied",
            PermissionState::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionStatus {
    pub state: PermissionState,
    pub suggestion: Option<String>,
}

impl PermissionStatus {
    pub fn from_value(value: Option<&Value>) -> Self {
        let state = value
            .and_then(|value| value.get("state"))
            .and_then(Value::as_str)
            .map(PermissionState::parse)
            .unwrap_or(PermissionState::Unknown);
        let suggestion = value
            .and_then(|value| value.get("suggestion"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Self { state, suggestion }
    }

    pub fn require(
        &self,
        scope: &'static str,
    ) -> Result<(), xai_desktop_platform::traits::PlatformError> {
        if self.state == PermissionState::Granted {
            Ok(())
        } else {
            Err(xai_desktop_platform::traits::PlatformError::PermissionDenied(scope))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tcc_states() {
        let granted = serde_json::json!({"state": "granted"});
        let denied = serde_json::json!({"state": "denied", "suggestion": "open settings"});
        assert_eq!(
            PermissionStatus::from_value(Some(&granted)).state,
            PermissionState::Granted
        );
        assert_eq!(
            PermissionStatus::from_value(Some(&denied))
                .suggestion
                .as_deref(),
            Some("open settings")
        );
        assert_eq!(
            PermissionStatus::from_value(None).state,
            PermissionState::Unknown
        );
    }
}
