use super::*;

impl Run {
    pub(crate) fn account(&mut self, sid: &str, tokens: u64) {
        self.used = self.used.saturating_add(tokens);
        if let Some(member) = self.members.values_mut().find(|m| m.session_id == sid) {
            member.tokens = member.tokens.saturating_add(tokens);
        }
    }

    // Only a response from the backend or a terminal child receipt can confirm
    // that an attempt stopped. A missing lock alone is not evidence of that.
    pub(crate) fn confirm_stopped(&mut self, sid: &str) {
        if self.status != RunStatus::Interrupted {
            return;
        }
        if let Some(member) = self
            .members
            .values_mut()
            .find(|m| m.session_id == sid && m.state.in_flight())
        {
            self.revision += 1;
            member.mailbox.signal("Execution interrupted. Inspect files, receipts and existing processes before continuing. Never repeat a completed action.".into());
            member.requeue(self.revision);
        }
    }

    pub(crate) fn unconfirmed(&self) -> Vec<String> {
        self.members
            .values()
            .filter(|m| m.state.in_flight())
            .map(|m| m.session_id.clone())
            .collect()
    }
}

#[test]
fn paused_team_keeps_claims_and_never_replays_unconfirmed_attempts() {
    let mut run = Run::new("id".into(), "root".into(), "work".into(), Limits::default()).unwrap();
    let a = run.dispatch(1).unwrap();
    run.apply(
        "A1",
        1,
        "recruit",
        "recruit",
        json!({"handoff":"check", "claim_key":"qa"}),
        2,
    )
    .unwrap();
    let b = run.dispatch(3).unwrap();
    run.account(&a.session_id, 27);
    run.stop(RunStatus::Interrupted, "quota exhausted".into());
    run.confirm_stopped(&a.session_id);
    assert!(run.dispatch(4).is_none());
    assert!(run.resume(5).is_err());
    run.confirm_stopped(&b.session_id);
    run.resume(6).unwrap();
    let retry = run.dispatch(7).unwrap();
    assert_eq!(retry.resume_from, Some(a.session_id));
    assert_eq!(retry.tokens, 27);
    assert_eq!(run.used, 27);
    assert_eq!(run.notes[0].owner.as_deref(), Some("A2"));
}
