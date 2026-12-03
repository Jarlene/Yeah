//! TASK-048 concurrency and result-size limits.

use serde_json::{json, Value};
use std::time::Instant;
use xai_desktop_core::contract;
use xai_desktop_core::envelope::{Disposition, Envelope};
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
use xai_desktop_host::invoke::{cap_result, MAX_RESULT_BYTES};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task048-limits-{tag}-{}",
        std::process::id()
    ))
}

fn host(tag: &str, max_concurrency: usize) -> (Host, std::path::PathBuf, String, String) {
    let root = temp_root(tag);
    let _ = std::fs::remove_dir_all(&root);
    let state = HostState::open(&root).unwrap();
    let token = "task048-token".to_owned();
    let nonce = "task048-nonce".to_owned();
    let config = HostConfig {
        platform: Platform::Macos,
        token: token.clone(),
        nonce: nonce.clone(),
        max_concurrency,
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

fn invoke(host: &mut Host, id: u64, request_id: &str, tool: &str) -> Value {
    let request = decode_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "invoke",
            "params": {"request_id": request_id, "tool": tool, "args": {}},
        }))
        .unwrap(),
    )
    .unwrap();
    host.handle(&request)
        .unwrap()
        .result
        .expect("invoke result")
}

// IT-061: eight slots are admitted; the ninth is rejected in <=100 ms.
#[test]
fn it_061_ninth_concurrent_call_is_rejected_without_queueing() {
    let (mut host, root, token, nonce) = host("it061", contract::MAX_CONCURRENCY);
    initialize(&mut host, &token, &nonce);
    host.set_inflight_for_test(contract::MAX_CONCURRENCY);
    let started = Instant::now();
    let result = invoke(&mut host, 2, "req-limit", "desktop_status");
    assert_eq!(result["envelope"]["error"]["code"], "CONCURRENCY_LIMIT");
    assert_eq!(result["envelope"]["disposition"]["retry"], "safe");
    assert!(
        started.elapsed().as_millis() < contract::CONCURRENCY_REJECT_MS as u128,
        "rejection took {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(root);
}

// IT-064: a >4 MiB result becomes RESULT_TOO_LARGE without panic.
#[test]
fn it_064_oversized_result_is_result_too_large() {
    assert_eq!(MAX_RESULT_BYTES, contract::MESSAGE_BYTES);
    let envelope = Envelope::success(
        "desktop_snapshot",
        json!({"blob": "x".repeat(MAX_RESULT_BYTES)}),
        Disposition::NOT_DELIVERED_SAFE,
    );
    let capped = cap_result(envelope);
    assert!(!capped.ok);
    assert_eq!(capped.error.unwrap().code, "RESULT_TOO_LARGE");
    assert!(capped.data.is_none());
}
