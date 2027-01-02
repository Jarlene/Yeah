//! A private Git object store and isolated member directories. No Git command,
//! checkout filters, hooks, or project code run during integration.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use git2::{Diff, DiffFormat, DiffOptions, Index, IndexEntry, IndexTime, Oid, Repository};
use serde::{Deserialize, Serialize};

use crate::session::storage::write_bytes_atomic;
use crate::session::workflow::store::read_bounded_nofollow;

#[derive(Clone, Debug)]
pub(crate) struct Integration {
    root: PathBuf,
    repo: PathBuf,
    inputs: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    repo: PathBuf,
    head: Option<String>,
    baseline: String,
    current: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    untracked_inputs: Vec<PathBuf>,
    // The exact tree this member last received or published. Publishing again
    // must not undo edits from peers which it has not seen.
    members: BTreeMap<String, String>,
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("{err:#}"))
}

impl Integration {
    pub(crate) async fn open(root: &Path, repo: &Path, resume: bool) -> Result<Self, String> {
        Self::open_with_inputs(root, repo, resume, Vec::new()).await
    }

    pub(crate) async fn open_with_inputs(
        root: &Path,
        repo: &Path,
        resume: bool,
        inputs: Vec<PathBuf>,
    ) -> Result<Self, String> {
        let root = root.to_owned();
        let repo = repo.to_owned();
        blocking(move || {
            let this = Self {
                root: dunce::canonicalize(root)?.join("integration"),
                repo: dunce::canonicalize(repo)?,
                inputs,
            };
            ensure!(
                !this.root.starts_with(&this.repo) && !this.repo.starts_with(&this.root),
                "SMAT isolation requires private storage outside the repository"
            );
            if resume {
                let (store, manifest) = this.load()?;
                this.check_baseline(&store, &manifest)?;
            } else {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(&this.root)?;
                let mut opts = git2::RepositoryInitOptions::new();
                opts.bare(true).no_reinit(true).external_template(false);
                let store = Repository::init_opts(this.root.join("objects.git"), &opts)?;
                let (head, baseline, untracked_inputs) =
                    snapshot_repo(&store, &this.repo, &this.inputs)?;
                this.save(&Manifest {
                    repo: this.repo.clone(),
                    head,
                    current: baseline.clone(),
                    baseline,
                    untracked_inputs,
                    members: BTreeMap::new(),
                })?;
            }
            Ok(this)
        })
        .await
    }

    fn load(&self) -> Result<(Repository, Manifest)> {
        let path = self.root.join("objects.git");
        ensure!(
            dunce::canonicalize(&path)? == path,
            "unsafe SMAT object store"
        );
        let store = Repository::open_bare(path)?;
        let manifest: Manifest = serde_json::from_slice(&read_bounded_nofollow(
            &self.root.join("manifest.json"),
            1024 * 1024,
        )?)?;
        ensure!(manifest.repo == self.repo, "SMAT repository mismatch");
        store.find_tree(Oid::from_str(&manifest.current)?)?;
        Ok((store, manifest))
    }

    fn save(&self, manifest: &Manifest) -> Result<()> {
        write_bytes_atomic(
            &self.root.join("manifest.json"),
            &serde_json::to_vec(manifest)?,
        )?;
        Ok(())
    }

    fn check_baseline(&self, store: &Repository, manifest: &Manifest) -> Result<()> {
        let (head, baseline, untracked_inputs) = snapshot_repo(store, &self.repo, &self.inputs)?;
        ensure!(
            head == manifest.head
                && baseline == manifest.baseline
                && untracked_inputs == manifest.untracked_inputs,
            "repository changed since SMAT started; candidate retained for manual integration"
        );
        Ok(())
    }

    fn validate_key(id: &str) -> Result<()> {
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid SMAT member ID"
        );
        Ok(())
    }

    fn member_dir(&self, id: &str) -> Result<PathBuf> {
        Self::validate_key(id)?;
        Ok(self.root.join(format!("member-{id}")))
    }

    // GAD persists immutable tree IDs in its graph. These operations never
    // advance the SMAT cursor or record disposable attempts as team members.
    pub(crate) async fn baseline(&self) -> Result<String, String> {
        let this = self.clone();
        blocking(move || Ok(this.load()?.1.baseline)).await
    }

    pub(crate) async fn checkout(
        &self,
        key: &str,
        tree: &str,
    ) -> Result<tempfile::TempDir, String> {
        let this = self.clone();
        let key = key.to_owned();
        let tree = tree.to_owned();
        blocking(move || {
            Self::validate_key(&key)?;
            let (store, _) = this.load()?;
            let dir = tempfile::Builder::new()
                .prefix(&format!("gad-{key}-"))
                .tempdir_in(&this.root)?;
            materialize(&store, &tree, dir.path())?;
            Ok(dir)
        })
        .await
    }

    pub(crate) async fn capture(&self, dir: &Path) -> Result<String, String> {
        let this = self.clone();
        let dir = dir.to_owned();
        blocking(move || {
            ensure!(
                dir.parent() == Some(this.root.as_path())
                    && dir
                        .file_name()
                        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"gad-")),
                "invalid GAD workspace"
            );
            let (store, _) = this.load()?;
            Ok(capture_tree(&store, &dir, "GAD")?.to_string())
        })
        .await
    }

    pub(crate) async fn merge(
        &self,
        key: &str,
        base: &str,
        current: &str,
        proposed: &str,
    ) -> Result<String, String> {
        let this = self.clone();
        let key = key.to_owned();
        let (base, current, proposed) = (base.to_owned(), current.to_owned(), proposed.to_owned());
        blocking(move || {
            Self::validate_key(&key)?;
            let (store, manifest) = this.load()?;
            let base = store.find_tree(Oid::from_str(&base)?)?;
            let current = store.find_tree(Oid::from_str(&current)?)?;
            let proposed = store.find_tree(Oid::from_str(&proposed)?)?;
            if proposed.id() == base.id() {
                return Ok(current.id().to_string());
            }
            let patch = this.root.join(format!("node-{key}.patch"));
            write_bytes_atomic(
                &patch,
                &checked_patch(&store, &base, &proposed, None, &manifest.untracked_inputs)?,
            )?;
            let merged = merge_trees(&store, &base, &current, &proposed, |paths| {
                Ok(format!(
                    "GAD merge conflict in {paths}; patch retained at {}",
                    patch.display()
                ))
            })?;
            let baseline = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
            checked_patch(
                &store,
                &baseline,
                &store.find_tree(merged)?,
                Some(&this.repo),
                &manifest.untracked_inputs,
            )
            .with_context(|| format!("GAD patch retained at {}", patch.display()))?;
            Ok(merged.to_string())
        })
        .await
    }

    pub(crate) async fn finish_tree(&self, tree: &str) -> Result<PathBuf, String> {
        let this = self.clone();
        let tree = tree.to_owned();
        blocking(move || {
            let (store, manifest) = this.load()?;
            this.check_baseline(&store, &manifest)?;
            this.export(&store, &manifest, &tree)
        })
        .await
    }

    /// Called serially by the run owner, like integrate and finish.
    pub(crate) async fn workspace(&self, member_id: &str) -> Result<PathBuf, String> {
        let this = self.clone();
        let id = member_id.to_owned();
        blocking(move || {
            let dir = this.member_dir(&id)?;
            let (store, mut manifest) = this.load()?;
            if manifest.members.contains_key(&id) {
                ensure!(
                    dunce::canonicalize(&dir)? == dir && dir.is_dir(),
                    "lost SMAT workspace"
                );
                return Ok(dir);
            }
            // A crash while populating the member must never leave a partial
            // tree that looks like the member deleted the missing files.
            let staging = tempfile::tempdir_in(&this.root)?;
            materialize(&store, &manifest.current, staging.path())?;
            ensure!(!dir.try_exists()?, "unresolved SMAT workspace for {id}");
            fs::rename(staging.path(), &dir)?;
            manifest.members.insert(id, manifest.current.clone());
            this.save(&manifest)?;
            Ok(dir)
        })
        .await
    }

    pub(crate) async fn integrate(&self, member_id: &str) -> Result<String, String> {
        let this = self.clone();
        let id = member_id.to_owned();
        blocking(move || {
            let dir = this.member_dir(&id)?;
            let (store, mut manifest) = this.load()?;
            let parent = manifest.members.get(&id).context("unknown SMAT member")?;
            let base = store.find_tree(Oid::from_str(parent)?)?;
            let current = store.find_tree(Oid::from_str(&manifest.current)?)?;
            let proposed = store.find_tree(capture_tree(&store, &dir, "SMAT")?)?;
            if proposed.id() == base.id() {
                return Ok(format!("No new changes from {id}"));
            }
            let merged = merge_trees(&store, &base, &current, &proposed, |paths| {
                let patch = this.root.join(format!("conflict-{id}.patch"));
                write_bytes_atomic(
                    &patch,
                    &checked_patch(&store, &base, &proposed, None, &manifest.untracked_inputs)?,
                )?;
                Ok(format!(
                    "SMAT merge conflict in {paths}; preserved {} and {}",
                    dir.display(),
                    patch.display()
                ))
            })?;
            let tree = store.find_tree(merged)?;
            let baseline = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
            checked_patch(
                &store,
                &baseline,
                &tree,
                Some(&this.repo),
                &manifest.untracked_inputs,
            )?;
            manifest.current = tree.id().to_string();
            manifest
                .members
                .insert(id.clone(), proposed.id().to_string());
            this.save(&manifest)?;
            Ok(format!("Integrated {id} into {}", manifest.current))
        })
        .await
    }

    pub(crate) async fn finish(&self) -> Result<PathBuf, String> {
        let this = self.clone();
        blocking(move || {
            let (store, manifest) = this.load()?;
            this.export(&store, &manifest, &manifest.current)
        })
        .await
    }

    /// The host holds the run lock and checks the user's write permissions.
    /// A preview may have been edited or tested. Never copy it into the worktree.
    pub(crate) async fn deliver(
        root: &Path,
        repo: &Path,
        apply: bool,
    ) -> Result<(String, Option<tempfile::TempDir>), String> {
        let this = Self::open(root, repo, true).await?;
        blocking(move || {
            let (store, manifest) = this.load()?;
            let base = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
            let tip = store.find_tree(Oid::from_str(&manifest.current)?)?;
            let patch = this.root.join("candidate.patch");
            let bytes = checked_patch(&store, &base, &tip, Some(&this.repo), &[])?;
            ensure!(
                !bytes.is_empty() && read_bounded_nofollow(&patch, bytes.len() as u64)? == bytes,
                "candidate.patch does not match the integrated tree"
            );
            let diff = Diff::from_buffer(&bytes)?;
            let mut added = Vec::new();
            let mut files = Vec::new();
            for delta in diff.deltas() {
                let file = delta.new_file();
                let path = file.path().context("missing candidate path")?;
                ensure!(allowed(path), "unsafe delivery path");
                if delta.status() == git2::Delta::Added {
                    added.push(path.to_owned());
                }
                files.push(format!("{:?} {path:?}", delta.status()));
            }
            let mut report = format!(
                "SMAT {} → {} · {}\n{}",
                base.id(),
                tip.id(),
                patch.display(),
                files.join("\n")
            );
            // checked_patch replays the diff against the private baseline. Check
            // that the resulting tree also survives an actual filesystem round trip.
            let preview = tempfile::Builder::new()
                .prefix("verify-")
                .tempdir_in(&this.root)?;
            materialize(&store, &manifest.current, preview.path())?;
            ensure!(
                capture_tree(&store, preview.path(), "SMAT")? == tip.id(),
                "candidate files differ from the integrated tree"
            );
            if !apply {
                report.push_str("\nVerified candidate · working tree unchanged");
                return Ok((report, Some(preview)));
            }

            // Save recovery data before the first user file can change. The
            // baseline includes any uncommitted edits present at launch.
            let reverse = this.root.join("reverse.patch");
            write_bytes_atomic(&reverse, &checked_patch(&store, &tip, &base, None, &[])?)?;
            this.check_baseline(&store, &manifest)?;
            let source = Repository::open(&this.repo)?;
            let target = git2::ApplyLocation::WorkDir;
            source.apply(&diff, target, Some(git2::ApplyOptions::new().check(true)))?;
            // The Git index and apply check do not cover untracked additions
            // that appeared while materializing the test copy.
            for path in &added {
                check_addition(&this.repo, path)?;
            }
            let recover = || {
                format!(
                    "Inspect the worktree for partial changes before using {}",
                    reverse.display()
                )
            };
            source.apply(&diff, target, None).with_context(recover)?;
            let (_, applied, _) =
                snapshot_repo(&store, &this.repo, &added).with_context(recover)?;
            ensure!(
                applied == manifest.current,
                "Applied files differ. {}",
                recover()
            );
            report.push_str(&format!(
                "\nApplied and checked · Git index unchanged · reverse patch: {}",
                reverse.display()
            ));
            Ok((report, None))
        })
        .await
    }

    fn export(&self, store: &Repository, manifest: &Manifest, tree: &str) -> Result<PathBuf> {
        let base = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
        let current = store.find_tree(Oid::from_str(tree)?)?;
        let patch = checked_patch(
            store,
            &base,
            &current,
            Some(&self.repo),
            &manifest.untracked_inputs,
        )?;
        ensure!(!patch.is_empty(), "No candidate changes to deliver");
        let path = self.root.join("candidate.patch");
        write_bytes_atomic(&path, &patch)?;
        self.check_baseline(store, manifest)
            .with_context(|| format!("check baseline before using {}", path.display()))?;
        Ok(path)
    }
}

fn materialize(store: &Repository, tree: &str, dir: &Path) -> Result<()> {
    let mut index = Index::new()?;
    index.read_tree(&store.find_tree(Oid::from_str(tree)?)?)?;
    for entry in index.iter() {
        let relative = Path::new(std::str::from_utf8(&entry.path)?);
        ensure!(
            allowed(relative) && matches!(entry.mode, 0o100644 | 0o100755),
            "unsafe tree entry"
        );
        let file = dir.join(relative);
        fs::create_dir_all(file.parent().context("missing member directory")?)?;
        let mut output = fs::File::create_new(&file)?;
        output.write_all(store.find_blob(entry.id)?.content())?;
        #[cfg(unix)]
        if entry.mode == 0o100755 {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

fn capture_tree(store: &Repository, dir: &Path, kind: &str) -> Result<Oid> {
    ensure!(
        dunce::canonicalize(dir)? == dir && dir.is_dir(),
        "lost {kind} workspace"
    );
    let mut index = Index::new()?;
    for entry in walkdir::WalkDir::new(dir).min_depth(1) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(dir)?;
        ensure!(
            allowed(relative),
            "protected path in candidate: {}",
            relative.display()
        );
        if !entry.file_type().is_dir() {
            add_file(store, &mut index, dir, relative)?;
        }
    }
    Ok(index.write_tree_to(store)?)
}

fn merge_trees(
    store: &Repository,
    base: &git2::Tree<'_>,
    current: &git2::Tree<'_>,
    proposed: &git2::Tree<'_>,
    conflict_message: impl FnOnce(&str) -> Result<String>,
) -> Result<Oid> {
    let mut merged = store.merge_trees(base, current, proposed, None)?;
    if merged.has_conflicts() {
        let mut paths = Vec::new();
        for conflict in merged.conflicts()?.take(10) {
            let conflict = conflict?;
            if let Some(file) = conflict.their.or(conflict.our).or(conflict.ancestor) {
                paths.push(String::from_utf8_lossy(&file.path).into_owned());
            }
        }
        anyhow::bail!("{}", conflict_message(&paths.join(", "))?);
    }
    Ok(merged.write_tree_to(store)?)
}

fn allowed(path: &Path) -> bool {
    path.components().all(|part| {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        !matches!(
            name.as_str(),
            ".git"
                | ".grok"
                | ".omx"
                | ".aws"
                | ".ssh"
                | ".env"
                | ".netrc"
                | ".npmrc"
                | "id_rsa"
                | "id_ed25519"
        ) && !name.starts_with(".env.")
            && !name.ends_with(".pem")
            && !name.ends_with(".key")
            && !name.contains(['\\', ':'])
    })
}

fn snapshot_repo(
    store: &Repository,
    path: &Path,
    inputs: &[PathBuf],
) -> Result<(Option<String>, String, Vec<PathBuf>)> {
    let source = Repository::open(path).context("SMAT requires a Git working tree")?;
    ensure!(
        dunce::canonicalize(source.workdir().context("bare repository")?)? == path,
        "SMAT requires the repository root"
    );
    let head = match source.head() {
        Ok(reference) => Some(reference.peel_to_commit()?.id().to_string()),
        Err(err) if err.code() == git2::ErrorCode::UnbornBranch => None,
        Err(err) => return Err(err.into()),
    };
    let tracked = source.index()?;
    ensure!(
        !tracked.has_conflicts(),
        "resolve Git index conflicts before using SMAT"
    );
    let mut index = Index::new()?;
    for entry in tracked.iter() {
        let relative = Path::new(std::str::from_utf8(&entry.path)?);
        if !allowed(relative) || !matches!(entry.mode, 0o100644 | 0o100755) {
            continue;
        }
        if path.join(relative).try_exists()? {
            add_file(store, &mut index, path, relative)?;
        }
    }
    // Only explicitly named regular files may supplement the tracked tree.
    // Recompute their tracking status on resume and before export.
    let mut untracked = Vec::new();
    for input in inputs {
        let relative = input.strip_prefix(".").unwrap_or(input);
        ensure!(
            allowed(relative)
                && !relative.as_os_str().is_empty()
                && !relative.as_os_str().as_encoded_bytes().contains(&0),
            "protected GAD input: {}",
            input.display()
        );
        if index.get_path(relative, 0).is_some() {
            continue;
        }
        ensure!(
            tracked.get_path(relative, 0).is_none(),
            "unsupported GAD input: {}",
            input.display()
        );
        add_file(store, &mut index, path, relative)?;
        untracked.push(relative.to_owned());
    }
    untracked.sort();
    Ok((head, index.write_tree_to(store)?.to_string(), untracked))
}

fn add_file(store: &Repository, index: &mut Index, root: &Path, relative: &Path) -> Result<()> {
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file() && dunce::canonicalize(&path)? == path,
        "unsafe candidate path: {}",
        relative.display()
    );
    let bytes = read_bounded_nofollow(&path, 32 * 1024 * 1024)?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    index.add(&IndexEntry {
        id: store.blob(&bytes)?,
        path: relative
            .to_str()
            .context("non-UTF-8 path")?
            .replace('\\', "/")
            .into_bytes(),
        mode: if executable { 0o100755 } else { 0o100644 },
        file_size: bytes.len() as u32,
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        uid: 0,
        gid: 0,
        flags: 0,
        flags_extended: 0,
    })?;
    Ok(())
}

/// Reparse and apply the exported patch to the exact input tree before
/// promoting the candidate, so an incomplete patch never advances the tip.
fn checked_patch(
    store: &Repository,
    base: &git2::Tree<'_>,
    tip: &git2::Tree<'_>,
    source: Option<&Path>,
    untracked_inputs: &[PathBuf],
) -> Result<Vec<u8>> {
    if base.id() == tip.id() {
        return Ok(Vec::new());
    }
    let mut opts = DiffOptions::new();
    opts.show_binary(true);
    let diff = store.diff_tree_to_tree(Some(base), Some(tip), Some(&mut opts))?;
    for delta in diff.deltas() {
        // No rename detection: removal, replacement and mode changes all
        // name the original input on the old side of the diff.
        if let Some(path) = delta.old_file().path() {
            ensure!(
                !untracked_inputs.iter().any(|p| p == path),
                "untracked GAD input is read-only: {}",
                path.display()
            );
        }
        let Some(source) = source.filter(|_| delta.status() == git2::Delta::Added) else {
            continue;
        };
        let relative = delta.new_file().path().context("missing candidate path")?;
        check_addition(source, relative)?;
    }
    let mut patch = Vec::new();
    diff.print(DiffFormat::Patch, |_, _, line| {
        if matches!(line.origin(), '+' | '-' | ' ') {
            patch.push(line.origin() as u8);
        }
        patch.extend_from_slice(line.content());
        true
    })?;
    let parsed = Diff::from_buffer(&patch)?;
    let mut checked = store.apply_to_tree(base, &parsed, None)?;
    ensure!(
        checked.write_tree_to(store)? == tip.id(),
        "SMAT patch failed its round trip"
    );
    Ok(patch)
}

fn check_addition(source: &Path, relative: &Path) -> Result<()> {
    let target = source.join(relative);
    for parent in target.ancestors().skip(1).take_while(|p| *p != source) {
        match fs::symlink_metadata(parent) {
            Ok(m) => ensure!(
                m.is_dir(),
                "unsafe candidate ancestor: {}",
                parent.display()
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    ensure!(
        matches!(fs::symlink_metadata(&target), Err(err) if err.kind() == std::io::ErrorKind::NotFound),
        "candidate collides with an existing path: {}",
        relative.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let git = Repository::init(repo.path()).unwrap();
        let mut index = git.index().unwrap();
        for (name, contents) in [("code", "original\n"), (".env", "secret\n")] {
            fs::write(repo.path().join(name), contents).unwrap();
            index.add_path(Path::new(name)).unwrap();
        }
        index.write().unwrap();
        fs::write(repo.path().join("code"), "user edit\n").unwrap();
        fs::write(repo.path().join("private"), "untracked\n").unwrap();
        repo
    }

    #[tokio::test]
    async fn gad_named_untracked_inputs_are_visible_but_never_patch_targets() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let spec = repo.path().join("req.md");
        fs::write(&spec, "requirements\n").unwrap();
        let open = |resume| {
            Integration::open_with_inputs(
                run.path(),
                repo.path(),
                resume,
                vec!["./req.md".into(), "code".into()],
            )
        };
        let git = open(false).await.unwrap();
        let base = git.baseline().await.unwrap();
        let dir = git.checkout("R", &base).await.unwrap();
        let input = dir.path().join("req.md");
        assert_eq!(fs::read_to_string(&input).unwrap(), "requirements\n");
        assert!(!dir.path().join("private").exists());
        fs::write(dir.path().join("code"), "change\n").unwrap();
        let candidate = git.capture(dir.path()).await.unwrap();
        let resumed = open(true).await.unwrap();
        let patch = fs::read_to_string(resumed.finish_tree(&candidate).await.unwrap()).unwrap();
        assert!(patch.contains("+change") && !patch.contains("req.md"));
        fs::write(&input, "rewrite\n").unwrap();
        let bad = git.capture(dir.path()).await.unwrap();
        assert!(
            git.merge("N1", &base, &base, &bad)
                .await
                .unwrap_err()
                .contains("read-only")
        );
        assert!(
            git.finish_tree(&bad)
                .await
                .unwrap_err()
                .contains("read-only")
        );
        fs::remove_file(&input).unwrap();
        let deleted = git.capture(dir.path()).await.unwrap();
        assert!(
            git.finish_tree(&deleted)
                .await
                .unwrap_err()
                .contains("read-only")
        );
        assert_eq!(fs::read_to_string(&spec).unwrap(), "requirements\n");
        fs::write(&spec, "new input\n").unwrap();
        assert!(open(true).await.is_err());
        assert!(git.finish_tree(&candidate).await.is_err());
        for invalid in ["../escape", ".env"] {
            let private = tempfile::tempdir().unwrap();
            assert!(
                Integration::open_with_inputs(
                    private.path(),
                    repo.path(),
                    false,
                    vec![invalid.into()]
                )
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn gad_immutable_trees_merge_without_publishing_to_smat_or_user() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let git = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        let base = git.baseline().await.unwrap();
        let (a, b) = tokio::join!(git.checkout("A", &base), git.checkout("B", &base));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(!a.path().join(".env").exists());
        assert!(!a.path().join("private").exists());
        fs::write(a.path().join("code"), "first\n").unwrap();
        fs::write(b.path().join("test"), "second\n").unwrap();
        let first = git.capture(a.path()).await.unwrap();
        let second = git.capture(b.path()).await.unwrap();
        let merged = git.merge("B", &base, &first, &second).await.unwrap();
        assert!(git.root.join("node-B.patch").is_file());
        let checkout = git.checkout("B", &merged).await.unwrap();
        assert_ne!(checkout.path(), b.path());
        assert_eq!(
            fs::read_to_string(checkout.path().join("code")).unwrap(),
            "first\n"
        );
        assert_eq!(
            fs::read_to_string(checkout.path().join("test")).unwrap(),
            "second\n"
        );
        assert_eq!(git.capture(checkout.path()).await.unwrap(), merged);
        assert!(git.finish().await.is_err());
        let patch = fs::read_to_string(git.finish_tree(&merged).await.unwrap()).unwrap();
        assert!(
            patch.contains("-user edit") && patch.contains("+first") && patch.contains("+second")
        );
        assert!(!repo.path().join("test").exists());
        assert_eq!(
            fs::read_to_string(repo.path().join("code")).unwrap(),
            "user edit\n"
        );
        fs::write(b.path().join("code"), "conflicting\n").unwrap();
        let conflict = git.capture(b.path()).await.unwrap();
        let error = git.merge("C", &base, &merged, &conflict).await.unwrap_err();
        assert!(
            error.contains("merge conflict") && error.contains("node-C.patch"),
            "{error}"
        );
        assert!(git.root.join("node-C.patch").is_file());
        fs::write(repo.path().join("code"), "another edit\n").unwrap();
        assert!(
            git.finish_tree(&merged)
                .await
                .unwrap_err()
                .contains("changed")
        );
    }

    #[tokio::test]
    async fn gad_private_trees_reject_unsafe_paths_and_untracked_collisions() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let git = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        let base = git.baseline().await.unwrap();
        assert!(git.checkout("../escape", &base).await.is_err());
        assert!(git.capture(repo.path()).await.is_err());
        let dir = git.checkout("A", &base).await.unwrap();
        fs::write(dir.path().join("private"), "candidate\n").unwrap();
        let tip = git.capture(dir.path()).await.unwrap();
        assert!(git.merge("../escape", &base, &base, &tip).await.is_err());
        assert!(
            git.merge("A", &base, &base, &tip)
                .await
                .unwrap_err()
                .contains("collides")
        );
        assert!(git.root.join("node-A.patch").is_file());
        assert!(
            git.finish_tree(&tip)
                .await
                .unwrap_err()
                .contains("collides")
        );
        fs::write(dir.path().join(".env"), "forbidden").unwrap();
        assert!(git.capture(dir.path()).await.is_err());
        assert_eq!(
            fs::read_to_string(repo.path().join("private")).unwrap(),
            "untracked\n"
        );
    }

    #[tokio::test]
    async fn smat_private_trees_preserve_dirty_input_and_merge_across_restart() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let host = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        let first = host.workspace("A").await.unwrap();
        let second = host.workspace("B").await.unwrap();
        let conflict = host.workspace("C").await.unwrap();
        assert!(!first.join(".git").exists());
        assert!(!first.join("private").exists());
        assert!(!first.join(".env").exists());
        assert_eq!(
            fs::read_to_string(first.join("code")).unwrap(),
            "user edit\n"
        );
        fs::write(first.join("code"), "user edit\nchange A\n").unwrap();
        fs::write(second.join("added"), "from B\n").unwrap();
        fs::write(conflict.join("code"), "user edit\nchange C\n").unwrap();
        host.integrate("A").await.unwrap();
        let resumed = Integration::open(run.path(), repo.path(), true)
            .await
            .unwrap();
        assert_eq!(resumed.workspace("B").await.unwrap(), second);
        resumed.integrate("B").await.unwrap();
        resumed.integrate("A").await.unwrap();
        assert!(
            resumed
                .integrate("C")
                .await
                .unwrap_err()
                .contains("conflict")
        );
        assert!(conflict.join("code").is_file());
        let patch = fs::read_to_string(resumed.finish().await.unwrap()).unwrap();
        assert!(patch.contains("+change A") && patch.contains("+from B"));
        assert!(!patch.contains("change C") && !patch.contains("original"));
        assert!(!repo.path().join("added").exists());
        assert_eq!(
            fs::read_to_string(repo.path().join("code")).unwrap(),
            "user edit\n"
        );
        fs::write(repo.path().join("code"), "new user edit\n").unwrap();
        assert!(resumed.finish().await.unwrap_err().contains("changed"));
        assert!(
            Integration::open(run.path(), repo.path(), true)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn smat_delivery_checks_candidate_and_preserves_the_index_and_local_edits() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let host = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        let workspace = host.workspace("A").await.unwrap();
        fs::write(workspace.join("code"), "user edit\nnew line\n").unwrap();
        fs::create_dir(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/new"), "added\n").unwrap();
        host.integrate("A").await.unwrap();
        let patch = host.finish().await.unwrap();
        let deliver = |apply| Integration::deliver(run.path(), repo.path(), apply);
        let (report, preview) = deliver(false).await.unwrap();
        assert!(report.contains("src/new") && report.contains("working tree unchanged"));
        let preview = preview.unwrap();
        let copy = preview.path();
        assert_eq!(fs::read_to_string(copy.join("src/new")).unwrap(), "added\n");
        fs::write(copy.join("src/new"), "mutated preview").unwrap();
        assert!(!repo.path().join("src/new").exists());
        let code = repo.path().join("code");
        assert_eq!(fs::read_to_string(&code).unwrap(), "user edit\n");
        let original = fs::read(&patch).unwrap();
        fs::write(&patch, "tampered").unwrap();
        assert!(deliver(true).await.is_err());
        fs::write(&patch, original).unwrap();
        fs::write(&code, "local change\n").unwrap();
        assert!(deliver(true).await.unwrap_err().contains("changed"));
        assert_eq!(fs::read_to_string(&code).unwrap(), "local change\n");
        fs::write(&code, "user edit\n").unwrap();
        let git = Repository::open(repo.path()).unwrap();
        let index = git.index().unwrap().write_tree().unwrap();
        assert!(deliver(true).await.unwrap().0.contains("Applied"));
        assert_eq!(git.index().unwrap().write_tree().unwrap(), index);
        assert_eq!(fs::read_to_string(&code).unwrap(), "user edit\nnew line\n");
        assert_eq!(
            fs::read_to_string(repo.path().join("src/new")).unwrap(),
            "added\n"
        );
        assert!(deliver(true).await.is_err());
        let reverse = fs::read(host.root.join("reverse.patch")).unwrap();
        git.apply(
            &Diff::from_buffer(&reverse).unwrap(),
            git2::ApplyLocation::WorkDir,
            None,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&code).unwrap(), "user edit\n");
        assert!(!repo.path().join("src/new").exists());
    }

    #[tokio::test]
    async fn smat_delivery_rechecks_untracked_additions_at_apply_time() {
        let repo = tempfile::tempdir().unwrap();
        Repository::init(repo.path()).unwrap();
        let run = tempfile::tempdir().unwrap();
        let host = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        let workspace = host.workspace("A").await.unwrap();
        fs::write(workspace.join("code"), "candidate").unwrap();
        host.integrate("A").await.unwrap();
        host.finish().await.unwrap();
        let code = repo.path().join("code");
        fs::write(&code, "untracked").unwrap();
        assert!(
            Integration::deliver(run.path(), repo.path(), true)
                .await
                .unwrap_err()
                .contains("collides")
        );
        assert_eq!(fs::read_to_string(&code).unwrap(), "untracked");
        fs::remove_file(&code).unwrap();
        Integration::deliver(run.path(), repo.path(), true)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(code).unwrap(), "candidate");
    }

    #[tokio::test]
    async fn smat_rejects_untracked_collisions_and_unsafe_paths() {
        let repo = working_repo();
        let run = tempfile::tempdir().unwrap();
        let host = Integration::open(run.path(), repo.path(), false)
            .await
            .unwrap();
        assert!(host.workspace("../outside").await.is_err());
        let workspace = host.workspace("A").await.unwrap();
        fs::write(workspace.join("private"), "overwrite\n").unwrap();
        assert!(host.integrate("A").await.unwrap_err().contains("collides"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.path(), workspace.join("link")).unwrap();
            assert!(host.integrate("A").await.unwrap_err().contains("unsafe"));
        }
        assert!(
            host.finish()
                .await
                .unwrap_err()
                .contains("No candidate changes")
        );
        assert_eq!(
            fs::read_to_string(repo.path().join("private")).unwrap(),
            "untracked\n"
        );
    }
}
