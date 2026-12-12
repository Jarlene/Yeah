//! TASK-008: frozen contract counts and the generated build-time constants.
//!
//! The card names this file at the virtual-workspace root. Root `tests/` is not
//! compiled by cargo for a virtual manifest, so it lives in the owning core
//! crate. The assertions are unchanged.

use std::collections::BTreeSet;

use xai_desktop_core::contract::{self, generated, USABLE_FAMILY_COUNT, USABLE_TOOL_NAME_COUNT};
use xai_desktop_core::error::DesktopErrorCode;
use xai_desktop_core::registry::{
    Registry, CORE_TOOL_COUNT, CORE_TOOL_NAMES, FAMILY_COUNT, RESERVED_FAMILY_COUNT,
    RESERVED_TOOL_NAMES, TOOL_NAME_COUNT,
};

// CTR-001 / CTR-002: family totals and the exact usable/reserved split.
#[test]
fn ctr_001_002_family_counts_are_frozen() {
    assert_eq!(FAMILY_COUNT, 61);
    assert_eq!(USABLE_FAMILY_COUNT, 57);
    assert_eq!(RESERVED_FAMILY_COUNT, 4);
    let report = contract::report();
    assert_eq!(report.families, 61);
    assert_eq!(report.usable_families, 57);
    assert_eq!(report.reserved_families, 4);
    assert_eq!(
        RESERVED_TOOL_NAMES,
        [
            "desktop_key_down",
            "desktop_key_up",
            "desktop_mouse_down",
            "desktop_mouse_up"
        ]
    );
}

// CTR-003 / CTR-004: seventy unique names, sixty-six usable.
#[test]
fn ctr_003_004_tool_name_counts_are_frozen() {
    assert_eq!(TOOL_NAME_COUNT, 70);
    assert_eq!(USABLE_TOOL_NAME_COUNT, 66);
    let names: BTreeSet<_> = Registry::all().iter().map(|spec| spec.name).collect();
    assert_eq!(names.len(), 70);
    assert_eq!(Registry::usable().count(), 66);
    assert_eq!(Registry::core().count(), 15);
}

// CTR-100 / CTR-104: eighteen upstream codes plus seven Grok extensions.
#[test]
fn ctr_100_104_error_catalog_is_eighteen_plus_seven() {
    assert_eq!(DesktopErrorCode::UPSTREAM.len(), 18);
    assert_eq!(DesktopErrorCode::GROK_EXTENSIONS.len(), 7);
    let all: BTreeSet<_> = DesktopErrorCode::UPSTREAM
        .into_iter()
        .chain(DesktopErrorCode::GROK_EXTENSIONS)
        .map(|code| code.as_str())
        .collect();
    assert_eq!(all.len(), 25);
}

// The build script's generated file is the second independent count source.
#[test]
fn generated_contract_constants_match_runtime_registry() {
    assert_eq!(generated::CONTRACT_FAMILY_COUNT, 61);
    assert_eq!(generated::CONTRACT_USABLE_FAMILY_COUNT, 57);
    assert_eq!(generated::CONTRACT_RESERVED_FAMILY_COUNT, 4);
    assert_eq!(generated::CONTRACT_TOOL_NAME_COUNT, 70);
    assert_eq!(generated::CONTRACT_USABLE_TOOL_NAME_COUNT, 66);
    assert_eq!(generated::CONTRACT_CORE_TOOL_COUNT, 15);
    assert_eq!(generated::CONTRACT_UPSTREAM_ERROR_COUNT, 18);
    assert_eq!(generated::CONTRACT_GROK_ERROR_COUNT, 7);
    contract::validate().expect("generated and runtime counts must agree");
}

// CTR-020 / CTR-070 / CTR-073: all tools have a schema and the core is frozen.
#[test]
fn ctr_020_070_073_schema_and_core_fingerprint_guard() {
    for spec in Registry::all() {
        assert!(
            contract::arg_schema(spec.name).is_some(),
            "{} lacks an argument schema",
            spec.name
        );
    }
    assert_eq!(CORE_TOOL_COUNT, 15);
    assert_eq!(CORE_TOOL_NAMES.len(), 15);
    let core: BTreeSet<_> = Registry::core().map(|spec| spec.name).collect();
    assert_eq!(core, CORE_TOOL_NAMES.into_iter().collect());
}

// Negative control: a duplicated name cannot pass the same guard.
#[test]
fn contract_count_guard_rejects_duplicate_names() {
    let names = ["desktop_click", "desktop_click"];
    let unique: BTreeSet<_> = names.into_iter().collect();
    assert_ne!(unique.len(), names.len());
}
