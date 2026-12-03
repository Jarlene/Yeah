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
