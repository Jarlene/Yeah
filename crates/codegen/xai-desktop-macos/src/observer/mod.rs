//! Accessibility observation: convert the helper's snapshot tree into the
//! platform observation model and enforce the refmap budget.

use std::collections::BTreeMap;

use serde_json::Value;
use xai_desktop_core::contract::REFMAP_BYTES;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::session::RefEntry;
use xai_desktop_platform::traits::{Observation, PlatformError};

use crate::helper::Helper;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotData {
    pub snapshot_id: String,
    pub app: Option<String>,
    pub complete: bool,
    pub identity_unproven: Option<String>,
    pub refs: BTreeMap<String, RefEntry>,
}

pub fn snapshot(app: Option<&str>, window_id: Option<&str>) -> Result<SnapshotData, PlatformError> {
    let mut args = vec!["snapshot", "-i"];
    if let Some(app) = app {
        args.push("--app");
        args.push(app);
    }
    if let Some(window_id) = window_id {
        args.push("--window-id");
        args.push(window_id);
    }
    let data = Helper::default().data(&args, None)?;
    parse_snapshot(&data)
}

pub fn observe(app: Option<&str>, window_id: Option<&str>) -> Result<Observation, PlatformError> {
    let snapshot = snapshot(app, window_id)?;
    Ok(Observation {
        snapshot_id: snapshot.snapshot_id,
        refs: snapshot.refs.into_iter().collect(),
        complete: snapshot.complete,
    })
}

fn parse_snapshot(data: &Value) -> Result<SnapshotData, PlatformError> {
    let snapshot_id = data
        .get("snapshot_id")
        .and_then(Value::as_str)
        .ok_or_else(|| PlatformError::Internal("snapshot missing snapshot_id".to_owned()))?
        .to_owned();
    let complete = data
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut refs = BTreeMap::new();
    if let Some(tree) = data.get("tree") {
        let mut index = 0;
        walk_refs(tree, &mut refs, &mut index);
    }
    let serialized = serde_json::to_vec(&refs)
        .map_err(|error| PlatformError::Internal(format!("serialize refmap: {error}")))?;
    if serialized.len() > REFMAP_BYTES {
        let error = DesktopError::new(DesktopErrorCode::TreeTooLarge, "refmap exceeds 1 MiB")
            .with_details(serde_json::json!({
                "serialized_bytes": serialized.len(),
                "limit_bytes": REFMAP_BYTES,
                "ref_count": refs.len(),
            }));
        return Err(PlatformError::Internal(format!(
            "{}: {}",
            error.code, error.message
        )));
    }
    Ok(SnapshotData {
        snapshot_id,
        app: data.get("app").and_then(Value::as_str).map(str::to_owned),
        complete,
        identity_unproven: data
            .get("identity_unproven")
            .and_then(Value::as_str)
            .map(str::to_owned),
        refs,
    })
}

fn walk_refs(node: &Value, refs: &mut BTreeMap<String, RefEntry>, index: &mut u32) {
    if let Some(raw_ref) = node.get("ref_id").and_then(Value::as_str) {
        let key = raw_ref
            .rsplit_once(':')
            .map(|(_, suffix)| suffix)
            .unwrap_or(raw_ref)
            .trim_start_matches('@')
            .to_owned();
        if !key.is_empty() {
            *index += 1;
            refs.insert(
                key,
                RefEntry {
                    element_index: *index,
                    role: node
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    name: node
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    bounds: bounds(node),
                    states: states(node),
                    identity_unproven: node
                        .get("identity_unproven")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                },
            );
        }
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            walk_refs(child, refs, index);
        }
    }
}

fn bounds(node: &Value) -> [i32; 4] {
    node.get("bounds")
        .and_then(Value::as_array)
        .filter(|array| array.len() == 4)
        .map(|array| {
            [
                array[0].as_i64().unwrap_or(0) as i32,
                array[1].as_i64().unwrap_or(0) as i32,
                array[2].as_i64().unwrap_or(0) as i32,
                array[3].as_i64().unwrap_or(0) as i32,
            ]
        })
        .unwrap_or([0, 0, 0, 0])
}

fn states(node: &Value) -> Vec<String> {
    node.get("states")
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::ids::{AgentId, RefId, SessionId, SnapshotId};
    use xai_desktop_core::session::{make_snapshot, SessionStore};

    fn fixture() -> Value {
        serde_json::json!({
            "app": "Finder",
            "snapshot_id": "s123",
            "ref_count": 2,
            "complete": true,
            "tree": {
                "role": "window",
                "name": "Downloads",
                "children": [
                    {"role": "button", "name": "OK", "ref_id": "@s123:e1",
                     "bounds": [1, 2, 30, 40], "states": ["enabled"]}
                ]
            }
        })
    }

    fn live_store() -> (SessionStore, SessionId) {
        let mut store = SessionStore::new();
        let session = SessionId::parse("sess-macos").unwrap();
        store
            .start(session.clone(), AgentId::parse("agent-1").unwrap(), None)
            .unwrap();
        (store, session)
    }

    #[test]
    fn parses_helper_refs_and_bounds() {
        let snapshot = parse_snapshot(&fixture()).unwrap();
        assert_eq!(snapshot.app.as_deref(), Some("Finder"));
        assert!(snapshot.complete);
        let entry = &snapshot.refs["e1"];
        assert_eq!(entry.role, "button");
        assert_eq!(entry.bounds, [1, 2, 30, 40]);
        assert_eq!(entry.states, vec!["enabled"]);
    }

    // IT-011: find/get resolve refs in the same snapshot; unknown refs are
    // STALE_REF and unknown snapshots are SNAPSHOT_NOT_FOUND.
    #[test]
    fn it_011_ref_resolution_is_scoped_and_fails_closed() {
        let (mut store, session) = live_store();
        let parsed = parse_snapshot(&fixture()).unwrap();
        let snapshot_id = SnapshotId::parse(&parsed.snapshot_id).unwrap();
        store
            .add_snapshot(
                &session,
                make_snapshot(snapshot_id.clone(), parsed.refs, true),
            )
            .unwrap();
        let found = store
            .resolve_ref(&session, &snapshot_id, &RefId::parse("e1").unwrap())
            .unwrap();
        assert_eq!(found.name, "OK");
        let err = store
            .resolve_ref(&session, &snapshot_id, &RefId::parse("e404").unwrap())
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::StaleRef.as_str());
        let unknown = SnapshotId::parse("s404").unwrap();
        let err = store
            .resolve_ref(&session, &unknown, &RefId::parse("e1").unwrap())
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::SnapshotNotFound.as_str());
    }

    // IT-013: a refmap above 1 MiB is rejected with TREE_TOO_LARGE details.
    #[test]
    fn it_013_refmap_budget_is_enforced() {
        let (mut store, session) = live_store();
        let payload = "x".repeat(300);
        let refs: BTreeMap<_, _> = (0..5_000)
            .map(|index| {
                (
                    format!("e{index}"),
                    RefEntry {
                        element_index: index,
                        role: "cell".into(),
                        name: payload.clone(),
                        bounds: [0, 0, 1, 1],
                        states: vec![],
                        identity_unproven: false,
                    },
                )
            })
            .collect();
        let err = store
            .add_snapshot(
                &session,
                make_snapshot(SnapshotId::parse("s-huge").unwrap(), refs, true),
            )
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::TreeTooLarge.as_str());
        assert_eq!(err.details.unwrap()["limit_bytes"], REFMAP_BYTES);
    }

    // IT-014: partial trees carry complete:false plus truncation metadata.
    #[test]
    fn it_014_partial_tree_is_explicit() {
        let (mut store, session) = live_store();
        let mut snapshot = make_snapshot(
            SnapshotId::parse("s-partial").unwrap(),
            BTreeMap::from([(
                "e1".to_owned(),
                RefEntry {
                    element_index: 1,
                    role: "window".into(),
                    name: "Untitled".into(),
                    bounds: [0, 0, 10, 10],
                    states: vec![],
                    identity_unproven: true,
                },
            )]),
            false,
        );
        snapshot.identity_unproven_count = 1;
        let id = store.add_snapshot(&session, snapshot).unwrap();
        let stored = store.get(&session).unwrap().snapshots().get(&id).unwrap();
        assert!(!stored.complete);
        assert_eq!(stored.identity_unproven_count, 1);
        assert_eq!(
            stored.refs["e1"].identity_unproven, true,
            "IT-014 must preserve per-element identity_unproven"
        );
    }

    // TC-002: real Finder snapshot through the vendored helper. Gated behind
    // GROK_DESKTOP_E2E=1 so the hermetic suite stays green; with the flag set a
    // denied Accessibility grant is a real, un-simulated failure.
    #[test]
    fn tc_002_real_finder_snapshot_roundtrip() {
        if std::env::var("GROK_DESKTOP_E2E").as_deref() != Ok("1") {
            eprintln!("TC-002 SKIPPED (GROK_DESKTOP_E2E != 1); run with the flag for real e2e");
            return;
        }
        let parsed = snapshot(Some("Finder"), None).expect("TC-002 requires Accessibility");
        assert!(!parsed.snapshot_id.is_empty());
        assert!(
            !parsed.refs.is_empty(),
            "a real Finder snapshot has elements"
        );
    }
}
