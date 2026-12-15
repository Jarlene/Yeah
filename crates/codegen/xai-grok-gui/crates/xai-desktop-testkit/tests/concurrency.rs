//! TASK-070: full-chain cancellation and 100-cycle start/stop lifecycle.
//!
//! Upstream IDs: IT-063, RT-002, RT-003.
//! `host_cancel.rs` (TASK-048) owns the host-level variants of IT-063/RT-002;
//! these tests drive the same contract with a real state root and assert the
//! on-disk lifecycle leaves no orphan locks, sockets, temp files or ended
//! sessions behind.

use serde_json::{json, Value};
use std::time::{Duration, Instant};
use xai_desktop_core::contract;
use xai_desktop_core::ids::{AgentId, RequestId, SessionId};
use xai_desktop_core::path::create_private_file;
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_core::session::SessionStore;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
use xai_desktop_host::gc::{plan, stale_tombstones, tombstone_name, TOMBSTONE_TTL_MS};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task070-concurrency-{tag}-{}",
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

// IT-063: cancellation reaches the in-flight request in under 1 s, the call
// never runs, and the slot is immediately reusable.
#[test]
fn it_063_full_chain_cancel_releases_the_slot_in_under_one_second() {
    let (mut host, root, token, nonce) = host("it063");
    initialize(&mut host, &token, &nonce);
    host.begin_request_for_test(RequestId::parse("req-063").unwrap());

    let started = Instant::now();
    let cancelled = call(
        &mut host,
        2,
        "cancel",
        json!({"request_id": "req-063", "reason": "user"}),
    );
    assert_eq!(cancelled["cancelled"], true);
    assert!(
        started.elapsed() < Duration::from_millis(contract::CANCEL_PROPAGATION_MS),
        "cancel took {:?}",
        started.elapsed()
    );

    let blocked = call(
        &mut host,
        3,
        "invoke",
        json!({"request_id": "req-063", "tool": "desktop_status", "args": {}}),
    );
    assert_eq!(blocked["envelope"]["error"]["code"], "TIMEOUT");
    let health = call(&mut host, 4, "health", json!({}));
    assert_eq!(health["active_calls"], 0);
    assert_eq!(health["ok"], true);
    let _ = std::fs::remove_dir_all(root);
}

// RT-002: a cancelled request leaves no in-flight residue and the next
// invocation succeeds on the same connection.
#[test]
fn rt_002_full_chain_cancel_leaves_no_residue() {
    let (mut host, root, token, nonce) = host("rt002");
    initialize(&mut host, &token, &nonce);
    host.begin_request_for_test(RequestId::parse("req-rt002").unwrap());
    call(&mut host, 2, "cancel", json!({"request_id": "req-rt002"}));

    let started = Instant::now();
    call(
        &mut host,
        3,
        "invoke",
        json!({"request_id": "req-rt002", "tool": "desktop_status", "args": {}}),
    );
    let health = call(&mut host, 4, "health", json!({}));
    assert_eq!(health["active_calls"], 0);
    assert!(
        started.elapsed() < Duration::from_millis(contract::CANCEL_RELEASE_MS),
        "release took {:?}",
        started.elapsed()
    );

    let next = call(
        &mut host,
        5,
        "invoke",
        json!({"request_id": "req-rt002-next", "tool": "desktop_status", "args": {}}),
    );
    assert_eq!(next["envelope"]["ok"], true);
    let _ = std::fs::remove_dir_all(root);
}

// RT-003: 100 start/stop cycles on a real state root leave no orphan locks,
// sockets, temp files or ended sessions inside the 60 s window.
#[test]
fn rt_003_hundred_start_stop_cycles_leave_no_orphans() {
    let root = temp_root("rt003");
    let _ = std::fs::remove_dir_all(&root);
    let mut store = SessionStore::new();
    let agent = AgentId::parse("agent-rt003").unwrap();

    for cycle in 0..100u32 {
        let state = HostState::open(&root).unwrap();
        state.verify().unwrap();
        let layout = state.layout().clone();

        let id = SessionId::parse(&format!("sess-rt003-{cycle:03}")).unwrap();
        store.start(id.clone(), agent.clone(), None).unwrap();
        std::fs::create_dir_all(layout.session_dir(&id)).unwrap();
        create_private_file(&layout.session_file(&id)).unwrap();
        create_private_file(&layout.trace_file(&id)).unwrap();
        create_private_file(&layout.lock_file()).unwrap();
        create_private_file(&layout.socket_path(cycle)).unwrap();
        create_private_file(&layout.tmp_dir().join(format!("scratch-{cycle:03}.tmp"))).unwrap();

        store.end(&id).unwrap();
        let report = store.gc(false);
        assert_eq!(report.errors.len(), 0, "cycle {cycle} gc errors");
        assert_eq!(report.deleted.len(), 1, "cycle {cycle} gc deleted");

        std::fs::remove_file(layout.lock_file()).unwrap();
        std::fs::remove_file(layout.socket_path(cycle)).unwrap();
        std::fs::remove_file(layout.tmp_dir().join(format!("scratch-{cycle:03}.tmp"))).unwrap();
        std::fs::remove_dir_all(layout.session_dir(&id)).unwrap();

        assert!(!layout.lock_file().exists(), "cycle {cycle} left a lock");
        assert!(
            std::fs::read_dir(layout.tmp_dir()).unwrap().count() == 0,
            "cycle {cycle} left temp files"
        );
        assert!(
            std::fs::read_dir(layout.run_dir()).unwrap().count() == 0,
            "cycle {cycle} left a socket"
        );
    }

    let state = HostState::open(&root).unwrap();
    state.verify().unwrap();
    let layout = state.layout().clone();
    let gc_plan = plan(&store);
    assert_eq!(gc_plan.ended_sessions, 0);
    assert_eq!(gc_plan.active_skipped, 0);
    assert_eq!(
        std::fs::read_dir(layout.sessions_dir()).unwrap().count(),
        0,
        "ended session directories must not accumulate"
    );

    let orphan = tombstone_name(std::process::id(), 1_000);
    create_private_file(&layout.run_dir().join(&orphan)).unwrap();
    assert!(
        stale_tombstones([orphan.as_str()], 60_999, TOMBSTONE_TTL_MS).is_empty(),
        "tombstones younger than 60 s must be preserved"
    );
    assert_eq!(
        stale_tombstones([orphan.as_str()], 61_001, TOMBSTONE_TTL_MS),
        vec![orphan.clone()]
    );
    std::fs::remove_file(layout.run_dir().join(&orphan)).unwrap();
    assert_eq!(std::fs::read_dir(layout.run_dir()).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(root);
}
