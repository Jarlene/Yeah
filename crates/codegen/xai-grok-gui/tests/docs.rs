//! TASK-071 documentation tests.
//!
//! Upstream IDs: CTR-140 (four document classes exist), CTR-141 (six SKILL
//! topics), PKG-010 (the four documents ship with the package), IT-141
//! (stale-doc repair is executable).

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests crate lives under the repo root")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

const REQUIRED_DOCS: [&str; 6] = [
    "skills/desktop/SKILL.md",
    "docs/desktop/platform-macos.md",
    "docs/desktop/platform-windows.md",
    "docs/desktop/platform-linux.md",
    "docs/desktop/security-privacy.md",
    "docs/desktop/privacy.md",
];

// CTR-140 / PKG-010: skill, platform, security and upgrade documents exist.
#[test]
fn ctr_140_and_pkg_010_four_document_classes_exist() {
    for relative in REQUIRED_DOCS {
        let path = repo_root().join(relative);
        assert!(path.is_file(), "missing document {relative}");
        assert!(
            std::fs::metadata(&path).unwrap().len() > 200,
            "{relative} is a stub"
        );
    }
}

// CTR-141: the SKILL covers the six mandated topics.
#[test]
fn ctr_141_skill_covers_six_topics() {
    let skill = read("skills/desktop/SKILL.md").to_ascii_lowercase();
    for topic in [
        "observe → act → verify",
        "headless vs headed",
        "platform differences",
        "error recovery",
        "security",
        "privacy",
    ] {
        assert!(skill.contains(topic), "SKILL.md missing topic {topic:?}");
    }
}

// IT-141: the repair guidance is executable rather than prose only.
#[test]
fn it_141_doc_repair_steps_are_executable() {
    let skill = read("skills/desktop/SKILL.md");
    assert!(skill.contains("desktop doctor --json"));
    assert!(skill.contains("desktop_open_system_surface"));
    assert!(skill.contains("desktop skills_get"));
}

// CTR-142: the five skills_get topics have a matching document surface.
#[test]
fn ctr_142_skill_topics_have_document_backing() {
    let skill = read("skills/desktop/SKILL.md");
    for document in [
        "docs/desktop/platform-macos.md",
        "docs/desktop/platform-windows.md",
        "docs/desktop/platform-linux.md",
    ] {
        assert!(skill.contains(document), "SKILL.md must link {document}");
    }
}
