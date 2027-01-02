use super::{BTreeMap, MemberState, Run, RunStatus, Value};

impl Run {
    pub(crate) fn topology(&self) -> String {
        // One durable send can reach several peers. Count participation once per
        // send, but count each delivery when showing who spoke to whom.
        let mut edges = BTreeMap::<&str, BTreeMap<&str, usize>>::new();
        let mut involved = BTreeMap::<&str, usize>::new();
        let mut sends = 0;
        for receipt in self.receipts.values() {
            let result = &receipt.result;
            let (Some(_), Some(from)) = (result.get("message_id"), result["from"].as_str()) else {
                continue;
            };
            sends += 1;
            *involved.entry(from).or_default() += 1;
            let outgoing = edges.entry(from).or_default();
            // Older point-to-point receipts only have target.
            let recipients = result["recipients"]
                .as_array()
                .map_or_else(|| std::slice::from_ref(&result["target"]), Vec::as_slice);
            for to in recipients.iter().filter_map(Value::as_str) {
                *outgoing.entry(to).or_default() += 1;
                *involved.entry(to).or_default() += 1;
            }
        }

        let mut report = format!(
            "SMAT {} {:?} · {} tokens · {sends} sends",
            self.run_id, self.status, self.used
        );
        if sends > 0 {
            let a1 = involved.get("A1").copied().unwrap_or_default();
            report.push_str(&format!(" · A1 involved in {a1}/{sends}"));
        }
        let mut unattributed = self.used;
        for m in self.members.values() {
            unattributed = unattributed.saturating_sub(m.tokens);
            let unread = m
                .mailbox
                .inbox
                .iter()
                .rev()
                .take_while(|msg| msg.id > m.mailbox.read_through)
                .count();
            report.push_str(&format!(
                "\n{} recruited by {} · {:?} · {} tokens · {unread} unread",
                m.id,
                m.recruited_by.as_deref().unwrap_or("root"),
                m.state,
                m.tokens,
            ));
            if let Some(outgoing) = edges.remove(m.id.as_str()) {
                let mut peers: Vec<_> = outgoing.into_iter().collect();
                peers.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
                report.push_str(" · sent →");
                for (to, count) in peers.iter().take(5) {
                    report.push_str(&format!(" {to}×{count}"));
                }
                if peers.len() > 5 {
                    report.push_str(&format!(" +{} peers", peers.len() - 5));
                }
            }
            if matches!(m.state, MemberState::Waiting | MemberState::Parking) {
                report.push_str(&format!(" · waiting for {:?}", preview(&m.summary)));
            }
        }
        if unattributed > 0 {
            report.push_str(&format!(
                "\n{unattributed} tokens without member attribution"
            ));
        }
        for note in self
            .notes
            .iter()
            .filter(|n| !n.deleted && n.kind == "claim")
        {
            report.push_str(&format!(
                "\nClaim #{} v{} {:?} · owner {}",
                note.note_id,
                note.version,
                preview(note.key.as_deref().unwrap_or_default()),
                note.owner.as_deref().unwrap_or("none"),
            ));
            if let Some(offer) = &note.offer {
                report.push_str(&format!(
                    " · pending → {}",
                    offer.target.as_deref().unwrap_or("any peer")
                ));
            }
        }
        if self.status == RunStatus::Running
            && self.members.len() >= 4
            && sends >= 8
            && let Some((id, count)) = involved.iter().max_by_key(|(_, count)| **count)
            && count * 4 >= sends * 3
            && self
                .members
                .get(*id)
                .is_some_and(|m| m.state.accepts_messages())
        {
            report.push_str(&format!(
                "\nHigh coordination share for {id}. Route updates directly to claim owners and send one summary per group."
            ));
        }
        report
    }
}

fn preview(text: &str) -> String {
    let mut chars = text.chars();
    let mut preview: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::super::{Limits, Run, json};

    #[test]
    fn topology_counts_sends_once_and_preserves_each_delivery_across_restart() {
        let mut run = Run::new(
            "test".into(),
            "root".into(),
            "goal".into(),
            Limits::default(),
        )
        .unwrap();
        let lead = run.dispatch(1).unwrap();
        for key in ["tests", "docs", "api"] {
            run.apply(
                &lead.id,
                lead.generation,
                key,
                "recruit",
                json!({"handoff":key,"claim_key":key}),
                1,
            )
            .unwrap();
        }
        run.members.get_mut("A1").unwrap().tokens = 20;
        run.used = 30;
        for i in 0..8 {
            run.apply(
                &lead.id,
                lead.generation,
                &i.to_string(),
                "send",
                json!({"target":"A2","cc":["A2","A3"],"body":"private"}),
                1,
            )
            .unwrap();
        }
        // Simulate a direct send from before cc support.
        let old = run
            .receipts
            .values_mut()
            .find(|r| r.result.get("message_id").is_some())
            .unwrap();
        old.result.as_object_mut().unwrap().remove("recipients");
        let restored: Run = serde_json::from_value(serde_json::to_value(&run).unwrap()).unwrap();
        let report = restored.topology();
        assert!(report.contains("8 sends · A1 involved in 8/8"));
        assert!(report.contains("20 tokens · 0 unread · sent → A2×8 A3×7"));
        assert!(report.contains("A2 recruited by A1 · Queued · 0 tokens · 8 unread"));
        assert!(report.contains("10 tokens without member attribution"));
        assert!(report.contains("Claim #1 v1 \"tests\" · owner A2"));
        assert!(report.contains("Route updates directly"));
        assert!(!report.contains("private"));
    }
}
