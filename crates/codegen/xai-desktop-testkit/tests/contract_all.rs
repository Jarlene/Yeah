//! TASK-069: full contract consistency across YAML, build output and goldens.
//!
//! Upstream IDs: CTR-001..CTR-016, CTR-030..CTR-034, CTR-060..CTR-064,
//! CTR-070..CTR-074, CTR-100..CTR-104. Schema-specific IDs CTR-020..CTR-026
//! live in `xai-desktop-core/tests/schema_snapshot.rs`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{json, Value};
use xai_desktop_core::contract;
use xai_desktop_core::discovery::{self, PrepareOutcome};
use xai_desktop_core::envelope::{Delivery, Disposition, Envelope, Retry, RetryGate};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode, ErrorCategory};
use xai_desktop_core::output::{Output, PartialSnapshot};
use xai_desktop_core::policy::{AllowAll, DefaultPolicy, PolicyConfig, PolicyContext};
use xai_desktop_core::registry::{
    AccessClass, CommandGroup, ListContext, OutputKind, Platform, PlatformMask, Registry,
    SearchQuery, RESERVED_TOOL_NAMES,
};
use xai_desktop_host::handlers::interaction::{steps_for, InteractionRequest};
use xai_desktop_platform::matrix;

const CONTRACT_YAML: &str = include_str!("../../../../contracts/desktop/tool-contract.yaml");
const CORE_GOLDEN: &str = include_str!("../golden/core-tools.json");
const ERROR_GOLDEN: &str = include_str!("../golden/errors.json");

#[derive(Deserialize)]
struct CoreGolden {
    contract_version: String,
    tool_kind: String,
    tool_namespace: String,
    core_tools: Vec<String>,
}

#[derive(Deserialize)]
struct ErrorGolden {
    upstream: Vec<String>,
    grok_extensions: Vec<String>,
}

fn mac_context() -> PolicyContext {
    PolicyContext::for_visibility(Platform::Macos)
}

fn yaml_group_count(group: &str) -> usize {
    let start = CONTRACT_YAML
        .find("\n  groups:\n")
        .expect("contract must declare groups");
    let rest = &CONTRACT_YAML[start..];
    let end = rest
        .find("\n  coreTools:\n")
        .expect("groups must end before coreTools");
    let mut current = None;
    for line in rest[..end].lines() {
        if let Some(id) = line.strip_prefix("    - id: ") {
            current = Some(id.trim());
        } else if let Some(raw) = line.strip_prefix("      count: ") {
            if current == Some(group) {
                return raw.trim().parse().expect("group count must be an integer");
            }
        }
    }
    panic!("group {group} has no count");
}

fn expected_family_groups() -> BTreeMap<&'static str, usize> {
    BTreeMap::from([
        ("app_window", 10),
        ("observation", 8),
        ("interaction", 14),
        ("scroll", 2),
        ("keyboard", 3),
        ("mouse", 7),
        ("notifications", 4),
        ("clipboard", 3),
        ("wait", 1),
        ("system", 7),
        ("sandbox", 1),
        ("batch", 1),
    ])
}

fn expected_tool_groups() -> BTreeMap<CommandGroup, usize> {
    BTreeMap::from([
        (CommandGroup::AppWindow, 10),
        (CommandGroup::Observation, 8),
        (CommandGroup::Interaction, 14),
        (CommandGroup::Scroll, 2),
        (CommandGroup::Keyboard, 3),
        (CommandGroup::Mouse, 7),
        (CommandGroup::Notifications, 4),
        (CommandGroup::Clipboard, 3),
        (CommandGroup::Wait, 1),
        (CommandGroup::System, 10),
        (CommandGroup::Sandbox, 7),
        (CommandGroup::Batch, 1),
    ])
}

fn fnv1a(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x100000001b3);
    }
}

fn core_fingerprint() -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for spec in Registry::core() {
        for field in [spec.name, spec.summary, spec.args_schema_id] {
            fnv1a(&mut hash, field.as_bytes());
            fnv1a(&mut hash, &[0xff]);
        }
    }
    hash
}

fn failure_envelope(tool: &str, error: DesktopError) -> Envelope {
    Envelope::failure(tool, error, Disposition::NOT_DELIVERED_SAFE)
}

// CTR-001: family totals are frozen at 61 with a 57/4 split.
#[test]
fn ctr_001_family_totals_are_frozen() {
    let report = contract::report();
    assert_eq!(report.families, 61);
    assert_eq!(report.usable_families, 57);
    assert_eq!(report.reserved_families, 4);
    assert_eq!(contract::USABLE_FAMILY_COUNT, 57);
    assert_eq!(
        xai_desktop_core::registry::FAMILY_COUNT,
        contract::generated::CONTRACT_FAMILY_COUNT
    );
}

// CTR-002: the four reserved families are the key up/down and mouse up/down
// commands.
#[test]
fn ctr_002_reserved_family_split_is_frozen() {
    let reserved: BTreeSet<_> = Registry::all()
        .iter()
        .filter(|spec| spec.reserved)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(reserved.len(), 4);
    assert_eq!(
        reserved,
        RESERVED_TOOL_NAMES.into_iter().collect::<BTreeSet<_>>()
    );
}

// CTR-003: there are exactly seventy unique tool names.
#[test]
fn ctr_003_tool_names_are_seventy_and_unique() {
    let names: BTreeSet<_> = Registry::all().iter().map(|spec| spec.name).collect();
    assert_eq!(names.len(), 70);
    assert_eq!(Registry::all().len(), 70);
    Registry.validate_unique().unwrap();
}

// CTR-004: sixty-six tool names remain usable after the four reserved names.
#[test]
fn ctr_004_usable_tool_names_are_sixty_six() {
    assert_eq!(Registry::usable().count(), 66);
    assert_eq!(contract::USABLE_TOOL_NAME_COUNT, 66);
    assert_eq!(Registry::all().len() - Registry::usable().count(), 4);
}

// CTR-005: spec.coreTools and tools[].core select the same fifteen entries.
#[test]
fn ctr_005_core_tools_are_fifteen_and_consistent() {
    let core: BTreeSet<_> = Registry::core().map(|spec| spec.name).collect();
    let flag: BTreeSet<_> = Registry::all()
        .iter()
        .filter(|spec| spec.core)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(core.len(), 15);
    assert_eq!(core, flag);
    assert_eq!(contract::core_specs().len(), 15);
}

// CTR-006: every name follows the lower-case desktop_ pattern.
#[test]
fn ctr_006_naming_pattern_is_enforced() {
    for spec in Registry::all() {
        assert!(spec.name.starts_with("desktop_"), "{}", spec.name);
        assert!(
            spec.name
                .chars()
                .skip("desktop_".len())
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_'),
            "{}",
            spec.name
        );
        assert!(!spec.name.ends_with('_'), "{}", spec.name);
        assert_eq!(
            spec.name,
            xai_desktop_core::registry::derive_name(spec.family, spec.subcommand)
        );
    }
}

// CTR-007: the twelve family groups have the frozen family counts and the
// runtime expands to seventy tools.
#[test]
fn ctr_007_group_counts_match_the_contract() {
    let expected = expected_family_groups();
    let mut total = 0;
    for (group, count) in &expected {
        assert_eq!(yaml_group_count(group), *count, "{group}");
        total += count;
    }
    assert_eq!(total, 61);
    assert_eq!(contract::group_counts(), expected_tool_groups());
    assert_eq!(contract::group_counts().values().sum::<usize>(), 70);
}

// CTR-008: session has four commands, skills one, sandbox seven.
#[test]
fn ctr_008_subcommands_expand_to_the_frozen_surface() {
    let by_family = |family: &str| {
        Registry::all()
            .iter()
            .filter(|spec| spec.family == family)
            .map(|spec| spec.name)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        by_family("session"),
        BTreeSet::from([
            "desktop_session_start",
            "desktop_session_end",
            "desktop_session_list",
            "desktop_session_gc",
        ])
    );
    assert_eq!(by_family("skills"), BTreeSet::from(["desktop_skills_get"]));
    assert_eq!(
        by_family("sandbox"),
        BTreeSet::from([
            "desktop_sandbox_list",
            "desktop_sandbox_providers",
            "desktop_sandbox_create",
            "desktop_sandbox_start",
            "desktop_sandbox_exec",
            "desktop_sandbox_stop",
            "desktop_sandbox_delete",
        ])
    );
}

// CTR-009: no MCP/server aliases exist in the frozen registry.
#[test]
fn ctr_009_no_aliases_or_mcp_names_exist() {
    for spec in Registry::all() {
        assert!(!spec.name.contains("__"), "{}", spec.name);
        assert!(!spec.name.contains(':'), "{}", spec.name);
        assert!(!spec.name.contains('.'), "{}", spec.name);
        assert_eq!(Registry::get(spec.name).unwrap().name, spec.name);
    }
}

// CTR-010: all four reserved commands are outside the usable set.
#[test]
fn ctr_010_reserved_commands_are_not_usable() {
    for name in RESERVED_TOOL_NAMES {
        let spec = Registry::get(name).unwrap();
        assert!(spec.reserved, "{name}");
        assert!(!Registry::usable().any(|usable| usable.name == name));
    }
}

// CTR-011: find/get/is expose the observation argument contract and fail
// closed on missing refs.
#[test]
fn ctr_011_find_get_is_schemas_and_validation() {
    for name in ["desktop_find", "desktop_get", "desktop_is"] {
        assert!(contract::arg_schema(name).is_some(), "{name}");
        let spec = Registry::get(name).unwrap();
        assert_eq!(spec.group, CommandGroup::Observation, "{name}");
    }
    assert_eq!(
        contract::validate_args("desktop_get", &json!({}))
            .unwrap_err()
            .code,
        "INVALID_ARGS"
    );
    contract::validate_args("desktop_get", &json!({"ref":"ref-1"})).unwrap();
    contract::validate_args("desktop_is", &json!({"ref":"ref-1"})).unwrap();
}

// CTR-012: screenshots are an inline image block or a path, never both.
#[test]
fn ctr_012_screenshot_output_contract_is_exclusive() {
    let inline = xai_desktop_core::output::screenshot_output(None, "abc", 10);
    assert_eq!(inline.kind, "image_block");
    assert!(inline.image_block.is_some());
    assert!(inline.artifact_path.is_none());

    let file = xai_desktop_core::output::screenshot_output(Some("/tmp/a.png"), "abc", 10);
    assert_eq!(file.kind, "file");
    assert!(file.image_block.is_none());
    assert_eq!(file.artifact_path.as_deref(), Some("/tmp/a.png"));
}

// CTR-013: ref maps over 1 MiB fail with the complete diagnostic payload.
#[test]
fn ctr_013_refmap_limit_is_actionable() {
    let error = xai_desktop_core::output::enforce_refmap_budget(contract::REFMAP_BYTES + 1, 1_000)
        .unwrap_err();
    assert_eq!(error.code, "TREE_TOO_LARGE");
    let details = error.details.unwrap();
    for key in ["bytes", "limit", "ref_count", "suggestion"] {
        assert!(details.get(key).is_some(), "missing {key}: {details}");
    }
    assert_eq!(details["limit"], contract::REFMAP_BYTES);
}

// CTR-014: a partial snapshot is explicitly incomplete and carries truncation
// and identity evidence.
#[test]
fn ctr_014_partial_snapshot_fields_are_explicit() {
    let value = PartialSnapshot::new("snap-1", 12, 2).to_value();
    assert_eq!(value["complete"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["identity_unproven"], 2);
    assert_eq!(value["ref_count"], 12);
}

// CTR-015: snapshot output carries the four frozen fields from TR2.
#[test]
fn ctr_015_snapshot_output_fields_are_present() {
    let (mut host, root, token, nonce) = test_host("ctr015");
    initialize(&mut host, &token, &nonce);
    let result = invoke(&mut host, 2, "desktop_snapshot", json!({}));
    let data = &result["envelope"]["data"];
    for key in ["snapshot_id", "ref_count", "complete", "tree"] {
        assert!(data.get(key).is_some(), "snapshot missing {key}: {data}");
    }
    assert!(data["ref_count"].as_u64().unwrap() > 0);
    assert_eq!(data["complete"], true);
    let _ = std::fs::remove_dir_all(root);
}

// CTR-016: headless interaction result steps are semantic_api only.
#[test]
fn ctr_016_headless_steps_are_semantic_only() {
    let envelope = xai_desktop_host::handlers::interaction::handle(InteractionRequest {
        tool: "desktop_click",
        scope: None,
        enabled: true,
    });
    let steps = envelope.data.unwrap()["steps"].clone();
    assert_eq!(steps.as_array().unwrap().len(), 1);
    assert_eq!(steps[0]["kind"], "semantic_api");
    assert_ne!(steps[0]["kind"], "physical_synthetic");
    assert_eq!(steps_for("desktop_type")[0]["kind"], "semantic_api");
}

// CTR-030: reserved commands never produce a success envelope.
#[test]
fn ctr_030_reserved_command_envelope_is_action_not_supported() {
    let error = match discovery::prepare(
        "desktop_key_down",
        json!({"key":"a"}),
        &mac_context(),
        &AllowAll,
    ) {
        Err(PrepareOutcome::Rejected(error)) => error,
        other => panic!("unexpected {other:?}"),
    };
    let envelope = failure_envelope("desktop_key_down", error);
    assert!(!envelope.ok);
    assert_eq!(envelope.error.unwrap().code, "ACTION_NOT_SUPPORTED");
}

// CTR-031: success and failure envelopes retain the frozen v2.7 golden shape.
#[test]
fn ctr_031_envelope_golden_shape_is_stable() {
    let ok = serde_json::to_value(Envelope::success(
        "desktop_status",
        json!({"ok":true}),
        Disposition::NOT_DELIVERED_SAFE,
    ))
    .unwrap();
    assert_eq!(ok["version"], "2.7");
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["disposition"]["delivery"], "not_delivered");
    assert_eq!(ok["disposition"]["retry"], "safe");

    let bad = serde_json::to_value(failure_envelope(
        "desktop_click",
        DesktopError::new(DesktopErrorCode::ActionFailed, "boom"),
    ))
    .unwrap();
    assert_eq!(bad["version"], "2.7");
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "ACTION_FAILED");
    assert!(bad["error"]["recovery"].is_string());
    assert_eq!(bad["disposition"]["delivery"], "not_delivered");
}

// CTR-032: screenshot and sandbox outputs use their dedicated output kinds.
#[test]
fn ctr_032_screenshot_and_sandbox_output_kinds_are_distinct() {
    assert_eq!(
        Registry::get("desktop_screenshot").unwrap().output,
        OutputKind::ImageOrPath
    );
    assert_eq!(
        Registry::get("desktop_sandbox_exec").unwrap().output,
        OutputKind::SandboxStream
    );
    let output = xai_desktop_core::output::screenshot_output(None, "deadbeef", 4);
    assert_eq!(output.kind, "image_block");
    assert_eq!(output.image_block.unwrap().mime, "image/png");
}

// CTR-033: global flags are rejected before dispatch.
#[test]
fn ctr_033_global_flags_fail_as_invalid_args() {
    for tool in ["desktop_snapshot", "desktop_click", "desktop_batch"] {
        let error = contract::validate_args(tool, &json!({"headed":true})).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS", "{tool}");
        assert_eq!(error.details.unwrap()["argument"], "headed");
    }
}

// CTR-034: unknown fields and codes downgrade without losing the raw input.
#[test]
fn ctr_034_unknown_fields_and_codes_degrade() {
    let envelope = Envelope::from_json(
        r#"{"version":"2.7","ok":false,"command":"desktop_click","error":{"code":"BRAND_NEW","message":"future"},"disposition":{"delivery":"unknown","retry":"unsafe"},"future":{"kept":1}}"#,
    )
    .unwrap();
    assert_eq!(
        envelope.error.as_ref().unwrap().category(),
        ErrorCategory::Internal
    );
    assert_eq!(envelope.extra["future"]["kept"], 1);
    let json = serde_json::to_value(&envelope).unwrap();
    assert_eq!(json["future"]["kept"], 1);
}

// CTR-060: concurrency is capped at eight and the ninth call is rejected
// within the frozen budget.
#[test]
fn ctr_060_concurrency_limit_matches_the_contract() {
    assert_eq!(contract::MAX_CONCURRENCY, 8);
    assert_eq!(contract::CONCURRENCY_REJECT_MS, 100);
    assert!(
        CONTRACT_YAML.contains("maxConcurrency: 8")
            && CONTRACT_YAML.contains("concurrencyRejectMs: 100")
    );
}

// CTR-061: the message, refmap and text budgets are frozen.
#[test]
fn ctr_061_byte_limits_match_the_contract() {
    assert_eq!(contract::MESSAGE_BYTES, 4 * 1024 * 1024);
    assert_eq!(contract::REFMAP_BYTES, 1024 * 1024);
    assert_eq!(contract::TEXT_OUTPUT_BYTES, 256 * 1024);
    assert!(CONTRACT_YAML.contains("messageBytes: 4194304"));
    assert!(CONTRACT_YAML.contains("refmapBytes: 1048576"));
    assert!(CONTRACT_YAML.contains("textOutputBytes: 262144"));
}

// CTR-062: sandbox tools are macOS-only.
#[test]
fn ctr_062_sandbox_platform_is_macos_only() {
    let sandbox: Vec<_> = Registry::all()
        .iter()
        .filter(|spec| spec.family == "sandbox")
        .collect();
    assert_eq!(sandbox.len(), 7);
    for spec in sandbox {
        assert_eq!(spec.platforms.0, PlatformMask::MACOS, "{}", spec.name);
    }
}

// CTR-063: all four platform matrix entries are complete.
#[test]
fn ctr_063_platform_matrix_has_four_complete_entries() {
    let expected = [
        Platform::Macos,
        Platform::Windows,
        Platform::LinuxX11,
        Platform::LinuxWayland,
    ];
    let mut seen = BTreeSet::new();
    for platform in expected {
        let entry = matrix::for_platform(platform);
        assert_eq!(entry.platform, platform);
        assert!(!entry.min_version.is_empty());
        assert!(!entry.architectures.is_empty());
        assert!(!entry.surfaces.is_empty());
        assert!(matches!(entry.priority, "P0" | "P1"));
        assert!(seen.insert(entry.platform.as_str()));
    }
    assert_eq!(seen.len(), 4);
}

// CTR-064: Wayland is observation-only for pointer, keyboard and window
// control tools.
#[test]
fn ctr_064_wayland_is_observation_only() {
    for spec in Registry::all() {
        let control = matches!(
            spec.group,
            CommandGroup::Interaction
                | CommandGroup::Scroll
                | CommandGroup::Keyboard
                | CommandGroup::Mouse
        ) || matches!(
            spec.access,
            AccessClass::Act | AccessClass::Headed | AccessClass::Launch
        );
        if control {
            assert!(
                !spec.platforms.contains(Platform::LinuxWayland),
                "{} must not be a Wayland control tool",
                spec.name
            );
        }
    }
    assert!(Registry::get("desktop_snapshot")
        .unwrap()
        .platforms
        .contains(Platform::LinuxWayland));
    assert!(Registry::get("desktop_list_windows")
        .unwrap()
        .platforms
        .contains(Platform::LinuxWayland));
}

// CTR-070: the fifteen core tools match the golden list exactly.
#[test]
fn ctr_070_core_tools_match_the_golden() {
    let golden: CoreGolden = serde_json::from_str(CORE_GOLDEN).unwrap();
    assert_eq!(
        golden.contract_version,
        xai_desktop_core::TOOL_CONTRACT_VERSION
    );
    assert_eq!(golden.tool_kind, "Desktop");
    assert_eq!(golden.tool_namespace, "Desktop");
    let actual: BTreeSet<_> = Registry::core().map(|spec| spec.name).collect();
    let expected: BTreeSet<&str> = golden.core_tools.iter().map(String::as_str).collect();
    assert_eq!(actual.len(), expected.len());
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 15);
}

// CTR-071: disabled and denied tools are absent from list and search.
#[test]
fn ctr_071_disabled_and_denied_tools_are_not_discoverable() {
    let mut ctx = ListContext::new(Platform::Macos);
    let mut denied_config = PolicyConfig::enabled();
    denied_config.deny_tools.insert("desktop_type".to_owned());
    let denied = DefaultPolicy::new(denied_config);
    let listed = xai_desktop_core::registry::listed(&ctx, &denied);
    assert!(!listed.iter().any(|spec| spec.name == "desktop_type"));
    let hits = xai_desktop_core::registry::search(&SearchQuery::new("desktop_type"), &ctx, &denied)
        .unwrap();
    assert!(hits.is_empty());

    ctx.enabled = false;
    assert!(xai_desktop_core::registry::listed(&ctx, &AllowAll).is_empty());
}

// CTR-072: the four reserved commands are never callable.
#[test]
fn ctr_072_reserved_commands_are_never_callable() {
    let policy = DefaultPolicy::new(PolicyConfig::enabled());
    for name in RESERVED_TOOL_NAMES {
        match discovery::prepare(name, json!({}), &mac_context(), &policy) {
            Err(PrepareOutcome::Rejected(error)) => {
                assert_eq!(error.code, "ACTION_NOT_SUPPORTED", "{name}");
            }
            other => panic!("{name}: unexpected {other:?}"),
        }
    }
}

// CTR-073: description/schema fingerprints are stable across registrations.
#[test]
fn ctr_073_core_catalog_fingerprint_is_stable() {
    let first = core_fingerprint();
    let second = core_fingerprint();
    assert_eq!(first, second);
    assert_eq!(
        first, 7_969_938_522_432_049_779,
        "core catalog fingerprint drifted"
    );
}

// CTR-074: truncated outputs expose both `truncated` and `artifactPath`.
#[test]
fn ctr_074_truncated_output_fields_are_frozen() {
    let output = Output::text(&"x".repeat(300_000), Some("/tmp/full.txt"));
    let value = output.to_value();
    assert_eq!(value["truncated"], true);
    assert_eq!(value["artifactPath"], "/tmp/full.txt");
    assert!(value["text"].as_str().unwrap().len() < 300_000);
}

// CTR-100: eighteen upstream error codes are unique and classified.
#[test]
fn ctr_100_upstream_error_catalog_is_complete() {
    assert_eq!(DesktopErrorCode::UPSTREAM.len(), 18);
    let codes: BTreeSet<_> = DesktopErrorCode::UPSTREAM
        .iter()
        .map(|code| code.as_str())
        .collect();
    assert_eq!(codes.len(), 18);
    assert_eq!(
        DesktopErrorCode::PermDenied.category(),
        ErrorCategory::Permission
    );
    assert_eq!(
        DesktopErrorCode::TreeTooLarge.category(),
        ErrorCategory::Resource
    );
    assert_eq!(
        DesktopErrorCode::ActionNotSupported.category(),
        ErrorCategory::Unsupported
    );
}

// CTR-101: the 5x3 disposition grid is complete and only safe retries pass the
// gate.
#[test]
fn ctr_101_disposition_grid_and_retry_gate() {
    let deliveries = [
        Delivery::NotDelivered,
        Delivery::DeliveryUncertain,
        Delivery::DeliveredUnverified,
        Delivery::DeliveredVerified,
        Delivery::Unknown,
    ];
    let retries = [Retry::Safe, Retry::Unsafe, Retry::Unknown];
    for delivery in deliveries {
        for retry in retries {
            let disposition = Disposition { delivery, retry };
            let round_trip: Disposition =
                serde_json::from_str(&serde_json::to_string(&disposition).unwrap()).unwrap();
            assert_eq!(round_trip, disposition);
        }
    }
    let gate = RetryGate::default();
    let safe = failure_envelope(
        "desktop_click",
        DesktopError::new(DesktopErrorCode::Timeout, "deadline"),
    );
    assert!(gate.should_retry(&safe, 0, true));
    assert!(!gate.should_retry(&safe, 0, false));
    let mut uncertain = failure_envelope(
        "desktop_click",
        DesktopError::new(DesktopErrorCode::Timeout, "deadline"),
    );
    uncertain.disposition = Disposition {
        delivery: Delivery::DeliveryUncertain,
        retry: Retry::Safe,
    };
    assert!(!RetryGate::default().should_retry(&uncertain, 0, true));
}

// CTR-102: unknown codes degrade to Internal without panic or retry.
#[test]
fn ctr_102_unknown_error_codes_degrade_to_internal() {
    assert!(DesktopErrorCode::from_code("BRAND_NEW").is_none());
    let error = DesktopError {
        code: "BRAND_NEW".into(),
        message: "future".into(),
        details: None,
        recovery: None,
        requires_fresh_snapshot: false,
        extra: Default::default(),
    };
    assert_eq!(error.category(), ErrorCategory::Internal);
    assert!(!error.retryable());
}

// CTR-103: every code has a non-empty recovery hint and stale/freshness can be
// represented.
#[test]
fn ctr_103_every_error_has_recovery_guidance() {
    for code in DesktopErrorCode::UPSTREAM
        .iter()
        .chain(DesktopErrorCode::GROK_EXTENSIONS.iter())
    {
        let error = DesktopError::new(*code, "x");
        assert!(
            error
                .recovery
                .as_deref()
                .is_some_and(|hint| !hint.is_empty()),
            "{code:?}"
        );
    }
    assert!(
        DesktopError::new(DesktopErrorCode::StaleRef, "stale")
            .fresh_snapshot()
            .requires_fresh_snapshot
    );
}

// CTR-104: seven Grok extensions are unique and never shadow upstream codes.
#[test]
fn ctr_104_grok_error_extensions_are_complete() {
    let golden: ErrorGolden = serde_json::from_str(ERROR_GOLDEN).unwrap();
    assert_eq!(golden.upstream.len(), 18);
    assert_eq!(golden.grok_extensions.len(), 7);
    let upstream: BTreeSet<_> = DesktopErrorCode::UPSTREAM
        .iter()
        .map(|code| code.as_str())
        .collect();
    let extensions: BTreeSet<_> = DesktopErrorCode::GROK_EXTENSIONS
        .iter()
        .map(|code| code.as_str())
        .collect();
    assert_eq!(extensions.len(), 7);
    assert!(extensions.is_disjoint(&upstream));
    assert_eq!(
        extensions,
        golden.grok_extensions.iter().map(String::as_str).collect()
    );
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task069-contract-{tag}-{}",
        std::process::id()
    ))
}

fn test_host(
    tag: &str,
) -> (
    xai_desktop_host::dispatch::Host,
    std::path::PathBuf,
    String,
    String,
) {
    use xai_desktop_core::policy::AllowAll;
    use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
    use xai_desktop_host::state::HostState;
    use xai_desktop_platform::backends::InMemoryBackend;

    let root = temp_root(tag);
    let _ = std::fs::remove_dir_all(&root);
    let state = HostState::open(&root).unwrap();
    let token = format!("task069-{tag}-token");
    let nonce = format!("task069-{tag}-nonce");
    let host = Host::new(
        HostConfig {
            platform: Platform::Macos,
            token: token.clone(),
            nonce: nonce.clone(),
            max_concurrency: 8,
        },
        state,
        Box::new(InMemoryBackend::new(Platform::Macos)),
        Box::new(AllowAll),
        Box::new(AllowApprovals),
    );
    (host, root, token, nonce)
}

fn initialize(host: &mut xai_desktop_host::dispatch::Host, token: &str, nonce: &str) {
    let request = xai_desktop_host::rpc::decode_line(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
    ))
    .unwrap();
    let response = host.handle(&request).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
}

fn invoke(host: &mut xai_desktop_host::dispatch::Host, id: u64, tool: &str, args: Value) -> Value {
    let request = xai_desktop_host::rpc::decode_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "invoke",
            "params": {"request_id": format!("req-{id}"), "tool": tool, "args": args},
        }))
        .unwrap(),
    )
    .unwrap();
    host.handle(&request).unwrap().result.expect("host result")
}
