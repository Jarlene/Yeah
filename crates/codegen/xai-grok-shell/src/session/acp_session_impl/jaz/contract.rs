//! Pure persistence contract for Jaz turns (TASK-012).
//!
//! This module deliberately has no dependency on `archive.rs`, `trace.rs` or
//! the Jaz runner. It freezes the observable vocabulary — `TurnOutcome`,
//! `SavePolicy`, `PersistencePort` — so the runner (TASK-008), the archive
//! layer (TASK-013) and the host wiring (TASK-014/015) can agree on a single
//! contract without writing any bytes themselves.
//!
//! Nothing in this file touches the filesystem.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a single Jaz turn ended.
///
/// The four terminal states mirror the v2 `status` field of
/// `jaz-turns.jsonl`. There is no `pending` turn status: only terminal turns
/// are persisted (a `pending` step may exist inside a terminal turn's
/// `steps[]`, but never as the turn's own status).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Success,
    Failed,
    Cancelled,
    TimedOut,
}

impl TurnOutcome {
    /// The wire representation used in v2 archive rows.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    /// A successful turn is the only kind that may be reloaded as a snapshot.
    pub fn is_loadable(self) -> bool {
        matches!(self, Self::Success)
    }

    /// Only `success` is skipped when saving is disabled; failures and
    /// cancellations are always persisted for diagnostics.
    pub fn forced_when_save_off(self) -> bool {
        !matches!(self, Self::Success)
    }
}

/// Whether a given terminal outcome must be written to disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavePolicy {
    /// Write every terminal turn.
    Always,
    /// Write failures, cancellations and timeouts, but skip successes
    /// (the `/jaz save off` behaviour).
    OnlyForced,
    /// Never write (used by tests and internal probes).
    Never,
}

impl SavePolicy {
    /// Decide whether a turn with this outcome should hit the persistence port.
    pub fn should_persist(self, outcome: TurnOutcome) -> bool {
        match self {
            Self::Always => true,
            Self::OnlyForced => outcome.forced_when_save_off(),
            Self::Never => false,
        }
    }
}

/// A single step recorded inside a turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub depth: usize,
    pub source: String,
    pub outcome: StepOutcome,
}

/// Per-step outcome status; only produced from a completed turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StepOutcome {
    Completed {
        value: Value,
        output: Vec<String>,
        #[serde(default)]
        error: Option<String>,
    },
    Failed {
        error: String,
        #[serde(default)]
        output: Vec<String>,
    },
    Pending,
}

/// The immutable record of one finished turn that the contract hands to the
/// persistence port.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnRecord {
    pub round_id: String,
    pub session_id: String,
    pub request_id: String,
    pub input: String,
    pub manual: bool,
    pub status: TurnOutcome,
    pub steps: Vec<StepRecord>,
    pub result: TurnResult,
    #[serde(default)]
    pub error_code: Option<String>,
    pub created_at: String,
}

/// `result` is either `{"ok": "..."}` or `{"error": "..."}` (mutually exclusive).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TurnResult {
    Ok { ok: String },
    Error { error: String },
}

impl TurnResult {
    pub fn success(message: impl Into<String>) -> Self {
        Self::Ok { ok: message.into() }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self::Error {
            error: message.into(),
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok { .. })
    }
}

/// Why a persistence request failed. The runner keeps its in-memory state on
/// any error and only logs a warning; nothing is silently overwritten.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistenceError {
    Conflict {
        round_id: String,
        expected: String,
        actual: String,
    },
    Io {
        message: String,
    },
    Quota {
        message: String,
    },
    SessionBusy {
        waited_ms: u64,
    },
}

/// The only way the runner writes a terminal turn.
pub trait PersistencePort: Send + Sync {
    fn append_turn(&self, record: &TurnRecord) -> Result<(), PersistenceError>;

    /// Confirm that `record` was persisted as the newest row.
    fn confirm_turn(&self, record: &TurnRecord) -> Result<(), PersistenceError> {
        self.append_turn(record)
    }
}

/// A no-op port for tests and for code paths that must not write.
pub struct NullPersistencePort;

impl PersistencePort for NullPersistencePort {
    fn append_turn(&self, _record: &TurnRecord) -> Result<(), PersistenceError> {
        Ok(())
    }
}

/// A test spy that records every append request without writing to disk.
#[derive(Default)]
pub struct RecordingPersistencePort {
    appended: std::sync::Mutex<Vec<TurnRecord>>,
}

impl RecordingPersistencePort {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> Vec<TurnRecord> {
        self.appended.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.appended.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl PersistencePort for RecordingPersistencePort {
    fn append_turn(&self, record: &TurnRecord) -> Result<(), PersistenceError> {
        self.appended.lock().unwrap().push(record.clone());
        Ok(())
    }
}

impl SavePolicy {
    /// Apply the policy: append through the port only when the outcome
    /// requires it.
    pub fn persist(
        self,
        record: &TurnRecord,
        port: &dyn PersistencePort,
    ) -> Result<bool, PersistenceError> {
        if self.should_persist(record.status) {
            port.append_turn(record)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

impl TurnRecord {
    /// Validate the structural invariants frozen by the v2 contract. Returns a
    /// human-readable reason when the record must be rejected before writing.
    pub fn validate(&self) -> Result<(), String> {
        if self.round_id.trim().is_empty() {
            return Err("round_id is required".into());
        }
        if self.session_id.trim().is_empty() {
            return Err("session_id is required".into());
        }
        if self.request_id.trim().is_empty() {
            return Err("request_id is required".into());
        }
        if self.created_at.trim().is_empty() {
            return Err("created_at is required".into());
        }
        match (&self.result, self.status) {
            (TurnResult::Ok { .. }, TurnOutcome::Success) => {}
            (TurnResult::Error { .. }, TurnOutcome::Success) => {
                return Err("success turns must carry result.ok".into());
            }
            (TurnResult::Ok { .. }, _) => {
                return Err("failed/cancelled/timed_out turns must carry result.error".into());
            }
            (TurnResult::Error { .. }, _) => {}
        }
        match (self.status, &self.error_code) {
            (TurnOutcome::Success, Some(_)) => {
                return Err("success turns must not carry error_code".into());
            }
            (outcome, None) if outcome != TurnOutcome::Success => {
                return Err("failed/cancelled/timed_out turns require error_code".into());
            }
            _ => {}
        }
        for step in &self.steps {
            if let StepOutcome::Failed { error, .. } = &step.outcome {
                if error.trim().is_empty() {
                    return Err("failed steps require a non-empty error".into());
                }
            }
        }
        Ok(())
    }

    /// Only a successful turn whose steps all completed can be reloaded.
    pub fn is_loadable(&self) -> bool {
        self.status.is_loadable()
            && self
                .steps
                .iter()
                .all(|step| matches!(step.outcome, StepOutcome::Completed { .. }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn completed_step() -> StepRecord {
        StepRecord {
            depth: 0,
            source: "x = 1".into(),
            outcome: StepOutcome::Completed {
                value: json!(1),
                output: vec![],
                error: None,
            },
        }
    }

    fn success_record() -> TurnRecord {
        TurnRecord {
            round_id: "round-1".into(),
            session_id: "session-1".into(),
            request_id: "xai-jaz-1".into(),
            input: "add".into(),
            manual: false,
            status: TurnOutcome::Success,
            steps: vec![completed_step()],
            result: TurnResult::success("1"),
            error_code: None,
            created_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn outcome_strings_match_v2_status() {
        assert_eq!(TurnOutcome::Success.as_str(), "success");
        assert_eq!(TurnOutcome::Failed.as_str(), "failed");
        assert_eq!(TurnOutcome::Cancelled.as_str(), "cancelled");
        assert_eq!(TurnOutcome::TimedOut.as_str(), "timed_out");
    }

    #[test]
    fn only_success_is_loadable() {
        assert!(TurnOutcome::Success.is_loadable());
        assert!(!TurnOutcome::Failed.is_loadable());
        assert!(!TurnOutcome::Cancelled.is_loadable());
        assert!(!TurnOutcome::TimedOut.is_loadable());
    }

    #[test]
    fn save_policy_skips_success_when_off_but_forces_failures() {
        assert!(!SavePolicy::OnlyForced.should_persist(TurnOutcome::Success));
        assert!(SavePolicy::OnlyForced.should_persist(TurnOutcome::Failed));
        assert!(SavePolicy::OnlyForced.should_persist(TurnOutcome::Cancelled));
        assert!(SavePolicy::OnlyForced.should_persist(TurnOutcome::TimedOut));
        assert!(SavePolicy::Always.should_persist(TurnOutcome::Success));
        assert!(!SavePolicy::Never.should_persist(TurnOutcome::TimedOut));
    }

    #[test]
    fn persist_writes_only_when_policy_allows() {
        let port = RecordingPersistencePort::new();
        let record = success_record();
        assert_eq!(SavePolicy::OnlyForced.persist(&record, &port), Ok(false));
        assert!(port.is_empty());
        assert_eq!(SavePolicy::Always.persist(&record, &port), Ok(true));
        assert_eq!(port.len(), 1);
        assert_eq!(port.records()[0], record);
    }

    #[test]
    fn validation_rejects_mismatched_result_and_status() {
        let mut record = success_record();
        record.result = TurnResult::failure("boom");
        assert!(record.validate().is_err());

        let mut record = success_record();
        record.status = TurnOutcome::Failed;
        record.result = TurnResult::failure("boom");
        record.error_code = Some("RuntimeError".into());
        assert!(record.validate().is_ok());
    }

    #[test]
    fn validation_requires_error_code_for_non_success() {
        let mut record = success_record();
        record.status = TurnOutcome::TimedOut;
        record.result = TurnResult::failure("timeout");
        assert!(record.validate().is_err());
    }

    #[test]
    fn failed_step_requires_non_empty_error() {
        let mut record = success_record();
        record.status = TurnOutcome::Failed;
        record.result = TurnResult::failure("boom");
        record.error_code = Some("RuntimeError".into());
        record.steps = vec![StepRecord {
            depth: 0,
            source: "boom()".into(),
            outcome: StepOutcome::Failed {
                error: "".into(),
                output: vec![],
            },
        }];
        assert!(record.validate().is_err());
    }

    #[test]
    fn only_success_with_all_completed_steps_is_loadable() {
        let record = success_record();
        assert!(record.is_loadable());
        let mut with_pending = record.clone();
        with_pending.steps = vec![StepRecord {
            depth: 0,
            source: "x".into(),
            outcome: StepOutcome::Pending,
        }];
        assert!(!with_pending.is_loadable());
    }

    #[test]
    fn record_serializes_to_contract_shape() {
        let record = success_record();
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["status"], "success");
        assert_eq!(value["result"]["ok"], "1");
        assert!(value.get("error_code").is_none_or(Value::is_null));
    }
}
