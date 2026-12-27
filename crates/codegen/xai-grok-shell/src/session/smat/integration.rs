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
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    repo: PathBuf,
    head: Option<String>,
    baseline: String,
    current: String,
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
        let root = root.to_owned();
        let repo = repo.to_owned();
        blocking(move || {
            let this = Self {
                root: dunce::canonicalize(root)?.join("integration"),
                repo: dunce::canonicalize(repo)?,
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
                let (head, baseline) = snapshot_repo(&store, &this.repo)?;
                this.save(&Manifest {
                    repo: this.repo.clone(),
                    head,
                    current: baseline.clone(),
                    baseline,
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
        let (head, baseline) = snapshot_repo(store, &self.repo)?;
        ensure!(
            head == manifest.head && baseline == manifest.baseline,
            "repository changed since SMAT started; candidate retained for manual integration"
        );
        Ok(())
    }

    fn member_dir(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid SMAT member ID"
        );
        Ok(self.root.join(format!("member-{id}")))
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
            let mut index = Index::new()?;
            index.read_tree(&store.find_tree(Oid::from_str(&manifest.current)?)?)?;
            for entry in index.iter() {
                let relative = Path::new(std::str::from_utf8(&entry.path)?);
                ensure!(
                    allowed(relative) && matches!(entry.mode, 0o100644 | 0o100755),
                    "unsafe SMAT tree entry"
                );
                let file = staging.path().join(relative);
                fs::create_dir_all(file.parent().context("missing member directory")?)?;
                let mut output = fs::File::create_new(&file)?;
                output.write_all(store.find_blob(entry.id)?.content())?;
                #[cfg(unix)]
                if entry.mode == 0o100755 {
                    use std::os::unix::fs::PermissionsExt;
                    output.set_permissions(fs::Permissions::from_mode(0o700))?;
                }
            }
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
            ensure!(
                dunce::canonicalize(&dir)? == dir && dir.is_dir(),
                "lost SMAT workspace"
            );
            let (store, mut manifest) = this.load()?;
            let parent = manifest.members.get(&id).context("unknown SMAT member")?;
            let base = store.find_tree(Oid::from_str(parent)?)?;
            let current = store.find_tree(Oid::from_str(&manifest.current)?)?;
            let mut index = Index::new()?;
            for entry in walkdir::WalkDir::new(&dir).min_depth(1) {
                let entry = entry?;
                let relative = entry.path().strip_prefix(&dir)?;
                ensure!(
                    allowed(relative),
                    "protected path in candidate: {}",
                    relative.display()
                );
                if !entry.file_type().is_dir() {
                    add_file(&store, &mut index, &dir, relative)?;
                }
            }
            let proposed = store.find_tree(index.write_tree_to(&store)?)?;
            if proposed.id() == base.id() {
                return Ok(format!("No new changes from {id}"));
            }
            let mut merged = store.merge_trees(&base, &current, &proposed, None)?;
            if merged.has_conflicts() {
                let mut paths = Vec::new();
                for conflict in merged.conflicts()?.take(10) {
                    let conflict = conflict?;
                    if let Some(file) = conflict.their.or(conflict.our).or(conflict.ancestor) {
                        paths.push(String::from_utf8_lossy(&file.path).into_owned());
                    }
                }
                let patch = this.root.join(format!("conflict-{id}.patch"));
                write_bytes_atomic(&patch, &checked_patch(&store, &base, &proposed, None)?)?;
                anyhow::bail!(
                    "SMAT merge conflict in {}; preserved {} and {}",
                    paths.join(", "),
                    dir.display(),
                    patch.display()
                );
            }
            let tree = store.find_tree(merged.write_tree_to(&store)?)?;
            let baseline = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
            checked_patch(&store, &baseline, &tree, Some(&this.repo))?;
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
            let base = store.find_tree(Oid::from_str(&manifest.baseline)?)?;
            let current = store.find_tree(Oid::from_str(&manifest.current)?)?;
            let patch = checked_patch(&store, &base, &current, Some(&this.repo))?;
            ensure!(!patch.is_empty(), "No candidate changes to deliver");
            let path = this.root.join("candidate.patch");
            write_bytes_atomic(&path, &patch)?;
            this.check_baseline(&store, &manifest)
                .with_context(|| format!("check baseline before using {}", path.display()))?;
            Ok(path)
        })
        .await
    }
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

fn snapshot_repo(store: &Repository, path: &Path) -> Result<(Option<String>, String)> {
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
    Ok((head, index.write_tree_to(store)?.to_string()))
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
) -> Result<Vec<u8>> {
    if base.id() == tip.id() {
        return Ok(Vec::new());
    }
    let mut opts = DiffOptions::new();
    opts.show_binary(true);
    let diff = store.diff_tree_to_tree(Some(base), Some(tip), Some(&mut opts))?;
    for delta in diff
        .deltas()
        .filter(|delta| delta.status() == git2::Delta::Added)
    {
        let Some(source) = source else { break };
        let relative = delta.new_file().path().context("missing candidate path")?;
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
