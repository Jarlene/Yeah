//! Application lifecycle: launch, observe running state and terminate.

use std::time::Duration;

use xai_desktop_platform::traits::{AppInfo, PlatformError};

use crate::apps;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

pub fn launch(app: &str) -> Result<AppInfo, PlatformError> {
    apps::launch(app, DEFAULT_TIMEOUT)
}

pub fn running(app: &str) -> Result<Option<AppInfo>, PlatformError> {
    Ok(apps::find(app)?.map(|found| found.to_app_info()))
}

pub fn terminate(app: &str) -> Result<(), PlatformError> {
    let Some(found) = apps::find(app)? else {
        return Err(PlatformError::AppNotFound(app.to_owned()));
    };
    apps::terminate(found.pid, DEFAULT_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-010: lifecycle launch/running/terminate is a real round-trip.
    #[test]
    fn it_010_lifecycle_round_trip() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let already_running = running("TextEdit").expect("running").is_some();
        let app = launch("TextEdit").expect("launch TextEdit");
        assert_eq!(app.bundle_id.as_deref(), Some("com.apple.TextEdit"));
        assert!(running("TextEdit").expect("running").is_some());
        if !already_running {
            terminate("TextEdit").expect("terminate TextEdit");
            assert!(running("TextEdit").expect("running").is_none());
        }
    }

    #[test]
    fn missing_app_has_a_structured_error() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let error = launch("../definitely-not-an-app").unwrap_err();
        assert!(matches!(error, PlatformError::AppNotFound(_)));
    }
}
