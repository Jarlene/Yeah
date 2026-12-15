//! Explicit text truncation with an artifact pointer.

use crate::contract::TEXT_OUTPUT_BYTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TruncatedText {
    pub text: String,
    pub truncated: bool,
    pub original_bytes: usize,
    pub artifact_path: Option<String>,
}

pub fn truncate_text(text: &str, limit: usize, artifact_path: Option<&str>) -> TruncatedText {
    let original_bytes = text.len();
    if original_bytes <= limit {
        return TruncatedText {
            text: text.to_owned(),
            truncated: false,
            original_bytes,
            artifact_path: artifact_path.map(str::to_owned),
        };
    }
    let marker =
        format!("\n... [truncated; original {original_bytes} bytes, limit {limit} bytes] ...\n");
    let budget = limit.saturating_sub(marker.len());
    let mut cut = budget.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + marker.len());
    out.push_str(&text[..cut]);
    out.push_str(&marker);
    TruncatedText {
        text: out,
        truncated: true,
        original_bytes,
        artifact_path: artifact_path.map(str::to_owned),
    }
}

pub fn truncate_default(text: &str, artifact_path: Option<&str>) -> TruncatedText {
    truncate_text(text, TEXT_OUTPUT_BYTES, artifact_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_text_is_untouched() {
        let out = truncate_text("hello", 100, None);
        assert_eq!(out.text, "hello");
        assert!(!out.truncated);
        assert_eq!(out.original_bytes, 5);
    }

    #[test]
    fn large_text_is_explicitly_marked() {
        let out = truncate_text(&"a".repeat(1000), 200, Some("/tmp/artifact.txt"));
        assert!(out.truncated);
        assert!(out.text.contains("truncated"));
        assert!(out.text.len() <= 200);
        assert_eq!(out.artifact_path.as_deref(), Some("/tmp/artifact.txt"));
    }

    #[test]
    fn multi_byte_boundary_is_respected() {
        let text = "é".repeat(500);
        let out = truncate_text(&text, 101, None);
        assert!(out.truncated);
        assert!(out
            .text
            .is_char_boundary(out.text.len() - out.text.trim_start_matches('é').len()));
        // The prefix must be valid UTF-8 by construction.
        assert!(std::str::from_utf8(out.text.as_bytes()).is_ok());
    }

    #[test]
    fn default_limit_is_256_kib() {
        assert_eq!(TEXT_OUTPUT_BYTES, 262_144);
        let text = "x".repeat(TEXT_OUTPUT_BYTES + 1);
        assert!(truncate_default(&text, None).truncated);
    }
}
