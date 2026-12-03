//! Fault-injecting platform backend.

use std::sync::Mutex;
use xai_desktop_core::registry::Platform;
use xai_desktop_platform::backends::InMemoryBackend;
use xai_desktop_platform::traits::{
    ActResult, AppInfo, Observation, PlatformBackend, PlatformError, Screenshot, SemanticAction,
    WindowInfo,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Timeout,
    ActionFailed,
    PermissionDenied,
    AppUnresponsive,
    NotSupported,
    Delay(u64),
}

pub struct MockPlatform {
    inner: InMemoryBackend,
    faults: Mutex<Vec<Fault>>,
    calls: Mutex<Vec<&'static str>>,
}

impl MockPlatform {
    pub fn new(platform: Platform) -> Self {
        Self {
            inner: InMemoryBackend::new(platform),
            faults: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn inject(&self, fault: Fault) {
        self.faults.lock().unwrap().push(fault);
    }

    pub fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn note(&self, call: &'static str) -> Result<(), PlatformError> {
        self.calls.lock().unwrap().push(call);
        let fault = {
            let mut faults = self.faults.lock().unwrap();
            if faults.is_empty() {
                None
            } else {
                Some(faults.remove(0))
            }
        };
        match fault {
            None => Ok(()),
            Some(Fault::Timeout) => Err(PlatformError::Timeout("injected timeout")),
            Some(Fault::ActionFailed) => {
                Err(PlatformError::Internal("injected action failure".into()))
            }
            Some(Fault::PermissionDenied) => {
                Err(PlatformError::PermissionDenied("injected denial"))
            }
            Some(Fault::AppUnresponsive) => Err(PlatformError::Unresponsive(
                "injected unresponsive app".into(),
            )),
            Some(Fault::NotSupported) => Err(PlatformError::NotSupported("injected unsupported")),
            Some(Fault::Delay(ms)) => {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                Ok(())
            }
        }
    }
}

impl PlatformBackend for MockPlatform {
    fn platform(&self) -> Platform {
        self.inner.platform()
    }

    fn variant(&self) -> &'static str {
        "mock"
    }

    fn observe(
        &self,
        app: Option<&str>,
        window_id: Option<&str>,
    ) -> Result<Observation, PlatformError> {
        self.note("observe")?;
        self.inner.observe(app, window_id)
    }

    fn act(&self, action: &SemanticAction) -> Result<ActResult, PlatformError> {
        self.note("act")?;
        self.inner.act(action)
    }

    fn screenshot(&self, artifact_path: Option<&str>) -> Result<Screenshot, PlatformError> {
        self.note("screenshot")?;
        self.inner.screenshot(artifact_path)
    }

    fn launch(&self, app: &str) -> Result<AppInfo, PlatformError> {
        self.note("launch")?;
        self.inner.launch(app)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, PlatformError> {
        self.note("list_windows")?;
        self.inner.list_windows()
    }

    fn clipboard_get(&self) -> Result<String, PlatformError> {
        self.note("clipboard_get")?;
        self.inner.clipboard_get()
    }

    fn clipboard_set(&self, value: &str) -> Result<(), PlatformError> {
        self.note("clipboard_set")?;
        self.inner.clipboard_set(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_are_consumed_in_order() {
        let mock = MockPlatform::new(Platform::Macos);
        mock.inject(Fault::Timeout);
        mock.inject(Fault::PermissionDenied);
        assert!(matches!(
            mock.observe(None, None),
            Err(PlatformError::Timeout(_))
        ));
        assert!(matches!(
            mock.observe(None, None),
            Err(PlatformError::PermissionDenied(_))
        ));
        assert!(mock.observe(None, None).is_ok());
        assert_eq!(mock.calls(), vec!["observe", "observe", "observe"]);
    }

    #[test]
    fn fault_injection_does_not_change_platform_matrix() {
        let mock = MockPlatform::new(Platform::LinuxWayland);
        mock.inject(Fault::NotSupported);
        assert!(mock.observe(None, None).is_err());
        assert!(matches!(
            mock.act(&SemanticAction::Press { key: "a".into() }),
            Err(PlatformError::NotSupported(_))
        ));
    }
}
