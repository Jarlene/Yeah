//! Mechanical checks precede a fresh review. Only validated reviews issue verified artifacts.
use super::state::{Node, Run, RunStatus};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    items: Vec<Item>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    passed: bool,
    evidence_steps: Vec<String>,
    reason: String,
}

impl Run {
    pub(super) fn complete_check(
        &mut self,
        id: &str,
        generation: u64,
        ok: bool,
    ) -> Result<(), String> {
        let epoch = self.version(id);
        let n = self.nodes.get_mut(id).ok_or("missing checker node")?;
        let candidate = n.candidate.as_mut().ok_or("missing check request")?;
        let result = self.evidence.iter().find(|(_, e)| {
            e.generation == generation
                && e.epoch == epoch
                && e.node == id
                && matches!(
                    e.tool.as_str(),
                    "run_terminal_command" | "run_terminal_cmd" | "bash"
                )
        });
        if let Some((key, e)) = result
            && ok
            && e.ok
        {
            candidate.evidence_steps.push(key.clone());
            n.checked += 1;
        } else {
            let detail = result
                .map(|(_, e)| e.detail.as_str())
                .unwrap_or("missing foreground command result");
            n.feedback = format!("Mechanical check {} failed: {detail}", n.checked + 1);
            n.candidate = None;
            n.checked = 0;
        }
        Ok(())
    }

    fn validate_review(&self, n: &Node, text: &str) -> Result<(), String> {
        let candidate = n.candidate.as_ref().ok_or("missing verification request")?;
        if candidate.epoch != self.version(&candidate.node) || n.checked != n.checks.len() {
            return Err("stale verification request".into());
        }
        let verdict: Verdict = serde_json::from_str(text).map_err(|_| "invalid verifier JSON")?;
        let required = if n.depth == 0 {
            1
        } else {
            n.acceptance.len() + 1
        };
        let mut missing = (1..=required)
            .map(|i| format!("K{i}"))
            .collect::<BTreeSet<_>>();
        let mut cited = BTreeSet::new();
        let mut gaps = vec![];
        for item in verdict.items {
            if !missing.remove(&item.id) || item.reason.trim().is_empty() {
                return Err("missing, unknown or duplicate review condition".into());
            }
            let mut supported = false;
            for key in item.evidence_steps {
                let e = self
                    .evidence
                    .get(&key)
                    .filter(|e| {
                        e.epoch == candidate.epoch
                            && e.node == candidate.node
                            && candidate.evidence_steps.contains(&key)
                    })
                    .ok_or("invalid or stale review citation")?;
                supported |= e.ok;
                cited.insert(key);
            }
            if !item.passed || !supported {
                gaps.push(format!("{}: {}", item.id, item.reason));
            }
        }
        if !gaps.is_empty() {
            return Err(gaps.join("\n"));
        }
        if !missing.is_empty() {
            return Err("review did not cover every condition".into());
        }
        if candidate
            .evidence_steps
            .iter()
            .rev()
            .take(n.checked)
            .any(|k| !cited.contains(k))
        {
            return Err("review omitted mechanical check evidence".into());
        }
        Ok(())
    }

    pub(super) fn complete_verifier(
        &mut self,
        id: &str,
        ok: bool,
        summary: String,
    ) -> Result<(), String> {
        if !ok {
            self.stop(
                RunStatus::Paused,
                "GAD verifier unavailable. Resume to retry.".into(),
            );
            return Ok(());
        }
        let verdict = self.validate_review(
            self.nodes.get(id).ok_or("missing verification node")?,
            &summary,
        );
        let n = self.nodes.get_mut(id).ok_or("missing verifier")?;
        let mut candidate = n.candidate.take().ok_or("missing candidate")?;
        if let Err(gap) = verdict {
            n.feedback = gap;
            n.checked = 0;
        } else {
            candidate.kind = "verified".into();
            n.feedback.clear();
            n.verified = Some(candidate.clone());
            self.artifacts.push(candidate);
        }
        Ok(())
    }
}
