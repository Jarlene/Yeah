//! Host audit sink: append-only hash chain with tamper detection.
//!
//! Upstream test IDs: UT-022 (hash chain + trace audit), covered here through
//! the host-facing sink used by dispatch.

use std::collections::BTreeMap;
use xai_desktop_core::audit::{AuditLog, AuditViolation};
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
