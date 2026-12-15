//! Independent audit-chain verification and export validation.
//!
//! Upstream IDs: IT-082, IT-122, ST-003. The host sink in `audit.rs` owns the
//! live chain; this module verifies an exported JSONL payload without trusting
//! the writer, so an operator can prove a persisted log was not edited.

use serde::Serialize;
use xai_desktop_core::audit::{AuditLog, AuditRecord, AuditViolation, GENESIS_HASH};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerificationReport {
    pub records: usize,
    pub head_hash: String,
    pub genesis_hash: &'static str,
}

/// Verify an exported JSONL audit log by re-importing every record and then
/// re-computing the sequence, `prev_hash` and record hash. A malformed line is
/// a hard failure rather than a silent truncation.
pub fn verify_export(raw: &str) -> Result<VerificationReport, DesktopError> {
    let log = AuditLog::import_jsonl(raw).map_err(|error| {
        DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("audit export is not valid JSONL: {error}"),
        )
    })?;
    let records = log.verify().map_err(|violation| {
        DesktopError::new(
            DesktopErrorCode::Internal,
            format!("audit chain verification failed: {violation}"),
        )
    })?;
    let head_hash = log
        .records()
        .last()
        .map(|record| record.hash.clone())
        .unwrap_or_else(|| GENESIS_HASH.to_owned());
    Ok(VerificationReport {
        records,
        head_hash,
        genesis_hash: GENESIS_HASH,
    })
}

/// Re-verify already-parsed records, including a record vector supplied by a
/// different process. The round-trip through JSON matches what a reader would
/// see on disk.
pub fn verify_records(records: &[AuditRecord]) -> Result<usize, AuditViolation> {
    let mut raw = String::new();
    for record in records {
        raw.push_str(&serde_json::to_string(record).expect("audit record serializes"));
        raw.push('\n');
    }
    AuditLog::import_jsonl(&raw)
        .expect("records just serialized")
        .verify()
}

/// The five sensitive event classes that must be present in a complete audit
/// export (IT-082).
pub const SENSITIVE_EVENTS: [&str; 5] = [
    "permission.change",
    "headed.approval",
    "launch.execute",
    "clipboard.write",
    "screenshot.capture",
];

pub fn missing_sensitive_events(records: &[AuditRecord]) -> Vec<&'static str> {
    let present: std::collections::BTreeSet<&str> =
        records.iter().map(|record| record.event.as_str()).collect();
    SENSITIVE_EVENTS
        .into_iter()
        .filter(|event| !present.contains(event))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use xai_desktop_core::ids::SessionId;

    fn sink() -> AuditLog {
        let mut log = AuditLog::new();
        let session = SessionId::parse("sess-audit").unwrap();
        for event in SENSITIVE_EVENTS {
            let mut detail = BTreeMap::new();
            detail.insert("event".to_owned(), event.to_owned());
            log.append(event, Some(session.clone()), detail);
        }
        log
    }

    // IT-082: the five sensitive event classes all land in the hash chain.
    #[test]
    fn it_082_five_sensitive_event_classes_are_chained() {
        let log = sink();
        assert_eq!(log.records().len(), 5);
        assert!(missing_sensitive_events(log.records()).is_empty());
        assert_eq!(verify_records(log.records()).unwrap(), 5);
    }

    // IT-122: export round-trips and verifies; the head hash is reported.
    #[test]
    fn it_122_audit_exports_and_verifies_independently() {
        let log = sink();
        let raw = log.export_jsonl().unwrap();
        let report = verify_export(&raw).unwrap();
        assert_eq!(report.records, 5);
        assert_eq!(report.head_hash, log.records().last().unwrap().hash);
        assert_eq!(report.genesis_hash, GENESIS_HASH);
    }

    // ST-003: editing an exported record is detected at the precise index.
    #[test]
    fn st_003_tampered_export_is_detected() {
        let log = sink();
        let raw =
            log.export_jsonl()
                .unwrap()
                .replacen("launch.execute", "launch.execute.tampered", 1);
        let error = verify_export(&raw).unwrap_err();
        assert_eq!(error.code, "INTERNAL");
        assert!(error.message.contains("hash mismatch"), "{}", error.message);
    }

    // A malformed line fails closed instead of verifying a prefix.
    #[test]
    fn malformed_export_is_rejected() {
        let error = verify_export("{\"seq\":0}\nnot-json\n").unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
    }
}
