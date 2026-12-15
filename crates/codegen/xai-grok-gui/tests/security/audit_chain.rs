//! TASK-036: independent audit hash-chain and export verification.
//!
//! Upstream IDs: IT-082, IT-122, ST-003.

use std::collections::BTreeMap;
use xai_desktop_core::audit::{AuditLog, AuditViolation, GENESIS_HASH};
use xai_desktop_core::ids::SessionId;
use xai_desktop_host::audit::verify::{
    missing_sensitive_events, verify_export, verify_records, SENSITIVE_EVENTS,
};

fn sensitive_sink() -> AuditLog {
    let mut log = AuditLog::new();
    let session = SessionId::parse("sess-audit-chain").unwrap();
    for event in SENSITIVE_EVENTS {
        let mut detail = BTreeMap::new();
        detail.insert("event".to_owned(), event.to_owned());
        log.append(event, Some(session.clone()), detail);
    }
    log
}

// IT-082: all five sensitive event classes are present and hash-chained.
#[test]
fn it_082_five_sensitive_event_classes_are_chained() {
    let log = sensitive_sink();
    assert_eq!(log.records().len(), SENSITIVE_EVENTS.len());
    assert!(missing_sensitive_events(log.records()).is_empty());
    assert_eq!(verify_records(log.records()).unwrap(), 5);
    assert_eq!(log.records()[0].prev_hash, GENESIS_HASH);
    for pair in log.records().windows(2) {
        assert_eq!(pair[1].prev_hash, pair[0].hash);
    }
}

// IT-122: the exported JSONL verifies independently and reports a head hash.
#[test]
fn it_122_export_verifies_independently() {
    let log = sensitive_sink();
    let raw = log.export_jsonl().unwrap();
    let report = verify_export(&raw).unwrap();
    assert_eq!(report.records, 5);
    assert_eq!(report.head_hash, log.records().last().unwrap().hash);
    assert_eq!(report.genesis_hash, GENESIS_HASH);
}

// ST-003: a single edited event is rejected at the record index.
#[test]
fn st_003_tampered_export_is_detected() {
    let log = sensitive_sink();
    let tampered =
        log.export_jsonl()
            .unwrap()
            .replacen("headed.approval", "headed.approval.forged", 1);
    let error = verify_export(&tampered).unwrap_err();
    assert_eq!(error.code, "INTERNAL");
    assert!(error.message.contains("hash mismatch"), "{}", error.message);
    assert_eq!(verify_records(log.records()).unwrap(), 5);
}

// Reordering records is a prev-hash violation, not a silent success.
#[test]
fn reordered_records_are_rejected() {
    let log = sensitive_sink();
    let mut records = log.records().to_vec();
    records.swap(0, 1);
    assert!(matches!(
        verify_records(&records),
        Err(AuditViolation::BadSequence { at: 0, .. }) | Err(AuditViolation::BadPrevHash { at: 0 })
    ));
}
