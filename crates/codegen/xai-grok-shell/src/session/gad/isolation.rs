//! An immutable input and a private output per node. Only the driver advances tips.
use super::{Integration, Run};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Branch {
    base: String,
    pub(super) tip: String,
    version: u64,
    merged: usize,
}

impl Branch {
    fn new(tree: String) -> Self {
        Self {
            base: tree.clone(),
            tip: tree,
            version: 0,
            merged: 0,
        }
    }
}

impl Run {
    fn branch(&self, id: &str) -> Result<&Branch, String> {
        self.nodes
            .get(id)
            .and_then(|n| n.branch.as_ref())
            .ok_or_else(|| format!("Missing isolated input for {id}"))
    }

    pub(super) fn tip(&self, id: &str) -> Result<&str, String> {
        Ok(&self.branch(id)?.tip)
    }

    pub(super) fn version(&self, id: &str) -> u64 {
        self.nodes
            .get(id)
            .and_then(|n| n.branch.as_ref())
            .map_or(self.epoch, |b| b.version)
    }

    pub(super) fn open_branch(&mut self, baseline: String, resume: bool) -> Result<(), String> {
        if !resume {
            self.nodes.get_mut("R").ok_or("Missing root")?.branch = Some(Branch::new(baseline));
            self.needs_check = true;
        } else if self.branch("R")?.base != baseline
            || !self.needs_check
            || self.nodes.values().any(|n| match &n.branch {
                None => n.generation != 0,
                Some(b) => {
                    b.version > self.revision
                        || b.merged > n.routes.len()
                        || n.candidate
                            .iter()
                            .chain(&n.verified)
                            .any(|a| a.epoch != b.version)
                }
            })
        {
            return Err("Invalid isolated GAD checkpoint".into());
        }
        Ok(())
    }

    pub(super) fn advance(&mut self, id: &str, tree: String) -> Result<(), String> {
        let branch = self
            .nodes
            .get_mut(id)
            .and_then(|n| n.branch.as_mut())
            .ok_or("Missing branch")?;
        if branch.tip != tree {
            self.revision += 1;
            branch.tip = tree;
            branch.version = self.revision;
        }
        Ok(())
    }

    // Only sibling dependencies need replay. Ancestor dependencies are already
    // included in the parent's frozen tree. Each patch excludes its own inputs.
    async fn compose(
        &self,
        store: &Integration,
        parent: &str,
        inputs: &[String],
    ) -> Result<String, String> {
        let siblings = &self
            .nodes
            .get(parent)
            .and_then(|n| n.routes.last())
            .ok_or("Missing route")?
            .children;
        let mut tree = self.tip(parent)?.to_owned();
        let mut pending = inputs.iter().collect::<Vec<_>>();
        let mut order = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !siblings.contains(id) {
                continue;
            }
            let index = id
                .strip_prefix('N')
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or("Invalid child ID")?;
            if order.insert((index, id)) {
                let child = self.nodes.get(id).ok_or("Missing child")?;
                if child.verified.is_none() {
                    return Err(format!("Unverified dependency {id}"));
                }
                pending.extend(child.deps.iter());
            }
        }
        // propose_route assigns numeric IDs in topological order.
        for (_, id) in order {
            let b = self.branch(id)?;
            if b.base != b.tip {
                tree = store.merge(id, &b.base, &tree, &b.tip).await?;
            }
        }
        Ok(tree)
    }

    pub(super) async fn stage(&mut self, store: &Integration, id: &str) -> Result<(), String> {
        let node = self.nodes.get(id).ok_or("Missing isolated node")?;
        if let Some(b) = &node.branch {
            if let Some(route) = node.routes.last()
                && b.merged < node.routes.len()
                && !self.failed(route)
            {
                let count = node.routes.len();
                let tree = self.compose(store, id, &route.children).await?;
                // Publish once, only after every sibling merged successfully.
                self.advance(id, tree)?;
                self.nodes
                    .get_mut(id)
                    .and_then(|n| n.branch.as_mut())
                    .ok_or("Missing branch")?
                    .merged = count;
            }
        } else {
            let parent = self
                .nodes
                .iter()
                .find(|(_, n)| {
                    n.routes
                        .last()
                        .is_some_and(|r| r.children.iter().any(|c| c == id))
                })
                .ok_or("Missing isolated parent")?
                .0;
            let tree = self.compose(store, parent, &node.deps).await?;
            self.nodes.get_mut(id).ok_or("Missing child")?.branch = Some(Branch::new(tree));
        }
        Ok(())
    }
}

// Keep the existing terminal approval and evidence pipeline. Shell commands
// receive a disposable checkout and no filesystem write access outside it.
pub(in crate::session) fn check_command(root: &Path, command: &str) -> Result<String, String> {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let dir = quote(root.to_str().ok_or("Non UTF-8 GAD checkout")?);
    let cmd = quote(command);
    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        Ok(format!(
            r#"cd {dir} && /usr/bin/sandbox-exec -D ROOT={dir} -p '(version 1)(allow default)(deny file-write*)(allow file-write* (subpath (param "ROOT")) (literal "/dev/null"))' /bin/sh -c {cmd}"#
        ))
    } else if cfg!(target_os = "linux") && Path::new("/usr/bin/bwrap").is_file() {
        Ok(format!(
            "cd {dir} && /usr/bin/bwrap --die-with-parent --unshare-pid --ro-bind / / --dev /dev --proc /proc --bind {dir} {dir} --chdir {dir} /bin/sh -c {cmd}"
        ))
    } else {
        Err("Isolated checks require macOS sandbox-exec or Linux /usr/bin/bwrap".into())
    }
}
