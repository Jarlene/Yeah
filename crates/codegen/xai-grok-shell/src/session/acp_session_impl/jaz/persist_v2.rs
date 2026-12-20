//! Persistence layer v2 for Jaz turns (TASK-013).
//!
//! `jaz-turns.jsonl` v2 rows carry `schema_version: 2` and the fields frozen
//! by `contract.rs`. Writes hold `.jaz-write.lock` (owner-only 0600), compare
//! the expected version stamp, rotate the archive at the 64 MiB quota, and
//! publish snapshots through a temp file + atomic rename.
//!
//! This module is independent of the runner; the host wires it in TASK-014.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::contract::{StepOutcome, TurnOutcome, TurnRecord};

pub(super) const TURNS_FILE: &str = "jaz-turns.jsonl";
pub(super) const LOCK_FILE: &str = ".jaz-write.lock";
pub(super) const SNAPSHOT_FILE: &str = "jaz-snapshot.json";
pub(super) const QUOTA_BYTES: u64 = 64 * 1024 * 1024;
/// trace 32 MiB + snapshot 16 MiB + log 16 MiB.
pub(super) const TRACE_QUOTA_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const SNAPSHOT_QUOTA_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const LOG_QUOTA_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(2);

/// A v2 row persisted in `jaz-turns.jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct TurnV2 {
    pub schema_version: u8,
    pub round_id: String,
    pub session_id: String,
    pub request_id: String,
    pub input: String,
    pub manual: bool,
    pub status: TurnOutcome,
    pub steps: Vec<StepV2>,
    pub result: Value,
    #[serde(default)]
    pub error_code: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct StepV2 {
    pub depth: usize,
    pub source: String,
    pub outcome: StepOutcome,
}

impl From<&TurnRecord> for TurnV2 {
    fn from(record: &TurnRecord) -> Self {
        Self {
            schema_version: 2,
            round_id: record.round_id.clone(),
            session_id: record.session_id.clone(),
            request_id: record.request_id.clone(),
            input: record.input.clone(),
            manual: record.manual,
            status: record.status,
            steps: record
                .steps
                .iter()
                .map(|step| StepV2 {
                    depth: step.depth,
                    source: step.source.clone(),
                    outcome: step.outcome.clone(),
                })
                .collect(),
            result: serde_json::to_value(&record.result).unwrap_or(Value::Null),
            error_code: record.error_code.clone(),
            created_at: record.created_at.clone(),
        }
    }
}

impl TurnV2 {
    /// A v2 row is only loadable when it succeeded and every step completed.
    pub(super) fn is_loadable(&self) -> bool {
        self.schema_version == 2
            && self.status.is_loadable()
            && self
                .steps
                .iter()
                .all(|step| matches!(step.outcome, StepOutcome::Completed { .. }))
    }
}

/// Stable persistence errors (mirrored into `turn_not_loadable` and friends).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PersistError {
    SessionBusy,
    Conflict {
        round_id: String,
        expected: u64,
        actual: u64,
    },
    StaleVersion,
    TurnNotLoadable,
    Io(String),
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionBusy => f.write_str("jaz_session_busy"),
            Self::Conflict {
                round_id,
                expected,
                actual,
            } => write!(
                f,
                "jaz_conflict round_id={round_id} expected={expected} actual={actual}"
            ),
            Self::StaleVersion => f.write_str("stale_version"),
            Self::TurnNotLoadable => f.write_str("turn_not_loadable"),
            Self::Io(error) => f.write_str(error),
        }
    }
}

impl From<io::Error> for PersistError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The version stamp of the archive: the byte length of the last valid row.
pub(super) fn current_version(session_dir: &Path) -> u64 {
    fs::metadata(session_dir.join(TURNS_FILE))
        .map(|meta| meta.len())
        .unwrap_or(0)
}

/// Write-lock guard. The lock file is created owner-only 0600 and removed on
/// drop; waiting is bounded by `LOCK_WAIT`.
pub(super) struct WriteLock {
    path: PathBuf,
}

impl WriteLock {
    pub(super) fn acquire(session_dir: &Path) -> Result<Self, PersistError> {
        let path = session_dir.join(LOCK_FILE);
        let started = Instant::now();
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if started.elapsed() >= LOCK_WAIT {
                        return Err(PersistError::SessionBusy);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Append one terminal v2 turn under the write lock, with optimistic version
/// check and quota rotation. Old rows stay byte-for-byte intact on conflict.
pub(super) fn append_turn(
    session_dir: &Path,
    turn: &TurnRecord,
    expected_version: Option<u64>,
) -> Result<u64, PersistError> {
    let _lock = WriteLock::acquire(session_dir)?;
    let actual = current_version(session_dir);
    if let Some(expected) = expected_version {
        if expected != actual {
            return Err(PersistError::Conflict {
                round_id: turn.round_id.clone(),
                expected,
                actual,
            });
        }
    }
    let row = TurnV2::from(turn);
    let mut line = serde_json::to_vec(&row).map_err(|error| PersistError::Io(error.to_string()))?;
    line.push(b'\n');
    rotate_if_needed(session_dir, actual, line.len() as u64)?;
    let path = session_dir.join(TURNS_FILE);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(&line)?;
    file.sync_all()?;
    Ok(current_version(session_dir))
}

/// Rotate the trace archive when appending `incoming` would exceed the 32 MiB
/// trace quota (the 64 MiB total is trace 32 + snapshot 16 + log 16).
fn rotate_if_needed(session_dir: &Path, current: u64, incoming: u64) -> Result<(), PersistError> {
    if current + incoming <= TRACE_QUOTA_BYTES {
        return Ok(());
    }
    let path = session_dir.join(TURNS_FILE);
    let bytes = fs::read(&path)?;
    // Keep only the newest rows that fit in half the quota.
    let keep = (TRACE_QUOTA_BYTES / 2) as usize;
    let mut start = bytes.len().saturating_sub(keep);
    if start > 0 {
        if let Some(offset) = bytes[start..].iter().position(|byte| *byte == b'\n') {
            start += offset + 1;
        } else {
            start = bytes.len();
        }
    }
    let tail = &bytes[start..];
    let tmp = session_dir.join(format!("{TURNS_FILE}.tmp"));
    let mut file = File::create(&tmp)?;
    file.write_all(tail)?;
    file.sync_all()?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Write a snapshot atomically: write `*.tmp`, then rename. A failure leaves
/// the old snapshot loadable.
pub(super) fn write_snapshot(session_dir: &Path, value: &Value) -> Result<(), PersistError> {
    let bytes = serde_json::to_vec(value).map_err(|error| PersistError::Io(error.to_string()))?;
    if bytes.len() as u64 > SNAPSHOT_QUOTA_BYTES {
        return Err(PersistError::Io("snapshot exceeds quota".into()));
    }
    let tmp = session_dir.join(format!("{SNAPSHOT_FILE}.tmp"));
    let path = session_dir.join(SNAPSHOT_FILE);
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Load the newest valid, loadable v2 row. Unknown or corrupt rows are
/// skipped; a non-loadable row yields `TurnNotLoadable`.
pub(super) fn load_snapshot(session_dir: &Path) -> Result<Value, PersistError> {
    let path = session_dir.join(TURNS_FILE);
    let mut text = String::new();
    File::open(&path)?.read_to_string(&mut text)?;
    let latest = text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| serde_json::from_str::<TurnV2>(line).ok())
        .ok_or(PersistError::TurnNotLoadable)?;
    if !latest.is_loadable() {
        return Err(PersistError::TurnNotLoadable);
    }
    Ok(latest.result)
}

/// Version of a record written at `created_at` (nanos since epoch, monotonic
/// for the conflict stamp).
pub(super) fn now_created_at() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos().to_string())
        .unwrap_or_else(|_| "0".into())
}

#[cfg(test)]
mod tests {
    use super::super::contract::{StepOutcome, StepRecord, TurnOutcome, TurnRecord, TurnResult};
    use super::*;
    use serde_json::json;

    fn session_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    fn record(round_id: &str, status: TurnOutcome) -> TurnRecord {
        TurnRecord {
            round_id: round_id.into(),
            session_id: "s".into(),
            request_id: "r".into(),
            input: "task".into(),
            manual: false,
            status,
            steps: vec![StepRecord {
                depth: 0,
                source: "print(1)".into(),
                outcome: StepOutcome::Completed {
                    value: json!(1),
                    output: vec!["1".into()],
                    error: None,
                },
            }],
            result: match status {
                TurnOutcome::Success => TurnResult::success("1"),
                _ => TurnResult::failure("x"),
            },
            error_code: None,
            created_at: now_created_at(),
        }
    }

    #[test]
    fn append_writes_v2_row_with_version_check() {
        let dir = session_dir();
        let version = append_turn(dir.path(), &record("r1", TurnOutcome::Success), None).unwrap();
        assert!(version > 0);
        let text = fs::read_to_string(dir.path().join(TURNS_FILE)).unwrap();
        let row: TurnV2 = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(row.schema_version, 2);
        assert!(row.is_loadable());
        assert_eq!(load_snapshot(dir.path()).unwrap(), json!({"ok": "1"}));
        // A stale expected version is a conflict and leaves the row intact.
        let before = fs::read_to_string(dir.path().join(TURNS_FILE)).unwrap();
        let error =
            append_turn(dir.path(), &record("r2", TurnOutcome::Success), Some(0)).unwrap_err();
        assert!(matches!(error, PersistError::Conflict { .. }), "{error}");
        assert_eq!(
            fs::read_to_string(dir.path().join(TURNS_FILE)).unwrap(),
            before
        );
    }

    #[test]
    fn failed_turn_is_not_loadable_and_corrupt_rows_are_skipped() {
        let dir = session_dir();
        append_turn(dir.path(), &record("r1", TurnOutcome::Failed), None).unwrap();
        assert_eq!(
            load_snapshot(dir.path()),
            Err(PersistError::TurnNotLoadable)
        );
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.path().join(TURNS_FILE))
            .unwrap();
        file.write_all(b"{not json\n").unwrap();
        assert_eq!(
            load_snapshot(dir.path()),
            Err(PersistError::TurnNotLoadable)
        );
        let updated = append_turn(dir.path(), &record("r2", TurnOutcome::Success), None).unwrap();
        assert!(updated > 0);
        assert_eq!(load_snapshot(dir.path()).unwrap(), json!({"ok": "1"}));
    }

    #[test]
    fn lock_is_exclusive_and_released() {
        let dir = session_dir();
        let lock = WriteLock::acquire(dir.path()).unwrap();
        assert!(dir.path().join(LOCK_FILE).exists());
        let busy = WriteLock::acquire(dir.path()).err();
        assert_eq!(busy, Some(PersistError::SessionBusy));
        drop(lock);
        assert!(!dir.path().join(LOCK_FILE).exists());
        assert!(WriteLock::acquire(dir.path()).is_ok());
    }

    #[test]
    fn snapshot_is_published_atomically() {
        let dir = session_dir();
        write_snapshot(dir.path(), &json!({"v": 1})).unwrap();
        write_snapshot(dir.path(), &json!({"v": 2})).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(
                &fs::read_to_string(dir.path().join(SNAPSHOT_FILE)).unwrap()
            )
            .unwrap(),
            json!({"v": 2})
        );
        assert!(!dir.path().join(format!("{SNAPSHOT_FILE}.tmp")).exists());
    }
}
