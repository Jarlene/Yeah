//! Append-only audit hash chain.

use crate::ids::SessionId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub seq: u64,
    pub ts_ms: u64,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(default)]
    pub detail: BTreeMap<String, String>,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditViolation {
    BadSequence {
        at: usize,
        expected: u64,
        actual: u64,
    },
    BadPrevHash {
        at: usize,
    },
    HashMismatch {
        at: usize,
    },
}

impl std::fmt::Display for AuditViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadSequence {
                at,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "audit record {at}: expected seq {expected}, got {actual}"
                )
            }
            Self::BadPrevHash { at } => write!(f, "audit record {at}: prev_hash mismatch"),
            Self::HashMismatch { at } => write!(f, "audit record {at}: hash mismatch"),
        }
    }
}

impl std::error::Error for AuditViolation {}

#[derive(Default)]
pub struct AuditLog {
    records: Vec<AuditRecord>,
    clock_ms: u64,
}

impl AuditLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append(
        &mut self,
        event: impl Into<String>,
        session: Option<SessionId>,
        detail: BTreeMap<String, String>,
    ) -> &AuditRecord {
        self.clock_ms += 1;
        let seq = self.records.len() as u64;
        let prev_hash = self
            .records
            .last()
            .map(|record| record.hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_owned());
        let mut record = AuditRecord {
            seq,
            ts_ms: self.clock_ms,
            event: event.into(),
            session,
            detail,
            prev_hash,
            hash: String::new(),
        };
        record.hash = hash_record(&record);
        self.records.push(record);
        self.records.last().unwrap()
    }

    pub fn verify(&self) -> Result<usize, AuditViolation> {
        let mut prev = GENESIS_HASH.to_owned();
        for (at, record) in self.records.iter().enumerate() {
            if record.seq != at as u64 {
                return Err(AuditViolation::BadSequence {
                    at,
                    expected: at as u64,
                    actual: record.seq,
                });
            }
            if record.prev_hash != prev {
                return Err(AuditViolation::BadPrevHash { at });
            }
            if record.hash != hash_record(record) {
                return Err(AuditViolation::HashMismatch { at });
            }
            prev = record.hash.clone();
        }
        Ok(self.records.len())
    }

    pub fn records(&self) -> &[AuditRecord] {
        &self.records
    }

    pub fn export_jsonl(&self) -> Result<String, serde_json::Error> {
        let mut out = String::new();
        for record in &self.records {
            out.push_str(&serde_json::to_string(record)?);
            out.push('\n');
        }
        Ok(out)
    }

    pub fn import_jsonl(raw: &str) -> Result<Self, serde_json::Error> {
        let mut log = Self::new();
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            let record: AuditRecord = serde_json::from_str(line)?;
            log.clock_ms = log.clock_ms.max(record.ts_ms);
            log.records.push(record);
        }
        Ok(log)
    }
}

fn hash_record(record: &AuditRecord) -> String {
    #[derive(Serialize)]
    struct Payload<'a> {
        seq: u64,
        ts_ms: u64,
        event: &'a str,
        session: Option<&'a SessionId>,
        detail: &'a BTreeMap<String, String>,
        prev_hash: &'a str,
    }
    let payload = Payload {
        seq: record.seq,
        ts_ms: record.ts_ms,
        event: &record.event,
        session: record.session.as_ref(),
        detail: &record.detail,
        prev_hash: &record.prev_hash,
    };
    let bytes = serde_json::to_vec(&payload).expect("audit payload serializes");
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Option<SessionId> {
        Some(SessionId::parse("task-A").unwrap())
    }

    #[test]
    fn chain_verifies_and_links_hashes() {
        let mut log = AuditLog::new();
        log.append("session_start", session(), BTreeMap::new());
        log.append(
            "invoke",
            session(),
            BTreeMap::from([("tool".into(), "desktop_snapshot".into())]),
        );
        log.append("session_gc", session(), BTreeMap::new());
        assert_eq!(log.verify().unwrap(), 3);
        assert_eq!(log.records()[0].prev_hash, GENESIS_HASH);
        assert_eq!(log.records()[1].prev_hash, log.records()[0].hash);
    }

    #[test]
    fn tampering_is_detected() {
        let mut log = AuditLog::new();
        log.append("session_start", session(), BTreeMap::new());
        log.append("invoke", session(), BTreeMap::new());
        log.records[1]
            .detail
            .insert("tool".into(), "desktop_click".into());
        assert!(matches!(
            log.verify(),
            Err(AuditViolation::HashMismatch { at: 1 })
        ));
    }

    #[test]
    fn sequence_gaps_are_detected() {
        let mut log = AuditLog::new();
        log.append("a", None, BTreeMap::new());
        log.append("b", None, BTreeMap::new());
        log.records[1].seq = 5;
        assert!(matches!(
            log.verify(),
            Err(AuditViolation::BadSequence { at: 1, .. })
        ));
    }

    #[test]
    fn reordered_records_break_prev_hash() {
        let mut log = AuditLog::new();
        log.append("a", None, BTreeMap::new());
        log.append("b", None, BTreeMap::new());
        log.records.swap(0, 1);
        assert!(log.verify().is_err());
    }

    #[test]
    fn export_import_round_trip() {
        let mut log = AuditLog::new();
        log.append("a", session(), BTreeMap::new());
        log.append("b", None, BTreeMap::from([("k".into(), "v".into())]));
        let raw = log.export_jsonl().unwrap();
        assert_eq!(raw.lines().count(), 2);
        let restored = AuditLog::import_jsonl(&raw).unwrap();
        assert_eq!(restored.verify().unwrap(), 2);
        assert_eq!(restored.records(), log.records());
    }
}
