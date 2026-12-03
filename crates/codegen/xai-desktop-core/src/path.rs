//! State-root layout and permission guard.

use crate::error::{DesktopError, DesktopErrorCode};
use crate::ids::{SessionId, SnapshotId};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_ROOT: &str = ".agent-desktop";
pub const ENV_OVERRIDE: &str = "GROK_DESKTOP_HOME";

#[derive(Clone, Debug)]
pub struct StateLayout {
    root: PathBuf,
}

impl StateLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest(&self) -> PathBuf {
        self.root.join("desktop-state.json")
    }

    pub fn allowlist(&self) -> PathBuf {
        self.root.join("launch-allowlist.json")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.sessions_dir().join(id.as_str())
    }

    pub fn session_file(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("session.json")
    }

    pub fn snapshot_dir(&self, session: &SessionId, snapshot: &SnapshotId) -> PathBuf {
        self.session_dir(session)
            .join("snapshots")
            .join(snapshot.as_str())
    }

    pub fn trace_file(&self, session: &SessionId) -> PathBuf {
        self.session_dir(session).join("trace/trace.jsonl")
    }

    pub fn screenshots_dir(&self) -> PathBuf {
        self.root.join("artifacts/screenshots")
    }

    pub fn audit_file(&self, yyyymmdd: &str) -> PathBuf {
        self.root
            .join("audit")
            .join(format!("audit-{yyyymmdd}.jsonl"))
    }

    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn socket_path(&self, uid: u32) -> PathBuf {
        self.run_dir().join(format!("host-{uid}.sock"))
    }

    pub fn lock_file(&self) -> PathBuf {
        self.root.join("locks/interaction.lock")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// Create the layout with 0700 directories and 0600 files.
    pub fn ensure(&self) -> Result<(), DesktopError> {
        reject_symlink(&self.root)?;
        create_private_dir(&self.root)?;
        for dir in [
            self.sessions_dir(),
            self.screenshots_dir(),
            self.root.join("audit"),
            self.run_dir(),
            self.root.join("locks"),
            self.tmp_dir(),
        ] {
            create_private_dir(&dir)?;
        }
        for file in [self.manifest(), self.allowlist()] {
            if !file.exists() {
                create_private_file(&file)?;
            }
        }
        self.check_permissions()
    }

    pub fn check_permissions(&self) -> Result<(), DesktopError> {
        reject_symlink(&self.root)?;
        require_private_dir(&self.root)?;
        for dir in [
            self.sessions_dir(),
            self.screenshots_dir(),
            self.root.join("audit"),
            self.run_dir(),
            self.root.join("locks"),
            self.tmp_dir(),
        ] {
            if dir.exists() {
                require_private_dir(&dir)?;
            }
        }
        for file in [self.manifest(), self.allowlist()] {
            if file.exists() {
                reject_symlink(&file)?;
                require_private_file(&file)?;
            }
        }
        Ok(())
    }

    /// Join a validated segment and prove the result stays below the root.
    pub fn safe_join(&self, segment: &str) -> Result<PathBuf, DesktopError> {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('/')
            || segment.contains('\\')
            || segment.chars().any(char::is_control)
        {
            return Err(unsafe_path("illegal path segment"));
        }
        let joined = self.root.join(segment);
        if !joined.starts_with(&self.root) {
            return Err(unsafe_path("path escapes state root"));
        }
        Ok(joined)
    }
}

pub fn resolve_root(override_value: Option<&str>, home: &Path) -> PathBuf {
    if let Some(value) = override_value.filter(|value| !value.trim().is_empty()) {
        return expand_tilde(value, home);
    }
    home.join(DEFAULT_ROOT)
}

fn expand_tilde(value: &str, home: &Path) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/") {
        home.join(rest)
    } else if value == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(value)
    }
}

pub fn create_private_dir(path: &Path) -> Result<(), DesktopError> {
    fs::create_dir_all(path).map_err(io_error)?;
    set_mode(path, 0o700)?;
    Ok(())
}

pub fn create_private_file(path: &Path) -> Result<(), DesktopError> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    if !path.exists() {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(io_error)?;
    }
    set_mode(path, 0o600)?;
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), DesktopError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(unsafe_path("state root is a symlink")),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(err)),
    }
}

fn require_private_dir(path: &Path) -> Result<(), DesktopError> {
    let meta = fs::metadata(path).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(unsafe_path("state directory is group/world accessible"));
        }
        if !same_owner(meta.uid()) {
            return Err(unsafe_path(
                "state directory is not owned by the current user",
            ));
        }
    }
    Ok(())
}

fn require_private_file(path: &Path) -> Result<(), DesktopError> {
    let meta = fs::metadata(path).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(unsafe_path("state file is group/world accessible"));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn same_owner(uid: u32) -> bool {
    // SAFETY: geteuid has no preconditions and no side effects.
    uid == unsafe { libc::geteuid() }
}

fn set_mode(path: &Path, mode: u32) -> Result<(), DesktopError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_error)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

fn unsafe_path(reason: &str) -> DesktopError {
    DesktopError::new(DesktopErrorCode::StateRootUnsafe, reason)
}

fn io_error(err: io::Error) -> DesktopError {
    DesktopError::new(DesktopErrorCode::PermDenied, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("xai-desktop-test-{tag}-{nanos}"))
    }

    #[test]
    fn resolve_root_respects_override_and_tilde() {
        let home = PathBuf::from("/home/u");
        assert_eq!(
            resolve_root(None, &home),
            PathBuf::from("/home/u/.agent-desktop")
        );
        assert_eq!(
            resolve_root(Some("~/state"), &home),
            PathBuf::from("/home/u/state")
        );
        assert_eq!(resolve_root(Some("/tmp/x"), &home), PathBuf::from("/tmp/x"));
        assert_eq!(
            resolve_root(Some("  "), &home),
            PathBuf::from("/home/u/.agent-desktop")
        );
    }

    #[test]
    fn ensure_creates_private_layout() {
        let root = temp_root("layout");
        let layout = StateLayout::new(&root);
        layout.ensure().unwrap();
        assert!(layout.manifest().exists());
        assert!(layout.screenshots_dir().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
            assert_eq!(
                fs::metadata(layout.manifest()).unwrap().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn group_writable_root_is_rejected() {
        let root = temp_root("unsafe");
        let layout = StateLayout::new(&root);
        layout.ensure().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(layout.check_permissions().is_err());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn symlink_root_is_rejected() {
        let target = temp_root("target");
        fs::create_dir_all(&target).unwrap();
        let link = temp_root("link");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let layout = StateLayout::new(&link);
            assert!(layout.ensure().is_err());
            let _ = fs::remove_file(&link);
        }
        let _ = fs::remove_dir_all(&target);
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let layout = StateLayout::new("/tmp/root");
        assert!(layout.safe_join("ok").is_ok());
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "\n"] {
            assert!(layout.safe_join(bad).is_err(), "{bad:?}");
        }
    }

    // UT-052: 0700 passes, 0755 is rejected with an actionable recovery.
    #[test]
    fn ut_052_state_root_permission_guard() {
        let root = temp_root("ut052");
        let layout = StateLayout::new(&root);
        layout.ensure().unwrap();
        assert!(layout.check_permissions().is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            let err = layout.check_permissions().unwrap_err();
            assert_eq!(err.code, "STATE_ROOT_UNSAFE");
            assert!(
                err.recovery
                    .as_deref()
                    .is_some_and(|text| text.contains("chmod")),
                "recovery must tell the operator how to fix it: {err:?}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    // IT-052: symlinked roots and public files fail closed without writing data.
    #[test]
    fn it_052_symlink_and_public_file_fail_closed() {
        let target = temp_root("it052-target");
        fs::create_dir_all(&target).unwrap();
        let link = temp_root("it052-link");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let err = StateLayout::new(&link).ensure().unwrap_err();
            assert_eq!(err.code, "STATE_ROOT_UNSAFE");
            assert!(err.recovery.is_some());
            let _ = fs::remove_file(&link);

            use std::os::unix::fs::PermissionsExt;
            let root = temp_root("it052-file");
            let layout = StateLayout::new(&root);
            layout.ensure().unwrap();
            fs::set_permissions(layout.manifest(), fs::Permissions::from_mode(0o644)).unwrap();
            let err = layout.check_permissions().unwrap_err();
            assert_eq!(err.code, "STATE_ROOT_UNSAFE");
            assert!(err
                .recovery
                .as_deref()
                .is_some_and(|text| text.contains("chmod")));
            let _ = fs::remove_dir_all(&root);
        }
        let _ = fs::remove_dir_all(&target);
    }

    // CTR-054: the layout paths match the design's `state.files` list exactly.
    #[test]
    fn ctr_054_layout_matches_design() {
        let root = PathBuf::from("/state");
        let layout = StateLayout::new(&root);
        let session = SessionId::parse("sess-1").unwrap();
        let snapshot = SnapshotId::parse("snap-1").unwrap();
        let expected: Vec<(PathBuf, PathBuf)> = vec![
            (layout.manifest(), root.join("desktop-state.json")),
            (layout.allowlist(), root.join("launch-allowlist.json")),
            (
                layout.session_file(&session),
                root.join("sessions/sess-1/session.json"),
            ),
            (
                layout.snapshot_dir(&session, &snapshot),
                root.join("sessions/sess-1/snapshots/snap-1"),
            ),
            (
                layout.trace_file(&session),
                root.join("sessions/sess-1/trace/trace.jsonl"),
            ),
            (layout.screenshots_dir(), root.join("artifacts/screenshots")),
            (
                layout.audit_file("20261203"),
                root.join("audit/audit-20261203.jsonl"),
            ),
            (layout.socket_path(501), root.join("run/host-501.sock")),
            (layout.lock_file(), root.join("locks/interaction.lock")),
            (layout.tmp_dir(), root.join("tmp")),
        ];
        for (actual, want) in expected {
            assert_eq!(actual, want);
        }
    }
}
