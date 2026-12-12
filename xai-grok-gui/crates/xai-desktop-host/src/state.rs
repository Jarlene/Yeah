//! State-root bootstrap and manifest.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::path::{create_private_file, StateLayout};

pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const UPSTREAM_TAG: &str = "v1.4.0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub layout_version: u32,
    pub host_version: String,
    pub pid: u32,
    pub created_at_ms: u64,
}

pub struct HostState {
    layout: StateLayout,
    manifest: Manifest,
    started_at_ms: u64,
    invocations: u64,
}

impl HostState {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, DesktopError> {
        let layout = StateLayout::new(root);
        layout.ensure()?;
        let manifest = Manifest {
            layout_version: xai_desktop_core::STATE_LAYOUT_VERSION,
            host_version: HOST_VERSION.to_owned(),
            pid: std::process::id(),
            created_at_ms: now_ms(),
        };
        let state = Self {
            layout,
            manifest,
            started_at_ms: now_ms(),
            invocations: 0,
        };
        state.write_manifest()?;
        Ok(state)
    }

    pub fn layout(&self) -> &StateLayout {
        &self.layout
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn root(&self) -> &Path {
        self.layout.root()
    }

    pub fn started_at_ms(&self) -> u64 {
        self.started_at_ms
    }

    pub fn uptime_ms(&self) -> u64 {
        now_ms().saturating_sub(self.started_at_ms)
    }

    pub fn record_invocation(&mut self) -> u64 {
        self.invocations += 1;
        self.invocations
    }

    pub fn invocations(&self) -> u64 {
        self.invocations
    }

    pub fn verify(&self) -> Result<(), DesktopError> {
        self.layout.check_permissions()
    }

    fn write_manifest(&self) -> Result<(), DesktopError> {
        let path = self.layout.manifest();
        create_private_file(&path)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|err| state_io(&path, err))?;
        let body = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|err| DesktopError::new(DesktopErrorCode::Internal, err.to_string()))?;
        file.write_all(&body).map_err(|err| state_io(&path, err))?;
        file.write_all(b"\n").map_err(|err| state_io(&path, err))?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)
                .map_err(|err| state_io(&path, err))?
                .permissions()
                .mode();
            if mode & 0o777 != 0o600 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                    .map_err(|err| state_io(&path, err))?;
            }
        }
        Ok(())
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn state_io(path: &Path, err: std::io::Error) -> DesktopError {
    DesktopError::new(
        DesktopErrorCode::StateRootUnsafe,
        format!("{}: {err}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "xai-desktop-host-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn open_creates_private_layout_and_manifest() {
        let root = temp_root("manifest");
        let mut state = HostState::open(&root).unwrap();
        assert_eq!(
            state.manifest().layout_version,
            xai_desktop_core::STATE_LAYOUT_VERSION
        );
        assert_eq!(state.manifest().pid, std::process::id());
        assert_eq!(state.record_invocation(), 1);
        assert_eq!(state.record_invocation(), 2);
        assert_eq!(state.invocations(), 2);

        let mode = fs::metadata(state.layout().manifest())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let root_mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
        assert_eq!(root_mode, 0o700);
        state.verify().unwrap();
        let body = fs::read_to_string(state.layout().manifest()).unwrap();
        let parsed: Manifest = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.host_version, HOST_VERSION);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reopening_keeps_layout_version_and_refreshes_manifest() {
        let root = temp_root("reopen");
        let first = HostState::open(&root).unwrap();
        let pid = first.manifest().pid;
        drop(first);
        let second = HostState::open(&root).unwrap();
        assert_eq!(second.manifest().pid, pid);
        assert_eq!(
            second.manifest().layout_version,
            xai_desktop_core::STATE_LAYOUT_VERSION
        );
        let _ = fs::remove_dir_all(&root);
    }

    // UT-052 (host surface): `verify` rejects a world-readable state root.
    #[test]
    fn ut_052_host_verify_rejects_public_state_root() {
        let root = temp_root("ut052-host");
        let state = HostState::open(&root).unwrap();
        state.verify().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            let err = state.verify().unwrap_err();
            assert_eq!(err.code, "STATE_ROOT_UNSAFE");
            assert!(err
                .recovery
                .as_deref()
                .is_some_and(|text| text.contains("chmod")));
        }
        let _ = fs::remove_dir_all(&root);
    }
}
