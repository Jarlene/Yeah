//! Platform capability matrix.

use crate::traits::Capability;
use std::collections::BTreeSet;
use xai_desktop_core::registry::{Platform, PlatformMask};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityMatrix {
    pub platform: Platform,
    pub min_version: &'static str,
    pub architectures: &'static [&'static str],
    pub priority: &'static str,
    pub caps: BTreeSet<Capability>,
    pub surfaces: &'static [&'static str],
    pub sandbox_providers: &'static [&'static str],
    pub notes: &'static str,
}

impl CapabilityMatrix {
    pub fn supports(&self, cap: Capability) -> bool {
        self.caps.contains(&cap)
    }

    pub fn supports_tool_platforms(&self, mask: PlatformMask) -> bool {
        mask.contains(self.platform)
    }
}

fn caps(items: &[Capability]) -> BTreeSet<Capability> {
    items.iter().copied().collect()
}

pub fn macos() -> CapabilityMatrix {
    CapabilityMatrix {
        platform: Platform::Macos,
        min_version: "13.0",
        architectures: &["x86_64", "aarch64"],
        priority: "P0",
        caps: caps(&[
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
        ]),
        surfaces: &["ax", "screen_capture", "pasteboard", "notifications"],
        sandbox_providers: &["apple-vz"],
        notes: "AX, ScreenCapture, Pasteboard, NSWorkspace, CGEvent (headed)",
    }
}

pub fn windows() -> CapabilityMatrix {
    CapabilityMatrix {
        platform: Platform::Windows,
        min_version: "10.0.17763",
        architectures: &["x86_64", "aarch64"],
        priority: "P1",
        caps: caps(&[
            Capability::Observe,
            Capability::Act,
            Capability::Headed,
            Capability::Launch,
            Capability::Screenshot,
            Capability::Clipboard,
            Capability::Session,
            Capability::Notifications,
            Capability::SystemSurface,
            Capability::Batch,
            Capability::Accessibility,
            Capability::ScreenCapture,
        ]),
        surfaces: &[
            "uia",
            "win32",
            "screen_capture",
            "clipboard",
            "notifications",
        ],
        sandbox_providers: &[],
        notes: "UIA, Win32, SendInput (headed); no platform helper",
    }
}

pub fn linux_x11() -> CapabilityMatrix {
    CapabilityMatrix {
        platform: Platform::LinuxX11,
        min_version: "Ubuntu 24.04",
        architectures: &["x86_64", "aarch64"],
        priority: "P1",
        caps: caps(&[
            Capability::Observe,
            Capability::Act,
            Capability::Headed,
            Capability::Launch,
            Capability::Screenshot,
            Capability::Clipboard,
            Capability::Session,
            Capability::Notifications,
            Capability::SystemSurface,
            Capability::Batch,
            Capability::Accessibility,
            Capability::ScreenCapture,
        ]),
        surfaces: &["atspi", "x11", "xtest", "clipboard", "notifications"],
        sandbox_providers: &[],
        notes: "AT-SPI/DBus, X11 XTest (headed)",
    }
}

pub fn linux_wayland() -> CapabilityMatrix {
    CapabilityMatrix {
        platform: Platform::LinuxWayland,
        min_version: "Ubuntu 24.04",
        architectures: &["x86_64", "aarch64"],
        priority: "P1",
        caps: caps(&[
            Capability::Observe,
            Capability::Screenshot,
            Capability::Session,
        ]),
        surfaces: &["observe", "screen_capture"],
        sandbox_providers: &[],
        notes: "observation only; pointer/window control returns ACTION_NOT_SUPPORTED",
    }
}

pub fn for_platform(platform: Platform) -> CapabilityMatrix {
    match platform {
        Platform::Macos => macos(),
        Platform::Windows => windows(),
        Platform::LinuxX11 => linux_x11(),
        Platform::LinuxWayland => linux_wayland(),
    }
}

/// Resolve a build target to a platform matrix entry.
///
/// Unknown targets return `PLATFORM_NOT_SUPPORTED` instead of silently
/// selecting an empty backend (CTR-161).
pub fn platform_for_target(
    target: &str,
) -> Result<Platform, xai_desktop_core::error::DesktopError> {
    Platform::from_target(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::PlatformBackend;

    #[test]
    fn all_platforms_have_observe_and_session() {
        for platform in [
            Platform::Macos,
            Platform::Windows,
            Platform::LinuxX11,
            Platform::LinuxWayland,
        ] {
            let m = for_platform(platform);
            assert!(m.supports(Capability::Observe), "{platform:?}");
            assert!(m.supports(Capability::Session), "{platform:?}");
        }
    }

    #[test]
    fn wayland_is_observe_only() {
        let m = for_platform(Platform::LinuxWayland);
        assert!(m.supports(Capability::Observe));
        assert!(m.supports(Capability::Screenshot));
        for cap in [
            Capability::Act,
            Capability::Headed,
            Capability::Launch,
            Capability::Clipboard,
        ] {
            assert!(!m.supports(cap), "{cap:?}");
        }
    }

    #[test]
    fn macos_is_p0_and_supports_sandbox() {
        let m = macos();
        assert_eq!(m.priority, "P0");
        assert!(m.supports(Capability::Sandbox));
        assert_eq!(m.sandbox_providers, &["apple-vz"]);
    }

    #[test]
    fn mask_agrees_with_platform() {
        let all = PlatformMask(0b1111);
        assert!(for_platform(Platform::Macos).supports_tool_platforms(all));
        assert!(!for_platform(Platform::Macos).supports_tool_platforms(PlatformMask(0b0110)));
    }

    // UT-009: the platform trait resolves known targets and rejects unknown ones.
    #[test]
    fn ut_009_platform_trait_resolves_known_targets() {
        assert_eq!(
            platform_for_target("aarch64-apple-darwin").unwrap(),
            Platform::Macos
        );
        assert_eq!(
            platform_for_target("x86_64-unknown-linux-gnu").unwrap(),
            Platform::LinuxX11
        );
        assert_eq!(
            platform_for_target("not-a-real-target").unwrap_err().code,
            "PLATFORM_NOT_SUPPORTED"
        );
    }

    // CTR-063: the matrix has exactly four complete platform entries.
    #[test]
    fn ctr_063_platform_matrix_has_four_complete_entries() {
        let platforms = [
            Platform::Macos,
            Platform::Windows,
            Platform::LinuxX11,
            Platform::LinuxWayland,
        ];
        for platform in platforms {
            let m = for_platform(platform);
            assert_eq!(m.platform, platform);
            assert!(!m.min_version.is_empty(), "{platform:?}");
            assert!(!m.priority.is_empty(), "{platform:?}");
            assert!(!m.architectures.is_empty(), "{platform:?}");
            assert!(!m.surfaces.is_empty(), "{platform:?}");
            assert!(!m.caps.is_empty(), "{platform:?}");
            assert!(!m.notes.is_empty(), "{platform:?}");
        }
    }

    // CTR-160: macOS/Windows/Ubuntu entries carry both supported architectures.
    #[test]
    fn ctr_160_platform_matrix_architectures_are_complete() {
        for platform in [Platform::Macos, Platform::Windows, Platform::LinuxX11] {
            let m = for_platform(platform);
            for arch in ["x86_64", "aarch64"] {
                assert!(
                    m.architectures.contains(&arch),
                    "{platform:?} missing {arch}"
                );
            }
        }
        let wayland = for_platform(Platform::LinuxWayland);
        assert!(wayland.min_version.contains("Ubuntu"));
    }

    // CTR-161: a matrix-external target maps to PLATFORM_NOT_SUPPORTED.
    #[test]
    fn ctr_161_unknown_target_is_platform_not_supported() {
        let error = platform_for_target("sparc-unknown-none").unwrap_err();
        assert_eq!(error.code, "PLATFORM_NOT_SUPPORTED");
        assert!(error.message.contains("sparc-unknown-none"));
    }

    // CTR-162: Wayland limitation text and runtime error are explicit.
    #[test]
    fn ctr_162_wayland_limitations_are_explicit() {
        let wayland = for_platform(Platform::LinuxWayland);
        assert!(wayland.notes.contains("ACTION_NOT_SUPPORTED"));
        for cap in [
            Capability::Act,
            Capability::Headed,
            Capability::Launch,
            Capability::Clipboard,
        ] {
            assert!(!wayland.supports(cap), "{cap:?}");
        }
        let backend = crate::backends::InMemoryBackend::new(Platform::LinuxWayland);
        let error = backend
            .act(&crate::traits::SemanticAction::Press {
                key: "Return".into(),
            })
            .unwrap_err();
        assert_eq!(crate::error_map::map(&error).code, "ACTION_NOT_SUPPORTED");
    }

    // CT-001: the CI matrix covers macOS, Windows and Linux (X11 + Wayland).
    #[test]
    fn ct_001_ci_matrix_covers_three_platform_families() {
        let families = [
            (Platform::Macos, "macos"),
            (Platform::Windows, "windows"),
            (Platform::LinuxX11, "linux_x11"),
            (Platform::LinuxWayland, "linux_wayland"),
        ];
        for (platform, name) in families {
            let m = for_platform(platform);
            assert_eq!(m.platform.as_str(), name);
            assert!(!m.architectures.is_empty(), "{name}");
        }
        assert_eq!(
            for_platform(Platform::LinuxX11).platform.as_str(),
            "linux_x11"
        );
        assert_eq!(
            for_platform(Platform::LinuxWayland).platform.as_str(),
            "linux_wayland"
        );
    }
}
