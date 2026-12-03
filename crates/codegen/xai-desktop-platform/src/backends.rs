//! In-memory platform backends used for contract and integration tests.

use crate::matrix::{self, CapabilityMatrix};
use crate::traits::{
    ActResult, AppInfo, Capability, Observation, PlatformBackend, PlatformError, Screenshot,
    SemanticAction, WindowInfo,
};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use xai_desktop_core::registry::Platform;
use xai_desktop_core::session::RefEntry;

#[derive(Default)]
struct BackendState {
    apps: Vec<AppInfo>,
    windows: Vec<WindowInfo>,
    clipboard: String,
    acts: usize,
    screenshots: usize,
    launches: usize,
}

pub struct InMemoryBackend {
    matrix: CapabilityMatrix,
    state: Mutex<BackendState>,
}

impl InMemoryBackend {
    pub fn new(platform: Platform) -> Self {
        let mut state = BackendState::default();
        state.apps.push(AppInfo {
            name: "TextEdit".into(),
            bundle_id: Some("com.apple.TextEdit".into()),
            pid: 100,
        });
        state.windows.push(WindowInfo {
            window_id: "win-1".into(),
            app: "TextEdit".into(),
            title: "Untitled".into(),
        });
        state.clipboard = "seed".into();
        Self {
            matrix: matrix::for_platform(platform),
            state: Mutex::new(state),
        }
    }

    pub fn matrix(&self) -> &CapabilityMatrix {
        &self.matrix
    }

    pub fn act_count(&self) -> usize {
        self.state.lock().unwrap().acts
    }

    fn require(&self, cap: Capability, what: &'static str) -> Result<(), PlatformError> {
        if self.matrix.supports(cap) {
            Ok(())
        } else {
            Err(PlatformError::NotSupported(what))
        }
    }
}

impl PlatformBackend for InMemoryBackend {
    fn platform(&self) -> Platform {
        self.matrix.platform
    }

    fn variant(&self) -> &'static str {
        match self.matrix.platform {
            Platform::Macos => "macos-ax",
            Platform::Windows => "windows-uia",
            Platform::LinuxX11 => "linux-atspi-x11",
            Platform::LinuxWayland => "linux-observe-only",
        }
    }

    fn observe(
        &self,
        app: Option<&str>,
        window_id: Option<&str>,
    ) -> Result<Observation, PlatformError> {
        self.require(Capability::Observe, "observe")?;
        let state = self.state.lock().unwrap();
        if let Some(app) = app {
            if !state.apps.iter().any(|candidate| candidate.name == app) {
                return Err(PlatformError::AppNotFound(app.to_owned()));
            }
        }
        if let Some(window_id) = window_id {
            if !state
                .windows
                .iter()
                .any(|candidate| candidate.window_id == window_id)
            {
                return Err(PlatformError::WindowNotFound(window_id.to_owned()));
            }
        }
        let refs = vec![
            (
                "ref-save".to_owned(),
                RefEntry {
                    element_index: 1,
                    role: "button".into(),
                    name: "Save".into(),
                    bounds: [10, 20, 80, 24],
                    states: vec!["enabled".into()],
                    identity_unproven: false,
                },
            ),
            (
                "ref-title".to_owned(),
                RefEntry {
                    element_index: 2,
                    role: "text_field".into(),
                    name: "Title".into(),
                    bounds: [10, 60, 240, 24],
                    states: vec!["enabled".into(), "editable".into()],
                    identity_unproven: false,
                },
            ),
        ];
        Ok(Observation {
            snapshot_id: "snap-fake".into(),
            refs,
            complete: true,
        })
    }

    fn act(&self, action: &SemanticAction) -> Result<ActResult, PlatformError> {
        self.require(Capability::Act, "action")?;
        match action {
            SemanticAction::FocusWindow { window_id } => {
                let state = self.state.lock().unwrap();
                if !state
                    .windows
                    .iter()
                    .any(|candidate| &candidate.window_id == window_id)
                {
                    return Err(PlatformError::WindowNotFound(window_id.clone()));
                }
            }
            SemanticAction::Click { app, window_id } => {
                let state = self.state.lock().unwrap();
                if !state.apps.iter().any(|candidate| &candidate.name == app) {
                    return Err(PlatformError::AppNotFound(app.clone()));
                }
                if !state
                    .windows
                    .iter()
                    .any(|candidate| &candidate.window_id == window_id)
                {
                    return Err(PlatformError::WindowNotFound(window_id.clone()));
                }
            }
            SemanticAction::SetValue { app, .. } => {
                let state = self.state.lock().unwrap();
                if !state.apps.iter().any(|candidate| &candidate.name == app) {
                    return Err(PlatformError::AppNotFound(app.clone()));
                }
            }
            SemanticAction::FocusElement { app, .. } => {
                if let Some(app) = app {
                    let state = self.state.lock().unwrap();
                    if !state.apps.iter().any(|candidate| &candidate.name == app) {
                        return Err(PlatformError::AppNotFound(app.clone()));
                    }
                }
            }
            SemanticAction::Select { .. }
            | SemanticAction::Toggle { .. }
            | SemanticAction::ScrollTo { .. }
            | SemanticAction::Scroll { .. }
            | SemanticAction::Type { .. }
            | SemanticAction::Press { .. } => {}
        }
        let mut state = self.state.lock().unwrap();
        state.acts += 1;
        Ok(ActResult {
            delivered: true,
            verified: true,
            evidence: Some("in-memory".into()),
        })
    }

    fn screenshot(&self, artifact_path: Option<&str>) -> Result<Screenshot, PlatformError> {
        self.require(Capability::Screenshot, "screenshot")?;
        let mut state = self.state.lock().unwrap();
        state.screenshots += 1;
        let mut hasher = Sha256::new();
        hasher.update(b"fake-png-bytes");
        Ok(Screenshot {
            width: 1280,
            height: 800,
            png_sha256: format!("{:x}", hasher.finalize()),
            artifact_path: artifact_path.map(str::to_owned),
        })
    }

    fn launch(&self, app: &str) -> Result<AppInfo, PlatformError> {
        self.require(Capability::Launch, "launch")?;
        if app == "Missing" {
            return Err(PlatformError::AppNotFound(app.to_owned()));
        }
        let mut state = self.state.lock().unwrap();
        state.launches += 1;
        if let Some(found) = state.apps.iter().find(|candidate| candidate.name == app) {
            return Ok(found.clone());
        }
        let info = AppInfo {
            name: app.to_owned(),
            bundle_id: None,
            pid: 200 + state.launches as u32,
        };
        state.apps.push(info.clone());
        Ok(info)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, PlatformError> {
        self.require(Capability::Observe, "list_windows")?;
        Ok(self.state.lock().unwrap().windows.clone())
    }

    fn clipboard_get(&self) -> Result<String, PlatformError> {
        self.require(Capability::Clipboard, "clipboard_get")?;
        Ok(self.state.lock().unwrap().clipboard.clone())
    }

    fn clipboard_set(&self, value: &str) -> Result<(), PlatformError> {
        self.require(Capability::Clipboard, "clipboard_set")?;
        self.state.lock().unwrap().clipboard = value.to_owned();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_backend_round_trips_actions_and_clipboard() {
        let backend = InMemoryBackend::new(Platform::Macos);
        let observation = backend.observe(Some("TextEdit"), Some("win-1")).unwrap();
        assert_eq!(observation.refs.len(), 2);
        let result = backend
            .act(&SemanticAction::Click {
                app: "TextEdit".into(),
                window_id: "win-1".into(),
            })
            .unwrap();
        assert!(result.delivered && result.verified);
        assert_eq!(backend.act_count(), 1);
        backend.clipboard_set("hello").unwrap();
        assert_eq!(backend.clipboard_get().unwrap(), "hello");
        assert!(backend.launch("Terminal").is_ok());
        assert!(!backend.list_windows().unwrap().is_empty());
    }

    #[test]
    fn wayland_backend_rejects_control_but_allows_observation() {
        let backend = InMemoryBackend::new(Platform::LinuxWayland);
        assert!(backend.observe(None, None).is_ok());
        assert!(backend.screenshot(None).is_ok());
        assert!(matches!(
            backend.act(&SemanticAction::Press {
                key: "Return".into()
            }),
            Err(PlatformError::NotSupported(_))
        ));
        assert!(matches!(
            backend.launch("TextEdit"),
            Err(PlatformError::NotSupported(_))
        ));
        assert!(matches!(
            backend.clipboard_get(),
            Err(PlatformError::NotSupported(_))
        ));
    }

    #[test]
    fn unknown_app_and_window_are_reported() {
        let backend = InMemoryBackend::new(Platform::Macos);
        assert!(matches!(
            backend.observe(Some("Nope"), None),
            Err(PlatformError::AppNotFound(_))
        ));
        assert!(matches!(
            backend.observe(None, Some("win-404")),
            Err(PlatformError::WindowNotFound(_))
        ));
    }

    #[test]
    fn screenshot_hash_is_stable() {
        let backend = InMemoryBackend::new(Platform::Macos);
        let a = backend.screenshot(None).unwrap();
        let b = backend.screenshot(None).unwrap();
        assert_eq!(a.png_sha256, b.png_sha256);
        assert_eq!(a.png_sha256.len(), 64);
    }
}
