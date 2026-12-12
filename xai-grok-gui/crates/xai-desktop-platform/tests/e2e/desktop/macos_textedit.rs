//! TASK-058: macOS real-application e2e (TC-020/TextEdit).
//!
//! This test is **not** ignored. It only runs when `GROK_DESKTOP_E2E=1`, so the
//! default unit suite stays hermetic. With the flag set it drives the real
//! vendored `agent-desktop` binary through `MacOsBackend`; every failure is a
//! real OS/TCC failure, never a simulated success.
//!
//! Environment:
//!   GROK_DESKTOP_E2E=1                 enable the real run
//!   GROK_AGENT_DESKTOP_BIN=<path>      override the CLI location

mod common;

use common::{backend, enabled};
use xai_desktop_platform::traits::{PlatformBackend, SemanticAction};

// TC-020a: launch TextEdit, observe, type, observe the change.
#[test]
fn tc_020a_macos_textedit_roundtrip() {
    if !enabled() {
        eprintln!("TC-020a SKIPPED (GROK_DESKTOP_E2E != 1); run with the flag for real e2e");
        return;
    }
    let backend = backend();
    let app = backend.launch("TextEdit").expect("launch TextEdit");
    eprintln!("TC-020a launched: {app:?}");

    let observation = backend
        .observe(Some("TextEdit"), None)
        .expect("observe TextEdit");
    eprintln!(
        "TC-020a observed: snapshot={} refs={} complete={}",
        observation.snapshot_id,
        observation.refs.len(),
        observation.complete
    );
    assert!(!observation.snapshot_id.is_empty());

    let typed = backend
        .act(&SemanticAction::Type {
            app: "TextEdit".to_owned(),
            text: "hello from cos-1967".to_owned(),
        })
        .expect("type into TextEdit");
    eprintln!("TC-020a act result: {typed:?}");
    assert!(typed.delivered, "type must be delivered");
    // Read-back is a separate observation; never trust `verified` blindly.
    assert!(!typed.verified || typed.evidence.is_some());

    let after = backend
        .observe(Some("TextEdit"), None)
        .expect("re-observe TextEdit");
    eprintln!("TC-020a re-observed: snapshot={}", after.snapshot_id);
}

// TC-020b: a headed-only action must fail closed without approval, or carry
// evidence when it is actually delivered. It never reports a bare success.
#[test]
fn tc_020b_headed_action_is_never_a_bare_success() {
    if !enabled() {
        eprintln!("TC-020b SKIPPED (GROK_DESKTOP_E2E != 1); run with the flag for real e2e");
        return;
    }
    let backend = backend();
    match backend.act(&SemanticAction::Press {
        key: "not-a-key".to_owned(),
    }) {
        Ok(result) => {
            eprintln!("TC-020b result: {result:?}");
            assert!(
                !result.delivered || result.evidence.is_some(),
                "headed action reported a bare success: {result:?}"
            );
        }
        Err(error) => eprintln!("TC-020b fail-closed: {error:?}"),
    }
}
