//! Localization and locale-stable formatting (TASK-078).
//!
//! Upstream IDs: IT-170 (locale selection, UTF-8, localizable errors),
//! IT-171 (ISO-8601 UTC and non-ASCII paths), CT-006 (non-ASCII path and
//! timezone), CTR-180/PKG-011 (privacy disclosure), PKG-012 (overseas
//! baseline self-check).
//!
//! English is always the fallback. A caller may pass a preference list; the
//! first supported tag wins and an empty/unknown list resolves to English.

use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Locale {
    En,
    Zh,
    Ja,
}

impl Locale {
    pub const ALL: [Self; 3] = [Self::En, Self::Zh, Self::Ja];

    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Zh => "zh",
            Self::Ja => "ja",
        }
    }

    /// Accept bare tags and BCP-47 variants such as `zh-Hans-CN` or `en_US`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let primary = tag
            .split(['-', '_'])
            .next()
            .unwrap_or(tag)
            .to_ascii_lowercase();
        match primary.as_str() {
            "en" => Some(Self::En),
            "zh" => Some(Self::Zh),
            "ja" => Some(Self::Ja),
            _ => None,
        }
    }
}

/// English-first locale selection (IT-170).
pub fn select_locale(preferred: &[&str]) -> Locale {
    preferred
        .iter()
        .find_map(|tag| Locale::from_tag(tag))
        .unwrap_or(Locale::En)
}

/// Localizable error message. The code is never translated; only the human
/// readable part is (IT-170).
pub fn translate(code: &str, locale: Locale) -> String {
    let (en, zh, ja) = match code {
        "PERM_DENIED" => (
            "permission denied by the operating system",
            "操作系统拒绝了所需权限",
            "オペレーティングシステムに拒否されました",
        ),
        "POLICY_DENIED" => (
            "denied by desktop policy",
            "被桌面策略拒绝",
            "デスクトップポリシーにより拒否されました",
        ),
        "STALE_REF" => (
            "reference is stale; take a fresh snapshot",
            "引用已过期；请重新获取快照",
            "参照が古いため、新しいスナップショットを取得してください",
        ),
        "TIMEOUT" => (
            "the operation timed out",
            "操作超时",
            "操作がタイムアウトしました",
        ),
        "ACTION_NOT_SUPPORTED" => (
            "this action is not supported on the current platform",
            "当前平台不支持该操作",
            "現在のプラットフォームではこの操作はサポートされていません",
        ),
        _ => (
            "desktop command failed",
            "桌面命令执行失败",
            "デスクトップコマンドが失敗しました",
        ),
    };
    let (message, tag) = match locale {
        Locale::En => (en, "en"),
        Locale::Zh => (zh, "zh"),
        Locale::Ja => (ja, "ja"),
    };
    format!("{code}: {message} [{tag}]")
}

/// ISO-8601 UTC with a trailing `Z`, no local timezone leakage (IT-171).
pub fn format_utc(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let secs_of_day = epoch_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let mut out = String::with_capacity(20);
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    );
    out
}

/// Howard Hinnant's `civil_from_days`; works for dates before 1970 too.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

/// Paths must round-trip as UTF-8 without lossy replacement (CT-006).
pub fn normalize_unicode_path(raw: &str) -> Result<String, &'static str> {
    if raw.contains('\u{FFFD}') {
        return Err("path contains unicode replacement characters");
    }
    if raw.is_empty() {
        return Err("path is empty");
    }
    Ok(raw.trim_end_matches('/').to_owned())
}

/// Privacy disclosure in four mandatory parts (CTR-180 / PKG-011).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivacyDisclosure {
    pub collected: &'static str,
    pub stored: &'static str,
    pub retention: &'static str,
    pub deletion: &'static str,
    pub default_local: bool,
}

pub const PRIVACY: PrivacyDisclosure = PrivacyDisclosure {
    collected:
        "Screenshots, accessibility trees, clipboard content and action results only while a \
         desktop tool call is in flight.",
    stored:
        "On the local machine: state root, session snapshots and the audit/trace log. Nothing is \
         uploaded by default.",
    retention: "Snapshots are pruned to the newest 96 per session; audit/trace rotates and is \
                kept for 14 days unless the operator configures otherwise.",
    deletion:
        "`desktop state reset` removes the state root; deleting the state root directory removes \
         every artifact.",
    default_local: true,
};

/// Overseas release baseline self-check (PKG-012). Each item carries an owner
/// and a tracking reference so an unmet item cannot silently pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BaselineItem {
    pub id: &'static str,
    pub requirement: &'static str,
    pub owner: &'static str,
    pub tracking: &'static str,
    pub met: bool,
}

pub const OVERSEAS_BASELINE: [BaselineItem; 4] = [
    BaselineItem {
        id: "OB-1",
        requirement: "No upload without explicit opt-in",
        owner: "desktop-privacy",
        tracking: "xai-grok-gui/docs/desktop/privacy.md",
        met: true,
    },
    BaselineItem {
        id: "OB-2",
        requirement: "Local-only default storage",
        owner: "desktop-privacy",
        tracking: "xai-grok-gui/docs/desktop/privacy.md",
        met: true,
    },
    BaselineItem {
        id: "OB-3",
        requirement: "Signed and notarized macOS artifact",
        owner: "desktop-release",
        tracking: "TASK-064 (not run on this host)",
        met: false,
    },
    BaselineItem {
        id: "OB-4",
        requirement: "SBOM attached to the release",
        owner: "desktop-release",
        tracking: "TASK-066 (not run on this host)",
        met: false,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_the_fallback_and_first_supported_tag_wins() {
        assert_eq!(select_locale(&[]), Locale::En);
        assert_eq!(select_locale(&["de", "fr"]), Locale::En);
        assert_eq!(select_locale(&["de", "zh-Hans-CN", "en"]), Locale::Zh);
    }

    #[test]
    fn iso_utc_round_trips_known_instants() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_766_000_000), "2025-12-17T19:33:20Z");
        assert_eq!(format_utc(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn privacy_disclosure_has_all_four_parts_and_is_local_by_default() {
        let default_local = PRIVACY.default_local;
        assert!(default_local);
        assert!(!PRIVACY.collected.is_empty());
        assert!(!PRIVACY.stored.is_empty());
        assert!(!PRIVACY.retention.is_empty());
        assert!(!PRIVACY.deletion.is_empty());
    }
}
