//! Host-side snapshot retention policy (128 retained, prune to 96, pins win).
//!
//! Upstream test IDs: UT-053 (ref scope), UT-054 (128→96 and pinned survive).

use xai_desktop_core::contract::{SNAPSHOTS_AFTER_PRUNE, SNAPSHOTS_PER_SESSION};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub trigger_at: usize,
    pub keep: usize,
}

pub const DEFAULT_RETENTION: RetentionPolicy = RetentionPolicy {
    trigger_at: SNAPSHOTS_PER_SESSION,
    keep: SNAPSHOTS_AFTER_PRUNE,
};

impl RetentionPolicy {
    pub fn should_prune(&self, count: usize) -> bool {
        count > self.trigger_at
    }

    /// Given snapshots ordered oldest→newest with their pinned flag, return the
    /// ids that may be removed. Pinned snapshots are never returned.
    pub fn removable<'a, I>(&self, ordered: I) -> Vec<&'a str>
    where
        I: IntoIterator<Item = (&'a str, bool)>,
    {
        let ordered: Vec<(&str, bool)> = ordered.into_iter().collect();
        if !self.should_prune(ordered.len()) {
            return Vec::new();
        }
        let mut remaining = ordered.len();
        let mut remove = Vec::new();
        for (id, pinned) in &ordered {
            if remaining <= self.keep {
                break;
            }
            if !pinned {
                remove.push(*id);
                remaining -= 1;
            }
        }
        remove
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // UT-054: 128 trigger prunes down to 96 and pinned snapshots survive.
    #[test]
    fn ut_054_prune_keeps_newest_ninety_six_and_pins() {
        let policy = DEFAULT_RETENTION;
        assert!(!policy.should_prune(128));
        assert!(policy.should_prune(129));

        let mut items: Vec<(String, bool)> =
            (0..129).map(|i| (format!("snap_{i:03}"), false)).collect();
        items[0].1 = true;
        let refs: Vec<(&str, bool)> = items.iter().map(|(id, p)| (id.as_str(), *p)).collect();
        let removed = policy.removable(refs);
        assert_eq!(removed.len(), 33);
        assert!(!removed.contains(&"snap_000"));
        assert!(removed.contains(&"snap_001"));
        assert!(!removed.contains(&"snap_128"));
    }

    // UT-053: unknown/ended/cross-session refs are rejected by the core store.
    #[test]
    fn ut_053_ref_resolution_is_scoped_to_active_session() {
        use std::collections::BTreeMap;
        use xai_desktop_core::ids::{AgentId, RefId, SessionId, SnapshotId};
        use xai_desktop_core::session::{make_snapshot, RefEntry, SessionStore};

        let mut store = SessionStore::new();
        let agent = AgentId::parse("agent-1").unwrap();
        let first = SessionId::parse("sess-first").unwrap();
        let second = SessionId::parse("sess-second").unwrap();
        store.start(first.clone(), agent.clone(), None).unwrap();
        store.start(second.clone(), agent, None).unwrap();
        let mut refs = BTreeMap::new();
        refs.insert(
            "ref-1".to_owned(),
            RefEntry {
                element_index: 1,
                role: "button".into(),
                name: "OK".into(),
                bounds: [0, 0, 10, 10],
                states: vec![],
                identity_unproven: false,
            },
        );
        let snap = store
            .add_snapshot(
                &first,
                make_snapshot(SnapshotId::parse("snap-a").unwrap(), refs, true),
            )
            .unwrap();
        let ok = RefId::parse("ref-1").unwrap();
        assert!(store.resolve_ref(&first, &snap, &ok).is_ok());
        assert!(store.resolve_ref(&second, &snap, &ok).is_err());
    }

    // CTR-055: the retention limits are the frozen 128/96 values.
    #[test]
    fn ctr_055_retention_limits_match_contract() {
        assert_eq!(DEFAULT_RETENTION.trigger_at, 128);
        assert_eq!(DEFAULT_RETENTION.keep, 96);
    }
}

#[cfg(test)]
mod upstream_snapshot_tests {
    use std::collections::BTreeMap;

    use super::*;
    use xai_desktop_core::contract::REFMAP_BYTES;
    use xai_desktop_core::error::DesktopErrorCode;
    use xai_desktop_core::ids::{AgentId, RefId, SessionId, SnapshotId};
    use xai_desktop_core::path::StateLayout;
    use xai_desktop_core::session::{
        make_snapshot, RefEntry, SessionStore, Snapshot, Truncation, TruncationReason,
    };

    fn entry(index: u32, role: &str, name: &str) -> RefEntry {
        RefEntry {
            element_index: index,
            role: role.to_owned(),
            name: name.to_owned(),
            bounds: [0, 0, 10, 10],
            states: vec![],
            identity_unproven: false,
        }
    }

    fn live_store() -> (SessionStore, SessionId) {
        let mut store = SessionStore::new();
        let session = SessionId::parse("sess-it").unwrap();
        store
            .start(session.clone(), AgentId::parse("agent-1").unwrap(), None)
            .unwrap();
        (store, session)
    }

    fn snapshot_with(id: &str, refs: BTreeMap<String, RefEntry>, complete: bool) -> Snapshot {
        make_snapshot(SnapshotId::parse(id).unwrap(), refs, complete)
    }

    // IT-010: a 1,000-node snapshot stays complete and keeps every ref.
    #[test]
    fn it_010_thousand_node_snapshot_is_complete() {
        let (mut store, session) = live_store();
        let refs: BTreeMap<_, _> = (0..1_000)
            .map(|index| (format!("ref-{index:04}"), entry(index, "button", "OK")))
            .collect();
        let id = store
            .add_snapshot(&session, snapshot_with("snap-1000", refs, true))
            .unwrap();
        let snapshot = store.get(&session).unwrap().snapshots().get(&id).unwrap();
        assert!(snapshot.complete);
        assert_eq!(snapshot.refs.len(), 1_000);
        let first = RefId::parse("ref-0000").unwrap();
        let last = RefId::parse("ref-0999").unwrap();
        assert_eq!(
            store
                .resolve_ref(&session, &id, &first)
                .unwrap()
                .element_index,
            0
        );
        assert_eq!(
            store
                .resolve_ref(&session, &id, &last)
                .unwrap()
                .element_index,
            999
        );
    }

    // IT-011: find/get resolve known refs and reject unknown refs/snapshots.
    #[test]
    fn it_011_find_get_and_unknown_refs_fail_closed() {
        let (mut store, session) = live_store();
        let mut refs = BTreeMap::new();
        refs.insert("ref-1".to_owned(), entry(1, "button", "Save"));
        refs.insert("ref-2".to_owned(), entry(2, "text_field", "Title"));
        let id = store
            .add_snapshot(&session, snapshot_with("snap-find", refs, true))
            .unwrap();

        // get: resolve a ref and return its frozen fields.
        let resolved = store
            .resolve_ref(&session, &id, &RefId::parse("ref-2").unwrap())
            .unwrap();
        assert_eq!(resolved.role, "text_field");
        assert_eq!(resolved.name, "Title");
        assert_eq!(resolved.bounds, [0, 0, 10, 10]);

        // find: filter by role over the same snapshot.
        let snapshot = store.get(&session).unwrap().snapshots().get(&id).unwrap();
        let found: Vec<_> = snapshot
            .refs
            .iter()
            .filter(|(_, value)| value.role == "button")
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(found, vec!["ref-1"]);

        // is/get with an unknown ref is STALE_REF, not a panic or empty result.
        let missing = RefId::parse("ref-404").unwrap();
        let err = store.resolve_ref(&session, &id, &missing).unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::StaleRef.as_str());

        // An unknown snapshot id is SNAPSHOT_NOT_FOUND.
        let unknown = SnapshotId::parse("snap-404").unwrap();
        let err = store
            .resolve_ref(&session, &unknown, &RefId::parse("ref-1").unwrap())
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::SnapshotNotFound.as_str());
    }

    // IT-013: a refmap above 1 MiB is TREE_TOO_LARGE with an actionable body.
    #[test]
    fn it_013_oversized_refmap_is_tree_too_large() {
        let (mut store, session) = live_store();
        let name = "x".repeat(256);
        let refs: BTreeMap<_, _> = (0..6_000)
            .map(|index| (format!("ref-{index:05}"), entry(index, "cell", &name)))
            .collect();
        let err = store
            .add_snapshot(&session, snapshot_with("snap-huge", refs, true))
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::TreeTooLarge.as_str());
        let details = err.details.expect("TREE_TOO_LARGE must carry details");
        assert_eq!(details["limit_bytes"], REFMAP_BYTES);
        assert!(details["serialized_bytes"].as_u64().unwrap() > REFMAP_BYTES as u64);
        assert_eq!(details["ref_count"], 6_000);
        assert!(err.recovery.is_some(), "must suggest a recovery step");
    }

    // IT-014: a partial tree is complete:false with truncation metadata.
    #[test]
    fn it_014_partial_tree_records_truncation() {
        let (mut store, session) = live_store();
        let mut refs = BTreeMap::new();
        refs.insert("ref-1".to_owned(), entry(1, "window", "Untitled"));
        let mut snapshot = snapshot_with("snap-partial", refs, false);
        snapshot.truncated = Some(Truncation {
            reason: TruncationReason::MaxDepth,
            observed_depth: 12,
            limit_bytes: REFMAP_BYTES as u64,
        });
        snapshot.identity_unproven_count = 3;
        let id = store.add_snapshot(&session, snapshot).unwrap();
        let stored = store.get(&session).unwrap().snapshots().get(&id).unwrap();
        assert!(!stored.complete);
        assert_eq!(
            stored.truncated.as_ref().unwrap().reason,
            TruncationReason::MaxDepth
        );
        assert_eq!(stored.identity_unproven_count, 3);

        // A partial snapshot that hides why it is partial fails closed.
        let mut refs = BTreeMap::new();
        refs.insert("ref-2".to_owned(), entry(2, "window", "Untitled"));
        let err = store
            .add_snapshot(&session, snapshot_with("snap-bad-partial", refs, false))
            .unwrap_err();
        assert_eq!(err.code, DesktopErrorCode::InvalidArgs.as_str());
    }

    // CTR-054: the state-root layout matches the frozen YAML state.files list.
    #[test]
    fn ctr_054_state_root_layout_matches_contract() {
        let layout = StateLayout::new("/tmp/cos1967-layout");
        let session = SessionId::parse("sess-x").unwrap();
        let snapshot = SnapshotId::parse("snap-x").unwrap();
        assert_eq!(
            layout.manifest(),
            std::path::Path::new("/tmp/cos1967-layout/desktop-state.json")
        );
        assert_eq!(
            layout.allowlist(),
            std::path::Path::new("/tmp/cos1967-layout/launch-allowlist.json")
        );
        assert_eq!(
            layout.session_file(&session),
            std::path::Path::new("/tmp/cos1967-layout/sessions/sess-x/session.json")
        );
        assert_eq!(
            layout.snapshot_dir(&session, &snapshot),
            std::path::Path::new("/tmp/cos1967-layout/sessions/sess-x/snapshots/snap-x")
        );
        assert_eq!(
            layout.trace_file(&session),
            std::path::Path::new("/tmp/cos1967-layout/sessions/sess-x/trace/trace.jsonl")
        );
        assert_eq!(
            layout.screenshots_dir(),
            std::path::Path::new("/tmp/cos1967-layout/artifacts/screenshots")
        );
    }
}
