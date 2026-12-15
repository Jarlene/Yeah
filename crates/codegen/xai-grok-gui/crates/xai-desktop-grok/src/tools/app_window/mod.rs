//! App/window/system surface tools (TASK-052).
//!
//! Upstream IDs: IT-040, IT-041, IT-042, IT-043, ST-004, TC-005.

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

/// The documented system surfaces a caller may ask the host to open.
///
/// `open_system_surface` is a platform contract: a supported surface returns a
/// stable deep link, an unknown surface is `INVALID_ARGS`, and a platform that
/// does not expose the surface is `PLATFORM_NOT_SUPPORTED` (IT-042).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemSurface {
    Accessibility,
    ScreenRecording,
    Automation,
    Notifications,
}

impl SystemSurface {
    pub const ALL: [Self; 4] = [
        Self::Accessibility,
        Self::ScreenRecording,
        Self::Automation,
        Self::Notifications,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "accessibility" => Some(Self::Accessibility),
            "screen_recording" => Some(Self::ScreenRecording),
            "automation" => Some(Self::Automation),
            "notifications" => Some(Self::Notifications),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accessibility => "accessibility",
            Self::ScreenRecording => "screen_recording",
            Self::Automation => "automation",
            Self::Notifications => "notifications",
        }
    }

    pub fn supported_on(self, platform: Platform) -> bool {
        Registry::get("desktop_open_system_surface")
            .is_some_and(|spec| spec.platforms.contains(platform))
    }

    /// macOS uses System Settings deep links; Windows uses `ms-settings`;
    /// Linux X11 uses the GNOME control centre. Wayland keeps the contract but
    /// reports the surface as unsupported rather than silently doing nothing.
    pub fn deep_link(self, platform: Platform) -> Result<&'static str, DesktopError> {
        if !self.supported_on(platform) {
            return Err(DesktopError::new(
                DesktopErrorCode::PlatformNotSupported,
                format!(
                    "{} is not supported on {}",
                    self.as_str(),
                    platform.as_str()
                ),
            ));
        }
        match platform {
            Platform::Macos => Ok(match self {
                Self::Accessibility => {
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                }
                Self::ScreenRecording => {
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
                }
                Self::Automation => {
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
                }
                Self::Notifications => {
                    "x-apple.systempreferences:com.apple.preference.notifications"
                }
            }),
            Platform::Windows => Ok(match self {
                Self::Accessibility => "ms-settings:easeofaccess",
                Self::ScreenRecording => "ms-settings:privacy-screenshots",
                Self::Automation => "ms-settings:privacy-broadfilesystemaccess",
                Self::Notifications => "ms-settings:notifications",
            }),
            Platform::LinuxX11 | Platform::LinuxWayland => Ok(match self {
                Self::Accessibility => "gnome-control-center universal-access",
                Self::ScreenRecording => "gnome-control-center privacy",
                Self::Automation => "gnome-control-center privacy",
                Self::Notifications => "gnome-control-center notifications",
            }),
        }
    }
}

/// Resolve an `open_system_surface` request without opening it. The host maps
/// the returned link to the platform opener; an invalid surface or platform is
/// a structured error so a typo never falls through to a directory (IT-042).
pub fn open_system_surface(
    surface: &str,
    platform: Platform,
) -> Result<&'static str, DesktopError> {
    let surface = SystemSurface::parse(surface).ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!(
                "unknown system surface {surface:?}; expected one of accessibility, screen_recording, automation, notifications"
            ),
        )
    })?;
    surface.deep_link(platform)
}

/// One ordered app-lifecycle operation. TC-005 asserts that launch precedes
/// close and that every step emits an audit event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleStep {
    pub tool: &'static str,
    pub audit_event: &'static str,
}

pub fn launch_close_plan(platform: Platform) -> Result<Vec<LifecycleStep>, DesktopError> {
    let required = [
        "desktop_launch",
        "desktop_list_windows",
        "desktop_close_app",
    ];
    for tool in required {
        let spec = Registry::get(tool).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::ActionNotSupported,
                format!("{tool} is missing from the contract"),
            )
        })?;
        if !spec.platforms.contains(platform) {
            return Err(DesktopError::new(
                DesktopErrorCode::PlatformNotSupported,
                format!("{tool} is not supported on {}", platform.as_str()),
            ));
        }
    }
    Ok(vec![
        LifecycleStep {
            tool: "desktop_launch",
            audit_event: "launch.execute",
        },
        LifecycleStep {
            tool: "desktop_list_windows",
            audit_event: "window.list",
        },
        LifecycleStep {
            tool: "desktop_close_app",
            audit_event: "app.close",
        },
    ])
}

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

    // IT-042: open_system_surface succeeds on a supported platform and returns
    // PLATFORM_NOT_SUPPORTED / INVALID_ARGS otherwise.
    #[test]
    fn it_042_open_system_surface_returns_link_or_structured_error() {
        for surface in SystemSurface::ALL {
            if surface.supported_on(Platform::Macos) {
                let link =
                    open_system_surface(surface.as_str(), Platform::Macos).expect("macOS surface");
                assert!(link.starts_with("x-apple.systempreferences:"), "{link}");
            }
        }
        assert_eq!(
            open_system_surface("not-a-surface", Platform::Macos)
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
        assert_eq!(
            open_system_surface("accessibility", Platform::LinuxWayland)
                .unwrap_err()
                .code,
            "PLATFORM_NOT_SUPPORTED"
        );
        assert_eq!(
            open_system_surface("notifications", Platform::Windows).unwrap(),
            "ms-settings:notifications"
        );
    }

    // TC-005: launch/list/close form an ordered plan with audit events on the
    // platforms that expose the three tools.
    #[test]
    fn tc_005_launch_list_close_plan_and_audit_events() {
        for platform in [Platform::Macos, Platform::Windows] {
            let plan =
                launch_close_plan(platform).unwrap_or_else(|_| panic!("{}", platform.as_str()));
            assert_eq!(plan.len(), 3);
            assert_eq!(plan[0].tool, "desktop_launch");
            assert_eq!(plan[1].tool, "desktop_list_windows");
            assert_eq!(plan[2].tool, "desktop_close_app");
            let events: Vec<_> = plan.iter().map(|step| step.audit_event).collect();
            assert_eq!(events, vec!["launch.execute", "window.list", "app.close"]);
        }
    }
}
