//! Version of tracked and non-ignored workspace inputs, including uncommitted contents.
use std::{collections::BTreeSet, path::Path};

pub(super) async fn snapshot(root: &Path, state_dir: &Path) -> Result<String, String> {
    let root = root.to_owned();
    let state_dir = state_dir.to_owned();
    tokio::task::spawn_blocking(move || digest(&root, &state_dir))
        .await
        .map_err(|e| e.to_string())?
}

fn digest(root: &Path, state_dir: &Path) -> Result<String, String> {
    let mut paths = BTreeSet::new();
    let excluded = state_dir.to_path_buf();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .git_global(false)
        .ignore(false)
        .require_git(false)
        .filter_entry(move |e| e.file_name() != ".git" && e.path() != excluded)
        .build();
    for entry in walker {
        let e = entry.map_err(|e| e.to_string())?;
        if !e.file_type().is_some_and(|t| t.is_dir()) {
            paths.insert(e.into_path());
        }
    }
    // A tracked file can also match a later .gitignore rule.
    if let Ok(repo) = git2::Repository::discover(root)
        && let Some(work) = repo.workdir()
    {
        let index = repo.index().map_err(|e| e.to_string())?;
        for entry in index.iter() {
            let path =
                work.join(std::str::from_utf8(&entry.path).map_err(|_| "Non UTF-8 Git path")?);
            if path.starts_with(root)
                && !path.starts_with(state_dir)
                && path.try_exists().map_err(|e| e.to_string())?
            {
                paths.insert(path);
            }
        }
    }
    let mut hash = blake3::Hasher::new();
    for path in paths {
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        let name = path.as_os_str().as_encoded_bytes();
        hash.update(&name.len().to_le_bytes()).update(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            hash.update(&meta.mode().to_le_bytes());
        }
        if meta.is_symlink() {
            let link = std::fs::read_link(&path).map_err(|e| e.to_string())?;
            hash.update(blake3::hash(link.as_os_str().as_encoded_bytes()).as_bytes());
        } else if meta.is_file() {
            let mut file =
                xai_grok_feedback::open_regular_nofollow(&path).map_err(|e| e.to_string())?;
            let mut body = blake3::Hasher::new();
            std::io::copy(&mut file, &mut body)
                .map_err(|e| format!("Cannot snapshot {}: {e}", path.display()))?;
            hash.update(body.finalize().as_bytes());
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}
