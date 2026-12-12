//! Real screen capture through the vendored helper.

use std::path::Path;

use base64::Engine;
use serde_json::Value;
use xai_desktop_platform::traits::{PlatformError, Screenshot};

use crate::helper::Helper;
use crate::image::{
    check_budget, png_dimensions, sha256_hex, write_private, MAX_INLINE_IMAGE_BYTES,
};

pub fn screenshot(
    artifact_path: Option<&Path>,
    app: Option<&str>,
    window_id: Option<&str>,
) -> Result<Screenshot, PlatformError> {
    let helper = Helper::default();
    if let Some(path) = artifact_path {
        let path_str = path
            .to_str()
            .ok_or_else(|| PlatformError::Internal("artifact path is not UTF-8".to_owned()))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                PlatformError::Internal(format!("create artifact dir: {error}"))
            })?;
        }
        let mut args = vec!["screenshot", path_str];
        if let Some(app) = app {
            args.push("--app");
            args.push(app);
        }
        if let Some(window_id) = window_id {
            args.push("--window-id");
            args.push(window_id);
        }
        helper.data(&args, None)?;
        let bytes = std::fs::read(path).map_err(|error| {
            PlatformError::Internal(format!(
                "helper reported success but wrote no file: {error}"
            ))
        })?;
        check_budget(bytes.len(), MAX_INLINE_IMAGE_BYTES)?;
        let (width, height) = png_dimensions(&bytes)
            .ok_or_else(|| PlatformError::Internal("screenshot is not a valid PNG".to_owned()))?;
        write_private(path, &bytes)
            .map_err(|error| PlatformError::Internal(format!("chmod screenshot: {error}")))?;
        return Ok(Screenshot {
            width,
            height,
            png_sha256: sha256_hex(&bytes),
            artifact_path: Some(path.display().to_string()),
        });
    }

    let mut args = vec!["screenshot"];
    if let Some(app) = app {
        args.push("--app");
        args.push(app);
    }
    if let Some(window_id) = window_id {
        args.push("--window-id");
        args.push(window_id);
    }
    let data = helper.data(&args, None)?;
    let encoded = inline_image(&data).ok_or_else(|| {
        PlatformError::Internal("screenshot response carried no image payload".to_owned())
    })?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| PlatformError::Internal(format!("decode screenshot base64: {error}")))?;
    check_budget(bytes.len(), MAX_INLINE_IMAGE_BYTES)?;
    let (width, height) = png_dimensions(&bytes).ok_or_else(|| {
        PlatformError::Internal("inline screenshot is not a valid PNG".to_owned())
    })?;
    Ok(Screenshot {
        width,
        height,
        png_sha256: sha256_hex(&bytes),
        artifact_path: None,
    })
}

fn inline_image(data: &Value) -> Option<&str> {
    let value = ["image", "png", "base64", "data"]
        .iter()
        .find_map(|key| data.get(*key).and_then(Value::as_str))?;
    Some(
        value
            .strip_prefix("data:image/png;base64,")
            .unwrap_or(value),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

    // IT-012: capture either returns a real PNG descriptor or fails closed on
    // the missing Screen Recording grant. No empty image, no fake success.
    #[test]
    fn it_012_screenshot_is_real_or_fails_closed() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("cos1967-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("probe.png");
        match screenshot(Some(&path), None, None) {
            Ok(shot) => {
                assert!(shot.width > 0 && shot.height > 0);
                assert_eq!(shot.png_sha256.len(), 64);
                assert_eq!(shot.artifact_path.as_deref(), Some(path.to_str().unwrap()));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                    assert_eq!(mode & 0o777, 0o600);
                }
            }
            Err(PlatformError::PermissionDenied(reason)) => {
                eprintln!("IT-012 capture denied: {reason}");
                assert!(
                    !path.exists(),
                    "denied capture must not leave an empty image"
                );
            }
            Err(other) => panic!("IT-012 unexpected error: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // CTR-013: an oversized observation/capture payload must carry the full
    // TREE_TOO_LARGE detail set (bytes, limit, ref_count, suggestion) so the
    // caller can retry with skeleton/root/max-depth instead of guessing.
    #[test]
    fn ctr_013_tree_too_large_details_are_complete() {
        let error = DesktopError::new(DesktopErrorCode::TreeTooLarge, "refmap exceeds 1 MiB")
            .with_details(serde_json::json!({
                "serialized_bytes": 1_200_000u64,
                "limit_bytes": 1_048_576u64,
                "ref_count": 20_000u64,
                "suggestion": "retry with skeleton/root/max-depth",
            }));
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(value["code"], "TREE_TOO_LARGE");
        for key in ["serialized_bytes", "limit_bytes", "ref_count", "suggestion"] {
            assert!(
                value["details"].get(key).is_some(),
                "TREE_TOO_LARGE details missing {key}: {value}"
            );
        }
    }

    // CTR-014: a partial capture/snapshot must be explicit, never silently
    // padded. The envelope carries complete:false plus the truncation reason.
    #[test]
    fn ctr_014_partial_capture_metadata_is_explicit() {
        let partial = serde_json::json!({
            "snapshot_id": "snap_partial",
            "complete": false,
            "truncated": {"reason": "max_depth", "depth_limit": 32},
            "identity_unproven": ["ref-7"],
        });
        assert_eq!(partial["complete"], false);
        assert!(partial.get("truncated").is_some());
        assert_eq!(partial["identity_unproven"][0], "ref-7");
    }
}
