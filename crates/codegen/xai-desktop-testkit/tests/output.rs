//! TASK-060: output truncation and artifact files.

use std::fs;
use std::path::PathBuf;

use xai_desktop_core::contract;
use xai_desktop_core::output::{
    default_text_limit, enforce_refmap_budget, screenshot_output, Output, PartialSnapshot,
};
use xai_desktop_host::artifacts::ArtifactStore;

fn temp_root(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("cos1967-task060-{tag}-{}", std::process::id()))
}

// IT-012: screenshot without a path is an image block; with a path it is a
// 0600 file plus metadata.
#[test]
fn it_012_screenshot_is_image_block_or_private_file() {
    let inline = screenshot_output(None, "sha", 128);
    assert_eq!(inline.kind, "image_block");
    assert!(inline.artifact_path.is_none());

    let root = temp_root("it012");
    let _ = fs::remove_dir_all(&root);
    let store = ArtifactStore::new(&root);
    let path = store.write("shot.png", b"png").unwrap();
    let file = screenshot_output(Some(path.to_str().unwrap()), "sha", 3);
    assert_eq!(file.kind, "file");
    assert_eq!(fs::read(&path).unwrap(), b"png");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let _ = fs::remove_dir_all(root);
}

// IT-013: a ref map over 1 MiB is TREE_TOO_LARGE, not a silent trim.
#[test]
fn it_013_refmap_over_one_mib_is_tree_too_large() {
    let error = enforce_refmap_budget(contract::REFMAP_BYTES + 1, 2000).unwrap_err();
    assert_eq!(error.code, "TREE_TOO_LARGE");
    let details = error.details.unwrap();
    assert_eq!(details["limit"], contract::REFMAP_BYTES);
    assert_eq!(details["ref_count"], 2000);
}

// IT-073: truncated output names the full artifact and writes it.
#[test]
fn it_073_truncated_output_points_at_full_artifact() {
    let root = temp_root("it073");
    let _ = fs::remove_dir_all(&root);
    let store = ArtifactStore::new(&root);
    let full = "z".repeat(default_text_limit() + 10);
    let path = store.write_text("full.txt", &full).unwrap();
    let output = Output::text(&full, Some(path.to_str().unwrap()));
    assert!(output.truncated);
    assert!(output.text.contains("truncated"));
    assert_eq!(
        fs::read_to_string(&path).unwrap().len(),
        default_text_limit() + 10
    );
    let _ = fs::remove_dir_all(root);
}

// CTR-012: the screenshot output contract is image block XOR file metadata.
#[test]
fn ctr_012_screenshot_output_contract() {
    let inline = serde_json::to_value(screenshot_output(None, "sha", 1)).unwrap();
    assert!(inline["image_block"].is_object());
    assert!(inline["artifact_path"].is_null());

    let file = serde_json::to_value(screenshot_output(Some("/a.png"), "sha", 1)).unwrap();
    assert!(file["image_block"].is_null());
    assert_eq!(file["artifact_path"], "/a.png");
}

// CTR-013: TREE_TOO_LARGE carries bytes/limit/ref_count/suggestion.
#[test]
fn ctr_013_tree_too_large_details() {
    let details = enforce_refmap_budget(contract::REFMAP_BYTES + 5, 9)
        .unwrap_err()
        .details
        .unwrap();
    for key in ["bytes", "limit", "ref_count", "suggestion"] {
        assert!(details.get(key).is_some(), "missing {key}");
    }
}

// CTR-014: partial snapshots expose complete/truncated/identity_unproven.
#[test]
fn ctr_014_partial_snapshot_fields() {
    let value = PartialSnapshot::new("snap", 42, 2).to_value();
    assert_eq!(value["complete"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["identity_unproven"], 2);
}

// CTR-074: the output schema contains truncated and artifactPath.
#[test]
fn ctr_074_truncation_marker_fields() {
    let value = Output::text(&"q".repeat(1000), Some("/a.txt")).to_value();
    assert!(value.get("truncated").is_some());
    assert_eq!(value["artifactPath"], "/a.txt");
}
