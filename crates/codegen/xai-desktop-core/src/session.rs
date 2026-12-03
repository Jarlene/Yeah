//! Session, snapshot, ref resolution and GC model.

use crate::contract::{REFMAP_BYTES, SNAPSHOTS_AFTER_PRUNE, SNAPSHOTS_PER_SESSION};
use crate::error::{DesktopError, DesktopErrorCode};
use crate::ids::{AgentId, RefId, SessionId, SnapshotId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Clean,
    GcPending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub schema_version: u32,
    pub id: SessionId,
    pub agent_id: AgentId,
    pub grok_session_id: Option<String>,
    pub status: SessionStatus,
    pub created_at: u64,
    pub ended_at: Option<u64>,
    pub last_used_at: u64,
    pub state: SessionState,
    snapshots: BTreeMap<SnapshotId, Snapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub session_id: SessionId,
    pub complete: bool,
    pub created_at: u64,
    pub refs: BTreeMap<String, RefEntry>,
    pub serialized_bytes: u64,
    pub truncated: Option<Truncation>,
    pub identity_unproven_count: u32,
    pub pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TruncationReason {
    RefmapLimit,
    MaxDepth,
    Skeleton,
    NodeLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Truncation {
    pub reason: TruncationReason,
    pub observed_depth: u32,
    pub limit_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefEntry {
    pub element_index: u32,
    pub role: String,
    pub name: String,
    pub bounds: [i32; 4],
    pub states: Vec<String>,
    pub identity_unproven: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcReport {
    pub deleted: Vec<SessionId>,
    pub skipped: Vec<SessionId>,
    pub errors: Vec<(SessionId, String)>,
}

#[derive(Default)]
pub struct SessionStore {
    sessions: BTreeMap<SessionId, Session>,
    clock: u64,
}

impl SessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    pub fn start(
        &mut self,
        id: SessionId,
        agent: AgentId,
        grok_session_id: Option<String>,
    ) -> Result<&Session, DesktopError> {
        let existing_status = self.sessions.get(&id).map(|existing| existing.status);
        if let Some(status) = existing_status {
            if status == SessionStatus::Active {
                return Ok(&self.sessions[&id]);
            }
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                "session already ended; use a new id or run session gc",
            ));
        }
        let now = self.tick();
        let session = Session {
            schema_version: 1,
            id: id.clone(),
            agent_id: agent,
            grok_session_id,
            status: SessionStatus::Active,
            created_at: now,
            ended_at: None,
            last_used_at: now,
            state: SessionState::Clean,
            snapshots: BTreeMap::new(),
        };
        self.sessions.insert(id.clone(), session);
        Ok(&self.sessions[&id])
    }

    pub fn end(&mut self, id: &SessionId) -> Result<&Session, DesktopError> {
        let now = self.tick();
        let session = self
            .sessions
            .get_mut(id)
            .ok_or_else(|| DesktopError::new(DesktopErrorCode::InvalidArgs, "unknown session"))?;
        if session.status == SessionStatus::Active {
            session.status = SessionStatus::Ended;
            session.ended_at = Some(now);
            session.last_used_at = now;
        }
        session.snapshots.clear();
        Ok(&*session)
    }

    pub fn get(&self, id: &SessionId) -> Option<&Session> {
        self.sessions.get(id)
    }

    pub fn is_active(&self, id: &SessionId) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|session| session.status == SessionStatus::Active)
    }

    pub fn list(&self, status: Option<SessionStatus>, limit: usize) -> Vec<&Session> {
        let mut sessions: Vec<_> = self
            .sessions
            .values()
            .filter(|session| status.is_none_or(|want| session.status == want))
            .collect();
        sessions.sort_by(|a, b| {
            b.last_used_at
                .cmp(&a.last_used_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        sessions.truncate(limit.min(100));
        sessions
    }

    /// Count all sessions by status without the display-oriented `list` cap.
    pub fn status_counts(&self) -> (usize, usize) {
        let mut active = 0;
        let mut ended = 0;
        for session in self.sessions.values() {
            match session.status {
                SessionStatus::Active => active += 1,
                SessionStatus::Ended => ended += 1,
            }
        }
        (active, ended)
    }

    pub fn add_snapshot(
        &mut self,
        session_id: &SessionId,
        mut snapshot: Snapshot,
    ) -> Result<SnapshotId, DesktopError> {
        if snapshot.refs.is_empty() && snapshot.complete {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                "a complete snapshot must contain refs",
            ));
        }
        if !snapshot.complete
            && snapshot.truncated.is_none()
            && snapshot.identity_unproven_count == 0
        {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                "partial snapshots must record truncation or unproven identity",
            ));
        }
        let bytes = serialize_size(&snapshot)?;
        if bytes > REFMAP_BYTES as u64 {
            return Err(
                DesktopError::new(DesktopErrorCode::TreeTooLarge, "refmap exceeds 1 MiB")
                    .with_details(serde_json::json!({
                        "serialized_bytes": bytes,
                        "limit_bytes": REFMAP_BYTES,
                        "ref_count": snapshot.refs.len(),
                    })),
            );
        }
        snapshot.serialized_bytes = bytes;
        let now = self.tick();
        snapshot.created_at = now;
        let id = snapshot.id.clone();
        snapshot.session_id = session_id.clone();
        let session = self.sessions.get_mut(session_id).ok_or_else(|| {
            DesktopError::new(DesktopErrorCode::SnapshotNotFound, "unknown session")
        })?;
        if session.status != SessionStatus::Active {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                "cannot snapshot an ended session",
            ));
        }
        session.last_used_at = now;
        session.snapshots.insert(id.clone(), snapshot);
        prune(&mut session.snapshots);
        Ok(id)
    }

    pub fn pin_snapshot(&mut self, session_id: &SessionId, snapshot_id: &SnapshotId, pinned: bool) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            if let Some(snapshot) = session.snapshots.get_mut(snapshot_id) {
                snapshot.pinned = pinned;
            }
        }
    }

    pub fn resolve_ref(
        &self,
        session_id: &SessionId,
        snapshot_id: &SnapshotId,
        reference: &RefId,
    ) -> Result<&RefEntry, DesktopError> {
        let session = self
            .sessions
            .get(session_id)
            .filter(|s| s.status == SessionStatus::Active)
            .ok_or_else(|| {
                DesktopError::new(
                    DesktopErrorCode::SnapshotNotFound,
                    "session missing or ended",
                )
            })?;
        let snapshot = session.snapshots.get(snapshot_id).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::SnapshotNotFound,
                "snapshot missing, pruned or not owned by this session",
            )
        })?;
        snapshot.refs.get(reference.as_str()).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::StaleRef,
                "ref no longer resolves in this snapshot",
            )
        })
    }

    pub fn gc(&mut self, dry_run: bool) -> GcReport {
        let mut report = GcReport {
            deleted: vec![],
            skipped: vec![],
            errors: vec![],
        };
        let candidates: Vec<SessionId> = self
            .sessions
            .values()
            .filter(|session| session.status == SessionStatus::Ended)
            .map(|session| session.id.clone())
            .collect();
        for id in candidates {
            let still_ended = self
                .sessions
                .get(&id)
                .is_some_and(|session| session.status == SessionStatus::Ended);
            if !still_ended {
                report.skipped.push(id);
                continue;
            }
            if dry_run {
                report.skipped.push(id);
            } else {
                self.sessions.remove(&id);
                report.deleted.push(id);
            }
        }
        report
    }

    pub fn snapshot_count(&self, session_id: &SessionId) -> usize {
        self.sessions
            .get(session_id)
            .map_or(0, |session| session.snapshots.len())
    }

    pub fn snapshot_ids(&self, session_id: &SessionId) -> Vec<SnapshotId> {
        self.sessions
            .get(session_id)
            .map(|session| session.snapshots.keys().cloned().collect())
            .unwrap_or_default()
    }
}

impl Session {
    pub fn snapshots(&self) -> &BTreeMap<SnapshotId, Snapshot> {
        &self.snapshots
    }
}

fn prune(snapshots: &mut BTreeMap<SnapshotId, Snapshot>) {
    if snapshots.len() <= SNAPSHOTS_PER_SESSION {
        return;
    }
    let mut removable: Vec<(u64, SnapshotId)> = snapshots
        .values()
        .filter(|snapshot| !snapshot.pinned)
        .map(|snapshot| (snapshot.created_at, snapshot.id.clone()))
        .collect();
    removable.sort_by_key(|(created_at, _)| *created_at);
    let target = SNAPSHOTS_AFTER_PRUNE;
    for (_, id) in removable {
        if snapshots.len() <= target {
            break;
        }
        snapshots.remove(&id);
    }
}

fn serialize_size(snapshot: &Snapshot) -> Result<u64, DesktopError> {
    #[derive(Serialize)]
    struct Wire<'a> {
        snapshot_id: &'a SnapshotId,
        session_id: &'a SessionId,
        refs: &'a BTreeMap<String, RefEntry>,
    }
    let wire = Wire {
        snapshot_id: &snapshot.id,
        session_id: &snapshot.session_id,
        refs: &snapshot.refs,
    };
    serde_json::to_vec(&wire)
        .map(|bytes| bytes.len() as u64)
        .map_err(|err| DesktopError::new(DesktopErrorCode::Internal, err.to_string()))
}

pub fn make_snapshot(id: SnapshotId, refs: BTreeMap<String, RefEntry>, complete: bool) -> Snapshot {
    Snapshot {
        id,
        session_id: SessionId::parse("placeholder").unwrap(),
        complete,
        created_at: 0,
        refs,
        serialized_bytes: 0,
        truncated: None,
        identity_unproven_count: 0,
        pinned: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }
    fn aid() -> AgentId {
        AgentId::parse("agent-1").unwrap()
    }
    fn snap(raw: &str) -> Snapshot {
        let mut refs = BTreeMap::new();
        refs.insert(
            "ref-1".to_owned(),
            RefEntry {
                element_index: 1,
                role: "button".into(),
                name: "Save".into(),
                bounds: [100, 200, 80, 32],
                states: vec!["enabled".into()],
                identity_unproven: false,
            },
        );
        make_snapshot(SnapshotId::parse(raw).unwrap(), refs, true)
    }

    #[test]
    fn start_is_idempotent_and_ended_session_cannot_restart() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        store.start(id.clone(), aid(), None).unwrap();
        assert_eq!(store.list(Some(SessionStatus::Active), 10).len(), 1);
        store.end(&id).unwrap();
        assert!(store.start(id, aid(), None).is_err());
    }

    #[test]
    fn end_invalidates_refs_and_is_idempotent() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        let snapshot_id = store.add_snapshot(&id, snap("snap_1")).unwrap();
        let reference = RefId::parse("ref-1").unwrap();
        assert!(store.resolve_ref(&id, &snapshot_id, &reference).is_ok());
        store.end(&id).unwrap();
        store.end(&id).unwrap();
        assert_eq!(
            store
                .resolve_ref(&id, &snapshot_id, &reference)
                .unwrap_err()
                .code,
            "SNAPSHOT_NOT_FOUND"
        );
    }

    #[test]
    fn cross_session_snapshot_is_not_found() {
        let mut store = SessionStore::new();
        let a = sid("task-A");
        let b = sid("task-B");
        store.start(a.clone(), aid(), None).unwrap();
        store.start(b.clone(), aid(), None).unwrap();
        let snapshot_id = store.add_snapshot(&a, snap("snap_1")).unwrap();
        let reference = RefId::parse("ref-1").unwrap();
        assert_eq!(
            store
                .resolve_ref(&b, &snapshot_id, &reference)
                .unwrap_err()
                .code,
            "SNAPSHOT_NOT_FOUND"
        );
    }

    #[test]
    fn missing_ref_is_stale_and_missing_snapshot_is_not_found() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        let snapshot_id = store.add_snapshot(&id, snap("snap_1")).unwrap();
        let missing = RefId::parse("ref-404").unwrap();
        assert_eq!(
            store
                .resolve_ref(&id, &snapshot_id, &missing)
                .unwrap_err()
                .code,
            "STALE_REF"
        );
        let missing_snapshot = SnapshotId::parse("snap_404").unwrap();
        assert_eq!(
            store
                .resolve_ref(&id, &missing_snapshot, &missing)
                .unwrap_err()
                .code,
            "SNAPSHOT_NOT_FOUND"
        );
    }

    #[test]
    fn prune_keeps_newest_ninety_six() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        for i in 0..128 {
            store
                .add_snapshot(&id, snap(&format!("snap_{i:03}")))
                .unwrap();
        }
        assert_eq!(store.snapshot_count(&id), 128);
        store.add_snapshot(&id, snap("snap_128")).unwrap();
        assert_eq!(store.snapshot_count(&id), 96);
        let ids = store.snapshot_ids(&id);
        assert!(ids.contains(&SnapshotId::parse("snap_128").unwrap()));
        assert!(!ids.contains(&SnapshotId::parse("snap_000").unwrap()));
    }

    #[test]
    fn pinned_snapshot_survives_pruning() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        let first = store.add_snapshot(&id, snap("snap_pin")).unwrap();
        store.pin_snapshot(&id, &first, true);
        for i in 0..150 {
            store
                .add_snapshot(&id, snap(&format!("snap_{i:03}")))
                .unwrap();
        }
        assert!(store.snapshot_ids(&id).contains(&first));
    }

    #[test]
    fn refmap_over_one_mib_is_rejected() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        let mut refs = BTreeMap::new();
        for i in 0..20_000 {
            refs.insert(
                format!("ref-{i}"),
                RefEntry {
                    element_index: i,
                    role: "button".into(),
                    name: "x".repeat(40),
                    bounds: [0, 0, 1, 1],
                    states: vec![],
                    identity_unproven: false,
                },
            );
        }
        let snapshot = make_snapshot(SnapshotId::parse("snap_big").unwrap(), refs, true);
        assert_eq!(
            store.add_snapshot(&id, snapshot).unwrap_err().code,
            "TREE_TOO_LARGE"
        );
    }

    #[test]
    fn partial_snapshot_must_mark_truncation() {
        let mut store = SessionStore::new();
        let id = sid("task-A");
        store.start(id.clone(), aid(), None).unwrap();
        let mut snapshot = snap("snap_partial");
        snapshot.complete = false;
        assert!(store.add_snapshot(&id, snapshot).is_err());
    }

    #[test]
    fn gc_only_deletes_ended_sessions() {
        let mut store = SessionStore::new();
        let active = sid("active");
        let ended = sid("ended");
        store.start(active.clone(), aid(), None).unwrap();
        store.start(ended.clone(), aid(), None).unwrap();
        store.end(&ended).unwrap();
        let dry = store.gc(true);
        assert!(dry.deleted.is_empty());
        let report = store.gc(false);
        assert_eq!(report.deleted, vec![ended]);
        assert!(store.get(&active).is_some());
    }

    #[test]
    fn list_is_bounded_to_one_hundred() {
        let mut store = SessionStore::new();
        for i in 0..120 {
            store.start(sid(&format!("s{i}")), aid(), None).unwrap();
        }
        assert_eq!(store.list(None, 1000).len(), 100);
        assert_eq!(store.list(None, 5).len(), 5);
    }
}
