//! TASK-070: full-chain concurrency admission and byte-budget limits.
//!
//! Upstream IDs: IT-061, IT-064, RT-004, CTR-060, CTR-061.
//! The host-level variants of IT-061/IT-064 live in `host_limits.rs` under
//! TASK-048; these tests re-exercise the same upstream contract through the
//! full chain (real state root + host dispatch + envelope capping).

use serde_json::{json, Value};
use std::time::Instant;
use xai_desktop_core::contract;
use xai_desktop_core::envelope::{Disposition, Envelope};
use xai_desktop_core::output::enforce_refmap_budget;
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
use xai_desktop_host::invoke::{cap_result, MAX_RESULT_BYTES};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

const CONTRACT_YAML: &str = include_str!("../../../../contracts/desktop/tool-contract.yaml");

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task070-limits-{tag}-{}",
        std::process::id()
    ))
}

fn host(tag: &str) -> (Host, std::path::PathBuf, String, String) {
    let root = temp_root(tag);
    let _ = std::fs::remove_dir_all(&root);
    let state = HostState::open(&root).unwrap();
    let token = "task070-token".to_owned();
    let nonce = "task070-nonce".to_owned();
    let config = HostConfig {
        platform: Platform::Macos,
        token: token.clone(),
        nonce: nonce.clone(),
        max_concurrency: contract::MAX_CONCURRENCY,
    };
    let host = Host::new(
        config,
        state,
        Box::new(InMemoryBackend::new(Platform::Macos)),
        Box::new(AllowAll),
        Box::new(AllowApprovals),
    );
    (host, root, token, nonce)
}

fn initialize(host: &mut Host, token: &str, nonce: &str) {
    let request = decode_line(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
    ))
    .unwrap();
    host.handle(&request).unwrap();
}

fn call(host: &mut Host, id: u64, method: &str, params: Value) -> Value {
    let request = decode_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap(),
    )
    .unwrap();
    host.handle(&request).unwrap().result.expect("result")
}

fn invoke(host: &mut Host, id: u64, request_id: &str, tool: &str) -> Value {
    call(
        host,
        id,
        "invoke",
        json!({"request_id": request_id, "tool": tool, "args": {}}),
    )
}

// IT-061: the ninth concurrent call is rejected inside the frozen budget and
// the slot is usable again once the in-flight work drains.
#[test]
fn it_061_full_chain_rejects_the_ninth_call_without_queueing() {
    let (mut host, root, token, nonce) = host("it061");
    initialize(&mut host, &token, &nonce);
    host.set_inflight_for_test(contract::MAX_CONCURRENCY);

    let started = Instant::now();
    let rejected = invoke(&mut host, 2, "req-061-rejected", "desktop_status");
    assert_eq!(rejected["envelope"]["error"]["code"], "CONCURRENCY_LIMIT");
    assert_eq!(rejected["envelope"]["disposition"]["retry"], "safe");
    assert!(
        started.elapsed().as_millis() < contract::CONCURRENCY_REJECT_MS as u128,
        "rejection took {:?}",
        started.elapsed()
    );
    let health = call(&mut host, 3, "health", json!({}));
    assert_eq!(health["active_calls"], contract::MAX_CONCURRENCY);

    host.set_inflight_for_test(0);
    let accepted = invoke(&mut host, 4, "req-061-accepted", "desktop_status");
    assert_eq!(accepted["envelope"]["ok"], true);
    let health = call(&mut host, 5, "health", json!({}));
    assert_eq!(health["active_calls"], 0);
    let _ = std::fs::remove_dir_all(root);
}

// IT-064: a >4 MiB result is capped with RESULT_TOO_LARGE and never panics.
#[test]
fn it_064_full_chain_oversized_result_is_result_too_large() {
    let (mut host, root, token, nonce) = host("it064");
    initialize(&mut host, &token, &nonce);
    assert_eq!(MAX_RESULT_BYTES, contract::MESSAGE_BYTES);

    let envelope = Envelope::success(
        "desktop_snapshot",
        json!({"tree": "x".repeat(MAX_RESULT_BYTES + 1)}),
        Disposition::NOT_DELIVERED_SAFE,
    );
    let capped = cap_result(envelope);
    assert!(!capped.ok);
    assert_eq!(capped.error.as_ref().unwrap().code, "RESULT_TOO_LARGE");
    assert!(capped.data.is_none());

    let health = call(&mut host, 2, "health", json!({}));
    assert_eq!(health["active_calls"], 0);
    assert_eq!(health["ok"], true);
    let _ = std::fs::remove_dir_all(root);
}

// RT-004: a 1 MiB refmap and a 4 MiB message are rejected explicitly with a
// recovery suggestion, never by aborting the process.
#[test]
fn rt_004_oversized_refmap_and_message_are_rejected_explicitly() {
    assert_eq!(contract::REFMAP_BYTES, 1024 * 1024);
    assert_eq!(contract::MESSAGE_BYTES, 4 * 1024 * 1024);

    enforce_refmap_budget(contract::REFMAP_BYTES, 4096).expect("1 MiB refmap is allowed");
    let error = enforce_refmap_budget(contract::REFMAP_BYTES + 1, 4097)
        .expect_err("1 MiB + 1 must be rejected");
    assert_eq!(error.code, "TREE_TOO_LARGE");
    let details = error.details.expect("actionable details");
    assert_eq!(details["limit"], contract::REFMAP_BYTES);
    assert_eq!(details["bytes"], contract::REFMAP_BYTES + 1);
    assert!(details["suggestion"].as_str().unwrap().len() > 10);

    let envelope = Envelope::success(
        "desktop_snapshot",
        json!({"tree": "y".repeat(contract::MESSAGE_BYTES)}),
        Disposition::NOT_DELIVERED_SAFE,
    );
    let capped = cap_result(envelope);
    assert!(!capped.ok);
    let error = capped.error.expect("capped error");
    assert_eq!(error.code, "RESULT_TOO_LARGE");
    assert!(error
        .recovery
        .as_deref()
        .is_some_and(|hint| !hint.is_empty()));
}

// CTR-060: concurrency 8 / ninth call 100 ms is frozen in the contract.
#[test]
fn ctr_060_concurrency_limits_match_the_frozen_contract() {
    assert_eq!(contract::MAX_CONCURRENCY, 8);
    assert_eq!(contract::CONCURRENCY_REJECT_MS, 100);
    assert!(
        CONTRACT_YAML.contains("maxConcurrency: 8"),
        "contract YAML must freeze maxConcurrency"
    );
    assert!(
        CONTRACT_YAML.contains("concurrencyRejectMs: 100"),
        "contract YAML must freeze concurrencyRejectMs"
    );
}

// CTR-061: 4 MiB message / 1 MiB refmap / 256 KiB text budgets are frozen.
#[test]
fn ctr_061_byte_budgets_match_the_frozen_contract() {
    assert_eq!(contract::MESSAGE_BYTES, 4 * 1024 * 1024);
    assert_eq!(contract::REFMAP_BYTES, 1024 * 1024);
    assert_eq!(contract::TEXT_OUTPUT_BYTES, 256 * 1024);
    for needle in [
        "messageBytes: 4194304",
        "refmapBytes: 1048576",
        "textOutputBytes: 262144",
    ] {
        assert!(CONTRACT_YAML.contains(needle), "missing {needle}");
    }
}
