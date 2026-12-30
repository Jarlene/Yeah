//! Only the driver mutates the graph. Physical attempts and durable obligations
//! are distinct: an accepted control operation still holds its slot until exit.
use crate::session::smat::{
    now,
    state::{Mailbox, check_refs},
};
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xai_grok_tools::implementations::grok_build::gad::{ArtifactKind, ChildSpec, GadControlInput};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Limits {
    pub(crate) max_active: usize,
    pub(crate) max_attempts: usize,
    pub(crate) max_nodes: usize,
    pub(crate) max_depth: usize,
    pub(crate) max_children: usize,
    pub(crate) max_routes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_active: 3,
            max_attempts: 256,
            max_nodes: 64,
            max_depth: 8,
            max_children: 4,
            max_routes: 3,
        }
    }
}

impl Limits {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(1..=64).contains(&self.max_active)
            || !(1..=4096).contains(&self.max_attempts)
            || !(1..=512).contains(&self.max_nodes)
            || !(1..=32).contains(&self.max_depth)
            || !(1..=32).contains(&self.max_children)
            || !(1..=16).contains(&self.max_routes)
        {
            return Err("invalid GAD limits (active 1..64, attempts 1..4096, nodes 1..512, depth/children 1..32, routes 1..16)".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RunStatus {
    Running,
    Paused,
    Interrupted,
    Partial,
    Succeeded,
    Cancelled,
    Failed,
}

pub(crate) struct Attempt {
    pub(crate) id: String,
    pub(crate) generation: u64,
    pub(crate) role: String,
    pub(crate) prompt: String,
    pub(crate) command: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) input: Option<usize>,
    pub(super) node: String,
    pub(super) generation: u64,
    pub(super) epoch: u64,
    pub(super) invocation: String,
    pub(super) tool: String,
    pub(super) detail: String,
    pub(super) ok: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Artifact {
    pub(super) node: String,
    pub(super) epoch: u64,
    pub(super) kind: String,
    pub(super) description: String,
    pub(super) evidence_steps: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Route {
    pub(super) children: Vec<String>,
    reason: String,
    evidence_steps: Vec<String>,
}

const MAX_TRUNCATION_RETRIES: u8 = 2;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Node {
    #[serde(default)]
    pub(super) mail: Mailbox,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) branch: Option<super::isolation::Branch>,
    pub(super) goal: String,
    pub(super) acceptance: Vec<String>,
    pub(super) deps: Vec<String>,
    pub(super) depth: usize,
    pub(super) routes: Vec<Route>,
    pub(super) feedback: String,
    pub(super) generation: u64,
    pub(super) active: bool,
    pub(super) ending: bool,
    pub(super) blocked: bool,
    unanswered: u8,
    #[serde(default)]
    pub(super) truncations: u8,
    pub(super) candidate: Option<Artifact>,
    pub(super) verified: Option<Artifact>,
    pub(super) checks: Vec<String>,
    pub(super) checked: usize,
}

impl Node {
    fn new(goal: String, acceptance: Vec<String>, deps: Vec<String>, depth: usize) -> Self {
        Self {
            branch: None,
            mail: Mailbox::default(),
            goal,
            acceptance,
            deps,
            depth,
            routes: Vec::new(),
            feedback: String::new(),
            generation: 0,
            active: false,
            ending: false,
            blocked: false,
            unanswered: 0,
            truncations: 0,
            candidate: None,
            verified: None,
            checks: Vec::new(),
            checked: 0,
        }
    }

    pub(super) fn role(&self) -> &'static str {
        if self.candidate.is_none() {
            "worker"
        } else if self.checked < self.checks.len() {
            "check"
        } else {
            "verifier"
        }
    }

    pub(super) fn retries_exhausted(&self) -> bool {
        self.truncations > MAX_TRUNCATION_RETRIES
    }

    fn accepts_messages(&self) -> bool {
        !self.blocked && self.verified.is_none() && self.candidate.is_none()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Run {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) inputs: Vec<std::path::PathBuf>,
    pub(crate) run_id: String,
    pub(crate) root_session_id: String,
    pub(crate) limits: Limits,
    pub(crate) status: RunStatus,
    pub(crate) reason: String,
    pub(crate) attempts: usize,
    pub(crate) revision: u64,
    pub(crate) used: u64,
    pub(super) epoch: u64,
    pub(super) needs_check: bool,
    pub(super) nodes: BTreeMap<String, Node>,
    pub(super) evidence: BTreeMap<String, Evidence>,
    pub(super) artifacts: Vec<Artifact>,
    receipts: BTreeMap<String, (String, Value)>,
}

impl Run {
    pub(crate) fn new(
        run_id: String,
        root_session_id: String,
        goal: String,
        limits: Limits,
    ) -> Result<Self, String> {
        limits.validate()?;
        if goal.trim().is_empty() {
            return Err("empty GAD instruction".into());
        }
        let root = Node::new(
            goal,
            vec!["Satisfy every requirement of the original instruction.".into()],
            vec![],
            0,
        );
        Ok(Self {
            inputs: Vec::new(),
            run_id,
            root_session_id,
            limits,
            status: RunStatus::Running,
            reason: String::new(),
            attempts: 0,
            revision: 0,
            used: 0,
            epoch: 0,
            needs_check: false,
            nodes: BTreeMap::from([("R".into(), root)]),
            evidence: BTreeMap::new(),
            artifacts: vec![],
            receipts: BTreeMap::new(),
        })
    }

    pub(crate) fn stop(&mut self, status: RunStatus, reason: String) {
        if matches!(
            self.status,
            RunStatus::Running | RunStatus::Interrupted | RunStatus::Paused
        ) {
            self.status = status;
            self.reason = reason;
            self.revision = self.revision.saturating_add(1);
        }
    }

    pub(crate) fn resume(&mut self) -> Result<(), String> {
        if !matches!(
            self.status,
            RunStatus::Running | RunStatus::Interrupted | RunStatus::Paused
        ) {
            return Err("GAD run is terminal".into());
        }
        self.limits.validate()?;
        if !self.nodes.contains_key("R")
            || self.nodes.len() > self.limits.max_nodes
            || self.attempts > self.limits.max_attempts
            || self.epoch > self.revision
            || self.revision > u64::MAX / 2
            || !(1..self.nodes.len()).all(|i| self.nodes.contains_key(&format!("N{i}")))
            || !(1..=self.evidence.len()).all(|i| self.evidence.contains_key(&format!("E{i}")))
            || self.nodes.iter().any(|(id, n)| {
                n.generation > self.attempts as u64
                    || n.mail.signal_seq > self.revision
                    || (n.mail.wake_at.is_some() && (!n.accepts_messages() || n.mail.has_unread()))
                    || n.unanswered > 2
                    || (n.depth == 0) != (id == "R")
                    || n.depth > self.limits.max_depth
                    || n.checked > n.checks.len()
                    || n.checks.len() > 4
                    || (id != "R" && !n.checks.is_empty())
                    || n.routes.len() > self.limits.max_routes
                    || n.routes.iter().any(|r| {
                        r.children.is_empty() || r.children.len() > self.limits.max_children
                    })
                    || n.candidate.iter().chain(&n.verified).any(|a| {
                        a.node != *id
                            || a.evidence_steps.is_empty()
                            || a.evidence_steps.iter().any(|key| {
                                !self
                                    .evidence
                                    .get(key)
                                    .is_some_and(|e| e.node == *id && e.epoch == a.epoch)
                            })
                    })
            })
        {
            return Err("invalid GAD checkpoint".into());
        }
        // Validate the union of dependency and route edges, including old routes.
        let mut resolved = BTreeSet::new();
        while resolved.len() < self.nodes.len() {
            let before = resolved.len();
            for (id, n) in &self.nodes {
                if n.deps
                    .iter()
                    .chain(n.routes.iter().flat_map(|r| &r.children))
                    .all(|p| resolved.contains(p.as_str()))
                {
                    resolved.insert(id.as_str());
                }
            }
            if resolved.len() == before {
                return Err("cyclic or missing GAD dependency".into());
            }
        }
        for node in self.nodes.values_mut() {
            if node.candidate.is_some() && (node.active && !node.ending || node.role() == "check") {
                node.candidate = None;
                node.feedback =
                    "Verification interrupted. Inspect actual state and request fresh validation."
                        .into();
            }
            node.active = false;
            node.ending = false;
            if node.retries_exhausted() {
                node.truncations = 0;
            }
        }
        self.status = RunStatus::Running;
        self.reason.clear();
        self.revision += 1;
        Ok(())
    }

    // A deliberate root edit preserves read-only research as historical context.
    // Current acceptance still needs fresh evidence and mechanical checks.
    pub(crate) fn require_check(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
        self.needs_check = true;
        self.revision += 1;
    }

    pub(crate) fn invalidate(&mut self, reason: String) {
        if !matches!(
            self.status,
            RunStatus::Running | RunStatus::Interrupted | RunStatus::Paused
        ) {
            return;
        }
        self.epoch = self.epoch.saturating_add(1);
        for n in self.nodes.values_mut() {
            n.active = false;
            n.ending = false;
            n.mail.wake_at = None;
            n.verified = None;
            n.candidate = None;
            n.checked = 0;
            n.feedback = reason.clone();
        }
        self.stop(RunStatus::Paused, reason);
    }

    pub(super) fn done(&self, id: &str) -> bool {
        self.nodes.get(id).is_some_and(|n| n.verified.is_some())
    }

    pub(super) fn failed(&self, route: &Route) -> bool {
        route
            .children
            .iter()
            .any(|id| self.nodes.get(id).is_some_and(|n| n.blocked))
    }

    // Queued dependents and parents can receive mail, but only the scheduler
    // decides when they may run. Never contact nodes on discarded routes.
    fn current_nodes(&self) -> BTreeSet<&str> {
        let mut ids = BTreeSet::new();
        let mut todo = vec!["R"];
        while let Some(id) = todo.pop() {
            if ids.insert(id)
                && let Some(route) = self.nodes.get(id).and_then(|n| n.routes.last())
                && !self.failed(route)
            {
                todo.extend(route.children.iter().map(String::as_str));
            }
        }
        ids
    }

    pub(super) fn next_wake(&self) -> Option<u64> {
        if self.nodes.values().all(|n| n.mail.wake_at.is_none()) {
            return None;
        }
        self.current_nodes()
            .into_iter()
            .filter_map(|id| self.nodes.get(id)?.mail.wake_at)
            .min()
    }

    fn peer(&mut self, from: &str, target: &str) -> Result<&mut Node, String> {
        if target == from {
            return Err("cannot message self".into());
        }
        let current = self.current_nodes();
        if !current.contains(from) || !current.contains(target) {
            return Err("node outside current route".into());
        }
        self.nodes
            .get_mut(target)
            .filter(|n| n.accepts_messages())
            .ok_or_else(|| "member_unavailable".into())
    }

    // Each route is an AND, evaluated only when the previous route was blocked.
    // Work on detached failed branches cannot make another route ready.
    pub(super) fn frontier(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut todo = vec!["R"];
        let mut ready = vec![];
        while let Some(id) = todo.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if node.active
                || node.retries_exhausted()
                || node.mail.wake_at.is_some()
                || node.verified.is_some()
                || node.blocked
                || !node.deps.iter().all(|d| self.done(d))
            {
                continue;
            }
            if let Some(route) = node.routes.last()
                && !self.failed(route)
                && !route.children.iter().all(|c| self.done(c))
            {
                todo.extend(route.children.iter().rev().map(String::as_str));
            } else {
                ready.push(id.to_string());
            }
        }
        ready.sort_by_key(|id| {
            self.nodes
                .get(id)
                .map(|n| (n.candidate.is_none(), n.routes.is_empty(), n.generation))
        });
        ready
    }

    pub(crate) fn tick(&mut self) -> bool {
        if self.status != RunStatus::Running {
            return false;
        }
        let time = now();
        for node in self.nodes.values_mut() {
            if node.mail.wake_at.is_some_and(|at| at <= time) {
                node.mail.signal("timeout".into());
                self.revision += 1;
            }
        }
        if self.nodes.values().any(|n| n.active) {
            return false;
        }
        if self.done("R") {
            self.stop(RunStatus::Succeeded, String::new());
        } else if self.attempts >= self.limits.max_attempts {
            self.stop(RunStatus::Partial, "GAD attempt budget exhausted".into());
        } else if self.frontier().is_empty() && self.next_wake().is_none() {
            let exhausted = self
                .current_nodes()
                .into_iter()
                .find(|id| self.nodes.get(*id).is_some_and(Node::retries_exhausted));
            if let Some(id) = exhausted {
                self.stop(RunStatus::Paused, format!("{id} reached max_tokens after {MAX_TRUNCATION_RETRIES} retries. Resume to continue from saved work."));
            } else {
                self.stop(RunStatus::Partial, "No executable route".into());
            }
        } else {
            return false;
        }
        true
    }

    pub(crate) fn dispatch(&mut self) -> Option<Attempt> {
        let active = self.nodes.values().filter(|n| n.active).count();
        if self.status != RunStatus::Running
            || active >= self.limits.max_active
            || self.attempts >= self.limits.max_attempts
        {
            return None;
        }
        let id = self.frontier().into_iter().next()?;
        if id == "R" && active > 0 {
            return None;
        }
        let Some(prompt) = self.prompt(&id) else {
            self.stop(RunStatus::Failed, "Missing GAD context or evidence".into());
            return None;
        };
        self.attempts += 1;
        self.revision += 1;
        let n = self.nodes.get_mut(&id)?;
        n.active = true;
        n.ending = false;
        n.generation = self.attempts as u64;
        let generation = n.generation;
        let role = n.role().to_string();
        let command = if role == "check" {
            n.checks.get(n.checked).cloned()
        } else {
            None
        };
        Some(Attempt {
            id,
            generation,
            role,
            command,
            prompt,
        })
    }

    fn active(&self, id: &str, generation: u64) -> Result<&Node, String> {
        self.nodes
            .get(id)
            .filter(|n| self.status == RunStatus::Running && n.active && n.generation == generation)
            .ok_or_else(|| "stale GAD attempt".into())
    }

    pub(crate) fn record(
        &mut self,
        id: &str,
        generation: u64,
        invocation_id: &str,
        tool: &str,
        detail: String,
        ok: bool,
    ) -> Result<String, String> {
        let n = self.active(id, generation)?;
        if n.ending || n.role() == "verifier" || invocation_id.is_empty() {
            return Err("evidence not permitted".into());
        }
        if let Some((key, _)) = self
            .evidence
            .iter()
            .find(|(_, e)| e.invocation == invocation_id && e.generation == generation)
        {
            return Ok(key.clone());
        }
        let key = format!("E{}", self.evidence.len() + 1);
        self.evidence.insert(
            key.clone(),
            Evidence {
                input: None,
                node: id.into(),
                generation,
                epoch: self.version(id),
                invocation: invocation_id.into(),
                tool: tool.into(),
                detail,
                ok,
            },
        );
        self.revision += 1;
        Ok(key)
    }

    // Release only this slot. The next attempt is rebuilt from recorded state,
    // so a partial tool call is never replayed as a complete mutation.
    pub(super) fn truncated(&mut self, id: &str, generation: u64) -> Result<(), String> {
        let node = self.active(id, generation)?;
        if node.ending || node.role() == "check" {
            return Err("Cannot retry a completed action or a check".into());
        }
        let node = self.nodes.get_mut(id).ok_or("missing GAD node")?;
        node.active = false;
        node.truncations = node.truncations.saturating_add(1);
        self.revision += 1;
        Ok(())
    }

    pub(crate) fn complete(
        &mut self,
        id: &str,
        generation: u64,
        ok: bool,
        summary: String,
    ) -> Result<(), String> {
        let Ok(n) = self.active(id, generation) else {
            return Ok(());
        };
        let role = if n.ending { "worker" } else { n.role() };
        match role {
            "check" => self.complete_check(id, generation, ok)?,
            "verifier" => self.complete_verifier(id, ok, summary)?,
            _ => {
                let n = self.nodes.get_mut(id).ok_or("missing worker")?;
                if n.ending {
                    n.unanswered = 0;
                } else if !ok {
                    self.stop(
                        RunStatus::Paused,
                        format!("Worker {id} failed. Inspect the child session before resuming."),
                    );
                } else {
                    n.unanswered += 1;
                    n.feedback = format!(
                        "Attempt exited without verification. Use gad_control. Last output: {}",
                        summary.chars().take(600).collect::<String>()
                    );
                    if n.unanswered >= 2 {
                        self.stop(
                            RunStatus::Partial,
                            format!("Worker {id} repeatedly exited without a control action"),
                        );
                    }
                }
            }
        }
        if let Some(n) = self.nodes.get_mut(id) {
            n.active = false;
            n.ending = false;
            n.truncations = 0;
        }
        self.revision += 1;
        Ok(())
    }
}

impl Run {
    // A file-backed root first delegates the work. The explicit single-node
    // configuration remains available for runs with decomposition disabled.
    pub(super) fn planning(&self, id: &str) -> bool {
        id == "R"
            && !self.inputs.is_empty()
            && self.limits.max_nodes > 1
            && self
                .nodes
                .get(id)
                .is_some_and(|n| n.routes.is_empty() && n.candidate.is_none())
    }

    pub(super) fn child_limit(&self) -> usize {
        self.limits
            .max_children
            .min(self.limits.max_nodes.saturating_sub(self.nodes.len()))
    }

    fn propose_route(
        &mut self,
        id: &str,
        children: Vec<ChildSpec>,
        reason: String,
        evidence_steps: Vec<String>,
    ) -> Result<Value, String> {
        let parent = self.nodes.get(id).ok_or("missing parent")?;
        let planning = self.planning(id);
        let max = if planning {
            self.child_limit()
        } else {
            self.limits.max_children
        };
        let min = if planning { 2.min(max) } else { 1 };
        if !(min..=max).contains(&children.len()) {
            return Err(format!(
                "Proposed {} children. Retry gad_control alone with {min}..={max} children. Group related work and split it further inside children.",
                children.len()
            ));
        }
        if planning {
            for (index, path) in self.inputs.iter().enumerate() {
                if !evidence_steps.iter().any(|k| {
                    self.evidence
                        .get(k)
                        .is_some_and(|e| e.ok && e.input == Some(index))
                }) {
                    return Err(format!(
                        "Read {} with read_file and cite its evidence ID in decompose.",
                        path.display()
                    ));
                }
            }
        }
        if parent.depth >= self.limits.max_depth || parent.routes.len() >= self.limits.max_routes {
            return Err("GAD depth or route limit reached".into());
        }
        let mut pending = BTreeMap::new();
        for child in children {
            if child.local_id.trim().is_empty()
                || child.local_id == id
                || self.nodes.contains_key(&child.local_id)
                || child.goal.trim().is_empty()
                || child.goal.trim() == parent.goal.trim()
                || child.acceptance.is_empty()
                || child.acceptance.iter().any(|a| a.trim().is_empty())
                || pending.insert(child.local_id.clone(), child).is_some()
            {
                return Err("invalid or duplicate child id, goal or acceptance".into());
            }
        }
        // Resolve in topological order in a private staging map. No edge can point
        // back to the parent: only this batch or already verified inputs are legal.
        let mut resolved = BTreeMap::<String, String>::new();
        let mut staged = BTreeMap::new();
        while !pending.is_empty() {
            let key = pending
                .iter()
                .find_map(|(key, child)| {
                    child
                        .depends_on
                        .iter()
                        .all(|dep| {
                            resolved.contains_key(dep)
                                || (parent.deps.contains(dep) && self.done(dep))
                        })
                        .then(|| key.clone())
                })
                .ok_or("cycle or unknown dependency")?;
            let child = pending.remove(&key).ok_or("missing child")?;
            let mut deps = child
                .depends_on
                .into_iter()
                .map(|dep| resolved.get(&dep).cloned().unwrap_or(dep))
                .collect::<Vec<_>>();
            deps.sort();
            deps.dedup();
            let existing = self.nodes.iter().find(|(_, n)| {
                // Writable nodes belong to one route and its immutable input tree.
                parent.branch.is_none()
                    && n.verified.as_ref().is_some_and(|a| a.epoch == self.epoch)
                    && n.goal == child.goal
                    && n.acceptance == child.acceptance
                    && n.deps == deps
            });
            let node_id = if let Some((found, _)) = existing {
                found.clone()
            } else {
                let next = self.nodes.len() + staged.len();
                if next >= self.limits.max_nodes {
                    return Err("node budget exhausted".into());
                }
                let next = format!("N{next}");
                staged.insert(
                    next.clone(),
                    Node::new(child.goal, child.acceptance, deps, parent.depth + 1),
                );
                next
            };
            resolved.insert(key, node_id);
        }
        let children = resolved.values().cloned().collect();
        self.nodes
            .get_mut(id)
            .ok_or("missing parent")?
            .routes
            .push(Route {
                children,
                reason,
                evidence_steps,
            });
        self.nodes.extend(staged);
        Ok(json!({"children":resolved}))
    }

    // Keep historical citations in the receipt, never in a candidate or artifact.
    fn select_evidence(
        &self,
        id: &str,
        op: &str,
        refs: &mut Vec<String>,
    ) -> Result<Vec<String>, String> {
        let epoch = self.version(id);
        let mut history = Vec::new();
        let mut successful = false;
        let mut errors = Vec::new();
        for (index, key) in refs.iter().enumerate() {
            match self.evidence.get(key) {
                Some(e) if e.node != id => errors.push(format!("{key} belongs to another node")),
                Some(e) if e.epoch != epoch => history.push(key.clone()),
                Some(e) => successful |= e.ok,
                None if key.len() <= 21
                    && key
                        .strip_prefix('E')
                        .is_some_and(|n| n.parse::<usize>().is_ok()) =>
                {
                    errors.push(format!("unknown ID {key}"));
                }
                None => errors.push(format!(
                    "evidence_steps[{index}] must be a bare ID without labels or descriptions"
                )),
            }
            if errors.len() == 4 {
                break;
            }
        }
        if errors.is_empty() {
            if refs.len() == history.len() && !matches!(op, "yield" | "abandon") {
                errors.push("at least one current local ID is required".into());
            } else if op == "verify" && !successful {
                errors.push("verification requires successful current local evidence".into());
            }
        }
        if !errors.is_empty() {
            if !history.is_empty() {
                history.truncate(10);
                errors.push(format!("expired IDs: {history:?}"));
            }
            let available: Vec<_> = self
                .local_evidence(id)
                .into_iter()
                .filter(|(_, e)| op != "verify" || e.ok)
                .take(10)
                .map(|(key, _)| key)
                .collect();
            let hint = if available.is_empty() {
                "No usable current IDs. Run a relevant tool such as read_file, then cite its bare ID.".into()
            } else {
                format!("Choose relevant IDs from recent current local evidence: {available:?}.")
            };
            return Err(format!("{op}: {}. {hint}", errors.join("; ")));
        }
        if !history.is_empty() {
            refs.retain(|key| self.evidence.get(key).is_some_and(|e| e.epoch == epoch));
        }
        Ok(history)
    }

    pub(crate) fn apply(
        &mut self,
        id: &str,
        generation: u64,
        call_id: &str,
        op: &str,
        mut args: Value,
    ) -> Result<Value, String> {
        use GadControlInput::*;
        let node = self.active(id, generation)?;
        if call_id.is_empty() {
            return Err("control call requires an ID".into());
        }
        let fields = args.as_object_mut().ok_or("expected object")?;
        if let Some(prev) = fields.insert("op".into(), json!(op))
            && prev != op
        {
            return Err("operation mismatch".into());
        }
        let key = format!("{id}/{generation}/{call_id}");
        let digest = blake3::hash(args.to_string().as_bytes()).to_string();
        if let Some((old, receipt)) = self.receipts.get(&key) {
            return if old == &digest {
                Ok(receipt.clone())
            } else {
                Err("conflicting call ID".into())
            };
        }
        if node.ending || node.role() != "worker" {
            return Err("worker is not accepting control calls".into());
        }
        if self.planning(id) && op == "verify" {
            return Err("Read the referenced files and submit gad_control with op=decompose alone before verification.".into());
        }
        let mut action =
            serde_json::from_value::<GadControlInput>(args).map_err(|e| e.to_string())?;
        if matches!(action, Verify { .. } | Wait { .. } | Block { .. }) && node.mail.has_unread() {
            return Err("Unread messages. Call gad_control with op=inbox first.".into());
        }
        let (field, text, refs) = match &mut action {
            List {} => {
                let ready = self.frontier();
                let members = self
                    .current_nodes()
                    .into_iter()
                    .filter_map(|peer| {
                        let n = self.nodes.get(peer)?;
                        let state = if n.verified.is_some() {
                            "verified"
                        } else if n.candidate.is_some() {
                            "reviewing"
                        } else if n.mail.wake_at.is_some() {
                            "waiting"
                        } else if n.active {
                            "active"
                        } else if ready.iter().any(|k| k == peer) {
                            "ready"
                        } else {
                            "pending"
                        };
                        Some(
                            json!({"member_id":peer,"goal":n.goal,"state":state,"deps":n.deps,
                        "can_send":peer!=id && n.accepts_messages()}),
                        )
                    })
                    .collect::<Vec<_>>();
                return Ok(
                    json!({"member_id":id,"members":members,"signal_seq":node.mail.signal_seq,"unread":node.mail.has_unread()}),
                );
            }
            Inbox { after_id } => {
                let unread = node.mail.has_unread();
                let result = self
                    .nodes
                    .get_mut(id)
                    .ok_or("missing worker")?
                    .mail
                    .read(*after_id)?;
                if unread {
                    self.revision += 1;
                }
                return Ok(result);
            }
            Send { body, .. } => ("body", body, None),
            Wait { reason, .. } | Wake { reason, .. } => ("reason", reason, None),
            Publish {
                description,
                evidence_steps,
                ..
            } => ("description", description, Some(evidence_steps)),
            Search { query } => ("query", query, None),
            Decompose {
                reason,
                evidence_steps,
                ..
            }
            | Block {
                reason,
                evidence_steps,
            }
            | Abandon {
                reason,
                evidence_steps,
            }
            | Yield {
                reason,
                evidence_steps,
            } => ("reason", reason, Some(evidence_steps)),
            Verify {
                summary,
                evidence_steps,
                ..
            } => ("summary", summary, Some(evidence_steps)),
        };
        if text.trim().is_empty() {
            return Err(format!("{op}: {field} must not be blank"));
        }
        let history = match refs {
            Some(refs) => self.select_evidence(id, op, refs)?,
            None => Vec::new(),
        };
        let ending = !matches!(
            action,
            Publish { .. } | Search { .. } | Send { .. } | Wake { .. }
        );
        let revision = self.revision + 1;
        let mut result = match action {
            List {} | Inbox { .. } => unreachable!("read-only operations return above"),
            Send { target, body } => {
                let peer = self.peer(id, &target)?;
                peer.mail.deliver(id, body, revision, "gad_control");
                json!({"message_id":revision,"from":id,"target":target,"signal_seq":peer.mail.signal_seq})
            }
            Wake {
                target,
                mut reason,
                refs,
            } => {
                check_refs(&refs)?;
                if !refs.is_empty() {
                    reason.push_str(&format!(" [{}]", refs.join(", ")));
                }
                let peer = self.peer(id, &target)?;
                peer.mail.signal(format!("{id}: {reason}"));
                json!({"target":target,"revision":revision,"signal_seq":peer.mail.signal_seq})
            }
            Wait {
                reason,
                timeout_s,
                seen_signal_seq,
            } => {
                let n = self.nodes.get_mut(id).ok_or("missing worker")?;
                if !n.mail.wait(timeout_s, seen_signal_seq, now())? {
                    return Ok(
                        json!({"state":"active","signal_seq":n.mail.signal_seq,"signals":n.mail.signals}),
                    );
                }
                n.feedback = reason;
                json!({"state":"parking","wake_at":n.mail.wake_at,"revision":revision})
            }
            Search { query } => json!({"artifacts":self.search(id,&query)}),
            Publish {
                kind,
                description,
                evidence_steps,
            } => {
                let kind = match kind {
                    ArtifactKind::Hypothesis => "hypothesis",
                    ArtifactKind::Observed => "observed",
                };
                self.artifacts.push(Artifact {
                    node: id.into(),
                    epoch: self.version(id),
                    kind: kind.into(),
                    description,
                    evidence_steps,
                });
                json!({"published":kind})
            }
            Decompose {
                children,
                reason,
                evidence_steps,
            } => self.propose_route(id, children, reason, evidence_steps)?,
            Verify {
                summary,
                evidence_steps,
                checks,
            } => {
                if (id != "R" && !checks.is_empty())
                    || checks.len() > 4
                    || checks.iter().any(|c| c.trim().is_empty())
                    || (id == "R" && self.needs_check && checks.is_empty())
                    || !node.checks.iter().all(|c| checks.contains(c))
                {
                    return Err("only R may propose up to four non-empty checks; keep prior required commands, include checks after edits".into());
                }
                let epoch = self.version(id);
                let node = self.nodes.get_mut(id).ok_or("missing candidate")?;
                node.checks = checks;
                node.checked = 0;
                node.candidate = Some(Artifact {
                    node: id.into(),
                    epoch,
                    kind: "candidate".into(),
                    description: summary,
                    evidence_steps,
                });
                json!({"verification":"requested"})
            }
            Block { reason, .. } | Abandon { reason, .. } | Yield { reason, .. } => {
                let n = self.nodes.get_mut(id).ok_or("missing node")?;
                n.blocked = op == "block";
                n.feedback = reason;
                json!({"accepted":op})
            }
        };
        if ending {
            self.nodes.get_mut(id).ok_or("missing node")?.ending = true;
        }
        if !history.is_empty()
            && let Some(receipt) = result.as_object_mut()
        {
            receipt.insert("historical_evidence_steps".into(), json!(history));
        }
        self.receipts.insert(key, (digest, result.clone()));
        self.revision += 1;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(slots: usize) -> Run {
        Run::new(
            "test".into(),
            "parent".into(),
            "Add JSON output".into(),
            Limits {
                max_active: slots,
                ..Default::default()
            },
        )
        .unwrap()
    }
    fn observe(r: &mut Run, a: &Attempt) -> String {
        r.record(
            &a.id,
            a.generation,
            "inv",
            "read_file",
            "observed".into(),
            true,
        )
        .unwrap()
    }
    fn end(r: &mut Run, a: &Attempt, summary: String) {
        r.complete(&a.id, a.generation, true, summary).unwrap();
        r.tick();
    }
    fn verify(r: &mut Run, a: &Attempt, e: &str, checks: Value) {
        r.apply(
            &a.id,
            a.generation,
            "verify",
            "verify",
            json!({"summary":format!("answer-{}",a.id),"evidence_steps":[e],"checks":checks}),
        )
        .unwrap();
        end(r, a, String::new());
    }
    fn review(r: &mut Run, e: &str, num: usize) {
        let v = r.dispatch().unwrap();
        assert_eq!(v.role, "verifier");
        let items=(1..=num).map(|i|json!({"id":format!("K{i}"),"reason":"observed","passed":true,"evidence_steps":[e]})).collect::<Vec<_>>();
        end(r, &v, json!({"items":items}).to_string());
    }

    #[test]
    fn mail_survives_restart_and_cannot_bypass_dependencies_or_review() {
        let mut r = run(2);
        let root = r.dispatch().unwrap();
        let e = observe(&mut r, &root);
        r.apply(
            "R",
            root.generation,
            "split",
            "decompose",
            json!({"reason":"different files","evidence_steps":[e],"children":[
                {"local_id":"a","goal":"inspect API","acceptance":["path"]},
                {"local_id":"b","goal":"inspect tests","acceptance":["cases"]},
                {"local_id":"c","goal":"review design","acceptance":["verdict"],"depends_on":["a"]}
            ]}),
        )
        .unwrap();
        end(&mut r, &root, String::new());
        let a = r.dispatch().unwrap();
        let b = r.dispatch().unwrap();
        assert!(
            r.apply(
                &a.id,
                a.generation,
                "self",
                "send",
                json!({"target":a.id,"body":"bad"})
            )
            .is_err()
        );
        r.apply(
            &a.id,
            a.generation,
            "early",
            "wake",
            json!({"target":"N3","reason":"review"}),
        )
        .unwrap();
        let send = json!({"target":b.id,"body":"need coverage"});
        let receipt = r
            .apply(&a.id, a.generation, "msg", "send", send.clone())
            .unwrap();
        assert_eq!(
            r.apply(&a.id, a.generation, "msg", "send", send).unwrap(),
            receipt
        );
        let wait = json!({"reason":"synchronizing","seen_signal_seq":0,"timeout_s":60});
        assert!(
            r.apply(&b.id, b.generation, "wait", "wait", wait.clone())
                .is_err()
        );
        assert!(
            r.apply(
                &b.id,
                b.generation,
                "skip",
                "inbox",
                json!({"after_id":100})
            )
            .is_err()
        );
        r.apply(&a.id, a.generation, "wait", "wait", wait.clone())
            .unwrap();
        // A reply during slot release must not activate another generation early.
        r.apply(
            &b.id,
            b.generation,
            "wake",
            "wake",
            json!({"target":a.id,"reason":"ready"}),
        )
        .unwrap();
        assert!(r.dispatch().is_none());
        end(&mut r, &a, String::new());
        let mut r: Run = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        r.resume().unwrap();
        let a = r.dispatch().unwrap();
        let b = r.dispatch().unwrap();
        assert_eq!(a.id, "N1");
        assert_eq!(b.id, "N2");
        let inbox = r
            .apply(&b.id, b.generation, "read", "inbox", json!({}))
            .unwrap();
        assert_eq!(inbox.get("messages").unwrap().as_array().unwrap().len(), 1);
        assert_eq!(inbox.pointer("/messages/0/from"), Some(&json!("N1")));
        let stale = r.apply(&b.id, b.generation, "old", "wait", wait).unwrap();
        assert_eq!(stale.get("state"), Some(&json!("active")));
        assert!(
            r.apply(
                &b.id,
                b.generation,
                "fake",
                "verify",
                json!({"summary":"ok","evidence_steps":["E1"]})
            )
            .is_err()
        );
        let eb = observe(&mut r, &b);
        verify(&mut r, &b, &eb, json!([]));
        assert!(
            r.apply(
                &a.id,
                a.generation,
                "late",
                "send",
                json!({"target":"N2","body":"too late"})
            )
            .is_err()
        );
    }

    #[test]
    fn waiting_run_keeps_its_timer_without_occupying_a_slot() {
        let mut r = run(1);
        let a = r.dispatch().unwrap();
        r.apply(
            "R",
            a.generation,
            "wait",
            "wait",
            json!({"reason":"progress","seen_signal_seq":0,"timeout_s":60}),
        )
        .unwrap();
        end(&mut r, &a, String::new());
        assert_eq!(r.status, RunStatus::Running);
        assert!(r.next_wake().is_some() && r.dispatch().is_none());
        r.nodes.get_mut("R").unwrap().mail.wake_at = Some(0);
        r.tick();
        assert!(r.next_wake().is_none());
        let next = r.dispatch().unwrap();
        assert!(next.generation > a.generation && next.prompt.contains("timeout"));
    }

    #[test]
    fn dag_waits_for_verified_dependencies_and_root_review() {
        let mut r = run(2);
        let root = r.dispatch().unwrap();
        let e = observe(&mut r, &root);
        let mut args = json!({"reason":"split by file","evidence_steps":[e],"children":[
            {"local_id":"a","goal":"inspect output","acceptance":["fields"]},
            {"local_id":"b","goal":"inspect parser","acceptance":["args"]},
            {"local_id":"c","goal":"propose tests","acceptance":["privacy"],"depends_on":["a","b"]}
        ]});
        let mut broken = args.clone();
        broken["children"][0]["depends_on"] = json!(["c"]);
        assert!(r.apply("R", 1, "d", "decompose", broken).is_err());
        assert_eq!(r.nodes.len(), 1);
        let out = r.apply("R", 1, "d", "decompose", args.clone()).unwrap();
        assert_eq!(
            r.apply("R", 1, "d", "decompose", args.clone()).unwrap(),
            out
        );
        args["reason"] = json!("changed");
        assert!(r.apply("R", 1, "d", "decompose", args).is_err());
        assert!(r.dispatch().is_none());
        end(&mut r, &root, "finished".into());
        let a = r.dispatch().unwrap();
        let b = r.dispatch().unwrap();
        let ea = observe(&mut r, &a);
        let eb = observe(&mut r, &b);
        assert!(
            r.apply(
                &b.id,
                b.generation,
                "p",
                "publish",
                json!({"kind":"observed","description":"wrong","evidence_steps":[eb,ea]})
            )
            .unwrap_err()
            .contains("another node")
        );
        verify(&mut r, &a, &ea, json!([]));
        review(&mut r, &ea, 2);
        assert!(r.dispatch().is_none());
        verify(&mut r, &b, &eb, json!([]));
        review(&mut r, &eb, 2);
        let c = r.dispatch().unwrap();
        assert!(c.prompt.contains("answer-N1") && c.prompt.contains("answer-N2"));
        let ec = observe(&mut r, &c);
        verify(&mut r, &c, &ec, json!([]));
        review(&mut r, &ec, 2);
        assert!(!r.done("R"));
        let fresh = r.dispatch().unwrap();
        assert_eq!(fresh.id, "R");
        assert!(r.apply("R", 1, "d", "decompose", json!({})).is_err());
        verify(&mut r, &fresh, &e, json!([]));
        review(&mut r, &e, 1);
        assert_eq!(r.status, RunStatus::Succeeded);
        assert!(r.resume().is_err());
    }

    #[tokio::test]
    async fn isolated_dag_replays_only_dependencies_and_invalidates_premerge_evidence() {
        let repo = tempfile::tempdir().unwrap();
        git2::Repository::init(repo.path()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = super::super::Integration::open(dir.path(), repo.path(), false)
            .await
            .unwrap();
        let base = store.baseline().await.unwrap();
        let mut r = run(2);
        r.open_branch(base.clone(), false).unwrap();
        let root = r.dispatch().unwrap();
        let old = observe(&mut r, &root);
        r.apply(
            "R",
            root.generation,
            "split",
            "decompose",
            json!({
                "reason":"independent files","evidence_steps":[old],"children":[
                    {"local_id":"a","goal":"add parser","acceptance":["parses"]},
                    {"local_id":"b","goal":"add docs","acceptance":["documented"]},
                    {"local_id":"c","goal":"test parser","acceptance":["tested"],"depends_on":["a"]}
                ]
            }),
        )
        .unwrap();
        end(&mut r, &root, String::new());
        let a = r.dispatch().unwrap();
        let b = r.dispatch().unwrap();
        r.stage(&store, &a.id).await.unwrap();
        r.stage(&store, &b.id).await.unwrap();
        // Complete in reverse order. Even a verified sibling must stay out of C's input.
        for attempt in [&b, &a] {
            let tree = r.tip(&attempt.id).unwrap();
            assert_eq!(tree, base);
            let copy = store.checkout(&attempt.id, tree).await.unwrap();
            std::fs::write(copy.path().join(&attempt.id), "new\n").unwrap();
            r.advance(&attempt.id, store.capture(copy.path()).await.unwrap())
                .unwrap();
            let evidence = observe(&mut r, attempt);
            verify(&mut r, attempt, &evidence, json!([]));
            review(&mut r, &evidence, 2);
        }
        let c = r.dispatch().unwrap();
        r.stage(&store, &c.id).await.unwrap();
        assert_eq!(r.tip(&c.id), r.tip(&a.id));
        let copy = store.checkout(&c.id, r.tip(&c.id).unwrap()).await.unwrap();
        assert!(!copy.path().join(&b.id).exists());
        std::fs::write(copy.path().join(&a.id), "tested\n").unwrap();
        r.advance(&c.id, store.capture(copy.path()).await.unwrap())
            .unwrap();
        let evidence = observe(&mut r, &c);
        verify(&mut r, &c, &evidence, json!([]));
        review(&mut r, &evidence, 2);
        assert_eq!(r.tip("R").unwrap(), base);
        r.stage(&store, "R").await.unwrap();
        let merged = r.tip("R").unwrap().to_owned();
        let mut r: Run = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        r.resume().unwrap();
        r.open_branch(base, true).unwrap();
        let fresh = r.dispatch().unwrap();
        r.stage(&store, "R").await.unwrap();
        assert_eq!(r.tip("R").unwrap(), merged);
        let copy = store.checkout("R", &merged).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(copy.path().join(a.id)).unwrap(),
            "tested\n"
        );
        assert!(copy.path().join(b.id).exists());
        assert!(
            r.apply(
                "R",
                fresh.generation,
                "stale",
                "verify",
                json!({"summary":"done","evidence_steps":[old],"checks":["test -f N1"]})
            )
            .is_err()
        );
        let e = observe(&mut r, &fresh);
        assert!(
            r.apply(
                "R",
                fresh.generation,
                "skip",
                "verify",
                json!({"summary":"done","evidence_steps":[e]})
            )
            .is_err()
        );
        verify(&mut r, &fresh, &e, json!(["test -f N1"]));
        assert_eq!(r.dispatch().unwrap().role, "check");
    }

    #[test]
    fn single_slot_blocked_route_can_be_replaced() {
        let mut r = run(1);
        let root = r.dispatch().unwrap();
        let e = observe(&mut r, &root);
        let split = json!({"reason":"need details","evidence_steps":[e],"children":[{"local_id":"x","goal":"inspect first API","acceptance":["version"]}]});
        r.apply("R", 1, "d", "decompose", split.clone()).unwrap();
        end(&mut r, &root, String::new());
        let x = r.dispatch().unwrap();
        let ex = observe(&mut r, &x);
        r.apply(
            &x.id,
            x.generation,
            "block",
            "block",
            json!({"reason":"API missing","evidence_steps":[ex]}),
        )
        .unwrap();
        end(&mut r, &x, String::new());
        let retry = r.dispatch().unwrap();
        assert!(retry.prompt.contains("API missing"));
        let mut alternative = split;
        alternative["children"][0]["goal"] = json!("inspect fallback");
        r.apply("R", retry.generation, "d", "decompose", alternative)
            .unwrap();
        end(&mut r, &retry, String::new());
        assert!(r.dispatch().unwrap().prompt.contains("inspect fallback"));
    }

    #[test]
    fn mixed_evidence_keeps_history_out_of_current_results() {
        let mut r = run(1);
        let a = r.dispatch().unwrap();
        let old = observe(&mut r, &a);
        r.require_check();
        let failed = r
            .record("R", 1, "fail", "read_file", "missing".into(), false)
            .unwrap();
        let current = r
            .record("R", 1, "read", "read_file", "seen".into(), true)
            .unwrap();
        let submit =
            |refs: Value| json!({"summary":"done","evidence_steps":refs,"checks":["test"]});
        for (refs, reason) in [
            (json!([old]), "expired IDs"),
            (json!([old, failed]), "successful current"),
            (json!([current, "E999"]), "unknown ID E999"),
            (json!(["[GAD evidence E1] read_file"]), "bare ID"),
        ] {
            let error = r.apply("R", 1, "v", "verify", submit(refs)).unwrap_err();
            assert!(
                error.contains(reason) && error.contains(&current),
                "{error}"
            );
            assert!(r.nodes["R"].candidate.is_none());
        }
        let refs = json!([old, current]);
        let published = r
            .apply(
                "R",
                1,
                "p",
                "publish",
                json!({
                    "kind":"observed","description":"seen","evidence_steps":refs
                }),
            )
            .unwrap();
        assert_eq!(published["historical_evidence_steps"], json!([old]));
        assert_eq!(r.artifacts[0].evidence_steps, [current.clone()]);
        let args = submit(refs);
        let receipt = r.apply("R", 1, "v", "verify", args.clone()).unwrap();
        assert_eq!(receipt["historical_evidence_steps"], json!([old]));
        assert_eq!(r.apply("R", 1, "v", "verify", args).unwrap(), receipt);
        assert_eq!(
            r.nodes["R"].candidate.as_ref().unwrap().evidence_steps,
            [current]
        );
        r.resume().unwrap();
    }

    #[test]
    fn mandatory_check_must_have_a_real_foreground_result() {
        let mut r = run(1);
        let a = r.dispatch().unwrap();
        let old = observe(&mut r, &a);
        r.require_check();
        let current = r
            .record("R", 1, "edit", "write", "edited".into(), true)
            .unwrap();
        for args in [
            json!({"summary":"done","evidence_steps":[old],"checks":["test"]}),
            json!({"summary":"done","evidence_steps":[current]}),
        ] {
            assert!(r.apply("R", 1, "v", "verify", args).is_err());
        }
        verify(&mut r, &a, &current, json!(["test"]));
        let check = r.dispatch().unwrap();
        assert_eq!(check.command.as_deref(), Some("test"));
        end(&mut r, &check, "PASS".into());
        let repair = r.dispatch().unwrap();
        assert_eq!(repair.role, "worker");
        verify(&mut r, &repair, &current, json!(["test"]));
        let recheck = r.dispatch().unwrap();
        let tested = r
            .record(
                "R",
                recheck.generation,
                "test",
                "run_terminal_command",
                "exit=0".into(),
                true,
            )
            .unwrap();
        end(&mut r, &recheck, String::new());
        review(&mut r, &tested, 1);
        assert_eq!(r.status, RunStatus::Succeeded);
    }

    #[test]
    fn exhausted_truncations_drain_other_workers_before_pause_and_resume() {
        let mut r = run(2);
        let root = r.dispatch().unwrap();
        let e = observe(&mut r, &root);
        r.apply(
            "R",
            root.generation,
            "split",
            "decompose",
            json!({
                "reason":"independent", "evidence_steps":[e], "children":[
                    {"local_id":"a","goal":"inspect API","acceptance":["path"]},
                    {"local_id":"b","goal":"inspect tests","acceptance":["cases"]}
                ]
            }),
        )
        .unwrap();
        end(&mut r, &root, String::new());
        let mut a = r.dispatch().unwrap();
        let b = r.dispatch().unwrap();
        for _ in 0..MAX_TRUNCATION_RETRIES {
            r.truncated(&a.id, a.generation).unwrap();
            assert!(!r.tick());
            a = r.dispatch().unwrap();
            assert_eq!(a.id, "N1");
        }
        r.truncated(&a.id, a.generation).unwrap();
        assert!(!r.tick());
        assert!(r.dispatch().is_none());
        let e = observe(&mut r, &b);
        verify(&mut r, &b, &e, json!([]));
        review(&mut r, &e, 2);
        assert!(r.done("N2"));
        assert_eq!(r.status, RunStatus::Paused);
        assert!(r.reason.contains("N1"));
        r.resume().unwrap();
        assert_eq!(r.dispatch().unwrap().id, "N1");
    }

    #[test]
    fn checkpoints_fail_closed_and_unanswered_work_is_bounded() {
        let mut r = run(1);
        let a = r.dispatch().unwrap();
        r.complete("R", a.generation, false, "transport".into())
            .unwrap();
        assert_eq!(r.status, RunStatus::Paused);
        let mut invalid = r.clone();
        invalid.nodes.get_mut("R").unwrap().deps.push("R".into());
        assert!(invalid.resume().is_err());
        let mut invalid = r.clone();
        invalid.nodes.insert(
            "../private".into(),
            Node::new("bad".into(), vec![], vec![], 1),
        );
        assert!(invalid.resume().is_err());
        r.resume().unwrap();
        for _ in 0..2 {
            let attempt = r.dispatch().unwrap();
            end(&mut r, &attempt, "no control action".into());
        }
        assert_eq!(r.status, RunStatus::Partial);
    }

    #[test]
    fn natural_exit_bad_citations_and_cold_recovery_never_verify() {
        let mut r = run(1);
        let first = r.dispatch().unwrap();
        end(&mut r, &first, "I am done".into());
        assert!(!r.done("R"));
        let worker = r.dispatch().unwrap();
        let e = observe(&mut r, &worker);
        verify(&mut r, &worker, &e, json!([]));
        review(&mut r, "fake", 1);
        let repair = r.dispatch().unwrap();
        assert_eq!(repair.role, "worker");
        verify(&mut r, &repair, &e, json!([]));
        let old = r.dispatch().unwrap();
        let mut r: Run = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        r.invalidate("files changed".into());
        r.resume().unwrap();
        let active = r.dispatch().unwrap();
        end(&mut r, &old, String::new());
        assert!(r.dispatch().is_none());
        assert_eq!(active.role, "worker");
        assert!(!active.prompt.contains("observed"));
        r.limits.max_attempts = r.attempts;
        end(&mut r, &active, String::new());
        assert_eq!(r.status, RunStatus::Partial);
    }
}
