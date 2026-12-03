//! GC planning helpers and tombstone crash recovery.
//!
//! Upstream test IDs: UT-055 (only ended sessions selected), UT-056
//! (tombstones older than 60 s are recovered at startup).

use xai_desktop_core::session::{SessionStatus, SessionStore};

pub const TOMBSTONE_TTL_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcPlan {
    pub ended_sessions: usize,
    pub active_skipped: usize,
}

/// Count what a GC pass would touch without deleting anything.
pub fn plan(store: &SessionStore) -> GcPlan {
    let mut ended = 0;
    let mut active = 0;
    for session in store.list(None, 100) {
        match session.status {
            SessionStatus::Ended => ended += 1,
            SessionStatus::Active => active += 1,
        }
    }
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
}
