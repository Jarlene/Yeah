//! Auxiliary tool adapters: skills guides and discovery (TASK-059).
//!
//! Upstream IDs: IT-134, IT-140, IT-142, CTR-142. The host owns execution;
//! this module owns the model-facing shapes and validates the topic against
//! the frozen schema before a call reaches the host.

use serde::Serialize;
use xai_desktop_core::contract;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

pub const SKILL_TOPICS: [&str; 5] = ["desktop", "platform", "macos", "windows", "linux"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SkillGuide {
    pub topic: &'static str,
    pub title: &'static str,
    pub sections: Vec<&'static str>,
}

/// Resolve the five guide topics and their section headings. The topic is also
/// validated against the generated args schema so the adapter cannot drift
/// from the contract (CTR-142).
pub fn guide(topic: &str) -> Result<SkillGuide, DesktopError> {
    let schema = contract::arg_schema("desktop_skills_get").ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::ActionNotSupported,
            "desktop_skills_get is missing from the contract",
        )
    })?;
    let allowed = schema
        .properties
        .iter()
        .find(|prop| prop.name == "topic")
        .map(|prop| prop.enum_values)
        .unwrap_or(&[]);
    if !allowed.contains(&topic) {
        return Err(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!(
                "unknown skills topic {topic:?}; contract allows {}",
                allowed.join(", ")
            ),
        ));
    }
    let (title, sections) = match topic {
        "desktop" => (
            "Desktop automation",
            vec![
                "observe-act-verify",
                "semantic refs",
                "headless vs headed",
                "error recovery",
                "security",
                "privacy",
            ],
        ),
        "platform" => (
            "Platform matrix",
            vec![
                "macos",
                "windows",
                "linux x11",
                "linux wayland",
                "capabilities",
            ],
        ),
        "macos" => (
            "macOS",
            vec!["accessibility", "screen recording", "automation", "helper"],
        ),
        "windows" => (
            "Windows",
            vec!["uia", "win32", "notifications", "no sandbox"],
        ),
        "linux" => (
            "Linux",
            vec!["at-spi", "x11", "wayland limits", "notifications"],
        ),
        _ => unreachable!("validated against the contract"),
    };
    Ok(SkillGuide {
        topic: SKILL_TOPICS
            .into_iter()
            .find(|candidate| *candidate == topic)
            .unwrap_or("desktop"),
        title,
        sections,
    })
}

/// User skill directories are searched before the built-in copy (IT-140).
pub fn discovery_paths(home: &str) -> Vec<String> {
    vec![
        format!("{home}/.grok/skills"),
        format!("{home}/.config/grok/skills"),
        "xai-grok-gui/skills/desktop".to_owned(),
    ]
}

pub const WORKFLOW: [&str; 4] = ["skills_get", "observe", "act", "verify"];

#[cfg(test)]
mod tests {
    use super::*;

    // IT-134 / CTR-142: five topics, all accepted by the frozen schema.
    #[test]
    fn it_134_and_ctr_142_guide_covers_the_five_schema_topics() {
        assert_eq!(SKILL_TOPICS.len(), 5);
        for topic in SKILL_TOPICS {
            let guide = guide(topic).expect(topic);
            assert_eq!(guide.topic, topic);
            assert!(!guide.sections.is_empty());
        }
        let desktop = guide("desktop").unwrap();
        for required in [
            "observe-act-verify",
            "headless vs headed",
            "security",
            "privacy",
        ] {
            assert!(desktop.sections.contains(&required), "{required}");
        }
        assert_eq!(guide("unknown").unwrap_err().code, "INVALID_ARGS");
    }

    // IT-140: discovery order prefers user paths.
    #[test]
    fn it_140_discovery_paths_prefer_user_skills() {
        let paths = discovery_paths("/tmp/home");
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0], "/tmp/home/.grok/skills");
        assert_eq!(paths[2], "xai-grok-gui/skills/desktop");
    }

    // IT-142: the guide directs the model to skills_get first.
    #[test]
    fn it_142_workflow_is_skills_get_then_observe_act_verify() {
        assert_eq!(WORKFLOW, ["skills_get", "observe", "act", "verify"]);
    }
}
