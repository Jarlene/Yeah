//! AC-107-2 mock runtime evidence (TASK-080).
//!
//! These tests drive the fault-injecting `MockPlatform`; they prove the runtime
//! surface (screenshot hash/path) without claiming a real screen capture.

use xai_desktop_core::registry::Platform;
use xai_desktop_platform::traits::PlatformBackend;
use xai_desktop_testkit::mock::MockPlatform;

// IT-012: screenshot returns an image descriptor or an artifact path and never
// duplicates raw base64 pixels in a second channel.
#[test]
fn it_012_screenshot_returns_image_or_path_without_duplicate_base64() {
    let mock = MockPlatform::new(Platform::Macos);
    let shot = mock
        .screenshot(Some("/tmp/cos1967-shot.png"))
        .expect("mock screenshot");
    assert_eq!(shot.width, 1280);
    assert_eq!(shot.height, 800);
    assert_eq!(
        shot.png_sha256.len(),
        64,
        "sha256 must be a full hex digest"
    );
    assert_eq!(shot.artifact_path.as_deref(), Some("/tmp/cos1967-shot.png"));
    assert!(
        !shot.png_sha256.starts_with("iVBOR"),
        "hash must not smuggle the base64 pixel payload"
    );
    assert_eq!(mock.calls(), vec!["screenshot"]);
}
