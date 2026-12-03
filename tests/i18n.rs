//! TASK-078 i18n and privacy tests.
//!
//! Upstream IDs: IT-170, IT-171, CTR-180, PKG-011, PKG-012, CT-006.

use std::path::{Path, PathBuf};

use xai_desktop_core::i18n::{
    format_utc, normalize_unicode_path, select_locale, translate, Locale, OVERSEAS_BASELINE,
    PRIVACY,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests crate lives under the repo root")
        .to_path_buf()
}

fn doc(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

// IT-170: English-first locale selection, UTF-8 messages, localizable errors.
#[test]
fn it_170_english_first_utf8_and_localizable_errors() {
    assert_eq!(select_locale(&[]), Locale::En);
    assert_eq!(select_locale(&["fr", "en-US"]), Locale::En);
    assert_eq!(select_locale(&["zh-Hans-CN"]), Locale::Zh);
    assert_eq!(select_locale(&["ja_JP", "en"]), Locale::Ja);

    let en = translate("PERM_DENIED", Locale::En);
    let zh = translate("PERM_DENIED", Locale::Zh);
    assert!(en.starts_with("PERM_DENIED"));
    assert!(zh.starts_with("PERM_DENIED"));
    assert_ne!(en, zh);
    assert!(zh.contains('操'), "zh message must be real UTF-8, got {zh}");
    assert!(!zh.contains('\u{FFFD}'));
}

// IT-171: ISO-8601 UTC timestamps and non-ASCII paths without mojibake.
#[test]
fn it_171_utc_timestamps_and_non_ascii_paths() {
    assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
    assert!(format_utc(1_766_000_000).ends_with('Z'));
    let path = "/Users/测试用户/文档/报告.txt";
    assert_eq!(normalize_unicode_path(path).unwrap(), path);
    assert!(!normalize_unicode_path(path).unwrap().contains('\u{FFFD}'));
}

// CT-006: non-ASCII path and timezone do not corrupt output.
#[test]
fn ct_006_non_ascii_path_and_timezone_are_stable() {
    let raw = "/tmp/数据/日志-2026.txt";
    let normalized = normalize_unicode_path(raw).expect("valid UTF-8 path");
    assert_eq!(normalized, raw);
    assert_eq!(normalize_unicode_path("/tmp//"), Ok("/tmp".to_owned()));
    assert!(normalize_unicode_path("/tmp/\u{FFFD}/x").is_err());
    assert!(format_utc(1_766_000_000).starts_with("2025-12-17T"));
}

// CTR-180: the privacy document has all four parts.
#[test]
fn ctr_180_privacy_document_has_four_parts() {
    let text = doc("docs/desktop/privacy.md");
    for heading in ["## Collection", "## Storage", "## Retention", "## Deletion"] {
        assert!(text.contains(heading), "privacy doc missing {heading}");
    }
}

// PKG-011: privacy disclosure and local-by-default storage.
#[test]
fn pkg_011_privacy_doc_states_local_default() {
    let text = doc("docs/desktop/privacy.md").to_ascii_lowercase();
    assert!(text.contains("local by default") || text.contains("stays on the local machine"));
    assert!(text.contains("nothing is uploaded by default"));
    const {
        assert!(PRIVACY.default_local);
    }
    for part in [
        PRIVACY.collected,
        PRIVACY.stored,
        PRIVACY.retention,
        PRIVACY.deletion,
    ] {
        assert!(!part.trim().is_empty());
    }
}

// PKG-012: the overseas baseline self-check keeps unmet items tracked.
#[test]
fn pkg_012_overseas_baseline_tracks_unmet_items() {
    let text = doc("docs/desktop/privacy.md");
    assert!(text.contains("Overseas baseline self-check"));
    for item in OVERSEAS_BASELINE {
        assert!(!item.owner.is_empty());
        assert!(!item.tracking.is_empty());
        if !item.met {
            assert!(
                item.tracking.contains("not run"),
                "{} must stay explicitly tracked",
                item.id
            );
        }
    }
    assert!(OVERSEAS_BASELINE.iter().any(|item| !item.met));
}
