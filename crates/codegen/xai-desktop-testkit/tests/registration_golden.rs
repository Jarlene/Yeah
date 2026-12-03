//! TASK-055: frozen catalog goldens independent of the grok adapter crate.

use xai_desktop_core::policy::PolicyContext;
use xai_desktop_core::policy::{AllowAll, DefaultPolicy, PolicyConfig, PolicyDecision, ToolPolicy};
use xai_desktop_core::registry::{listed, search, ListContext, Platform, Registry, SearchQuery};

const GOLDEN: [&str; 15] = [
    "desktop_launch",
    "desktop_list_windows",
    "desktop_focus_window",
    "desktop_snapshot",
    "desktop_find",
    "desktop_get",
    "desktop_screenshot",
    "desktop_click",
    "desktop_type",
    "desktop_set_value",
    "desktop_press",
    "desktop_status",
    "desktop_permissions",
    "desktop_version",
    "desktop_session_start",
];

fn mac() -> ListContext {
    ListContext::new(Platform::Macos)
}

fn fnv1a(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x100000001b3);
    }
}

fn core_fingerprint() -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for spec in Registry::core() {
        for field in [spec.name, spec.summary, spec.args_schema_id] {
            fnv1a(&mut h, field.as_bytes());
            fnv1a(&mut h, &[0xff]);
        }
    }
    h
}

// CTR-070: the runtime core list is exactly the frozen 15 names.
#[test]
fn ctr_070_core_catalog_is_the_frozen_fifteen() {
    let actual: Vec<_> = listed(&mac(), &AllowAll)
        .iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(actual, GOLDEN.to_vec());

    let mut sorted = GOLDEN.to_vec();
    sorted.sort_unstable();
    let mut registry: Vec<_> = Registry::core().map(|spec| spec.name).collect();
    registry.sort_unstable();
    assert_eq!(registry, sorted);
}

// CTR-071: disabled / denied tools are not discoverable through list or search.
#[test]
fn ctr_071_disabled_and_denied_tools_are_not_discoverable() {
    let mut ctx = mac();
    ctx.enabled = false;
    assert!(listed(&ctx, &AllowAll).is_empty());

    let mut config = PolicyConfig::enabled();
    config.enterprise_deny.insert("desktop_type".to_owned());
    let policy = DefaultPolicy::new(config);
    let listed_tools = listed(&mac(), &policy);
    assert_eq!(listed_tools.len(), 14);
    assert!(!listed_tools.iter().any(|spec| spec.name == "desktop_type"));

    let hits = search(&SearchQuery::new("desktop_type"), &mac(), &policy).unwrap();
    assert!(hits.is_empty(), "denied tool leaked into search: {hits:?}");

    // Sanity: the same tool is discoverable when not denied.
    let allowed = search(&SearchQuery::new("desktop_type"), &mac(), &AllowAll).unwrap();
    assert!(allowed.iter().any(|hit| hit.name == "desktop_type"));

    // Reserved tools are always withheld even under AllowAll.
    let spec = Registry::get("desktop_key_down").unwrap();
    assert_eq!(
        DefaultPolicy::new(PolicyConfig::enabled())
            .decide(spec, &PolicyContext::for_visibility(Platform::Macos)),
        PolicyDecision::Deny(xai_desktop_core::policy::PolicyReason::Reserved)
    );
}

// CTR-073: description/schema fingerprint is stable across registrations.
#[test]
fn ctr_073_core_fingerprint_is_stable() {
    let first = core_fingerprint();
    let second = core_fingerprint();
    assert_eq!(first, second);
    assert_ne!(first, 0);
    // Frozen at this commit; any silent description/schema drift fails here.
    assert_eq!(
        first, 7_969_938_522_432_049_779,
        "core catalog fingerprint drifted"
    );
}
