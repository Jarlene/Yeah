//! Select a Rust compiler and provide the matching standard-library sources to Evcxr.

use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use tempfile::TempDir;
use tokio::process::Command;

use crate::Error;

const BUNDLED_RELEASE: &str = "1.94.0";
const BUNDLED_COMMIT: &str = "4a4ef493e3a1488c6e321570238084b38948f6db";
const BUNDLED_SOURCES: &[u8] = include_bytes!("../assets/rust-src-1.94.0.tar.gz");
const LIBRARY_PATH: &str = "lib/rustlib/src/rust/library";

pub(crate) struct RustToolchain {
    pub(crate) sysroot: PathBuf,
    library: Library,
}

enum Library {
    Installed(PathBuf),
    Bundled,
}

impl RustToolchain {
    pub(crate) async fn discover() -> Result<Self, Error> {
        let configured = std::env::var_os("GROK_JAZ_RUST_SYSROOT").map(PathBuf::from);
        let sysroot = match &configured {
            Some(path) if path.is_absolute() => path.clone(),
            Some(_) => {
                return Err(Error::Worker(
                    "GROK_JAZ_RUST_SYSROOT must be an absolute path.".into(),
                ));
            }
            None => {
                let stdout = rustc_stdout(Path::new("rustc"), &["--print", "sysroot"])
                    .await
                    .map_err(|error| {
                        Error::Worker(format!(
                            "Jaz needs rustc and Cargo. Install Rust {BUNDLED_RELEASE} to use the bundled sources: {error}"
                        ))
                    })?;
                PathBuf::from(stdout.trim())
            }
        };
        if let Some(toolchain) = Self::with_matching_library(&sysroot).await {
            return Ok(toolchain);
        }
        if configured.is_none()
            && let Some(toolchain) = Self::rustup_fallback(&sysroot).await
        {
            return Ok(toolchain);
        }
        Err(Error::Worker(format!(
            "No usable Rust toolchain with matching sources at {}. Use Rust {BUNDLED_RELEASE} with the bundled sources, or install rust-src for your toolchain.",
            sysroot.display()
        )))
    }

    async fn with_matching_library(sysroot: &Path) -> Option<Self> {
        if let Some(toolchain) = Self::with_installed_library(sysroot) {
            return Some(toolchain);
        }
        let sysroot = compiler_root(sysroot)?;
        let version = rustc_stdout(&sysroot.join("bin/rustc"), &["--version", "--verbose"])
            .await
            .ok()?;
        if !version
            .lines()
            .any(|line| line.strip_prefix("commit-hash: ") == Some(BUNDLED_COMMIT))
        {
            return None;
        }
        Some(Self {
            sysroot,
            library: Library::Bundled,
        })
    }

    fn with_installed_library(sysroot: &Path) -> Option<Self> {
        let sysroot = compiler_root(sysroot)?;
        let library = sysroot.join(LIBRARY_PATH);
        is_library(&library).then_some(Self {
            sysroot,
            library: Library::Installed(library),
        })
    }

    async fn rustup_fallback(current: &Path) -> Option<Self> {
        let root = current.parent()?;
        if root.file_name()?.to_str()? != "toolchains" {
            return None;
        }
        let arch = format!("-{}-", std::env::consts::ARCH);
        let (_, platform) = current.file_name()?.to_str()?.split_once(&arch)?;
        let host_suffix = format!("{arch}{platform}");
        let pinned = root.join(format!("{BUNDLED_RELEASE}{host_suffix}"));
        if pinned != current
            && let Some(toolchain) = Self::with_matching_library(&pinned).await
        {
            return Some(toolchain);
        }
        std::fs::read_dir(root)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.ends_with(&host_suffix))
            })
            .map(|entry| entry.path())
            .filter_map(|path| Self::with_installed_library(&path))
            .max_by(|a, b| a.sysroot.cmp(&b.sysroot))
    }

    pub(crate) async fn prepare_sources(
        &self,
        scratch: TempDir,
    ) -> Result<(TempDir, PathBuf), Error> {
        match &self.library {
            Library::Installed(path) => Ok((scratch, path.clone())),
            Library::Bundled => tokio::task::spawn_blocking(move || {
                // Keep the scratch directory alive even if REPL startup is cancelled.
                let library = unpack_sources(scratch.path())?;
                Ok((scratch, library))
            })
            .await
            .map_err(|error| {
                Error::Worker(format!("Rust source extraction interrupted: {error}"))
            })?,
        }
    }
}

fn compiler_root(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let path = dunce::canonicalize(path).ok()?;
    (path.join("bin/rustc").is_file() && path.join("bin/cargo").is_file()).then_some(path)
}

fn is_library(path: &Path) -> bool {
    ["core", "alloc", "std"]
        .iter()
        .all(|name| path.join(name).join("src/lib.rs").is_file())
}

async fn rustc_stdout(program: &Path, args: &[&str]) -> std::io::Result<String> {
    let output = Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "rustc exited with {}",
            output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(std::io::Error::other)
}

fn unpack_sources(scratch: &Path) -> Result<PathBuf, Error> {
    let mut archive = tar::Archive::new(GzDecoder::new(BUNDLED_SOURCES));
    archive.set_preserve_mtime(false);
    archive.unpack(scratch).map_err(|error| {
        Error::Worker(format!("Could not unpack bundled Rust sources: {error}"))
    })?;
    let library = scratch
        .join(format!("rust-src-{BUNDLED_RELEASE}/rust-src"))
        .join(LIBRARY_PATH);
    if !is_library(&library) {
        return Err(Error::Worker(
            "Bundled Rust library sources are incomplete.".into(),
        ));
    }
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sources_include_the_standard_library_and_match_the_toolchain_pin() {
        let toolchain = include_str!("../../../../rust-toolchain.toml");
        assert!(
            toolchain
                .lines()
                .any(|line| line == format!("channel = \"{BUNDLED_RELEASE}\""))
        );
        let scratch = tempfile::tempdir().unwrap();
        let library = unpack_sources(scratch.path()).unwrap();
        assert!(is_library(&library));
        let distribution = scratch.path().join(format!("rust-src-{BUNDLED_RELEASE}"));
        let commit = std::fs::read_to_string(distribution.join("git-commit-hash")).unwrap();
        assert_eq!(commit.trim(), BUNDLED_COMMIT);
        for notice in ["COPYRIGHT", "LICENSE-APACHE", "LICENSE-MIT"] {
            assert!(distribution.join(notice).is_file());
        }
    }
}
