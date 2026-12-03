//! Host audit sink: append-only hash chain with tamper detection.
//!
//! Upstream test IDs: UT-022 (hash chain + trace audit), covered here through
//! the host-facing sink used by dispatch.

use std::collections::BTreeMap;
use xai_desktop_core::audit::{AuditLog, AuditViolation};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::ids::SessionId;

#[derive(Default)]
pub struct AuditSink {
    log: AuditLog,
}

impl AuditSink {
    pub fn new() -> Self {
        Self {
            log: AuditLog::new(),
        }
    }

    pub fn record(
        &mut self,
        event: impl Into<String>,
        session: Option<SessionId>,
        detail: BTreeMap<String, String>,
    ) -> String {
        self.log.append(event, session, detail).hash.clone()
    }

    pub fn verify(&self) -> Result<usize, AuditViolation> {
        self.log.verify()
    }

    pub fn len(&self) -> usize {
        self.log.records().len()
    }

    pub fn is_empty(&self) -> bool {
        self.log.records().is_empty()
    }

    /// Export the hash-chained log for offline verification.
    pub fn export_jsonl(&self) -> Result<String, String> {
        self.log.export_jsonl().map_err(|err| err.to_string())
    }

    /// Audit records are append-only: deletion is rejected rather than silently
    /// dropping evidence.
    pub fn delete(&mut self, _seq: u64) -> Result<(), DesktopError> {
        Err(DesktopError::new(
            DesktopErrorCode::PolicyDenied,
            "audit log is append-only and cannot be deleted",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::audit::AuditViolation;

    // Each record chains to the previous hash and verifies (IT-082 path).
    #[test]
    fn audit_chain_links_and_verifies() {
        let mut sink = AuditSink::new();
        let mut detail = BTreeMap::new();
        detail.insert("tool".to_owned(), "desktop_click".to_owned());
        let first = sink.record("tool_call", None, detail.clone());
        let second = sink.record("tool_result", None, detail);
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert_eq!(sink.verify().unwrap(), 2);
    }

    // IT-082: the five sensitive event classes all land in the hash chain.
    #[test]
    fn it_082_five_sensitive_event_classes_are_chained() {
        let mut sink = AuditSink::new();
        let session = SessionId::parse("sess-audit").unwrap();
        for event in [
            "permission.change",
            "headed.approval",
            "launch.execute",
            "clipboard.write",
            "screenshot.capture",
        ] {
            let mut detail = BTreeMap::new();
            detail.insert("event".to_owned(), event.to_owned());
            sink.record(event, Some(session.clone()), detail);
        }
        assert_eq!(sink.len(), 5);
        assert_eq!(sink.verify().unwrap(), 5);
    }

    // ST-003: tampering with a record breaks the hash chain.
    #[test]
    fn st_003_tampered_audit_record_is_detected() {
        let mut sink = AuditSink::new();
        sink.record("launch.execute", None, BTreeMap::new());
        sink.record("clipboard.write", None, BTreeMap::new());
        let tampered =
            sink.export_jsonl()
                .unwrap()
                .replacen("launch.execute", "launch.execute.tampered", 1);
        let imported = AuditLog::import_jsonl(&tampered).unwrap();
        assert!(matches!(
            imported.verify(),
            Err(AuditViolation::HashMismatch { at: 0 })
        ));
    }

    // IT-122: export round-trips and verifies; deletion is rejected.
    #[test]
    fn it_122_audit_exports_and_delete_is_rejected() {
        let mut sink = AuditSink::new();
        sink.record("launch.execute", None, BTreeMap::new());
        sink.record("screenshot.capture", None, BTreeMap::new());
        let exported = sink.export_jsonl().unwrap();
        assert_eq!(exported.lines().count(), 2);
        let imported = AuditLog::import_jsonl(&exported).unwrap();
        assert_eq!(imported.verify().unwrap(), 2);

        let err = sink.delete(0).unwrap_err();
        assert_eq!(err.code, "POLICY_DENIED");
    }
}
