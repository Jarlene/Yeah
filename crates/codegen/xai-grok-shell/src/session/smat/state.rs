//! Durable state of one team. The host serializes transitions and persists a
//! candidate snapshot before acknowledging it or executing its pending work.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_WAIT_SECONDS: u64 = 7 * 24 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Limits {
    pub(crate) max_active: usize,
    pub(crate) max_members: usize,
    pub(crate) max_attempts: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_active: 4,
            max_members: 12,
            max_attempts: 36,
        }
    }
}

impl Limits {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(1..=256).contains(&self.max_active)
            || !(1..=512).contains(&self.max_members)
            || !(1..=4096).contains(&self.max_attempts)
        {
            return Err(
                "invalid SMAT limits: active 1..256, members 1..512, attempts 1..4096".into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStatus {
    Running,
    Interrupted,
    Cancelled,
    Partial,
    Succeeded,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemberState {
    Queued,
    Active,
    Parking,
    Waiting,
    Retiring,
    Retired,
    Failed,
    Cancelled,
}

impl MemberState {
    fn in_flight(self) -> bool {
        matches!(self, Self::Active | Self::Parking | Self::Retiring)
    }

    fn done(self) -> bool {
        matches!(self, Self::Retired | Self::Failed | Self::Cancelled)
    }

    fn accepts_messages(self) -> bool {
        !self.done() && self != Self::Retiring
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Message {
    id: u64,
    from: String,
    body: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Mailbox {
    pub(crate) signal_seq: u64,
    pub(crate) signals: Vec<String>,
    #[serde(default)]
    inbox: Vec<Message>,
    #[serde(default)]
    read_through: u64,
    pub(crate) wake_at: Option<u64>,
}

impl Mailbox {
    pub(crate) fn has_unread(&self) -> bool {
        self.inbox.last().is_some_and(|m| m.id > self.read_through)
    }

    pub(crate) fn deliver(&mut self, from: &str, body: String, revision: u64, inbox_tool: &str) {
        self.inbox.push(Message {
            id: revision,
            from: from.into(),
            body,
        });
        self.signal(format!(
            "Message #{revision} from {from}. Read {inbox_tool} inbox."
        ));
    }

    pub(crate) fn signal(&mut self, reason: String) {
        self.wake_at = None;
        self.signal_seq = self.signal_seq.saturating_add(1);
        // Retain recent reasons while keeping the sequence monotonic even if flooded.
        if self.signals.len() >= 8 {
            self.signals.remove(0);
        }
        self.signals.push(reason);
    }

    pub(crate) fn read(&mut self, after_id: Option<u64>) -> Result<Value, String> {
        let after = after_id.unwrap_or_default();
        if after > self.read_through {
            return Err("after_id cannot skip unread messages".into());
        }
        let first = self.inbox.partition_point(|m| m.id <= after);
        let messages = self.inbox.get(first..).unwrap_or_default();
        if let Some(last) = messages.last() {
            self.read_through = self.read_through.max(last.id);
        }
        Ok(json!({"messages":messages,"read_through":self.read_through,
            "signal_seq":self.signal_seq,"signals":self.signals}))
    }

    // A signal racing a wait keeps the worker active, even after the inbox
    // has been read. Only the worker's last observed sequence may park it.
    pub(crate) fn wait(
        &mut self,
        timeout_s: u64,
        seen_signal_seq: u64,
        now: u64,
    ) -> Result<bool, String> {
        if self.has_unread() {
            return Err("unread_messages: read inbox before waiting".into());
        }
        if !(1..=MAX_WAIT_SECONDS).contains(&timeout_s) || seen_signal_seq > self.signal_seq {
            return Err("invalid wait timeout or signal sequence".into());
        }
        if seen_signal_seq < self.signal_seq {
            return Ok(false);
        }
        self.signals.clear();
        self.wake_at = Some(now.saturating_add(timeout_s));
        Ok(true)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Member {
    pub(crate) id: String,
    pub(crate) generation: u64,
    pub(crate) session_id: String,
    pub(crate) resume_from: Option<String>,
    pub(crate) recruited_by: Option<String>,
    pub(crate) handoff: String,
    pub(crate) inherit: bool,
    pub(crate) state: MemberState,
    #[serde(flatten)]
    pub(crate) mailbox: Mailbox,
    pub(crate) summary: String,
    pub(crate) outcome: String,
    pub(crate) refs: Vec<String>,
    pub(crate) remaining: Option<String>,
    queued_at: u64,
}

impl Member {
    fn queued(
        id: String,
        recruited_by: Option<String>,
        handoff: String,
        inherit: bool,
        revision: u64,
    ) -> Self {
        Self {
            id,
            generation: 1,
            session_id: Uuid::now_v7().to_string(),
            resume_from: None,
            recruited_by,
            handoff,
            inherit,
            state: MemberState::Queued,
            mailbox: Mailbox::default(),
            summary: String::new(),
            outcome: String::new(),
            refs: Vec::new(),
            remaining: None,
            queued_at: revision,
        }
    }

    fn deliver(&mut self, from: &str, body: String, revision: u64) {
        self.mailbox.deliver(from, body, revision, "team_member");
        if self.state == MemberState::Waiting {
            self.requeue(revision);
        }
    }

    fn requeue(&mut self, revision: u64) {
        self.state = MemberState::Queued;
        self.generation += 1;
        self.resume_from = Some(std::mem::replace(
            &mut self.session_id,
            Uuid::now_v7().to_string(),
        ));
        self.inherit = false;
        self.mailbox.wake_at = None;
        self.queued_at = revision;
    }

    fn signal(&mut self, reason: String, revision: u64) {
        self.mailbox.signal(reason);
        if self.state == MemberState::Waiting {
            self.requeue(revision);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Offer {
    target: Option<String>,
    handoff: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Note {
    note_id: u64,
    kind: String,
    key: Option<String>,
    author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offer: Option<Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_handoff: Option<String>,
    last_editor: String,
    version: u64,
    revision: u64,
    body: String,
    refs: Vec<String>,
    deleted: bool,
    reason: Option<String>,
}

impl Note {
    fn update(&mut self, editor: &str, revision: u64) {
        self.version += 1;
        self.revision = revision;
        self.last_editor = editor.into();
    }

    fn withdraw(&mut self, reason: String) {
        self.deleted = true;
        self.offer = None;
        self.last_handoff = None;
        self.reason = Some(reason);
        self.body.clear();
        self.refs.clear();
    }

    fn receipt(&self) -> Value {
        let mut result =
            json!({"note_id":self.note_id, "version":self.version, "revision":self.revision});
        if self.kind == "claim"
            && let Some(fields) = result.as_object_mut()
        {
            fields.insert("owner".into(), json!(self.owner));
            if let Some(offer) = &self.offer {
                fields.insert("target".into(), json!(offer.target));
            }
        }
        result
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    digest: String,
    result: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Run {
    schema_version: u32,
    pub(crate) run_id: String,
    pub(crate) root_session_id: String,
    pub(crate) goal: String,
    pub(crate) limits: Limits,
    pub(crate) status: RunStatus,
    pub(crate) members: BTreeMap<String, Member>,
    pub(crate) used: u64,
    pub(crate) attempts: usize,
    pub(crate) revision: u64,
    pub(crate) reason: String,
    notes: Vec<Note>,
    receipts: BTreeMap<String, Receipt>,
}

#[derive(Serialize)]
pub(super) struct Capacity {
    max_active: usize,
    active: usize,
    available_slots: usize,
    queued: usize,
    max_members: usize,
    remaining_members: usize,
    remaining_attempts: usize,
}

impl Capacity {
    fn can_recruit(&self) -> bool {
        self.remaining_members > 0 && self.remaining_attempts > self.queued
    }

    pub(super) fn reminder(&self, turn: usize) -> String {
        let mut text = format!(
            "SMAT capacity: {}/{} active, {} free slots, {} queued, {}/{} member places left, {} attempts left (queued starts count first).",
            self.active,
            self.max_active,
            self.available_slots,
            self.queued,
            self.remaining_members,
            self.max_members,
            self.remaining_attempts
        );
        if !self.can_recruit() {
            text.push_str(" Recruitment unavailable. Coordinate with existing peers.");
        } else if self.available_slots.saturating_sub(self.queued) * 2 >= self.max_active
            && turn % 5 == 1
        {
            text.push_str(" Reassess your remaining work now. If there are multiple independent deliverables, keep one and recruit peers for the others after checking claims. Do not split tightly coupled steps just to fill slots.");
        }
        text
    }
}

impl Run {
    pub(super) fn capacity(&self) -> Capacity {
        let active = self
            .members
            .values()
            .filter(|m| m.state.in_flight())
            .count();
        let queued = self
            .members
            .values()
            .filter(|m| m.state == MemberState::Queued)
            .count();
        Capacity {
            max_active: self.limits.max_active,
            active,
            available_slots: self.limits.max_active.saturating_sub(active),
            queued,
            max_members: self.limits.max_members,
            remaining_members: self.limits.max_members.saturating_sub(self.members.len()),
            remaining_attempts: self.limits.max_attempts.saturating_sub(self.attempts),
        }
    }

    pub(crate) fn new(
        run_id: String,
        root_session_id: String,
        goal: String,
        limits: Limits,
    ) -> Result<Self, String> {
        limits.validate()?;
        if run_id.is_empty() || root_session_id.is_empty() || goal.trim().is_empty() {
            return Err("SMAT requires a run id, root session and goal".into());
        }
        let first = Member::queued("A1".into(), None, goal.clone(), false, 1);
        Ok(Self {
            schema_version: 1,
            run_id,
            root_session_id,
            goal,
            limits,
            status: RunStatus::Running,
            members: BTreeMap::from([(first.id.clone(), first)]),
            used: 0,
            attempts: 0,
            revision: 1,
            reason: String::new(),
            notes: Vec::new(),
            receipts: BTreeMap::new(),
        })
    }

    pub(crate) fn dispatch(&mut self, now: u64) -> Option<Member> {
        self.tick(now);
        if self.status != RunStatus::Running
            || self.attempts >= self.limits.max_attempts
            || self.capacity().available_slots == 0
        {
            return None;
        }
        let member = self
            .members
            .values_mut()
            .filter(|m| m.state == MemberState::Queued)
            .min_by_key(|m| m.queued_at)?;
        member.state = MemberState::Active;
        self.attempts += 1;
        self.revision += 1;
        Some(member.clone())
    }

    pub(crate) fn complete(
        &mut self,
        id: &str,
        generation: u64,
        success: bool,
        summary: String,
        now: u64,
    ) -> Result<(), String> {
        let member = self.members.get_mut(id).ok_or("forbidden")?;
        if self.status != RunStatus::Running
            || member.generation != generation
            || !member.state.in_flight()
        {
            return Err("stale_generation".into());
        }
        self.revision += 1;
        if success && member.state == MemberState::Active && member.mailbox.has_unread() {
            // A message arrived during the recipient's final model response.
            member.requeue(self.revision);
        } else if success && member.state == MemberState::Parking {
            member.state = MemberState::Waiting;
            if !member.mailbox.signals.is_empty() {
                member.requeue(self.revision);
            }
        } else {
            if !success || member.state != MemberState::Retiring {
                member.summary = summary;
                member.outcome = if success { "completed" } else { "failed" }.into();
            }
            member.state = if member.outcome == "failed" {
                MemberState::Failed
            } else {
                MemberState::Retired
            };
            member.mailbox.wake_at = None;
            let unfinished = member.outcome != "completed"
                || member
                    .remaining
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
            self.release_claims(id, unfinished);
        }
        self.tick(now);
        Ok(())
    }

    fn release_claims(&mut self, id: &str, unfinished: bool) {
        for note in self
            .notes
            .iter_mut()
            .filter(|n| !n.deleted && n.kind == "claim")
        {
            if note.owner.as_deref() == Some(id) {
                // A failed worker must not erase the only description of unfinished work.
                self.revision += 1;
                note.update(id, self.revision);
                if !unfinished && note.offer.is_none() {
                    note.withdraw("owner finished".into());
                    continue;
                }
                note.owner = None;
                let offer = note.offer.get_or_insert_with(|| Offer {
                    target: None,
                    handoff: self
                        .members
                        .get(id)
                        .and_then(|m| m.remaining.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            format!(
                                "{id} left unfinished work. Verify the workspace before continuing."
                            )
                        }),
                });
                offer.target = None;
                notify_offer(&mut self.members, note, id);
            } else if note.offer.as_ref().and_then(|o| o.target.as_deref()) == Some(id) {
                self.revision += 1;
                note.update(id, self.revision);
                note.offer = None;
                if let Some(owner) = note.owner.as_ref().and_then(|s| self.members.get_mut(s))
                    && owner.state.accepts_messages()
                {
                    owner.deliver(
                        id,
                        format!(
                            "Offer #{} cancelled: recipient left. You still own v{}.",
                            note.note_id, note.version
                        ),
                        self.revision,
                    );
                }
            }
        }
    }

    pub(crate) fn tick(&mut self, now: u64) -> bool {
        if self.status != RunStatus::Running {
            return false;
        }
        let previous = self.revision;
        for member in self.members.values_mut() {
            if member.state == MemberState::Waiting
                && member.mailbox.wake_at.is_some_and(|t| t <= now)
            {
                self.revision += 1;
                member.signal("timeout".into(), self.revision);
            }
        }
        if self.members.values().all(|m| m.state.done()) {
            let success = !self.notes.iter().any(|n| n.offer.is_some())
                && self.members.values().all(|m| {
                    m.outcome == "completed"
                        && !m.summary.trim().is_empty()
                        && m.remaining.as_deref().is_none_or(str::is_empty)
                });
            self.stop(
                if success {
                    RunStatus::Succeeded
                } else {
                    RunStatus::Partial
                },
                String::new(),
            );
        } else if !self.members.values().any(|m| m.state.in_flight())
            && self.attempts >= self.limits.max_attempts
        {
            self.stop(RunStatus::Partial, "budget_exhausted".into());
        }
        self.revision != previous
    }

    pub(crate) fn stop(&mut self, status: RunStatus, reason: String) {
        if !matches!(self.status, RunStatus::Running | RunStatus::Interrupted)
            || status == RunStatus::Running
        {
            return;
        }
        self.status = status;
        self.reason = reason;
        self.revision += 1;
        if status != RunStatus::Interrupted {
            for member in self.members.values_mut().filter(|m| !m.state.done()) {
                member.state = MemberState::Cancelled;
                member.mailbox.wake_at = None;
            }
            for note in &mut self.notes {
                if !note.deleted && note.kind == "claim" && note.offer.is_none() {
                    note.version += 1;
                    note.revision = self.revision;
                    note.withdraw("team stopped".into());
                }
            }
        }
    }

    pub(crate) fn resume(&mut self, now: u64) -> Result<(), String> {
        self.limits.validate()?;
        if self.schema_version != 1
            || !matches!(self.status, RunStatus::Running | RunStatus::Interrupted)
        {
            return Err("unsupported or terminal SMAT run".into());
        }
        if self.attempts >= self.limits.max_attempts {
            return Err("budget_exhausted".into());
        }
        if self.members.values().any(|m| m.state.in_flight()) {
            return Err("unconfirmed in-flight work; reconcile before resuming".into());
        }
        if self.members.is_empty()
            || self.members.len() > self.limits.max_members
            || self.members.iter().any(|(id, m)| {
                *id != m.id
                    || m.generation == 0
                    || Uuid::parse_str(&m.session_id).is_err()
                    || m.resume_from
                        .as_ref()
                        .is_some_and(|s| Uuid::parse_str(s).is_err())
                    || (m.state == MemberState::Waiting && m.mailbox.wake_at.is_none())
            })
        {
            return Err("invalid SMAT snapshot".into());
        }
        // Checkpoints predating transfers used the note author as the owner.
        for note in &mut self.notes {
            if note.kind == "claim" && !note.deleted && note.owner.is_none() && note.offer.is_none()
            {
                note.owner = Some(note.author.clone());
            }
        }
        self.status = RunStatus::Running;
        self.reason.clear();
        self.revision += 1;
        self.tick(now);
        Ok(())
    }

    pub(crate) fn summary(&self) -> String {
        let mut report = format!(
            "SMAT {} {:?} · {} members · {} attempts · {} tokens · {}",
            self.run_id,
            self.status,
            self.members.len(),
            self.attempts,
            self.used,
            self.reason
        );
        if self.status == RunStatus::Running {
            let count = |state| self.members.values().filter(|m| m.state == state).count();
            let capacity = self.capacity();
            report.push_str(&format!(
                "{}/{} active · {} queued · {} waiting",
                capacity.active,
                capacity.max_active,
                capacity.queued,
                count(MemberState::Waiting),
            ));
        }
        for m in self.members.values() {
            report.push_str(&format!("\n{} {:?} {}", m.id, m.state, m.summary));
            let mut senders = BTreeMap::new();
            for message in &m.mailbox.inbox {
                let (read, total) = senders.entry(&message.from).or_insert((0usize, 0usize));
                *total += 1;
                *read += usize::from(message.id <= m.mailbox.read_through);
            }
            for (from, (read, total)) in senders {
                report.push_str(&format!("\n  {from} → {} · {read}/{total} read", m.id));
            }
            if m.mailbox.has_unread() {
                let unread = m
                    .mailbox
                    .inbox
                    .iter()
                    .rev()
                    .take_while(|msg| msg.id > m.mailbox.read_through)
                    .count();
                report.push_str(&format!(" · {unread} unread"));
            }
            if let Some(left) = &m.remaining {
                report.push_str(&format!("\nRemaining: {left}"));
            }
            if !m.refs.is_empty() {
                report.push_str(&format!("\nReferences: {}", m.refs.join(", ")));
            }
        }
        for note in self
            .notes
            .iter()
            .filter(|n| !n.deleted && n.kind == "claim")
        {
            report.push_str(&format!(
                "\nClaim #{} v{} · owner {}",
                note.note_id,
                note.version,
                note.owner.as_deref().unwrap_or("none")
            ));
            if let Some(offer) = &note.offer {
                report.push_str(&format!(
                    " · offered to {}",
                    offer.target.as_deref().unwrap_or("any peer")
                ));
            }
        }
        report
    }

    pub(crate) fn board(&self) -> Value {
        let notes: Vec<_> = self.notes.iter().filter(|note| !note.deleted).collect();
        json!({"revision": self.revision, "notes": notes})
    }
}

// Advertise open offers to everyone via list/search, but wake only one peer.
fn notify_offer(members: &mut BTreeMap<String, Member>, note: &Note, from: &str) {
    let Some(offer) = &note.offer else { return };
    let recipient = members
        .values_mut()
        .filter(|m| {
            m.id != from
                && m.state.accepts_messages()
                && offer.target.as_ref().is_none_or(|id| id == &m.id)
        })
        .min_by_key(|m| !matches!(m.state, MemberState::Waiting | MemberState::Parking));
    if let Some(peer) = recipient {
        peer.deliver(from, format!(
            "Claim #{} v{} offered. Check team_board search and accept before working. Handoff: {}",
            note.note_id, note.version, offer.handoff
        ), note.revision);
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    List {},
    Send {
        target: String,
        body: String,
    },
    Inbox {
        after_id: Option<u64>,
    },
    Recruit {
        handoff: String,
        context: Option<String>,
        claim_key: Option<String>,
    },
    Wait {
        reason: String,
        timeout_s: u64,
        seen_signal_seq: u64,
    },
    Wake {
        target: String,
        reason: String,
        #[serde(default)]
        refs: Vec<String>,
    },
    Retire {
        summary: String,
        outcome: String,
        #[serde(default)]
        refs: Vec<String>,
        remaining: Option<String>,
    },
    Post {
        kind: String,
        body: String,
        key: Option<String>,
        #[serde(default)]
        refs: Vec<String>,
    },
    Search {
        note_id: Option<u64>,
        kind: Option<String>,
        query: Option<String>,
        author: Option<String>,
        since_revision: Option<u64>,
        cursor: Option<u64>,
        limit: Option<usize>,
    },
    Edit {
        note_id: u64,
        expected_version: u64,
        body: String,
        refs: Option<Vec<String>>,
    },
    Delete {
        note_id: u64,
        expected_version: u64,
        reason: String,
    },
    Offer {
        note_id: u64,
        expected_version: u64,
        target: Option<String>,
        handoff: String,
    },
    Accept {
        note_id: u64,
        expected_version: u64,
    },
    Decline {
        note_id: u64,
        expected_version: u64,
        reason: String,
    },
    CancelOffer {
        note_id: u64,
        expected_version: u64,
    },
}

pub(crate) fn check_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("expected non-empty text".into());
    }
    Ok(())
}

pub(crate) fn check_refs(refs: &[String]) -> Result<(), String> {
    if refs.len() > 32 || refs.iter().map(String::len).sum::<usize>() > 1024 {
        return Err("references exceed 32 entries or 1024 bytes".into());
    }
    Ok(())
}

fn check_kind(kind: &str) -> Result<(), String> {
    if !matches!(
        kind,
        "claim" | "contract" | "finding" | "progress" | "result" | "blocker"
    ) {
        return Err("invalid note kind".into());
    }
    Ok(())
}

impl Run {
    pub(crate) fn apply(
        &mut self,
        member_id: &str,
        generation: u64,
        call_id: &str,
        op: &str,
        mut args: Value,
        now: u64,
    ) -> Result<Value, String> {
        let member = self.members.get(member_id).ok_or("forbidden")?;
        if self.status != RunStatus::Running || member.generation != generation {
            return Err("stale_generation".into());
        }
        if call_id.is_empty() || call_id.len() > 512 {
            return Err("invalid call id".into());
        }
        let fields = args.as_object_mut().ok_or("expected object")?;
        if let Some(name) = fields.insert("op".into(), Value::String(op.into()))
            && name.as_str() != Some(op)
        {
            return Err("operation mismatch".into());
        }
        fields.sort_keys();
        let key = format!("{member_id}:{generation}:{call_id}");
        let encoded = serde_json::to_vec(&args).map_err(|e| e.to_string())?;
        let digest = blake3::hash(&encoded).to_hex().to_string();
        if let Some(receipt) = self.receipts.get(&key) {
            return if receipt.digest == digest {
                Ok(receipt.result.clone())
            } else {
                Err("idempotency_conflict".into())
            };
        }
        if member.state != MemberState::Active {
            return Err("stale_generation".into());
        }
        let action: Operation = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if member.mailbox.has_unread()
            && matches!(action, Operation::Wait { .. } | Operation::Retire { .. })
        {
            return Err(
                "unread_messages: call team_member with op=inbox before waiting or retiring".into(),
            );
        }
        // A read must always see current notes. Never persist a duplicate of their old bodies.
        if let Operation::Search {
            note_id,
            kind,
            query,
            author,
            since_revision,
            cursor,
            limit,
        } = action
        {
            return self.search(
                member,
                note_id,
                kind,
                query,
                author,
                since_revision,
                cursor.unwrap_or_default(),
                limit.unwrap_or(20),
            );
        }
        let revision = self.revision + 1;
        let result = match action {
            Operation::List {} => {
                let mut claims: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
                let mut offers = Vec::new();
                for note in self
                    .notes
                    .iter()
                    .filter(|n| !n.deleted && n.kind == "claim")
                {
                    if let Some(owner) = &note.owner {
                        claims.entry(owner).or_default().push(note.note_id);
                    }
                    if let Some(offer) = &note.offer
                        && note.owner.as_deref() != Some(member_id)
                        && offer.target.as_deref().is_none_or(|t| t == member_id)
                    {
                        offers.push(note.receipt());
                    }
                }
                let members: Vec<_> = self
                    .members
                    .values()
                    .map(|m| {
                        json!({
                            "member_id":m.id, "state":m.state, "recruited_by":m.recruited_by,
                            "claims":claims.remove(m.id.as_str()).unwrap_or_default(),
                            "can_send":m.id != member_id && m.state.accepts_messages()
                        })
                    })
                    .collect();
                return Ok(
                    json!({"member_id":member_id,"members":members,"offers":offers,"capacity":self.capacity(),
                        "signal_seq":member.mailbox.signal_seq,"unread":member.mailbox.has_unread()}),
                );
            }
            Operation::Send { target, body } => {
                check_text(&body)?;
                if target == member_id {
                    return Err("cannot send to self".into());
                }
                let peer = self.members.get_mut(&target).ok_or("unknown_member")?;
                if !peer.state.accepts_messages() {
                    return Err("member_unavailable".into());
                }
                peer.deliver(member_id, body, revision);
                json!({"message_id":revision,"from":member_id,"target":target,"state":peer.state,"signal_seq":peer.mailbox.signal_seq})
            }
            Operation::Inbox { after_id } => {
                let unread = member.mailbox.has_unread();
                let own = self.members.get_mut(member_id).ok_or("forbidden")?;
                let inbox = own.mailbox.read(after_id)?;
                if unread {
                    self.revision = revision;
                }
                // Reads are replayable. Do not duplicate message bodies in receipts.
                return Ok(inbox);
            }
            Operation::Recruit {
                handoff,
                context,
                claim_key,
            } => {
                check_text(&handoff)?;
                let inherit = match context.as_deref().unwrap_or("fresh") {
                    "inherit" => true,
                    "fresh" => false,
                    _ => return Err("context must be fresh or inherit".into()),
                };
                if !self.capacity().can_recruit() {
                    return Err("budget_exhausted".into());
                }
                let id = format!("A{}", self.members.len() + 1);
                let claim = if let Some(key) = claim_key {
                    Some(self.post(&id, "claim".into(), Some(key), handoff.clone(), vec![])?)
                } else {
                    None
                };
                let next = Member::queued(
                    id.clone(),
                    Some(member_id.into()),
                    handoff,
                    inherit,
                    revision,
                );
                self.members.insert(id.clone(), next);
                json!({"member_id":id, "state":"queued", "revision":revision,"claim":claim})
            }
            Operation::Wait {
                reason,
                timeout_s,
                seen_signal_seq,
            } => {
                check_text(&reason)?;
                let own = self.members.get_mut(member_id).ok_or("forbidden")?;
                if !own.mailbox.wait(timeout_s, seen_signal_seq, now)? {
                    return Ok(
                        json!({"state":"active", "signal_seq":own.mailbox.signal_seq,"signals":own.mailbox.signals}),
                    );
                }
                own.state = MemberState::Parking;
                own.summary = reason;
                json!({"state":"parking", "wake_at":own.mailbox.wake_at, "revision":revision})
            }
            Operation::Wake {
                target,
                mut reason,
                refs,
            } => {
                check_text(&reason)?;
                check_refs(&refs)?;
                if member_id == target {
                    return Err("cannot wake self".into());
                }
                let peer = self.members.get_mut(&target).ok_or("forbidden")?;
                if !peer.state.accepts_messages() {
                    return Err("not_wakeable".into());
                }
                if !refs.is_empty() {
                    reason.push_str(&format!(" [{}]", refs.join(", ")));
                }
                peer.signal(format!("{member_id}: {reason}"), revision);
                json!({"target":target, "state":peer.state, "signal_seq":peer.mailbox.signal_seq, "revision":revision})
            }
            Operation::Retire {
                summary,
                outcome,
                refs,
                remaining,
            } => {
                if self
                    .notes
                    .iter()
                    .any(|n| n.offer.is_some() && n.owner.as_deref() == Some(member_id))
                {
                    return Err(
                        "handoff_pending: wait for acceptance or cancel_offer before retiring"
                            .into(),
                    );
                }
                check_text(&summary)?;
                check_refs(&refs)?;
                if !matches!(outcome.as_str(), "completed" | "partial" | "failed") {
                    return Err("invalid outcome".into());
                }
                let own = self.members.get_mut(member_id).ok_or("forbidden")?;
                own.state = MemberState::Retiring;
                own.summary = summary;
                own.outcome = outcome;
                own.refs = refs;
                own.remaining = remaining;
                json!({"state":"retiring", "revision":revision})
            }
            Operation::Offer {
                note_id,
                expected_version,
                target,
                handoff,
            } => {
                check_text(&handoff)?;
                if let Some(id) = &target {
                    if id == member_id {
                        return Err("cannot offer a claim to self".into());
                    }
                    if !self
                        .members
                        .get(id)
                        .ok_or("unknown_member")?
                        .state
                        .accepts_messages()
                    {
                        return Err("member_unavailable".into());
                    }
                }
                let note = versioned_note(&mut self.notes, note_id, expected_version)?;
                if note.kind != "claim" || note.owner.as_deref() != Some(member_id) {
                    return Err("only the current claim owner can offer work".into());
                }
                if note.offer.is_some() {
                    return Err("handoff_pending: cancel_offer before changing the offer".into());
                }
                note.offer = Some(Offer { target, handoff });
                note.update(member_id, revision);
                notify_offer(&mut self.members, note, member_id);
                note.receipt()
            }
            ref decision @ (Operation::Accept {
                note_id,
                expected_version,
            }
            | Operation::Decline {
                note_id,
                expected_version,
                ..
            }
            | Operation::CancelOffer {
                note_id,
                expected_version,
            }) => {
                let note = versioned_note(&mut self.notes, note_id, expected_version)?;
                let offer = note.offer.as_ref().ok_or("no_pending_offer")?;
                let owner = note.owner.clone();
                let is_owner = owner.as_deref() == Some(member_id);
                let (notify, outcome) = match decision {
                    Operation::CancelOffer { .. } if is_owner => {
                        (offer.target.clone(), "cancelled".to_owned())
                    }
                    Operation::Decline { reason, .. }
                        if offer.target.as_deref() == Some(member_id) =>
                    {
                        check_text(reason)?;
                        (owner, format!("declined: {reason}"))
                    }
                    Operation::Accept { .. }
                        if !is_owner && offer.target.as_deref().is_none_or(|t| t == member_id) =>
                    {
                        note.owner = Some(member_id.to_owned());
                        note.last_handoff = note.offer.take().map(|o| o.handoff);
                        (owner, "accepted".to_owned())
                    }
                    _ => return Err("forbidden: not the designated party for this offer".into()),
                };
                note.offer = None;
                note.update(member_id, revision);
                if let Some(peer) = notify.as_ref().and_then(|id| self.members.get_mut(id))
                    && peer.state.accepts_messages()
                {
                    peer.deliver(
                        member_id,
                        format!(
                            "Claim #{note_id} v{} {outcome}. Owner: {}.",
                            note.version,
                            note.owner.as_deref().unwrap_or("none")
                        ),
                        revision,
                    );
                }
                note.receipt()
            }
            Operation::Post {
                kind,
                body,
                key,
                refs,
            } => self.post(member_id, kind, key, body, refs)?,
            Operation::Edit {
                note_id,
                expected_version,
                body,
                refs,
            } => {
                check_text(&body)?;
                self.revise(member_id, note_id, expected_version, |note| {
                    note.body = body;
                    if let Some(items) = refs {
                        note.refs = items;
                    }
                    Ok(())
                })?
            }
            Operation::Delete {
                note_id,
                expected_version,
                reason,
            } => {
                check_text(&reason)?;
                self.revise(member_id, note_id, expected_version, |note| {
                    if note
                        .owner
                        .as_deref()
                        .is_some_and(|owner| owner != member_id)
                    {
                        return Err("only the current owner can release a claim".into());
                    }
                    note.withdraw(reason);
                    Ok(())
                })?
            }
            Operation::Search { .. } => unreachable!(),
        };
        self.revision = revision;
        self.receipts.insert(
            key,
            Receipt {
                digest,
                result: result.clone(),
            },
        );
        Ok(result)
    }

    fn post(
        &mut self,
        author: &str,
        kind: String,
        key: Option<String>,
        body: String,
        refs: Vec<String>,
    ) -> Result<Value, String> {
        check_kind(&kind)?;
        check_text(&body)?;
        let key = key.map(|key| key.trim().to_string());
        if key.as_ref().is_some_and(String::is_empty) {
            return Err("invalid note key".into());
        }
        if kind == "claim" {
            if key.is_none() {
                return Err("claim requires key".into());
            }
            if let Some(owner) = self
                .notes
                .iter()
                .find(|n| !n.deleted && n.kind == "claim" && n.key == key)
            {
                return Err(format!(
                    "claim_busy: {} owns note {}",
                    owner.owner.as_deref().unwrap_or("open offer"),
                    owner.note_id
                ));
            }
        }
        let note = Note {
            note_id: self.notes.len() as u64 + 1,
            owner: (kind == "claim").then(|| author.to_owned()),
            offer: None,
            last_handoff: None,
            kind,
            key,
            author: author.into(),
            last_editor: author.into(),
            version: 1,
            revision: self.revision + 1,
            body,
            refs,
            deleted: false,
            reason: None,
        };
        let result = note.receipt();
        self.notes.push(note);
        Ok(result)
    }

    fn revise(
        &mut self,
        editor: &str,
        note_id: u64,
        expected_version: u64,
        change: impl FnOnce(&mut Note) -> Result<(), String>,
    ) -> Result<Value, String> {
        let note = versioned_note(&mut self.notes, note_id, expected_version)?;
        if note.offer.is_some() {
            return Err("handoff_pending: resolve the offer before changing the claim".into());
        }
        change(note)?;
        note.update(editor, self.revision + 1);
        if let Some(id) = &note.owner
            && id != editor
            && let Some(owner) = self.members.get_mut(id)
        {
            owner.signal(
                format!(
                    "{editor} changed claim #{note_id} to version {}",
                    note.version
                ),
                note.revision,
            );
        }
        Ok(note.receipt())
    }

    fn search(
        &self,
        member: &Member,
        note_id: Option<u64>,
        kind: Option<String>,
        query: Option<String>,
        author: Option<String>,
        since: Option<u64>,
        cursor: u64,
        limit: usize,
    ) -> Result<Value, String> {
        if limit == 0 {
            return Err("limit must be positive".into());
        }
        if let Some(name) = &kind {
            check_kind(name)?;
        }
        let query = query.unwrap_or_default().to_lowercase();
        let mut notes = Vec::new();
        let mut next_cursor = None;
        for note in self.notes.iter().filter(|n| {
            n.note_id > cursor
                && note_id.is_none_or(|id| id == n.note_id)
                && kind.as_ref().is_none_or(|k| &n.kind == k)
                && author.as_ref().is_none_or(|a| &n.author == a)
                && since.is_none_or(|rev| n.revision > rev)
        }) {
            let entry = if note.deleted {
                if since.is_none() {
                    continue;
                }
                json!({"note_id":note.note_id,"version":note.version,"revision":note.revision,"deleted":true})
            } else {
                if !query.is_empty()
                    && !note.body.to_lowercase().contains(&query)
                    && !note
                        .key
                        .as_ref()
                        .is_some_and(|k| k.to_lowercase().contains(&query))
                {
                    continue;
                }
                json!(note)
            };
            if notes.len() == limit {
                next_cursor = Some(note.note_id - 1);
                break;
            }
            notes.push(entry);
        }
        Ok(json!({
            "revision":self.revision, "notes":notes, "next_cursor":next_cursor,
            "member_id":member.id,"state":member.state, "signal_seq":member.mailbox.signal_seq,
            "members":self.members.len(), "attempts":self.attempts, "used":self.used,
        }))
    }
}

fn versioned_note(
    notes: &mut [Note],
    note_id: u64,
    expected_version: u64,
) -> Result<&mut Note, String> {
    let note = notes
        .iter_mut()
        .find(|n| n.note_id == note_id && !n.deleted)
        .ok_or("note_not_found")?;
    if note.version != expected_version {
        return Err(format!(
            "version_conflict: current version {}",
            note.version
        ));
    }
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team() -> Run {
        Run::new(
            "test".into(),
            "root".into(),
            "verify".into(),
            Limits::default(),
        )
        .unwrap()
    }

    fn call(run: &mut Run, member: &Member, id: &str, op: &str, args: Value) -> Value {
        run.apply(&member.id, member.generation, id, op, args, 1)
            .unwrap()
    }

    #[test]
    fn live_capacity_reserves_queued_starts_and_spaces_recruitment_hints() {
        let mut run = team();
        run.limits.max_attempts = 3;
        let a = run.dispatch(1).unwrap();
        let list = call(&mut run, &a, "list", "list", json!({}));
        assert_eq!(
            list["capacity"],
            json!({
                "max_active":4, "active":1, "available_slots":3, "queued":0,
                "max_members":12, "remaining_members":11, "remaining_attempts":2
            })
        );
        let nudges = |r: &Run, turn| r.capacity().reminder(turn).contains("Reassess");
        assert!(nudges(&run, 1));
        assert!((2..=5).all(|turn| !nudges(&run, turn)));
        assert!(nudges(&run, 6));
        call(&mut run, &a, "one", "recruit", json!({"handoff":"one"}));
        call(&mut run, &a, "two", "recruit", json!({"handoff":"two"}));
        let list = call(&mut run, &a, "updated", "list", json!({}));
        assert_eq!(list["capacity"]["queued"], 2);
        assert_eq!(list["capacity"]["remaining_members"], 9);
        assert!(!run.capacity().can_recruit());
        assert!(!nudges(&run, 6));
        run.limits.max_attempts = 10;
        assert!(!nudges(&run, 6));
        run.dispatch(1).unwrap();
        run.dispatch(1).unwrap();
        assert_eq!(run.capacity().available_slots, 1);
        assert!(!nudges(&run, 6));
    }

    #[test]
    fn peers_transfer_claims_without_a_leader_and_reject_stale_decisions() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        call(
            &mut run,
            &a,
            "b",
            "recruit",
            json!({"handoff":"parser","claim_key":"parser"}),
        );
        call(&mut run, &a, "c", "recruit", json!({"handoff":"tests"}));
        let b = run.dispatch(1).unwrap();
        let c = run.dispatch(1).unwrap();
        let offer = json!({"note_id":1,"expected_version":1,"target":"A3","handoff":"parser ready, run tests"});
        assert!(
            run.apply("A1", 1, "take", "offer", offer.clone(), 1)
                .is_err()
        );
        let receipt = call(&mut run, &b, "o", "offer", offer.clone());
        assert_eq!(receipt["owner"], "A2");
        assert_eq!(receipt, call(&mut run, &b, "o", "offer", offer));
        let v2 = json!({"note_id":1,"expected_version":2});
        let pending = run.revision;
        for (who, op, args) in [
            ("A1", "accept", v2.clone()),
            ("A1", "cancel_offer", v2.clone()),
            ("A2", "accept", v2.clone()),
            (
                "A2",
                "delete",
                json!({"note_id":1,"expected_version":2,"reason":"gone"}),
            ),
            (
                "A2",
                "retire",
                json!({"summary":"bye","outcome":"completed"}),
            ),
        ] {
            assert!(run.apply(who, 1, "bad", op, args, 1).is_err());
        }
        assert_eq!(run.revision, pending);
        let mut run: Run = serde_json::from_value(serde_json::to_value(run).unwrap()).unwrap();
        assert_eq!(
            call(&mut run, &c, "ls", "list", json!({}))["offers"][0]["version"],
            2
        );
        assert_eq!(
            call(&mut run, &c, "in", "inbox", json!({}))["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let accepted = call(&mut run, &c, "yes", "accept", v2.clone());
        assert_eq!(accepted["owner"], "A3");
        assert_eq!(accepted, call(&mut run, &c, "yes", "accept", v2.clone()));
        assert!(
            run.apply("A2", 1, "late", "cancel_offer", v2, 1)
                .unwrap_err()
                .contains("version_conflict")
        );
        assert!(
            run.apply(
                "A2",
                1,
                "drop",
                "delete",
                json!({"note_id":1,"expected_version":3,"reason":"done"}),
                1
            )
            .is_err()
        );
        let mail = call(&mut run, &b, "in", "inbox", json!({}));
        assert_eq!(mail["messages"].as_array().unwrap().len(), 1);
        assert!(
            mail["messages"][0]["body"]
                .as_str()
                .unwrap()
                .contains("accepted")
        );
        run.complete("A2", 1, true, "passed on".into(), 1).unwrap();
        let board = call(&mut run, &c, "read", "search", json!({"note_id":1}));
        let claim = &board["notes"][0];
        assert_eq!(claim["owner"], "A3");
        assert_eq!(claim["author"], "A2");
        assert_eq!(claim["last_handoff"], "parser ready, run tests");
        assert_eq!(claim["key"], "parser");
        assert!(claim.get("offer").is_none());
        assert!(
            run.apply(
                "A1",
                1,
                "duplicate",
                "post",
                json!({"kind":"claim","key":"parser","body":"again"}),
                1
            )
            .is_err()
        );
    }

    #[test]
    fn decline_cancel_and_recipient_exit_return_control_to_the_owner() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        call(
            &mut run,
            &a,
            "claim",
            "post",
            json!({"kind":"claim","key":"x","body":"scope"}),
        );
        call(&mut run, &a, "b", "recruit", json!({"handoff":"help"}));
        let b = run.dispatch(1).unwrap();
        let offer =
            |v| json!({"note_id":1,"expected_version":v,"handoff":"remaining tests","target":"A2"});
        call(&mut run, &a, "o", "offer", offer(1));
        call(&mut run, &b, "in", "inbox", json!({}));
        call(
            &mut run,
            &b,
            "no",
            "decline",
            json!({"note_id":1,"expected_version":2,"reason":"busy"}),
        );
        assert!(
            call(&mut run, &a, "read", "inbox", json!({}))
                .to_string()
                .contains("busy")
        );
        call(&mut run, &a, "again", "offer", offer(3));
        call(
            &mut run,
            &a,
            "cancel",
            "cancel_offer",
            json!({"note_id":1,"expected_version":4}),
        );
        assert!(
            run.apply(
                "A2",
                1,
                "late",
                "accept",
                json!({"note_id":1,"expected_version":4}),
                1
            )
            .is_err()
        );
        call(&mut run, &a, "last", "offer", offer(5));
        run.complete("A2", 1, false, "lost".into(), 1).unwrap();
        assert!(run.summary().contains("Claim #1 v7 · owner A1"));
        assert!(run.board()["notes"][0].get("offer").is_none());
        assert!(
            call(&mut run, &a, "read", "inbox", json!({}))
                .to_string()
                .contains("recipient left")
        );
    }

    #[test]
    fn abandoned_work_wakes_a_waiting_peer_and_has_one_winner() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        call(
            &mut run,
            &a,
            "b",
            "recruit",
            json!({"handoff":"check","claim_key":"check"}),
        );
        call(&mut run, &a, "c", "recruit", json!({"handoff":"free"}));
        let b = run.dispatch(1).unwrap();
        let c = run.dispatch(1).unwrap();
        call(
            &mut run,
            &c,
            "park",
            "wait",
            json!({"reason":"free","timeout_s":60,"seen_signal_seq":0}),
        );
        run.complete("A3", 1, true, String::new(), 1).unwrap();
        call(
            &mut run,
            &b,
            "left",
            "retire",
            json!({"outcome":"partial","summary":"tested","remaining":"fix edge cases"}),
        );
        run.complete("A2", 1, true, String::new(), 1).unwrap();
        let c = run.dispatch(2).unwrap();
        assert_eq!(c.id, "A3");
        assert!(
            call(&mut run, &c, "in", "inbox", json!({}))
                .to_string()
                .contains("fix edge cases")
        );
        let available = call(&mut run, &a, "ls", "list", json!({}));
        assert!(available["offers"][0]["owner"].is_null());
        let accept = json!({"note_id":1,"expected_version":2});
        assert_eq!(
            call(&mut run, &c, "yes", "accept", accept.clone())["owner"],
            "A3"
        );
        assert!(
            run.apply("A1", 1, "race", "accept", accept, 2)
                .unwrap_err()
                .contains("version_conflict")
        );
        run.complete("A3", 2, false, "failed".into(), 2).unwrap();
        assert!(
            run.summary()
                .contains("Claim #1 v4 · owner none · offered to any peer")
        );
        assert_eq!(
            call(
                &mut run,
                &a,
                "rescue",
                "accept",
                json!({"note_id":1,"expected_version":4})
            )["owner"],
            "A1"
        );
    }

    #[test]
    fn mailbox_fields_stay_flat_in_member_checkpoints() {
        let mut run = team();
        let member = run.dispatch(1).unwrap();
        let saved = serde_json::to_value(&member).unwrap();
        assert!(saved.get("mailbox").is_none());
        for key in ["signals", "signal_seq", "inbox", "read_through", "wake_at"] {
            assert!(saved.get(key).is_some(), "{key}");
        }
        let restored: Member = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), saved);
    }

    #[test]
    fn peers_exchange_durable_mail_without_an_organizer() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        for id in ["b", "c"] {
            call(&mut run, &a, id, "recruit", json!({"handoff":id}));
        }
        let b = run.dispatch(1).unwrap();
        let c = run.dispatch(1).unwrap();
        let roster = call(&mut run, &b, "list", "list", json!({}));
        assert_eq!(roster.pointer("/members/2/member_id"), Some(&json!("A3")));
        assert_eq!(roster.pointer("/members/2/can_send"), Some(&json!(true)));
        for target in ["A2", "not-a-member"] {
            assert!(
                run.apply(
                    &b.id,
                    1,
                    target,
                    "send",
                    json!({"target":target,"body":"hello"}),
                    1
                )
                .is_err()
            );
        }
        assert!(
            run.apply(
                &b.id,
                1,
                "forged",
                "send",
                json!({"from":"A1","target":"A3","body":"!"}),
                1
            )
            .is_err()
        );
        for i in 0..12 {
            let args = json!({"target":"A3","body":format!("question {i}")});
            let id = format!("m{i}");
            let sent = call(&mut run, &b, &id, "send", args.clone());
            assert_eq!(call(&mut run, &b, &id, "send", args), sent);
        }
        assert!(
            run.apply(
                &c.id,
                1,
                "exit",
                "retire",
                json!({"summary":"done","outcome":"completed"}),
                1
            )
            .is_err()
        );
        assert!(
            run.apply(&c.id, 1, "skip", "inbox", json!({"after_id":999}), 1)
                .is_err()
        );
        assert_eq!(
            call(&mut run, &a, "private", "inbox", json!({})).get("messages"),
            Some(&json!([]))
        );
        // An in-flight final response cannot silently discard new mail.
        assert!(run.summary().contains("A2 → A3 · 0/12 read"));
        run.complete(&c.id, 1, true, "done".into(), 1).unwrap();
        let mut run: Run = serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
        let c = run.dispatch(2).unwrap();
        assert_eq!(c.generation, 2);
        let inbox = call(&mut run, &c, "read", "inbox", json!({}));
        assert_eq!(inbox.get("messages").unwrap().as_array().unwrap().len(), 12);
        assert_eq!(inbox.pointer("/messages/0/from"), Some(&json!("A2")));
        assert_eq!(
            inbox.pointer("/messages/11/body"),
            Some(&json!("question 11"))
        );
        let cursor = inbox.get("read_through").unwrap();
        assert_eq!(
            call(&mut run, &c, "delta", "inbox", json!({"after_id":cursor})).get("messages"),
            Some(&json!([]))
        );
        call(
            &mut run,
            &c,
            "reply",
            "send",
            json!({"target":"A2","body":"answer"}),
        );
        let reply = call(&mut run, &b, "read", "inbox", json!({}));
        assert_eq!(reply.pointer("/messages/0/body"), Some(&json!("answer")));
        assert_eq!(reply.pointer("/messages/0/from"), Some(&json!("A3")));
        let status = run.summary();
        assert!(status.contains("A2 → A3 · 12/12 read"));
        assert!(status.contains("A3 → A2 · 1/1 read"));
        assert!(!status.contains("question 11"));
        call(
            &mut run,
            &c,
            "exit",
            "retire",
            json!({"summary":"done","outcome":"completed"}),
        );
        assert!(
            run.apply(
                &b.id,
                1,
                "late",
                "send",
                json!({"target":"A3","body":"late"}),
                1
            )
            .is_err()
        );
    }

    #[test]
    fn one_slot_team_runs_three_generations_of_recruitment() {
        let mut run = team();
        run.limits.max_active = 1;
        let a = run.dispatch(1).unwrap();
        let recruit = json!({"handoff":"test", "context":"fresh", "claim_key":"tests"});
        let receipt = call(&mut run, &a, "r", "recruit", recruit.clone());
        assert_eq!(receipt, call(&mut run, &a, "r", "recruit", recruit));
        assert!(
            run.apply("A1", 1, "r", "recruit", json!({"handoff":"different"}), 1)
                .is_err()
        );
        assert_eq!(run.members.len(), 2);
        call(
            &mut run,
            &a,
            "p",
            "post",
            json!({"kind":"contract","body":"v1"}),
        );
        call(
            &mut run,
            &a,
            "w",
            "wait",
            json!({"reason":"needs tests","seen_signal_seq":0,"timeout_s":5}),
        );
        assert!(run.dispatch(1).is_none());
        run.complete("A1", 1, true, String::new(), 1).unwrap();
        let b = run.dispatch(1).unwrap();
        call(
            &mut run,
            &b,
            "r",
            "recruit",
            json!({"handoff":"check B", "context":"inherit"}),
        );
        call(
            &mut run,
            &b,
            "p",
            "post",
            json!({"kind":"result","body":"test passed"}),
        );
        call(
            &mut run,
            &b,
            "t",
            "retire",
            json!({"summary":"B done","outcome":"completed"}),
        );
        run.complete("A2", 1, true, String::new(), 1).unwrap();
        let mut restored: Run = serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
        restored.resume(1).unwrap();
        let c = restored.dispatch(1).unwrap();
        assert!(c.inherit);
        assert_eq!(c.recruited_by.as_deref(), Some("A2"));
        let board = call(&mut restored, &c, "s", "search", json!({})).to_string();
        assert!(!board.contains("claim") && board.contains("test passed"));
        call(
            &mut restored,
            &c,
            "e",
            "edit",
            json!({"note_id":2,"expected_version":1,"body":"v2"}),
        );
        call(
            &mut restored,
            &c,
            "w",
            "wake",
            json!({"target":"A1","reason":"review v2"}),
        );
        assert!(
            restored
                .apply(
                    "A3",
                    1,
                    "w2",
                    "wake",
                    json!({"target":"A2","reason":"request"}),
                    1
                )
                .is_err()
        );
        restored
            .complete("A3", 1, true, "verified".into(), 1)
            .unwrap();
        let resumed = restored.dispatch(6).unwrap();
        assert_eq!(resumed.resume_from.as_deref(), Some(a.session_id.as_str()));
        assert_ne!(a.session_id, resumed.session_id);
        assert_eq!(resumed.generation, 2);
        assert!(restored.complete("A1", 1, true, "late".into(), 6).is_err());
        let result = call(
            &mut restored,
            &resumed,
            "s",
            "search",
            json!({"kind":"contract"}),
        )
        .to_string();
        assert!(result.contains("v2") && !result.contains("v1"));
        restored.complete("A1", 2, true, "done".into(), 6).unwrap();
        assert_eq!(restored.status, RunStatus::Succeeded);
        assert_eq!(restored.attempts, 4);
        assert!(restored.resume(7).is_err());
    }

    #[test]
    fn signal_before_or_during_parking_is_never_lost() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        call(&mut run, &a, "r", "recruit", json!({"handoff":"parallel"}));
        let b = run.dispatch(1).unwrap();
        call(
            &mut run,
            &b,
            "w",
            "wake",
            json!({"target":"A1","reason":"early"}),
        );
        let unread = call(
            &mut run,
            &a,
            "wait1",
            "wait",
            json!({"reason":"blocked","seen_signal_seq":0,"timeout_s":5}),
        );
        assert!(unread.to_string().contains("early"));
        call(
            &mut run,
            &a,
            "wait2",
            "wait",
            json!({"reason":"blocked","seen_signal_seq":1,"timeout_s":5}),
        );
        call(
            &mut run,
            &b,
            "w2",
            "wake",
            json!({"target":"A1","reason":"racing"}),
        );
        assert!(run.dispatch(1).is_none());
        run.complete("A1", 1, true, String::new(), 1).unwrap();
        let resumed = run.dispatch(1).unwrap();
        assert_eq!(resumed.mailbox.signal_seq, 2);
        assert!(!run.tick(6));
        assert!(run.dispatch(6).is_none());
        run.stop(RunStatus::Cancelled, "user stop".into());
        assert!(run.dispatch(7).is_none());
        assert!(run.complete("A1", 2, true, "late".into(), 7).is_err());
        assert!(run.resume(7).is_err());
    }

    #[test]
    fn claims_cas_and_tombstones_survive_serialization() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        let args = json!({"kind":"claim","key":"parser/flags","body":"old text"});
        let successes = (0..100)
            .filter(|i| {
                run.apply("A1", 1, &i.to_string(), "post", args.clone(), 1)
                    .is_ok()
            })
            .count();
        assert_eq!(successes, 1);
        assert!(
            run.apply(
                "A1",
                1,
                "r",
                "recruit",
                json!({"handoff":"test","claim_key":"parser/flags"}),
                1
            )
            .is_err()
        );
        assert_eq!(run.members.len(), 1);
        call(
            &mut run,
            &a,
            "e",
            "edit",
            json!({"note_id":1,"expected_version":1,"body":"new text"}),
        );
        assert!(
            run.apply(
                "A1",
                1,
                "d",
                "delete",
                json!({"note_id":1,"expected_version":1,"reason":"old"}),
                1
            )
            .is_err()
        );
        call(
            &mut run,
            &a,
            "d",
            "delete",
            json!({"note_id":1,"expected_version":2,"reason":"done"}),
        );
        let mut restored: Run =
            serde_json::from_value(serde_json::to_value(&run).unwrap()).unwrap();
        let changes = call(
            &mut restored,
            &a,
            "s",
            "search",
            json!({"since_revision":1}),
        )
        .to_string();
        assert!(changes.contains("deleted") && !changes.contains("text"));
        assert_eq!(restored.board().get("notes"), Some(&json!([])));
        call(&mut restored, &a, "reclaim", "post", args);
    }

    #[test]
    fn waiting_only_team_sleeps_until_timeout_and_respects_attempt_cap() {
        let mut run = team();
        run.limits.max_attempts = 2;
        let a = run.dispatch(1).unwrap();
        let wait = json!({"reason":"pending","seen_signal_seq":0,"timeout_s":5});
        call(&mut run, &a, "wait", "wait", wait);
        assert!(run.resume(1).is_err());
        run.complete("A1", 1, true, String::new(), 1).unwrap();
        assert_eq!(run.status, RunStatus::Running);
        assert!(run.dispatch(5).is_none());
        let resumed = run.dispatch(6).unwrap();
        assert_eq!(resumed.generation, 2);
        call(
            &mut run,
            &resumed,
            "wait",
            "wait",
            json!({"reason":"pending","seen_signal_seq":1,"timeout_s":5}),
        );
        run.complete("A1", 2, true, String::new(), 7).unwrap();
        assert_eq!(run.status, RunStatus::Partial);
        assert_eq!(run.attempts, 2);
    }

    #[test]
    fn member_limit_does_not_reuse_departed_slots_or_expire_the_team() {
        let mut run = team();
        run.limits.max_members = 2;
        let a = run.dispatch(1).unwrap();
        call(&mut run, &a, "r", "recruit", json!({"handoff":"helper"}));
        let b = run.dispatch(1).unwrap();
        run.complete(&b.id, b.generation, true, "passed".into(), 1)
            .unwrap();
        let revision = run.revision;
        assert_eq!(
            run.apply("A1", 1, "r2", "recruit", json!({"handoff":"extra"}), 1)
                .unwrap_err(),
            "budget_exhausted"
        );
        assert!(
            run.apply(
                "A1",
                1,
                "r3",
                "retire",
                json!({"target":"A2","summary":"foreign", "outcome":"completed"}),
                1
            )
            .is_err()
        );
        assert_eq!(run.revision, revision);
        let later = 30 * 24 * 3600;
        assert!(!run.tick(later));
        assert_eq!(run.status, RunStatus::Running);
        assert!(run.dispatch(later).is_none());
        assert_eq!(run.members.len(), 2);
        run.apply(
            "A1",
            1,
            "late",
            "post",
            json!({"kind":"progress","body":"still working"}),
            later,
        )
        .unwrap();
        run.complete("A1", 1, true, "done".into(), later).unwrap();
        assert_eq!(run.status, RunStatus::Succeeded);
    }

    #[test]
    fn long_member_wait_survives_resume_without_a_team_deadline() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        let wait = call(
            &mut run,
            &a,
            "w",
            "wait",
            json!({
                "reason":"check later", "timeout_s":86400, "seen_signal_seq":0
            }),
        );
        assert_eq!(wait.get("wake_at"), Some(&json!(86401)));
        run.complete(&a.id, 1, true, String::new(), 1).unwrap();
        run.resume(7200).unwrap();
        assert!(run.dispatch(86400).is_none());
        let resumed = run.dispatch(86401).unwrap();
        assert_eq!(resumed.id, a.id);
        assert_eq!(resumed.generation, 2);
        assert!(!run.summary().contains("s remaining"));
    }

    #[test]
    fn long_member_text_survives_handoff_wake_and_completion() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        let text = "核对接口并补充边界测试。\n".repeat(600);
        assert!(text.len() > 16 * 1024);
        assert!(
            run.apply(
                "A1",
                a.generation,
                "empty",
                "recruit",
                json!({"handoff":"  "}),
                1
            )
            .is_err()
        );
        call(&mut run, &a, "r", "recruit", json!({"handoff":text}));
        let b = run.dispatch(1).unwrap();
        assert_eq!(b.handoff, text);
        call(
            &mut run,
            &a,
            "w",
            "wait",
            json!({"reason":text,"timeout_s":60,"seen_signal_seq":0}),
        );
        assert_eq!(run.members["A1"].summary, text);
        run.complete("A1", a.generation, true, String::new(), 1)
            .unwrap();
        call(
            &mut run,
            &b,
            "wake",
            "wake",
            json!({"target":"A1","reason":text}),
        );
        let resumed = run.dispatch(2).unwrap();
        assert_eq!(resumed.mailbox.signals, [format!("A2: {text}")]);
        call(
            &mut run,
            &b,
            "done",
            "retire",
            json!({"outcome":"partial","summary":text,"remaining":text}),
        );
        run.complete("A2", b.generation, true, String::new(), 2)
            .unwrap();
        run.complete("A1", resumed.generation, true, text.clone(), 2)
            .unwrap();
        let saved: Run = serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
        assert_eq!(saved.members["A1"].summary, text);
        assert_eq!(saved.members["A2"].summary, text);
        assert_eq!(
            saved.members["A2"].remaining.as_deref(),
            Some(text.as_str())
        );
    }

    #[test]
    fn long_board_entries_survive_edit_search_and_restore() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        let body = "核对结果\n\"路径\"\t".repeat(4096);
        let post = json!({"kind":"result","key":"k".repeat(512),"body":body,"refs":vec!["r".repeat(256); 40]});
        let receipt = call(&mut run, &a, "p", "post", post.clone());
        assert_eq!(call(&mut run, &a, "p", "post", post), receipt);
        assert_eq!(
            run.board().pointer("/notes/0/body").and_then(Value::as_str),
            Some(body.as_str())
        );
        let edited = format!("{body}复核完成");
        call(
            &mut run,
            &a,
            "e",
            "edit",
            json!({"note_id":1,"expected_version":1,"body":edited,"refs":vec!["证据"; 80]}),
        );
        for i in 0..1000 {
            call(
                &mut run,
                &a,
                &format!("p{i}"),
                "post",
                json!({"kind":"progress","body":"ok"}),
            );
        }
        call(
            &mut run,
            &a,
            "wait",
            "wait",
            json!({"reason":"pending","timeout_s":60,"seen_signal_seq":0}),
        );
        run.complete("A1", 1, true, String::new(), 1).unwrap();
        let mut saved: Run = serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
        saved.resume(62).unwrap();
        let resumed = saved.dispatch(62).unwrap();
        let result = call(&mut saved, &resumed, "s", "search", json!({"limit":1001}));
        assert_eq!(
            result.get("notes").and_then(Value::as_array).unwrap().len(),
            1001
        );
        assert_eq!(
            result.pointer("/notes/0/body").and_then(Value::as_str),
            Some(edited.as_str())
        );
        assert!(result.get("next_cursor").unwrap().is_null());
        call(
            &mut saved,
            &resumed,
            "d",
            "delete",
            json!({"note_id":1,"expected_version":2,"reason":body}),
        );
        assert!(!saved.board().to_string().contains("复核完成"));
    }

    #[test]
    fn paginated_board_and_peer_revisions_invalidate_the_old_claim() {
        let mut run = team();
        let a = run.dispatch(1).unwrap();
        call(
            &mut run,
            &a,
            "r",
            "recruit",
            json!({"handoff":"helper", "claim_key":"owned-by-B"}),
        );
        let b = run.dispatch(1).unwrap();
        call(
            &mut run,
            &a,
            "e",
            "edit",
            json!({"note_id":1,"expected_version":1,"body":"revised scope"}),
        );
        let wake = call(
            &mut run,
            &b,
            "w",
            "wait",
            json!({"timeout_s":10, "seen_signal_seq":0, "reason":"waiting"}),
        );
        assert_eq!(wake.get("signal_seq"), Some(&json!(1)));
        assert_eq!(wake.get("state"), Some(&json!("active")));
        for i in 0..5 {
            call(
                &mut run,
                &a,
                &format!("n{i}"),
                "post",
                json!({"kind":"finding","body":"x".repeat(20_000)}),
            );
        }
        let page = call(
            &mut run,
            &b,
            "s",
            "search",
            json!({"kind":"finding","author":"A1","limit":2}),
        );
        assert_eq!(page.get("notes").unwrap().as_array().unwrap().len(), 2);
        let cursor = page.get("next_cursor").unwrap().as_u64().unwrap();
        let rest = call(
            &mut run,
            &b,
            "s2",
            "search",
            json!({"kind":"finding","cursor":cursor}),
        );
        let count = |v: &Value| v.get("notes").unwrap().as_array().unwrap().len();
        assert_eq!(count(&page) + count(&rest), 5);
        assert!(rest.get("next_cursor").unwrap().is_null());
    }
}
