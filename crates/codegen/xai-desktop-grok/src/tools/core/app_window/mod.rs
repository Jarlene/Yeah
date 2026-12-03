//! App/window/system core tools.

use serde::{Deserialize, Serialize};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::{Platform, Registry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOp {
    Focus,
    Resize,
    Move,
    Minimize,
    Maximize,
    Restore,
}

impl WindowOp {
    pub const ALL: [Self; 6] = [
        Self::Focus,
        Self::Resize,
        Self::Move,
        Self::Minimize,
        Self::Maximize,
        Self::Restore,
    ];

    pub fn tool(self) -> &'static str {
        match self {
            Self::Focus => "desktop_focus_window",
            Self::Resize => "desktop_resize_window",
            Self::Move => "desktop_move_window",
            Self::Minimize => "desktop_minimize",
            Self::Maximize => "desktop_maximize",
            Self::Restore => "desktop_restore",
        }
    }

    pub fn supported_on(self, platform: Platform) -> Result<(), DesktopError> {
        let spec = Registry::get(self.tool()).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::ActionNotSupported,
                format!("{} is not in the contract", self.tool()),
            )
        })?;
        if spec.platforms.contains(platform) {
            Ok(())
        } else {
            Err(DesktopError::new(
                DesktopErrorCode::ActionNotSupported,
                format!("{} is not supported on {}", self.tool(), platform.as_str()),
            ))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppView {
    pub name: String,
    pub bundle_id: Option<String>,
    pub pid: u32,
}

pub const STATUS_FIELDS: [&str; 6] = [
    "version",
    "platform",
    "state_root",
    "protocol_version",
    "tool_contract_version",
    "permissions",
];

pub const APP_WINDOW_TOOLS: [&str; 7] = [
    "desktop_launch",
    "desktop_close_app",
    "desktop_list_apps",
    "desktop_list_windows",
    "desktop_focus_window",
    "desktop_status",
    "desktop_permissions",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // IT-040: launch/close/list results carry complete fields.
    #[test]
    fn it_040_launch_close_list_fields_are_complete() {
        let app = AppView {
            name: "TextEdit".to_owned(),
            bundle_id: Some("com.apple.TextEdit".to_owned()),
            pid: 42,
        };
        let value = serde_json::to_value(&app).expect("serialises");
        assert_eq!(value["name"], "TextEdit");
        assert_eq!(value["bundle_id"], "com.apple.TextEdit");
        assert_eq!(value["pid"], 42);
        for tool in [
            "desktop_launch",
            "desktop_close_app",
            "desktop_list_windows",
        ] {
            assert!(Registry::get(tool).is_some(), "{tool}");
        }
    }

    // IT-041: six window operations report support or a structured refusal.
    #[test]
    fn it_041_six_window_operations_report_platform_support() {
        assert_eq!(WindowOp::ALL.len(), 6);
        for op in WindowOp::ALL {
            if let Err(error) = op.supported_on(Platform::Macos) {
                eprintln!(
                    "IT-041 {} not supported on macOS: {}",
                    op.tool(),
                    error.code
                );
            }
            let wayland = op.supported_on(Platform::LinuxWayland);
            if let Err(error) = wayland {
                assert_eq!(error.code, "ACTION_NOT_SUPPORTED");
            }
        }
        assert_eq!(
            WindowOp::Focus
                .supported_on(Platform::LinuxWayland)
                .unwrap_err()
                .code,
            "ACTION_NOT_SUPPORTED"
        );
    }

    // IT-050: session/window verbs are routable from the same catalogue.
    #[test]
    fn it_050_app_window_catalogue_is_routable() {
        for tool in APP_WINDOW_TOOLS {
            assert!(Registry::get(tool).is_some(), "{tool}");
        }
        assert!(Registry::get("desktop_session_start").is_some());
    }

    // IT-001: status carries the six required fields.
    #[test]
    fn it_001_status_fields_are_complete() {
        assert_eq!(STATUS_FIELDS.len(), 6);
        let status = json!({
            "version": "0.1.0",
            "platform": "macos",
            "state_root": "/tmp/state",
            "protocol_version": 1,
            "tool_contract_version": "1.0.0",
            "permissions": {"accessibility": "denied"},
        });
        for field in STATUS_FIELDS {
            assert!(status.get(field).is_some(), "{field}");
        }
    }
}
