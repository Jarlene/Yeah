//! TASK-048 cancellation and Progress/Terminal integration.

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use xai_desktop_core::contract;
use xai_desktop_core::ids::RequestId;
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig, InvocationEvent};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task048-cancel-{tag}-{}",
        std::process::id()
    ))
}

fn host(tag: &str) -> (Host, std::path::PathBuf, String, String) {
    let root = temp_root(tag);
    let _ = std::fs::remove_dir_all(&root);
    let state = HostState::open(&root).unwrap();
    let token = "task048-token".to_owned();
    let nonce = "task048-nonce".to_owned();
    let config = HostConfig {
        platform: Platform::Macos,
        token: token.clone(),
        nonce: nonce.clone(),
        max_concurrency: 8,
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

// IT-072: every invocation emits Progress* and exactly one Terminal.
#[test]
fn it_072_progress_and_exactly_one_terminal_per_invocation() {
    let (mut host, root, token, nonce) = host("it072");
    initialize(&mut host, &token, &nonce);
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    host.set_event_sink(Arc::new(move |event: InvocationEvent| {
        sink.lock().unwrap().push(event);
    }));
    let response = call(
        &mut host,
        2,
        "invoke",
        json!({"request_id": "req-72", "tool": "desktop_status", "args": {}}),
    );
    assert_eq!(response["envelope"]["ok"], true);
    let events = events.lock().unwrap();
    let progress: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, InvocationEvent::Progress { .. }))
        .collect();
    let terminal: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, InvocationEvent::Terminal { .. }))
        .collect();
    assert!(!progress.is_empty(), "expected at least one Progress frame");
    assert_eq!(terminal.len(), 1, "expected exactly one Terminal frame");
    match terminal[0] {
        InvocationEvent::Terminal { request_id, ok } => {
            assert_eq!(request_id, "req-72");
            assert!(*ok);
        }
        _ => unreachable!(),
    }
    let _ = std::fs::remove_dir_all(root);
}

// IT-063: cancellation propagates within 1 s and the call never executes.
#[test]
fn it_063_cancel_propagates_within_one_second() {
    let (mut host, root, token, nonce) = host("it063");
    initialize(&mut host, &token, &nonce);
    host.begin_request_for_test(RequestId::parse("req-63").unwrap());
    let started = Instant::now();
    let cancelled = call(
        &mut host,
        2,
        "cancel",
        json!({"request_id": "req-63", "reason": "user"}),
    );
    assert_eq!(cancelled["cancelled"], true);
    assert!(
        started.elapsed() < Duration::from_millis(contract::CANCEL_PROPAGATION_MS),
        "cancel took {:?}",
        started.elapsed()
    );
    let result = call(
        &mut host,
        3,
        "invoke",
        json!({"request_id": "req-63", "tool": "desktop_snapshot", "args": {}}),
    );
    assert_eq!(result["envelope"]["error"]["code"], "TIMEOUT");
    let _ = std::fs::remove_dir_all(root);
}

// RT-002: after cancellation the host releases the slot within 3 s and leaves
// no in-flight request behind.
#[test]
fn rt_002_cancelled_request_leaves_no_residue() {
    let (mut host, root, token, nonce) = host("rt002");
    initialize(&mut host, &token, &nonce);
    host.begin_request_for_test(RequestId::parse("req-rt2").unwrap());
    call(&mut host, 2, "cancel", json!({"request_id": "req-rt2"}));
    let started = Instant::now();
    call(
        &mut host,
        3,
        "invoke",
        json!({"request_id": "req-rt2", "tool": "desktop_status", "args": {}}),
    );
    let health = call(&mut host, 4, "health", json!({}));
    assert_eq!(health["active_calls"], 0);
    assert!(
        started.elapsed() < Duration::from_millis(contract::CANCEL_RELEASE_MS),
        "release took {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(root);
}
