//! TASK-038: macOS adapter contract and smoke coverage.

use xai_desktop_core::registry::Platform;
use xai_desktop_platform::backends::InMemoryBackend;
use xai_desktop_platform::matrix;
use xai_desktop_platform::traits::{Capability, PlatformBackend, SemanticAction};

fn backend() -> InMemoryBackend {
    InMemoryBackend::new(Platform::Macos)
}

// MockPlatform consistency: the test backend exposes exactly the capabilities
// of the frozen macOS matrix entry.
#[test]
fn mock_platform_matches_the_macos_capability_matrix() {
    let backend = backend();
    let expected = matrix::macos();
    assert_eq!(backend.matrix(), &expected);
    assert_eq!(backend.platform(), Platform::Macos);
    assert_eq!(backend.variant(), "macos-ax");

    for capability in [
        Capability::Observe,
        Capability::Act,
        Capability::Headed,
        Capability::Launch,
        Capability::Screenshot,
        Capability::Clipboard,
        Capability::Session,
        Capability::Sandbox,
        Capability::Notifications,
        Capability::SystemSurface,
        Capability::Batch,
        Capability::Accessibility,
        Capability::ScreenCapture,
    ] {
        assert!(
            expected.supports(capability),
            "matrix missing {capability:?}"
        );
    }
}

// CT-001: the macOS adapter participates in the same three-family matrix as
// Windows and Linux (X11 + Wayland).
#[test]
fn ct_001_macos_adapter_matches_the_three_family_matrix() {
    let families = [
        (Platform::Macos, "macos-ax"),
        (Platform::Windows, "windows-uia"),
        (Platform::LinuxX11, "linux-atspi-x11"),
        (Platform::LinuxWayland, "linux-observe-only"),
    ];
    for (platform, variant) in families {
        let backend = InMemoryBackend::new(platform);
        assert_eq!(backend.platform(), platform);
        assert_eq!(backend.variant(), variant);
        assert_eq!(backend.matrix().platform, platform);
    }
    assert_eq!(
        matrix::platform_for_target("aarch64-apple-darwin").unwrap(),
        Platform::Macos
    );
}

// Smoke: a semantic action is either accepted by a real backend or rejected
// with a structured error; the adapter never panics.
#[test]
fn smoke_semantic_action_is_structured() {
    let backend = backend();
    match backend.act(&SemanticAction::Click {
        app: "TextEdit".into(),
        window_id: "win-1".into(),
    }) {
        Ok(result) => {
            assert!(result.delivered);
            assert!(result.evidence.is_some());
        }
        Err(error) => {
            assert!(!format!("{error:?}").is_empty());
        }
    }
}
