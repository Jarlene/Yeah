//! Output shaping: inline text, explicit truncation and artifact pointers.
//!
//! Upstream IDs: IT-012, IT-013, IT-073, CTR-012, CTR-013, CTR-014, CTR-074.

use serde::Serialize;
use serde_json::{json, Value};

use crate::contract::{REFMAP_BYTES, TEXT_OUTPUT_BYTES};
use crate::error::{DesktopError, DesktopErrorCode};
use crate::truncate::{truncate_default, TruncatedText};

/// A text output either fits inline or is truncated with an `artifactPath`
/// pointing at the full payload. `truncated` and `artifactPath` are frozen
/// output fields (CTR-074).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Output {
    pub text: String,
    pub truncated: bool,
    #[serde(rename = "artifactPath")]
    pub artifact_path: Option<String>,
    pub original_bytes: usize,
}

impl Output {
    pub fn text(text: &str, artifact_path: Option<&str>) -> Self {
        let TruncatedText {
            text,
            truncated,
            original_bytes,
            artifact_path,
        } = truncate_default(text, artifact_path);
        Self {
            text,
            truncated,
            artifact_path,
            original_bytes,
        }
    }

    pub fn needs_artifact(&self) -> bool {
        self.truncated
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("output is serialisable")
    }
}

/// The default text budget is 256 KiB.
pub fn default_text_limit() -> usize {
    TEXT_OUTPUT_BYTES
}

/// A screenshot with no path returns an inline image block; with a path it
/// returns file metadata and never repeats the payload (CTR-012).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenshotOutput {
    pub kind: &'static str,
    pub image_block: Option<ImageBlock>,
    pub artifact_path: Option<String>,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImageBlock {
    pub mime: &'static str,
    pub sha256: String,
}

pub fn screenshot_output(path: Option<&str>, sha256: &str, bytes: u64) -> ScreenshotOutput {
    match path {
        None => ScreenshotOutput {
            kind: "image_block",
            image_block: Some(ImageBlock {
                mime: "image/png",
                sha256: sha256.to_owned(),
            }),
            artifact_path: None,
            sha256: sha256.to_owned(),
            bytes,
        },
        Some(path) => ScreenshotOutput {
            kind: "file",
            image_block: None,
            artifact_path: Some(path.to_owned()),
            sha256: sha256.to_owned(),
            bytes,
        },
    }
}

/// Ref maps over 1 MiB are rejected with actionable details (CTR-013).
pub fn enforce_refmap_budget(bytes: usize, ref_count: usize) -> Result<(), DesktopError> {
    if bytes <= REFMAP_BYTES {
        return Ok(());
    }
    Err(DesktopError::new(
        DesktopErrorCode::TreeTooLarge,
        format!("ref map is {bytes} bytes; limit is {REFMAP_BYTES}"),
    )
    .with_details(json!({
        "bytes": bytes,
        "limit": REFMAP_BYTES,
        "ref_count": ref_count,
        "suggestion": "take a scoped snapshot or reduce the tree depth",
    })))
}

/// A partial snapshot is explicit: `complete:false` plus truncation and
/// identity evidence (CTR-014).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PartialSnapshot {
    pub snapshot_id: String,
    pub ref_count: usize,
    pub complete: bool,
    pub truncated: bool,
    pub identity_unproven: u32,
}

impl PartialSnapshot {
    pub fn new(snapshot_id: impl Into<String>, ref_count: usize, identity_unproven: u32) -> Self {
        Self {
            snapshot_id: snapshot_id.into(),
            ref_count,
            complete: false,
            truncated: true,
            identity_unproven,
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("partial snapshot is serialisable")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_output_is_inline() {
        let output = Output::text("hello", None);
        assert!(!output.truncated);
        assert!(output.artifact_path.is_none());
    }

    #[test]
    fn large_output_is_truncated_with_marker() {
        let oversized = "x".repeat(default_text_limit() + 1);
        let output = Output::text(&oversized, Some("/state/artifacts/a.txt"));
        assert!(output.truncated);
        assert!(output.text.contains("truncated"));
        assert_eq!(
            output.artifact_path.as_deref(),
            Some("/state/artifacts/a.txt")
        );
    }
}
