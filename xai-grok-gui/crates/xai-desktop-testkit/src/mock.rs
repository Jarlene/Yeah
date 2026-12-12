//! Fault-injecting platform backend.

use std::sync::Mutex;
use xai_desktop_core::registry::Platform;
use xai_desktop_platform::backends::InMemoryBackend;
use xai_desktop_platform::traits::{
    ActResult, AppInfo, Observation, PlatformBackend, PlatformError, Screenshot, SemanticAction,
    WindowInfo,
};

/// CTR-203: the fault catalogue frozen in the interface design (§14).
///
/// The eight classes cover the seven failure families required by the card:
/// timeout, permission, platform, oversized tree/message, stale ref, host
/// crash and slow dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Timeout { after_ms: u64 },
    PermissionDenied,
    PlatformUnsupported,
    TreeTooLarge { bytes: u64 },
    StaleRef,
    HostCrash,
    MessageTooLarge,
    Slow { delay_ms: u64 },
}

impl Fault {
    pub const ALL: [Fault; 8] = [
        Fault::Timeout { after_ms: 10 },
        Fault::PermissionDenied,
        Fault::PlatformUnsupported,
        Fault::TreeTooLarge {
            bytes: 2 * 1024 * 1024,
        },
        Fault::StaleRef,
        Fault::HostCrash,
        Fault::MessageTooLarge,
        Fault::Slow { delay_ms: 1 },
    ];

    pub fn class(self) -> &'static str {
        match self {
            Fault::Timeout { .. } => "timeout",
            Fault::PermissionDenied => "permission_denied",
            Fault::PlatformUnsupported => "platform_unsupported",
            Fault::TreeTooLarge { .. } => "tree_too_large",
            Fault::StaleRef => "stale_ref",
            Fault::HostCrash => "host_crash",
            Fault::MessageTooLarge => "message_too_large",
            Fault::Slow { .. } => "slow",
        }
    }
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
            Some(Fault::Timeout { .. }) => Err(PlatformError::Timeout("injected timeout")),
            Some(Fault::PermissionDenied) => {
                Err(PlatformError::PermissionDenied("injected denial"))
            }
            Some(Fault::PlatformUnsupported) => {
                Err(PlatformError::NotSupported("injected unsupported"))
            }
            Some(Fault::TreeTooLarge { bytes }) => Err(PlatformError::Internal(format!(
                "injected TREE_TOO_LARGE ({bytes} bytes)"
            ))),
            Some(Fault::StaleRef) => {
                Err(PlatformError::ElementNotFound("injected stale ref".into()))
            }
            Some(Fault::HostCrash) => Err(PlatformError::Internal("injected host crash".into())),
            Some(Fault::MessageTooLarge) => {
                Err(PlatformError::Internal("injected MESSAGE_TOO_LARGE".into()))
            }
            Some(Fault::Slow { delay_ms }) => {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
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
        mock.inject(Fault::Timeout { after_ms: 10 });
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
        mock.inject(Fault::PlatformUnsupported);
        assert!(mock.observe(None, None).is_err());
        assert!(matches!(
            mock.act(&SemanticAction::Press { key: "a".into() }),
            Err(PlatformError::NotSupported(_))
        ));
    }

    // CTR-203: every frozen fault class is injectable and observable.
    #[test]
    fn ctr_203_fault_catalogue_covers_all_classes() {
        let classes: Vec<_> = Fault::ALL.iter().map(|fault| fault.class()).collect();
        assert_eq!(classes.len(), 8);
        assert_eq!(
            classes
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            8
        );
        for fault in Fault::ALL {
            let mock = MockPlatform::new(Platform::Macos);
            mock.inject(fault);
            let result = mock.observe(None, None);
            if matches!(fault, Fault::Slow { .. }) {
                assert!(result.is_ok(), "slow is a delay, not a failure");
            } else {
                assert!(result.is_err(), "{} must fail", fault.class());
            }
        }
    }
}
