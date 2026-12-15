//! TASK-058: headed-only actions must not surface as a silent success (TC-004).

#[path = "common.rs"]
mod common;

use common::{backend, enabled};
use xai_desktop_platform::traits::{PlatformBackend, SemanticAction};

#[test]
fn tc_004_headed_action_is_not_silently_delivered() {
    if !enabled() {
        eprintln!("TC-004 SKIPPED (GROK_DESKTOP_E2E != 1); run with the flag for real e2e");
        return;
    }
    let backend = backend();
    match backend.act(&SemanticAction::Press {
        key: "not-a-key".to_owned(),
    }) {
        Ok(result) => assert!(
            !result.delivered || result.evidence.is_some(),
            "unexpected unverified silent success: {result:?}"
        ),
        Err(error) => eprintln!("TC-004 expected failure path: {error:?}"),
    }
}
