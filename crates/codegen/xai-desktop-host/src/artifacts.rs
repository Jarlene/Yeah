//! Artifact store for truncated text and screenshot files.
//!
//! Files are written with mode 0600 on Unix so a screenshot or the full text
//! payload is never world-readable (IT-012, IT-073).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join(sanitize(name));
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(bytes)?;
        Ok(path)
    }

    pub fn write_text(&self, name: &str, text: &str) -> std::io::Result<PathBuf> {
        self.write(name, text.as_bytes())
    }
}

fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "artifact.bin".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cos1967-artifacts-{tag}-{}", std::process::id()))
    }

    // IT-012: a screenshot path is a real 0600 file with the full payload.
    #[test]
    fn it_012_artifact_is_private_file() {
        let root = temp_root("it012");
        let _ = fs::remove_dir_all(&root);
        let store = ArtifactStore::new(&root);
        let path = store.write("shot.png", b"png-bytes").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"png-bytes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(root);
    }

    // IT-073: truncated text points at a full artifact on disk.
    #[test]
    fn it_073_full_payload_is_written_to_artifact() {
        let root = temp_root("it073");
        let _ = fs::remove_dir_all(&root);
        let store = ArtifactStore::new(&root);
        let full = "y".repeat(10_000);
        let path = store.write_text("full.txt", &full).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap().len(), full.len());
        let _ = fs::remove_dir_all(root);
    }

    // CTR-074: path traversal is stripped from artifact names.
    #[test]
    fn ctr_074_artifact_names_are_sanitised() {
        assert_eq!(sanitize("../../etc/passwd"), "....etcpasswd");
        assert_eq!(sanitize(".."), "artifact.bin");
    }
}
