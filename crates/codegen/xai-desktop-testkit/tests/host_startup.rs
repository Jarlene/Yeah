//! TASK-048 host startup integration: handshake and status.

use serde_json::{json, Value};
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task048-startup-{tag}-{}",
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

fn initialize(host: &mut Host, token: &str, nonce: &str) -> Value {
    let request = decode_line(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
    ))
    .unwrap();
    let response = host.handle(&request).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    response.result.unwrap()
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
    host.handle(&request).unwrap().result.expect("host result")
}

// IT-001: normal startup handshake plus a complete status snapshot.
#[test]
fn it_001_startup_handshake_and_status_are_complete() {
    let (mut host, root, token, nonce) = host("it001");
    let init = initialize(&mut host, &token, &nonce);
    assert_eq!(init["protocol_version"], 1);
    assert_eq!(init["upstream_tag"], "v1.4.0");
    assert_eq!(init["capabilities"]["platform"], "macos");

    let status = call(&mut host, 2, "status", json!({}));
    for field in [
        "host_version",
        "protocol_version",
        "platform",
        "state_root",
        "permissions",
        "self_test",
    ] {
        assert!(status.get(field).is_some(), "status missing {field}");
    }
    assert_eq!(status["platform"], "macos");
    assert_eq!(status["state_root"], root.display().to_string());
    assert_eq!(status["permissions"]["platform"], "macos");
    assert_eq!(status["self_test"]["ok"], true);
    let _ = std::fs::remove_dir_all(root);
}
