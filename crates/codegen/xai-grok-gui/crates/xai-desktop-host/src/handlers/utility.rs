//! Auxiliary capability handlers: batch, wait, skills, sandbox gate and
//! system surfaces (TASK-059).
//!
//! Upstream IDs: IT-130, IT-131, IT-133, IT-134, IT-140, IT-141, IT-142,
//! CTR-142.

use serde_json::{json, Value};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::Platform;

pub const SKILL_TOPICS: [&str; 5] = ["desktop", "platform", "macos", "windows", "linux"];

/// `desktop_skills_get` has exactly five topics (IT-134 / CTR-142). The body
/// is intentionally short: the full prose lives in `xai-grok-gui/skills/desktop/SKILL.md`
/// and `xai-grok-gui/docs/desktop/platform-*.md`.
pub fn skills_get(topic: &str) -> Result<Value, DesktopError> {
    if !SKILL_TOPICS.contains(&topic) {
        return Err(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!(
                "unknown skills topic {topic:?}; expected one of {}",
                SKILL_TOPICS.join(", ")
            ),
        ));
    }
    let (title, body, doc) = match topic {
        "desktop" => (
            "Desktop automation",
            "Use observe -> act -> verify. Prefer semantic refs; physical input is headed-only.",
            "xai-grok-gui/skills/desktop/SKILL.md",
        ),
        "platform" => (
            "Platform matrix",
            "macOS is P0, Windows and Linux X11 P1, Wayland is observe-only.",
            "xai-grok-gui/docs/desktop/platform-macos.md",
        ),
        "macos" => (
            "macOS specifics",
            "Accessibility and Screen Recording are TCC-gated; denial is fail-closed.",
            "xai-grok-gui/docs/desktop/platform-macos.md",
        ),
        "windows" => (
            "Windows specifics",
            "UIA/Win32 backends; sandbox execution is not available.",
            "xai-grok-gui/docs/desktop/platform-windows.md",
        ),
        "linux" => (
            "Linux specifics",
            "X11 uses AT-SPI/XTest; Wayland exposes observation and screenshots only.",
            "xai-grok-gui/docs/desktop/platform-linux.md",
        ),
        _ => unreachable!("topic validated above"),
    };
    Ok(json!({
        "topic": topic,
        "title": title,
        "body": body,
        "doc": doc,
        "workflow": workflow_guide(),
    }))
}

/// The canonical loop the model must follow (IT-142). `skills_get` is step 0
/// so a caller reads the guide before touching the screen.
pub fn workflow_guide() -> Value {
    json!([
        {"step": 0, "name": "skills_get", "detail": "read the desktop guide for this platform"},
        {"step": 1, "name": "observe", "detail": "take a scoped snapshot and resolve refs"},
        {"step": 2, "name": "act", "detail": "click/type/key through semantic APIs"},
        {"step": 3, "name": "verify", "detail": "read back state and never report unverified success"}
    ])
}

/// Skill discovery order: user skills before the built-in copy (IT-140).
pub fn skill_discovery_paths(home: &str) -> Vec<String> {
    vec![
        format!("{home}/.grok/skills"),
        format!("{home}/.config/grok/skills"),
        "xai-grok-gui/skills/desktop".to_owned(),
    ]
}

/// Executable repair steps for a stale guide or missing helper (IT-141).
pub fn repair_plan(problem: &str) -> Value {
    let steps: Vec<&str> = match problem {
        "stale_docs" => vec![
            "run `desktop skills_get --topic desktop` and compare with the installed version",
            "run `desktop doctor --json` and fix every FAIL check",
            "reinstall or upgrade the helper, then rerun the guide",
        ],
        "missing_helper" => vec![
            "run `desktop doctor --json` and confirm the helper path",
            "rebuild the helper for this platform/arch",
            "restart the host and rerun `desktop status`",
        ],
        _ => vec!["run `desktop doctor --json` and follow the failing check"],
    };
    json!({"problem": problem, "steps": steps})
}

/// The seven waitable conditions (IT-131). `timeout` is always available;
/// the other six depend on the platform matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCondition {
    RefPresent,
    WindowTitle,
    AppFocused,
    FileExists,
    ClipboardContains,
    NotificationPresent,
    Timeout,
}

impl WaitCondition {
    pub const ALL: [Self; 7] = [
        Self::RefPresent,
        Self::WindowTitle,
        Self::AppFocused,
        Self::FileExists,
        Self::ClipboardContains,
        Self::NotificationPresent,
        Self::Timeout,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RefPresent => "ref_present",
            Self::WindowTitle => "window_title",
            Self::AppFocused => "app_focused",
            Self::FileExists => "file_exists",
            Self::ClipboardContains => "clipboard_contains",
            Self::NotificationPresent => "notification_present",
            Self::Timeout => "timeout",
        }
    }
}

pub const WAIT_MAX_MS: u64 = xai_desktop_core::contract::WAIT_MAX_MS;

/// Validate the wait budget before sleeping. A timeout is a structured result,
/// not a panic or an unbounded loop (IT-131).
pub fn bounded_wait_ms(requested: u64) -> Result<u64, DesktopError> {
    if requested > WAIT_MAX_MS {
        Err(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("wait exceeds {WAIT_MAX_MS} ms"),
        ))
    } else {
        Ok(requested)
    }
}

/// Sandbox execution is macOS-only. Any other platform or architecture is
/// `PLATFORM_NOT_SUPPORTED` and never falls back to the host shell (IT-133).
pub fn sandbox_gate(platform: Platform, arch: &str) -> Result<(), DesktopError> {
    let supported_arch = matches!(arch, "aarch64" | "x86_64");
    if platform == Platform::Macos && supported_arch {
        Ok(())
    } else {
        Err(DesktopError::new(
            DesktopErrorCode::PlatformNotSupported,
            format!(
                "sandbox execution is macOS-only; got {} ({arch})",
                platform.as_str()
            ),
        ))
    }
}

/// Batch is ordered and non-atomic: completed steps are kept, the failing
/// index is reported, and `stop_on_error=false` continues (IT-130).
pub fn batch_outcome(step_oks: &[bool], stop_on_error: bool) -> (bool, usize, Vec<usize>) {
    let failed_indices: Vec<usize> = step_oks
        .iter()
        .enumerate()
        .filter_map(|(index, ok)| (!ok).then_some(index))
        .collect();
    let completed = if stop_on_error {
        failed_indices
            .first()
            .map(|first| first + 1)
            .unwrap_or(step_oks.len())
    } else {
        step_oks.len()
    };
    (!failed_indices.is_empty(), completed, failed_indices)
}

/// Platform-neutral system surface resolution used by the host dispatcher.
/// The macOS deep links match `xai-desktop-macos::system_surface`.
pub fn system_surface_link(
    surface: &str,
    platform: Platform,
) -> Result<&'static str, DesktopError> {
    let mask = xai_desktop_core::registry::Registry::get("desktop_open_system_surface")
        .map(|spec| spec.platforms)
        .ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::ActionNotSupported,
                "desktop_open_system_surface is not in the contract",
            )
        })?;
    if !mask.contains(platform) {
        return Err(DesktopError::new(
            DesktopErrorCode::PlatformNotSupported,
            format!("system surfaces are not supported on {}", platform.as_str()),
        ));
    }
    match (surface, platform) {
        ("accessibility", Platform::Macos) => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        }
        ("screen_recording", Platform::Macos) => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        }
        ("automation", Platform::Macos) => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
        }
        ("notifications", Platform::Macos) => {
            Ok("x-apple.systempreferences:com.apple.preference.notifications")
        }
        ("accessibility", Platform::Windows) => Ok("ms-settings:easeofaccess"),
        ("screen_recording", Platform::Windows) => Ok("ms-settings:privacy-screenshots"),
        ("automation", Platform::Windows) => Ok("ms-settings:privacy-broadfilesystemaccess"),
        ("notifications", Platform::Windows) => Ok("ms-settings:notifications"),
        ("accessibility", _) => Ok("gnome-control-center universal-access"),
        ("screen_recording", _) => Ok("gnome-control-center privacy"),
        ("automation", _) => Ok("gnome-control-center privacy"),
        ("notifications", _) => Ok("gnome-control-center notifications"),
        _ => Err(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("unknown system surface {surface:?}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-130: partial failure keeps completed results and reports the index.
    #[test]
    fn it_130_batch_partial_failure_does_not_roll_back() {
        let (failed, completed, indices) = batch_outcome(&[true, false, true], false);
        assert!(failed);
        assert_eq!(completed, 3, "completed steps must be retained");
        assert_eq!(indices, vec![1]);

        let (failed, completed, indices) = batch_outcome(&[true, false, true], true);
        assert!(failed);
        assert_eq!(completed, 2, "stop_on_error stops after the failure");
        assert_eq!(indices, vec![1]);

        assert_eq!(batch_outcome(&[true, true], false), (false, 2, vec![]));
    }

    // IT-131: seven wait conditions and a structured timeout error.
    #[test]
    fn it_131_wait_conditions_and_timeout_are_structured() {
        assert_eq!(WaitCondition::ALL.len(), 7);
        let names: Vec<_> = WaitCondition::ALL
            .iter()
            .map(|condition| condition.as_str())
            .collect();
        assert_eq!(names.len(), 7);
        assert_eq!(bounded_wait_ms(50).unwrap(), 50);
        let error = bounded_wait_ms(WAIT_MAX_MS + 1).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("wait exceeds"));
    }

    // IT-133: sandbox refuses non-macOS or unknown architectures.
    #[test]
    fn it_133_sandbox_gate_is_platform_and_arch_aware() {
        assert!(sandbox_gate(Platform::Macos, "aarch64").is_ok());
        assert!(sandbox_gate(Platform::Macos, "x86_64").is_ok());
        for platform in [
            Platform::Windows,
            Platform::LinuxX11,
            Platform::LinuxWayland,
        ] {
            assert_eq!(
                sandbox_gate(platform, "x86_64").unwrap_err().code,
                "PLATFORM_NOT_SUPPORTED"
            );
        }
        assert_eq!(
            sandbox_gate(Platform::Macos, "riscv64").unwrap_err().code,
            "PLATFORM_NOT_SUPPORTED"
        );
    }

    // IT-134 / CTR-142: exactly five skill topics, each resolvable.
    #[test]
    fn it_134_and_ctr_142_skills_get_covers_five_topics() {
        assert_eq!(SKILL_TOPICS.len(), 5);
        for topic in SKILL_TOPICS {
            let guide = skills_get(topic).expect(topic);
            assert_eq!(guide["topic"], topic);
            assert!(guide["body"].as_str().unwrap().len() > 10);
            assert!(guide["workflow"].as_array().unwrap().len() >= 3);
        }
        assert_eq!(skills_get("nope").unwrap_err().code, "INVALID_ARGS");
    }

    // IT-140: skill discovery checks user paths before the built-in copy.
    #[test]
    fn it_140_skill_discovery_paths_are_ordered() {
        let paths = skill_discovery_paths("/home/tester");
        assert_eq!(paths.len(), 3);
        assert!(paths[0].contains(".grok/skills"));
        assert_eq!(paths[2], "xai-grok-gui/skills/desktop");
    }

    // IT-141: stale docs and a missing helper have executable repair steps.
    #[test]
    fn it_141_repair_steps_are_executable() {
        for problem in ["stale_docs", "missing_helper"] {
            let plan = repair_plan(problem);
            let steps = plan["steps"].as_array().unwrap();
            assert!(steps.len() >= 3);
            assert!(steps
                .iter()
                .any(|step| step.as_str().unwrap().contains("doctor")));
        }
    }

    // IT-142: the guide starts with skills_get and then observe/act/verify.
    #[test]
    fn it_142_workflow_starts_with_skills_get_then_observe_act_verify() {
        let workflow = workflow_guide();
        let names: Vec<_> = workflow
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["skills_get", "observe", "act", "verify"]);
    }
}
