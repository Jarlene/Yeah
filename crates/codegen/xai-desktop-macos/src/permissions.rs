//! Permission report from the vendored helper.

use serde_json::Value;
use xai_desktop_platform::traits::PlatformError;

use crate::helper::Helper;
use crate::tcc::{PermissionState, PermissionStatus};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionReport {
    pub accessibility: PermissionStatus,
    pub screen_recording: PermissionStatus,
    pub automation: PermissionStatus,
}

impl PermissionReport {
    pub fn from_data(data: &Value) -> Self {
        Self {
            accessibility: PermissionStatus::from_value(data.get("accessibility")),
            screen_recording: PermissionStatus::from_value(data.get("screen_recording")),
            automation: PermissionStatus::from_value(data.get("automation")),
        }
    }

    pub fn ready_for_observe_act(&self) -> bool {
        self.accessibility.state == PermissionState::Granted
            && self.screen_recording.state == PermissionState::Granted
    }

    pub fn require_accessibility(&self) -> Result<(), PlatformError> {
        self.accessibility
            .require("Accessibility permission is required for observe/act")
    }

    pub fn require_screen_recording(&self) -> Result<(), PlatformError> {
        self.screen_recording
            .require("Screen Recording permission is required for screenshot")
    }
}

pub fn query() -> Result<PermissionReport, PlatformError> {
    let data = Helper::default().data(&["permissions"], None)?;
    Ok(PermissionReport::from_data(&data))
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-003: the status self-check is real and reports platform/privacy data.
    #[test]
    fn it_003_status_self_check_is_real() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let data = Helper::default().data(&["status"], None).expect("status");
        assert_eq!(data["platform"], "macos");
        assert!(data["version"].as_str().is_some());
        assert!(data["state_root"].as_str().is_some());
        assert_eq!(data["state_root_privacy"]["ok"], true);
    }

    // IT-080: a missing OS permission produces PERM_DENIED plus guidance.
    #[test]
    fn it_080_permission_report_and_guidance() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let report = query().expect("permissions");
        eprintln!(
            "IT-080 accessibility={} screen_recording={} automation={}",
            report.accessibility.state.as_str(),
            report.screen_recording.state.as_str(),
            report.automation.state.as_str()
        );
        if !report.ready_for_observe_act() {
            let error = report.require_accessibility().unwrap_err();
            assert!(matches!(error, PlatformError::PermissionDenied(_)));
            assert!(
                report.accessibility.suggestion.is_some(),
                "denial must carry guidance"
            );
        }
    }

    // IT-162: guidance names the responsible launching application.
    #[test]
    fn it_162_guidance_names_the_responsible_app() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let report = query().expect("permissions");
        let suggestion = report
            .accessibility
            .suggestion
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            suggestion.contains("app that launches")
                || suggestion.contains("terminal")
                || suggestion.contains("codex"),
            "unexpected guidance: {suggestion}"
        );
    }
}
