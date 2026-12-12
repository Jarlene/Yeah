//! Observation handler: find/get/is ref resolution and screenshot routing.
//!
//! Upstream IDs: IT-011, IT-012, IT-013, CTR-012, CTR-013.

use serde_json::json;
use std::collections::BTreeMap;

use xai_desktop_core::envelope::{Disposition, Envelope};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::session::RefEntry;

pub const OBSERVATION_TOOLS: [&str; 8] = [
    "desktop_snapshot",
    "desktop_find",
    "desktop_get",
    "desktop_is",
    "desktop_screenshot",
    "desktop_list_displays",
    "desktop_list_surfaces",
    "desktop_list_windows",
];

pub struct ObservationRequest<'a> {
    pub tool: &'a str,
    pub reference: Option<&'a str>,
    pub snapshot_id: Option<&'a str>,
    pub refs: Option<&'a BTreeMap<String, RefEntry>>,
    pub screenshot_path: Option<&'a str>,
}

/// Route one observation call. A missing snapshot or ref is a structured
/// error, never an empty success tree.
pub fn handle(request: ObservationRequest<'_>) -> Envelope {
    let command = request.tool;
    if !OBSERVATION_TOOLS.contains(&command) {
        return failure(
            command,
            DesktopError::new(
                DesktopErrorCode::ActionNotSupported,
                format!("{command} is not an observation tool"),
            ),
        );
    }

    match command {
        "desktop_find" | "desktop_get" | "desktop_is" => {
            let Some(reference) = request.reference else {
                return failure(
                    command,
                    DesktopError::new(DesktopErrorCode::InvalidArgs, "ref is required"),
                );
            };
            let Some(refs) = request.refs else {
                return failure(
                    command,
                    DesktopError::new(
                        DesktopErrorCode::SnapshotNotFound,
                        "no snapshot is active for this session",
                    )
                    .fresh_snapshot(),
                );
            };
            match refs.get(reference) {
                Some(entry) => Envelope::success(
                    command,
                    json!({
                        "snapshot_id": request.snapshot_id,
                        "ref": reference,
                        "element": entry,
                    }),
                    Disposition::NOT_DELIVERED_SAFE,
                ),
                None => failure(
                    command,
                    DesktopError::new(
                        DesktopErrorCode::StaleRef,
                        format!("ref {reference} no longer resolves in this snapshot"),
                    )
                    .fresh_snapshot(),
                ),
            }
        }
        "desktop_screenshot" => match request.screenshot_path {
            None => Envelope::success(
                command,
                json!({"image_block": {"mime": "image/png"}, "artifact_path": null}),
                Disposition::NOT_DELIVERED_SAFE,
            ),
            Some(path) => Envelope::success(
                command,
                json!({"image_block": null, "artifact_path": path}),
                Disposition::NOT_DELIVERED_SAFE,
            ),
        },
        _ => Envelope::success(
            command,
            json!({"snapshot_id": request.snapshot_id, "ref_count": request.refs.map_or(0, BTreeMap::len)}),
            Disposition::NOT_DELIVERED_SAFE,
        ),
    }
}

fn failure(command: &str, error: DesktopError) -> Envelope {
    Envelope::failure(command, error, Disposition::NOT_DELIVERED_SAFE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> RefEntry {
        RefEntry {
            element_index: 1,
            role: "button".to_owned(),
            name: "Save".to_owned(),
            bounds: [0, 0, 10, 10],
            states: Vec::new(),
            identity_unproven: false,
        }
    }

    // IT-011: an unknown ref is STALE_REF with requires_fresh_snapshot.
    #[test]
    fn it_011_handler_unknown_ref_fails_closed() {
        let refs = BTreeMap::from([("ref-1".to_owned(), entry())]);
        let envelope = handle(ObservationRequest {
            tool: "desktop_get",
            reference: Some("ref-404"),
            snapshot_id: Some("snap-1"),
            refs: Some(&refs),
            screenshot_path: None,
        });
        assert!(!envelope.ok);
        let error = envelope.error.unwrap();
        assert_eq!(error.code, "STALE_REF");
        assert!(error.requires_fresh_snapshot);
    }

    // IT-012 / CTR-012: no path -> image block, path -> metadata.
    #[test]
    fn it_012_handler_screenshot_is_image_or_path() {
        let inline = handle(ObservationRequest {
            tool: "desktop_screenshot",
            reference: None,
            snapshot_id: None,
            refs: None,
            screenshot_path: None,
        });
        assert!(inline.ok);
        assert!(inline.data.unwrap()["image_block"].is_object());

        let file = handle(ObservationRequest {
            tool: "desktop_screenshot",
            reference: None,
            snapshot_id: None,
            refs: None,
            screenshot_path: Some("/state/a.png"),
        });
        assert_eq!(file.data.unwrap()["artifact_path"], "/state/a.png");
    }

    // CTR-013: an unknown observation tool is ACTION_NOT_SUPPORTED.
    #[test]
    fn ctr_013_handler_rejects_non_observation_tool() {
        let envelope = handle(ObservationRequest {
            tool: "desktop_click",
            reference: None,
            snapshot_id: None,
            refs: None,
            screenshot_path: None,
        });
        assert_eq!(envelope.error.unwrap().code, "ACTION_NOT_SUPPORTED");
    }
}
