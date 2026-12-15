//! GC planning helpers and tombstone crash recovery.
//!
//! Upstream test IDs: UT-055 (only ended sessions selected), UT-056
//! (tombstones older than 60 s are recovered at startup).

use xai_desktop_core::session::SessionStore;

pub const TOMBSTONE_TTL_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcPlan {
    pub ended_sessions: usize,
    pub active_skipped: usize,
}

/// Count what a GC pass would touch without deleting anything.
pub fn plan(store: &SessionStore) -> GcPlan {
    let (active, ended) = store.status_counts();
    GcPlan {
        ended_sessions: ended,
        active_skipped: active,
    }
}

pub fn tombstone_name(pid: u32, created_ms: u64) -> String {
    format!("{pid}.gc-{created_ms}")
}

pub fn parse_tombstone(name: &str) -> Option<(u32, u64)> {
    let (pid, rest) = name.split_once(".gc-")?;
    let pid = pid.parse::<u32>().ok()?;
    let created = rest.parse::<u64>().ok()?;
    Some((pid, created))
}

/// Return tombstones that are old enough to delete. Unparseable names are
/// ignored (never deleted) so a stray file cannot break startup.
pub fn stale_tombstones<'a, I>(names: I, now_ms: u64, ttl_ms: u64) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    names
        .into_iter()
        .filter_map(|name| {
            let (_, created) = parse_tombstone(name)?;
            if now_ms.saturating_sub(created) > ttl_ms {
                Some(name.to_owned())
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::ids::{AgentId, SessionId};

    fn store_with_active_and_ended() -> SessionStore {
        let mut store = SessionStore::new();
        let agent = AgentId::parse("agent-1").unwrap();
        let active = SessionId::parse("sess-active").unwrap();
        let ended = SessionId::parse("sess-ended").unwrap();
        store.start(active, agent.clone(), None).unwrap();
        store.start(ended.clone(), agent, None).unwrap();
        store.end(&ended).unwrap();
        store
    }

    // UT-055: GC selects ended sessions and skips active ones.
    #[test]
    fn ut_055_gc_plan_only_selects_ended_sessions() {
        let plan = plan(&store_with_active_and_ended());
        assert_eq!(plan.ended_sessions, 1);
        assert_eq!(plan.active_skipped, 1);
    }

    // UT-056: tombstones older than the TTL are recovered/removed.
    #[test]
    fn ut_056_stale_tombstones_are_recovered() {
        let old = tombstone_name(7, 1_000);
        let young = tombstone_name(8, 100_000);
        let junk = "not-a-tombstone".to_owned();
        let stale = stale_tombstones(
            [old.as_str(), young.as_str(), junk.as_str()],
            100_500,
            TOMBSTONE_TTL_MS,
        );
        assert_eq!(stale, vec![old]);
        assert_eq!(parse_tombstone(&young), Some((8, 100_000)));
    }

    // CTR-053: the GC plan never selects active sessions.
    #[test]
    fn ctr_053_gc_only_deletes_ended_sessions() {
        let store = store_with_active_and_ended();
        let plan = plan(&store);
        assert_eq!(plan.ended_sessions, 1);
        assert_eq!(plan.active_skipped, 1);
    }

    fn snap(id: &str) -> xai_desktop_core::session::Snapshot {
        use std::collections::BTreeMap;
        use xai_desktop_core::ids::SnapshotId;
        use xai_desktop_core::session::{make_snapshot, RefEntry};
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
        make_snapshot(SnapshotId::parse(id).unwrap(), refs, true)
    }

    // IT-053: 130 snapshots prune to 96; 100 ended sessions are collected while
    // the active one survives.
    #[test]
    fn it_053_snapshot_retention_and_session_gc() {
        use xai_desktop_core::ids::{AgentId, SessionId, SnapshotId};

        let mut store = SessionStore::new();
        let agent = AgentId::parse("agent-gc").unwrap();
        let active = SessionId::parse("sess-active").unwrap();
        store.start(active.clone(), agent.clone(), None).unwrap();
        for i in 0..129 {
            store
                .add_snapshot(&active, snap(&format!("snap_{i:03}")))
                .unwrap();
        }
        assert_eq!(store.snapshot_count(&active), 96);
        assert!(store
            .snapshot_ids(&active)
            .contains(&SnapshotId::parse("snap_128").unwrap()));
        assert!(!store
            .snapshot_ids(&active)
            .contains(&SnapshotId::parse("snap_000").unwrap()));

        for i in 0..100 {
            let id = SessionId::parse(&format!("ended_{i:03}")).unwrap();
            store.start(id.clone(), agent.clone(), None).unwrap();
            store.end(&id).unwrap();
        }
        let plan = plan(&store);
        assert_eq!(plan.ended_sessions, 100);
        assert_eq!(plan.active_skipped, 1);
    }

    // RT-003: orphan tombstones are only reclaimed after the 60 s TTL.
    #[test]
    fn rt_003_orphans_are_reclaimed_after_sixty_seconds() {
        assert_eq!(TOMBSTONE_TTL_MS, 60_000);
        let name = tombstone_name(7, 1_000);
        assert!(stale_tombstones([name.as_str()], 60_999, TOMBSTONE_TTL_MS).is_empty());
        assert_eq!(
            stale_tombstones([name.as_str()], 61_001, TOMBSTONE_TTL_MS),
            vec![name]
        );
    }

    // RT-002: 100 GC rounds leave no orphaned ended sessions and never delete
    // the active session.
    #[test]
    fn rt_002_hundred_gc_rounds_leave_no_orphans() {
        use xai_desktop_core::ids::{AgentId, SessionId};
        use xai_desktop_core::session::SessionStatus;

        let mut store = SessionStore::new();
        let agent = AgentId::parse("agent-rt002").unwrap();
        let active = SessionId::parse("sess-active").unwrap();
        store.start(active.clone(), agent.clone(), None).unwrap();
        for i in 0..100 {
            let id = SessionId::parse(&format!("ended_{i:03}")).unwrap();
            store.start(id.clone(), agent.clone(), None).unwrap();
            store.end(&id).unwrap();
        }

        for round in 0..100 {
            let report = store.gc(false);
            assert!(report.errors.is_empty());
            assert_eq!(report.deleted.len(), if round == 0 { 100 } else { 0 });
            assert!(store.is_active(&active), "active session was collected");
        }
        assert!(store.list(Some(SessionStatus::Ended), 100).is_empty());
    }
}
