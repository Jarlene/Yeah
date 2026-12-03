//! Startup self-test used by `status` and `doctor`.

use serde::{Deserialize, Serialize};
use std::fs;
use xai_desktop_core::contract;
use xai_desktop_core::path::create_private_file;
use xai_desktop_core::registry::{Platform, Registry};
use xai_desktop_platform::matrix;
use xai_desktop_platform::traits::{Capability, PlatformBackend};

use crate::state::HostState;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestReport {
    pub ok: bool,
    pub platform: String,
    pub checks: Vec<Check>,
}

impl SelfTestReport {
    pub fn failed(&self) -> Vec<&Check> {
        self.checks.iter().filter(|check| !check.ok).collect()
    }
}

pub fn run(state: &HostState, platform: Platform, backend: &dyn PlatformBackend) -> SelfTestReport {
    let mut checks = Vec::new();

    let contract = contract::validate();
    checks.push(Check {
        name: "contract".into(),
        ok: contract.is_ok(),
        detail: match &contract {
            Ok(report) => format!(
                "{} families / {} tools / {} core",
                report.families, report.tool_names, report.core_tools
            ),
            Err(violations) => format!("{violations:?}"),
        },
    });

    let tool_count = Registry::all().len();
    let core_count = Registry::core().count();
    let unique = Registry.validate_unique();
    checks.push(Check {
        name: "registry".into(),
        ok: tool_count == 70
            && core_count == 15
            && Registry::usable().count() == 66
            && unique.is_ok(),
        detail: format!(
            "{tool_count} tools / {core_count} core / {} usable / {}",
            Registry::usable().count(),
            unique.err().unwrap_or_else(|| "unique".into())
        ),
    });

    checks.push(Check {
        name: "state_root".into(),
        ok: state.verify().is_ok() && probe_writable(state),
        detail: format!("{}", state.root().display()),
    });

    let matrix = matrix::for_platform(platform);
    checks.push(Check {
        name: "platform_matrix".into(),
        ok: matrix.platform == platform
            && matrix.supports(Capability::Observe)
            && (platform == Platform::LinuxWayland || matrix.supports(Capability::Act)),
        detail: format!(
            "{} priority {} min {}",
            matrix.platform.as_str(),
            matrix.priority,
            matrix.min_version
        ),
    });

    checks.push(Check {
        name: "backend".into(),
        ok: backend.platform() == platform,
        detail: backend.variant().to_owned(),
    });

    let versions = crate::version::check_runtime(platform, state.manifest().layout_version);
    checks.push(Check {
        name: "versions".into(),
        ok: versions.is_ok()
            && xai_desktop_core::ENVELOPE_VERSION == "2.7"
            && xai_desktop_core::TOOL_CONTRACT_VERSION == "1.0.0",
        detail: match &versions {
            Ok(()) => format!(
                "layout {} / protocol {} / envelope {} / contract {} / upstream {}",
                state.manifest().layout_version,
                xai_desktop_core::HOST_PROTOCOL_VERSION,
                xai_desktop_core::ENVELOPE_VERSION,
                xai_desktop_core::TOOL_CONTRACT_VERSION,
                crate::state::UPSTREAM_TAG
            ),
            Err(error) => format!("{}: {}", error.code, error.message),
        },
    });

    let ok = checks.iter().all(|check| check.ok);
    SelfTestReport {
        ok,
        platform: platform.as_str().to_owned(),
        checks,
    }
}

fn probe_writable(state: &HostState) -> bool {
    let path = state
        .layout()
        .tmp_dir()
        .join(format!("self-test-{}.json", std::process::id()));
    let result = create_private_file(&path).and_then(|_| {
        fs::write(&path, b"{}").map_err(|err| {
            xai_desktop_core::error::DesktopError::new(
                xai_desktop_core::error::DesktopErrorCode::StateRootUnsafe,
                err.to_string(),
            )
        })
    });
    let _ = fs::remove_file(&path);
    result.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use xai_desktop_platform::backends::InMemoryBackend;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "xai-desktop-selftest-{tag}-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ))
    }

    #[test]
    fn healthy_macos_host_passes_every_check() {
        let root = temp_root("ok");
        let _ = fs::remove_dir_all(&root);
        let state = HostState::open(&root).unwrap();
        let backend = InMemoryBackend::new(Platform::Macos);
        let report = run(&state, Platform::Macos, &backend);
        assert!(report.ok, "{:?}", report.failed());
        assert_eq!(report.checks.len(), 6);
        assert!(report.checks.iter().all(|check| check.ok));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wayland_is_observe_only_but_healthy() {
        let root = temp_root("wayland");
        let _ = fs::remove_dir_all(&root);
        let state = HostState::open(&root).unwrap();
        let backend = InMemoryBackend::new(Platform::LinuxWayland);
        let report = run(&state, Platform::LinuxWayland, &backend);
        assert!(report.ok);
        let matrix_check = report
            .checks
            .iter()
            .find(|c| c.name == "platform_matrix")
            .unwrap();
        assert!(matrix_check.detail.contains("linux_wayland"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backend_platform_mismatch_fails_the_backend_check() {
        let root = temp_root("mismatch");
        let _ = fs::remove_dir_all(&root);
        let state = HostState::open(&root).unwrap();
        let backend = InMemoryBackend::new(Platform::Windows);
        let report = run(&state, Platform::Macos, &backend);
        assert!(!report.ok);
        let failed: Vec<_> = report.failed().iter().map(|c| c.name.as_str()).collect();
        assert!(failed.contains(&"backend"));
        let _ = fs::remove_dir_all(&root);
    }
}
