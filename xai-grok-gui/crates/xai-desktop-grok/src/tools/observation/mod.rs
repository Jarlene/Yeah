//! Observation extensions: ref lookup, screenshot output, ref-map limits and
//! explicit truncation.
//!
//! Upstream IDs: IT-011, IT-012, IT-013, IT-014, IT-073, CTR-012, CTR-013,
//! CTR-014, CTR-074.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

use xai_desktop_core::contract;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::session::RefEntry;
use xai_desktop_core::truncate::{truncate_text, TruncatedText};

/// Resolve a ref inside a snapshot. An absent snapshot is `SNAPSHOT_NOT_FOUND`;
/// an absent ref inside a live snapshot is `STALE_REF` and requires a fresh
/// snapshot. This never returns an empty tree as success (IT-011).
pub fn resolve_ref<'a>(
    snapshot: Option<&'a BTreeMap<String, RefEntry>>,
    reference: &str,
) -> Result<&'a RefEntry, DesktopError> {
    let refs = snapshot.ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::SnapshotNotFound,
            "no snapshot is active for this session",
        )
        .fresh_snapshot()
    })?;
    refs.get(reference).ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::StaleRef,
            format!("ref {reference} no longer resolves in this snapshot"),
        )
        .fresh_snapshot()
    })
}

/// `find`, `get` and `is` share the same reference resolution rule.
pub fn find_get_is<'a>(
    snapshot: Option<&'a BTreeMap<String, RefEntry>>,
    reference: &str,
) -> Result<&'a RefEntry, DesktopError> {
    resolve_ref(snapshot, reference)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenshotOutput {
    pub kind: &'static str,
    /// Present only when no path was requested. The payload is never repeated
    /// in both the image block and the file metadata.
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

impl ScreenshotOutput {
    pub fn contract_name(&self) -> &'static str {
        self.kind
    }
}

/// A screenshot with no path is returned inline; a path is written to a 0600
/// artifact and only metadata is returned (CTR-012).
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

/// A ref map over 1 MiB is rejected with an actionable `TREE_TOO_LARGE`; it is
/// never silently trimmed (IT-013 / CTR-013).
pub fn enforce_refmap_budget(bytes: usize, ref_count: usize) -> Result<(), DesktopError> {
    if bytes <= contract::REFMAP_BYTES {
        return Ok(());
    }
    Err(DesktopError::new(
        DesktopErrorCode::TreeTooLarge,
        format!(
            "ref map is {bytes} bytes (limit {}), reduce the subtree or take a scoped snapshot",
            contract::REFMAP_BYTES
        ),
    )
    .with_details(json!({
        "bytes": bytes,
        "limit": contract::REFMAP_BYTES,
        "ref_count": ref_count,
        "suggestion": "scope the snapshot to a window or raise the depth limit explicitly",
    })))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationReason {
    MaxDepth,
    NodeLimit,
    RefmapLimit,
    Skeleton,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SnapshotTruncation {
    pub reason: TruncationReason,
    pub observed_depth: u32,
    pub limit_bytes: u64,
}

/// A partial snapshot is explicit: `complete:false` plus `truncated` and
/// `identity_unproven` (IT-014 / CTR-014).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SnapshotSummary {
    pub snapshot_id: String,
    pub ref_count: usize,
    pub complete: bool,
    pub truncated: Option<SnapshotTruncation>,
    pub identity_unproven: u32,
}

impl SnapshotSummary {
    pub fn partial(
        snapshot_id: impl Into<String>,
        ref_count: usize,
        reason: TruncationReason,
        observed_depth: u32,
        identity_unproven: u32,
    ) -> Self {
        Self {
            snapshot_id: snapshot_id.into(),
            ref_count,
            complete: false,
            truncated: Some(SnapshotTruncation {
                reason,
                observed_depth,
                limit_bytes: contract::REFMAP_BYTES as u64,
            }),
            identity_unproven,
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "snapshot_id": self.snapshot_id,
            "ref_count": self.ref_count,
            "complete": self.complete,
            "truncated": self.truncated,
            "identity_unproven": self.identity_unproven,
        })
    }
}

/// Truncated outputs carry an explicit marker and the full artifact path;
/// `truncated`/`artifactPath` are part of the frozen output schema (IT-073 /
/// CTR-074).
pub fn render_truncated(text: &str, limit: usize, artifact_path: &str) -> TruncatedText {
    truncate_text(text, limit, Some(artifact_path))
}

pub fn truncated_value(text: &str, limit: usize, artifact_path: &str) -> Value {
    let output = render_truncated(text, limit, artifact_path);
    json!({
        "text": output.text,
        "truncated": output.truncated,
        "artifactPath": output.artifact_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> RefEntry {
        RefEntry {
            element_index: 1,
            role: "button".to_owned(),
            name: name.to_owned(),
            bounds: [0, 0, 10, 10],
            states: Vec::new(),
            identity_unproven: false,
        }
    }

    // IT-011: find/get/is resolve a live ref, and an unknown ref fails closed.
    #[test]
    fn it_011_find_get_is_resolve_or_fail_closed() {
        let mut refs = BTreeMap::new();
        refs.insert("ref-1".to_owned(), entry("Save"));
        assert_eq!(find_get_is(Some(&refs), "ref-1").unwrap().name, "Save");

        let stale = find_get_is(Some(&refs), "ref-404").unwrap_err();
        assert_eq!(stale.code, "STALE_REF");
        assert!(stale.requires_fresh_snapshot);

        let missing = find_get_is(None, "ref-1").unwrap_err();
        assert_eq!(missing.code, "SNAPSHOT_NOT_FOUND");
    }

    // IT-012 / CTR-012: screenshot is an image block without a path, metadata
    // with one, and never duplicates the payload.
    #[test]
    fn it_012_screenshot_is_image_or_path() {
        let inline = screenshot_output(None, "abc123", 4096);
        assert_eq!(inline.contract_name(), "image_block");
        assert!(inline.image_block.is_some());

        let file = screenshot_output(Some("/state/artifacts/shot.png"), "abc123", 4096);
        assert_eq!(file.contract_name(), "file");
        let value = serde_json::to_value(&file).unwrap();
        assert_eq!(value["artifact_path"], "/state/artifacts/shot.png");
        assert!(value["image_block"].is_null());
    }

    // IT-013 / CTR-013: >1 MiB ref maps become TREE_TOO_LARGE with details.
    #[test]
    fn it_013_refmap_over_one_mib_is_tree_too_large() {
        enforce_refmap_budget(contract::REFMAP_BYTES, 1000).expect("at the limit");
        let error = enforce_refmap_budget(contract::REFMAP_BYTES + 1, 1001).unwrap_err();
        assert_eq!(error.code, "TREE_TOO_LARGE");
        let details = error.details.expect("details");
        assert_eq!(details["bytes"], contract::REFMAP_BYTES + 1);
        assert_eq!(details["limit"], contract::REFMAP_BYTES);
        assert_eq!(details["ref_count"], 1001);
        assert!(details["suggestion"].as_str().is_some());
    }

    // IT-014 / CTR-014: a partial tree is complete:false with truncation and
    // identity_unproven fields.
    #[test]
    fn it_014_partial_tree_reports_complete_false() {
        let partial =
            SnapshotSummary::partial("snap_partial", 40, TruncationReason::MaxDepth, 12, 3);
        let value = partial.to_value();
        assert_eq!(value["complete"], false);
        assert_eq!(value["truncated"]["reason"], "max_depth");
        assert_eq!(value["identity_unproven"], 3);
    }

    // IT-073 / CTR-074: truncation is marked and points at the full artifact.
    #[test]
    fn it_073_truncation_carries_marker_and_artifact_path() {
        let value = truncated_value(&"x".repeat(1000), 200, "/state/artifacts/full.txt");
        assert_eq!(value["truncated"], true);
        assert_eq!(value["artifactPath"], "/state/artifacts/full.txt");
        assert!(value["text"].as_str().unwrap().contains("truncated"));
    }

    // CTR-012: the output schema has no path for an inline image.
    #[test]
    fn ctr_012_screenshot_output_contract() {
        let value = serde_json::to_value(screenshot_output(None, "hash", 1)).unwrap();
        assert_eq!(value["image_block"]["mime"], "image/png");
        assert!(value["artifact_path"].is_null());
    }

    // CTR-013: TREE_TOO_LARGE details carry bytes/limit/ref_count/suggestion.
    #[test]
    fn ctr_013_tree_too_large_details() {
        let details = enforce_refmap_budget(contract::REFMAP_BYTES + 10, 5)
            .unwrap_err()
            .details
            .unwrap();
        for key in ["bytes", "limit", "ref_count", "suggestion"] {
            assert!(details.get(key).is_some(), "missing {key}");
        }
    }

    // CTR-014: partial snapshot field names are frozen.
    #[test]
    fn ctr_014_partial_snapshot_fields() {
        let value = SnapshotSummary::partial("s", 1, TruncationReason::NodeLimit, 2, 1).to_value();
        for key in [
            "snapshot_id",
            "ref_count",
            "complete",
            "truncated",
            "identity_unproven",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
    }

    // CTR-074: the output schema exposes truncated/artifactPath.
    #[test]
    fn ctr_074_truncation_marker_fields() {
        let value = truncated_value("short", 100, "/state/a.txt");
        assert_eq!(value["truncated"], false);
        assert_eq!(value["artifactPath"], "/state/a.txt");
    }
}
