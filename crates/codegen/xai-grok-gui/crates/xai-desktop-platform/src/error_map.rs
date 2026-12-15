//! Platform error to desktop error mapping.

use crate::traits::PlatformError;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

pub fn map(error: &PlatformError) -> DesktopError {
    match error {
        PlatformError::NotSupported(what) => {
            DesktopError::new(DesktopErrorCode::ActionNotSupported, *what)
        }
        PlatformError::PermissionDenied(what) => {
            DesktopError::new(DesktopErrorCode::PermDenied, *what)
        }
        PlatformError::AppNotFound(app) => DesktopError::new(
            DesktopErrorCode::AppNotFound,
            format!("app not found: {app}"),
        ),
        PlatformError::WindowNotFound(window) => DesktopError::new(
            DesktopErrorCode::WindowNotFound,
            format!("window not found: {window}"),
        ),
        PlatformError::ElementNotFound(element) => DesktopError::new(
            DesktopErrorCode::ElementNotFound,
            format!("element not found: {element}"),
        ),
        PlatformError::Unresponsive(app) => DesktopError::new(
            DesktopErrorCode::AppUnresponsive,
            format!("app unresponsive: {app}"),
        ),
        PlatformError::Timeout(kind) => {
            DesktopError::new(DesktopErrorCode::Timeout, format!("timed out: {kind}"))
                .with_details(serde_json::json!({"kind": kind}))
        }
        PlatformError::Internal(message) => {
            DesktopError::new(DesktopErrorCode::Internal, message.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_maps_to_a_stable_code() {
        let cases = [
            (
                PlatformError::NotSupported("wayland"),
                "ACTION_NOT_SUPPORTED",
            ),
            (PlatformError::PermissionDenied("tcc"), "PERM_DENIED"),
            (PlatformError::AppNotFound("x".into()), "APP_NOT_FOUND"),
            (
                PlatformError::WindowNotFound("w".into()),
                "WINDOW_NOT_FOUND",
            ),
            (
                PlatformError::ElementNotFound("e".into()),
                "ELEMENT_NOT_FOUND",
            ),
            (PlatformError::Unresponsive("a".into()), "APP_UNRESPONSIVE"),
            (PlatformError::Timeout("observe"), "TIMEOUT"),
            (PlatformError::Internal("boom".into()), "INTERNAL"),
        ];
        for (error, code) in cases {
            assert_eq!(map(&error).code, code);
        }
    }
}
