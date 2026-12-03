//! System Settings deep links used by permission guidance.

use xai_desktop_platform::traits::PlatformError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Accessibility,
    ScreenRecording,
    Automation,
    Notifications,
}

impl Surface {
    pub fn url(self) -> &'static str {
        match self {
            Surface::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Surface::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            Surface::Automation => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
            }
            Surface::Notifications => {
                "x-apple.systempreferences:com.apple.preference.notifications"
            }
        }
    }

    pub fn open(self) -> Result<(), PlatformError> {
        let status = std::process::Command::new("open")
            .arg(self.url())
            .status()
            .map_err(|error| PlatformError::Internal(format!("open settings: {error}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(PlatformError::Internal(
                "System Settings did not open".to_owned(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-132: every system surface has a stable, documented deep link.
    #[test]
    fn it_132_system_surfaces_have_stable_links() {
        for surface in [
            Surface::Accessibility,
            Surface::ScreenRecording,
            Surface::Automation,
            Surface::Notifications,
        ] {
            assert!(surface.url().starts_with("x-apple.systempreferences:"));
        }
    }
}
