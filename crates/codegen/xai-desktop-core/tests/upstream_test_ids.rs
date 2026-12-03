//! Upstream test-ID traceability for the migrated core contract.
//!
//! Every test name carries the frozen ID from
//! `nodes/03-方案设计-48b5a91a/03-测试与验收设计.md`; the behaviour itself
//! already lives in the crate unit tests, this file pins the ID and a
//! black-box assertion so a reviewer can run one ID at a time.

use std::collections::BTreeMap;

use xai_desktop_core::contract;
use xai_desktop_core::envelope::{Delivery, Disposition, Envelope, Retry, RetryGate};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode, ErrorCategory};
use xai_desktop_core::ids::{AgentId, RefId, SessionId, SnapshotId, ToolName};
use xai_desktop_core::policy::{
    AllowAll, DefaultPolicy, DenyAll, PolicyConfig, PolicyContext, PolicyDecision, PolicyReason,
    ToolPolicy,
};
use xai_desktop_core::registry::{ListContext, Platform, Registry, SearchQuery};
use xai_desktop_core::session::{make_snapshot, RefEntry, SessionStore};
use xai_desktop_core::truncate::{truncate_default, truncate_text};

fn success(command: &str) -> Envelope {
    Envelope::success(
        command,
        serde_json::json!({"ok": true}),
        Disposition::NOT_DELIVERED_SAFE,
    )
}

// UT-030: the success envelope is v2.7 and validates.
#[test]
fn ut_030_success_envelope_is_v27() {
    let env = success("status");
    assert_eq!(env.version, "2.7");
    env.validate().unwrap();
    let json = serde_json::to_string(&env).unwrap();
    assert!(json.contains("\"version\":\"2.7\""));
}

// UT-031: a failure envelope keeps isError and the full error body.
#[test]
fn ut_031_failure_envelope_keeps_error() {
    let env = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::PermDenied, "not granted"),
        Disposition::NOT_DELIVERED_SAFE,
    );
    assert!(!env.ok);
    assert_eq!(env.error.as_ref().unwrap().code, "PERM_DENIED");
    env.validate().unwrap();
}

// UT-001: SessionId accepts legal ids and rejects empty/oversized/separators.
#[test]
fn ut_001_session_ids_validate() {
    assert!(SessionId::parse("s-1").is_ok());
    for bad in ["", "a/b", "a\\b", "a\nb", "..", "a:b"] {
        assert!(SessionId::parse(bad).is_err(), "{bad:?}");
    }
    assert!(SessionId::parse(&"x".repeat(65)).is_err());
}

// UT-002: path traversal segments are rejected by safe_join.
#[test]
fn ut_002_path_traversal_is_rejected() {
    let root = xai_desktop_core::path::StateLayout::new("/tmp/cos1967-state");
    for bad in ["../escape", "/etc/passwd", "..", "a/../../b", "a\u{0}b"] {
        assert!(root.safe_join(bad).is_err(), "{bad:?} must be rejected");
    }
    assert!(root.safe_join("ok").is_ok());
}

// UT-003: ToolName only accepts desktop_[a-z0-9_]+ within the length budget.
#[test]
fn ut_003_tool_names_validate() {
    assert!(ToolName::parse("desktop_click").is_ok());
    assert!(ToolName::parse("click").is_err());
    assert!(ToolName::parse("desktop_Click").is_err());
    assert!(ToolName::parse("desktop_").is_err());
    assert!(ToolName::parse(&format!("desktop_{}", "x".repeat(130))).is_err());
}

// UT-060: an unknown envelope version fails closed but still round-trips.
#[test]
fn ut_060_unknown_version_fails_closed() {
    let raw = r#"{"version":"2.8","ok":true,"command":"status","data":{},"disposition":{"delivery":"not_delivered","retry":"safe"},"future":{"kept":1}}"#;
    let env = Envelope::from_json(raw).unwrap();
    assert!(env.validate().is_err());
    assert_eq!(env.extra.get("future").unwrap()["kept"], 1);
}

// UT-005: subcommands expand to stable desktop_ tool names.
#[test]
fn ut_005_subcommand_expansion() {
    for name in [
        "desktop_session_start",
        "desktop_session_end",
        "desktop_close_app",
        "desktop_list_windows",
    ] {
        assert!(Registry::get(name).is_some(), "missing {name}");
    }
}

// UT-034: only not-delivered + safe + idempotent + retryable categories retry.
#[test]
fn ut_034_retry_gate_is_narrow() {
    let gate = RetryGate::default();
    let mut env = Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::Timeout, "deadline"),
        Disposition::NOT_DELIVERED_SAFE,
    );
    assert!(gate.should_retry(&env, 0, true));
    assert!(!gate.should_retry(&env, 0, false));
    env.disposition = Disposition {
        delivery: Delivery::DeliveredUnverified,
        retry: Retry::Safe,
    };
    assert!(!gate.should_retry(&env, 0, true));
}

// UT-032: every error carries a category and stable code string.
#[test]
fn ut_032_error_categories_are_total() {
    for code in DesktopErrorCode::UPSTREAM
        .into_iter()
        .chain(DesktopErrorCode::GROK_EXTENSIONS)
    {
        let err = DesktopError::new(code, "x");
        assert_eq!(err.code, code.as_str());
        let _ = err.category();
    }
}

// UT-041: truncation is explicit and keeps a byte budget.
#[test]
fn ut_041_truncation_is_explicit() {
    assert!(!truncate_text("abc", 3, None).truncated);
    let cut = truncate_text("abcdef", 4, Some("artifacts/out.txt"));
    assert!(cut.truncated);
    assert!(cut.original_bytes == 6);
    assert_eq!(cut.artifact_path.as_deref(), Some("artifacts/out.txt"));
    let big = "x".repeat(contract::TEXT_OUTPUT_BYTES + 1);
    assert!(truncate_default(&big, None).truncated);
}

// UT-038: unknown codes fail closed to INTERNAL while keeping the code.
#[test]
fn ut_038_unknown_code_is_internal() {
    let err = DesktopError {
        code: "FUTURE_CODE".to_owned(),
        message: "x".to_owned(),
        details: None,
        recovery: None,
        requires_fresh_snapshot: false,
        extra: Default::default(),
    };
    assert_eq!(err.category(), ErrorCategory::Internal);
}

// UT-100: the disposition grid is a closed, serialisable set.
#[test]
fn ut_100_disposition_grid_round_trips() {
    for delivery in [
        Delivery::NotDelivered,
        Delivery::DeliveryUncertain,
        Delivery::DeliveredUnverified,
        Delivery::DeliveredVerified,
        Delivery::Unknown,
    ] {
        for retry in [Retry::Safe, Retry::Unsafe, Retry::Unknown] {
            let disposition = Disposition { delivery, retry };
            let json = serde_json::to_string(&disposition).unwrap();
            let back: Disposition = serde_json::from_str(&json).unwrap();
            assert_eq!(back, disposition);
        }
    }
    assert!(Disposition::NOT_DELIVERED_SAFE.is_auto_retryable_delivery());
    assert!(!Disposition::UNKNOWN_UNSAFE.is_auto_retryable_delivery());
}

// CTR-001/002/003/004: the frozen counts and invariants.
#[test]
fn ctr_001_002_003_004_contract_counts_and_invariants() {
    let report = contract::report();
    assert!(report.matches_contract(), "{report:?}");
    assert_eq!(report.families, 61);
    assert_eq!(report.usable_families, 57);
    assert_eq!(report.tool_names, 70);
    assert_eq!(report.usable_tool_names, 66);
    assert_eq!(report.core_tools, 15);
    assert_eq!(report.groups, 12);
    contract::validate().unwrap();
}

// CTR-020: every tool has an object argument schema.
#[test]
fn ctr_020_every_tool_schema_validates() {
    for spec in Registry::all() {
        assert!(!spec.args_schema_id.is_empty(), "{}", spec.name);
        assert!(
            contract::arg_schema(spec.name).is_some(),
            "{} has no schema",
            spec.name
        );
    }
}

// Registry names are unique and follow the desktop_ rule.
#[test]
fn registry_names_are_unique() {
    let mut seen = std::collections::BTreeSet::new();
    for spec in Registry::all() {
        assert!(seen.insert(spec.name), "duplicate {}", spec.name);
        assert!(spec.name.starts_with("desktop_"), "{}", spec.name);
    }
    Registry.validate_unique().unwrap();
}

// UT-008: a duplicate tool name is rejected instead of silently overwritten.
#[test]
fn ut_008_duplicate_tool_names_are_rejected() {
    use xai_desktop_core::registry::find_duplicate;

    assert_eq!(find_duplicate(["desktop_click", "desktop_type"]), None);
    assert_eq!(
        find_duplicate(["desktop_click", "desktop_type", "desktop_click"]),
        Some("desktop_click")
    );
    Registry.validate_unique().unwrap();
}

// UT-009: an unknown target is PLATFORM_NOT_SUPPORTED, never an empty backend.
#[test]
fn ut_009_unknown_platform_target_is_unsupported() {
    assert_eq!(
        Platform::from_target("aarch64-apple-darwin").unwrap(),
        Platform::Macos
    );
    assert_eq!(
        Platform::from_target("x86_64-pc-windows-msvc").unwrap(),
        Platform::Windows
    );
    assert_eq!(
        Platform::from_target("x86_64-unknown-linux-gnu").unwrap(),
        Platform::LinuxX11
    );
    let error = Platform::from_target("sparc-unknown-none").unwrap_err();
    assert_eq!(error.code, "PLATFORM_NOT_SUPPORTED");
}

// UT-010: major/minor/patch ordering is lexicographic and total.
#[test]
fn ut_010_semver_orders_major_minor_patch() {
    use xai_desktop_core::contract::SemVer;

    let a = SemVer::parse("1.0.0").unwrap();
    let b = SemVer::parse("1.0.1").unwrap();
    let c = SemVer::parse("1.1.0").unwrap();
    let d = SemVer::parse("2.0.0").unwrap();
    assert!(a < b && b < c && c < d);
    assert!(a.is_major_compatible_with(b));
    assert!(!a.is_major_compatible_with(d));
    assert_eq!(SemVer::parse("1.0").map(|v| v.major), None);
    assert_eq!(SemVer::parse("x.y.z").map(|v| v.major), None);
    assert_eq!(SemVer::parse("1.2.3-beta.1").unwrap().patch, 3);
}

// UT-039: unknown envelope fields survive a round trip instead of panicking.
#[test]
fn ut_039_unknown_fields_are_preserved() {
    let raw = r#"{"version":"2.7","ok":true,"command":"status","data":{},"disposition":{"delivery":"not_delivered","retry":"safe"},"future":{"nested":[1,2,3]}}"#;
    let env = Envelope::from_json(raw).unwrap();
    env.validate().unwrap();
    assert_eq!(env.extra.get("future").unwrap()["nested"][1], 2);
    let again = serde_json::to_value(&env).unwrap();
    assert_eq!(again["future"]["nested"][2], 3);
}

// CTR-031: success and failure envelopes keep the frozen golden shape.
#[test]
fn ctr_031_success_and_failure_envelope_golden() {
    let ok = serde_json::to_value(success("status")).unwrap();
    assert_eq!(ok["version"], "2.7");
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["command"], "status");
    assert_eq!(ok["disposition"]["delivery"], "not_delivered");
    assert_eq!(ok["disposition"]["retry"], "safe");
    assert!(ok.get("error").is_none());

    let bad = serde_json::to_value(Envelope::failure(
        "click",
        DesktopError::new(DesktopErrorCode::ActionFailed, "boom"),
        Disposition::UNKNOWN_UNSAFE,
    ))
    .unwrap();
    assert_eq!(bad["version"], "2.7");
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "ACTION_FAILED");
    assert_eq!(bad["error"]["message"], "boom");
    assert!(bad["error"]["recovery"].is_string());
    assert_eq!(bad["disposition"]["delivery"], "unknown");
    assert_eq!(bad["disposition"]["retry"], "unsafe");
    assert!(bad.get("data").is_none());
}

// UT-020: should_list returns core tools that the policy allows.
#[test]
fn ut_020_list_is_core_and_platform_aware() {
    let policy = AllowAll;
    let mac = ListContext::new(Platform::Macos);
    let listed = xai_desktop_core::registry::listed(&mac, &policy);
    assert_eq!(listed.len(), 15);
    assert!(listed.iter().all(|spec| spec.core));
    let wayland = ListContext::new(Platform::LinuxWayland);
    let wayland_listed = xai_desktop_core::registry::listed(&wayland, &policy);
    assert!(wayland_listed.len() <= listed.len());
}

// UT-021: should_list is false for every non-core tool.
#[test]
fn ut_021_non_core_tools_are_not_listed() {
    let ctx = ListContext::new(Platform::Macos);
    for spec in Registry::all().iter().filter(|spec| !spec.core) {
        assert!(!xai_desktop_core::registry::should_list(
            spec, &ctx, &AllowAll
        ));
    }
}

// UT-022: Disabled/Deny decisions remove a tool from should_list.
#[test]
fn ut_022_disabled_and_denied_tools_are_not_listed() {
    let ctx = ListContext::new(Platform::Macos);
    let spec = Registry::core().next().unwrap();
    assert!(xai_desktop_core::registry::should_list(
        spec, &ctx, &AllowAll
    ));
    assert!(!xai_desktop_core::registry::should_list(
        spec, &ctx, &DenyAll
    ));
    let mut config = PolicyConfig::enabled();
    config.enabled = false;
    let disabled = DefaultPolicy::new(config);
    assert!(!xai_desktop_core::registry::should_list(
        spec, &ctx, &disabled
    ));
}

// UT-023: search never returns tools hidden by Disabled/Deny.
#[test]
fn ut_023_search_excludes_disabled_and_denied() {
    let ctx = ListContext::new(Platform::Macos);
    let denied =
        xai_desktop_core::registry::search(&SearchQuery::new("snapshot"), &ctx, &DenyAll).unwrap();
    assert!(denied.is_empty());
}

// UT-021/UT-023: search validates input and honours the limit.
#[test]
fn search_validates_and_filters() {
    let policy = AllowAll;
    let ctx = ListContext::new(Platform::Macos);
    assert!(SearchQuery::new("  ").validate().is_err());
    let mut query = SearchQuery::new("snapshot");
    query.limit = 3;
    let hits = xai_desktop_core::registry::search(&query, &ctx, &policy).unwrap();
    assert!(!hits.is_empty());
    assert!(hits.len() <= 3);
    assert!(hits.iter().all(|hit| !hit.name.is_empty()));
}

// UT-028: reserved commands are denied before any allow policy applies.
#[test]
fn ut_028_reserved_tools_are_always_denied() {
    let policy = DefaultPolicy::new(PolicyConfig::enabled());
    for spec in Registry::all() {
        let decision = policy.decide(spec, &PolicyContext::for_visibility(Platform::Macos));
        if spec.reserved {
            assert!(matches!(
                decision,
                PolicyDecision::Deny(PolicyReason::Reserved)
            ));
        }
    }
}

// UT-050/UT-051: session start/end are idempotent.
#[test]
fn ut_050_ut_051_session_start_end_are_idempotent() {
    let mut store = SessionStore::new();
    let session = SessionId::parse("s1").unwrap();
    let agent = AgentId::parse("a1").unwrap();
    store.start(session.clone(), agent.clone(), None).unwrap();
    store.start(session.clone(), agent, None).unwrap();
    assert!(store.is_active(&session));
    store.end(&session).unwrap();
    store.end(&session).unwrap();
    assert!(!store.is_active(&session));
}

// UT-053: refs are scoped to the active session.
#[test]
fn ut_053_refs_are_session_scoped() {
    let mut store = SessionStore::new();
    let session = SessionId::parse("s1").unwrap();
    store
        .start(session.clone(), AgentId::parse("a1").unwrap(), None)
        .unwrap();
    let mut refs = BTreeMap::new();
    refs.insert(
        "e1".to_owned(),
        RefEntry {
            element_index: 0,
            role: "button".to_owned(),
            name: "OK".to_owned(),
            bounds: [0, 0, 10, 10],
            states: Vec::new(),
            identity_unproven: false,
        },
    );
    let snapshot_id = SnapshotId::parse("snap1").unwrap();
    let snapshot = make_snapshot(snapshot_id.clone(), refs, true);
    store.add_snapshot(&session, snapshot).unwrap();
    let ref_id = RefId::parse("e1").unwrap();
    assert!(store.resolve_ref(&session, &snapshot_id, &ref_id).is_ok());
    store.end(&session).unwrap();
    assert!(store.resolve_ref(&session, &snapshot_id, &ref_id).is_err());
}
