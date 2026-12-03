//! Shared helpers for the TASK-058 macOS desktop e2e tests.
//!
//! The real run is gated by `GROK_DESKTOP_E2E=1`; without it every test emits a
//! SKIPPED line and returns, so the default unit suite stays hermetic.

use xai_desktop_platform::macos::MacOsBackend;

pub fn enabled() -> bool {
    std::env::var("GROK_DESKTOP_E2E").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn backend() -> MacOsBackend {
    let backend = MacOsBackend::new();
    match std::env::var("GROK_AGENT_DESKTOP_BIN") {
        Ok(path) if !path.is_empty() => backend.with_program(path),
        _ => {
            let vendored = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../third_party/agent-desktop/target/debug/agent-desktop");
            if vendored.exists() {
                backend.with_program(vendored.to_string_lossy().into_owned())
            } else {
                backend
            }
        }
    }
}
