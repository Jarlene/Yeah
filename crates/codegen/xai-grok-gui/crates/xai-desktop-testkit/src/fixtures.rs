//! Golden fixtures shared by contract and integration tests.

pub mod injection;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use xai_desktop_core::contract;
use xai_desktop_core::envelope::Envelope;
use xai_desktop_core::error::DesktopErrorCode;
use xai_desktop_core::path::StateLayout;
use xai_desktop_core::registry::{Registry, CORE_TOOL_NAMES};

pub const SUCCESS_ENVELOPE: &str = r#"{
  "version": "2.7",
  "ok": true,
  "command": "snapshot",
  "data": {"snapshot_id": "snap_01", "ref_count": 42, "complete": true, "tree": {}},
  "disposition": {"delivery": "not_delivered", "retry": "safe"}
}"#;

pub const FAILURE_ENVELOPE: &str = r#"{
  "version": "2.7",
  "ok": false,
  "command": "click",
  "error": {
    "code": "STALE_REF",
    "message": "ref no longer resolves in this snapshot",
    "details": {"snapshot_id": "snap_01"},
    "recovery": "take a fresh snapshot and retry with a new ref",
    "requires_fresh_snapshot": true
  },
  "disposition": {"delivery": "not_delivered", "retry": "safe"}
}"#;

pub fn parse_goldens() -> Result<(Envelope, Envelope), String> {
    let success = Envelope::from_json(SUCCESS_ENVELOPE).map_err(|e| e.to_string())?;
    let failure = Envelope::from_json(FAILURE_ENVELOPE).map_err(|e| e.to_string())?;
    success.validate().map_err(|e| e.to_string())?;
    failure.validate().map_err(|e| e.to_string())?;
    Ok((success, failure))
}

pub fn golden_core_tools() -> Vec<&'static str> {
    CORE_TOOL_NAMES.to_vec()
}

pub fn golden_upstream_errors() -> Vec<&'static str> {
    DesktopErrorCode::UPSTREAM
        .iter()
        .map(|code| code.as_str())
        .collect()
}

pub fn assert_all_goldens() -> Result<(), String> {
    let (_, failure) = parse_goldens()?;
    if !failure
        .error
        .as_ref()
        .is_some_and(|e| e.requires_fresh_snapshot)
    {
        return Err("failure golden lost requires_fresh_snapshot".into());
    }
    let report = contract::validate().map_err(|v| format!("{v:?}"))?;
    if !report.matches_contract() {
        return Err(format!("contract counts drifted: {report:?}"));
    }
    let mut actual: Vec<_> = Registry::core().map(|spec| spec.name).collect();
    actual.sort_unstable();
    let mut expected = golden_core_tools();
    expected.sort_unstable();
    if actual != expected {
        return Err("core tool list drifted".into());
    }
    if golden_upstream_errors().len() != 18 {
        return Err("error catalog is not 18 entries".into());
    }
    Ok(())
}

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

/// CTR-202/CTR-204: a private state root under the OS temp directory.
///
/// Every harness instance gets its own `0700` directory and removes it on
/// drop. The type never resolves `$HOME` and refuses to point at the real
/// agent-desktop root, so tests cannot mutate a developer's live state.
pub struct TestStateRoot {
    path: PathBuf,
}

impl TestStateRoot {
    pub fn new(label: &str) -> std::io::Result<Self> {
        let safe: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("cos1967-{safe}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
        let root = Self { path };
        if !root.is_isolated() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "test state root resolved into the real agent-desktop root",
            ));
        }
        Ok(root)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn layout(&self) -> StateLayout {
        StateLayout::new(self.path.clone())
    }

    /// CTR-204: the root must be a direct child of the OS temp directory and
    /// must not equal or nest under the real default/override root.
    pub fn is_isolated(&self) -> bool {
        let temp = std::env::temp_dir();
        let is_under_temp = self.path.parent() == Some(temp.as_path());
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let override_root = std::env::var_os("GROK_DESKTOP_HOME").map(PathBuf::from);
        let mut forbidden = Vec::new();
        if let Some(home) = home {
            forbidden.push(home.join(xai_desktop_core::path::DEFAULT_ROOT));
        }
        forbidden.extend(override_root);
        let outside_real = forbidden
            .iter()
            .all(|real| !self.path.starts_with(real) && real != &self.path);
        is_under_temp && outside_real
    }

    pub fn write_fixture(&self, name: &str, contents: &str) -> std::io::Result<PathBuf> {
        let path = self.path.join(name);
        std::fs::write(&path, contents)?;
        Ok(path)
    }
}

impl Drop for TestStateRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goldens_are_valid() {
        assert_all_goldens().unwrap();
        let (success, failure) = parse_goldens().unwrap();
        assert!(success.ok);
        assert!(!failure.ok);
        assert_eq!(failure.error.unwrap().code, "STALE_REF");
    }

    #[test]
    fn core_and_error_goldens_match_registry() {
        assert_eq!(golden_core_tools().len(), 15);
        assert_eq!(golden_upstream_errors().len(), 18);
        assert!(golden_core_tools().contains(&"desktop_snapshot"));
        assert!(golden_upstream_errors().contains(&"POLICY_DENIED"));
    }

    // CTR-202: fixtures can be constructed and are cleaned up on drop.
    #[test]
    fn ctr_202_fixture_is_constructed_and_cleaned_up() {
        let path = {
            let root = TestStateRoot::new("ctr-202").expect("test root");
            let layout = root.layout();
            layout.ensure().expect("layout");
            let fixture = root
                .write_fixture("scenario.json", r#"{"windows":[]}"#)
                .expect("fixture");
            assert!(fixture.exists());
            assert!(layout.manifest().exists());
            root.path().to_path_buf()
        };
        assert!(!path.exists(), "test state root must be removed on drop");
    }

    // CTR-204: the harness root is private and never touches live state.
    #[test]
    fn ctr_204_test_state_root_is_environment_isolated() {
        let root = TestStateRoot::new("ctr-204").expect("test root");
        assert!(root.is_isolated());
        assert_eq!(root.path().parent(), Some(std::env::temp_dir().as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "state root must be private");
        }
        let real = std::env::var_os("GROK_DESKTOP_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(xai_desktop_core::path::DEFAULT_ROOT)
            });
        assert!(!root.path().starts_with(&real));
    }
}
