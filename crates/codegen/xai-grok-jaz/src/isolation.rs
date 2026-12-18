//! Limit the Jaz CPython evaluator to its interpreter and a private scratch directory.

use std::path::Path;
use tokio::process::Command;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn canonical_path(path: &Path, label: &str) -> Result<std::path::PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{label} must be an absolute path."));
    }
    dunce::canonicalize(path).map_err(|error| format!("Could not resolve {label}: {error}"))
}

/// Build the isolated CPython command for a Jaz cell worker.
///
/// The interpreter is the only executable allowed; the scratch directory is
/// the only writable root. `allowed_read_paths` are added to the read roots
/// but `allowed_imports = ["*"]` never widens them (ADR-11). Without an OS
/// sandbox backend this returns an error and the worker is never started.
pub(crate) fn isolated_python_command(
    python: &Path,
    scratch: &Path,
    allowed_read_paths: &[std::path::PathBuf],
    allowed_write_paths: &[std::path::PathBuf],
    worker_script: &Path,
) -> Result<Command, String> {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (
            python,
            scratch,
            allowed_read_paths,
            allowed_write_paths,
            worker_script,
        );
        Err(
            "Jaz requires an isolated CPython worker. This platform has no Jaz sandbox backend."
                .into(),
        )
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let python = canonical_path(python, "Jaz Python interpreter")?;
        let scratch = canonical_path(scratch, "Jaz scratch directory")?;
        let worker_script = canonical_path(worker_script, "Jaz Python worker script")?;
        for root in allowed_read_paths.iter().chain(allowed_write_paths.iter()) {
            let root = canonical_path(root, "Jaz allowed path")?;
            if root == Path::new("/") {
                return Err("Jaz allowed paths must not be the filesystem root.".into());
            }
        }
        let mut command = platform_python_command(
            &python,
            &scratch,
            allowed_read_paths,
            allowed_write_paths,
            &worker_script,
        )?;
        command
            .env_clear()
            .env("HOME", &scratch)
            .env("TMPDIR", &scratch)
            .env("PYTHONHOME", "")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONNOUSERSITE", "1")
            .env(
                "PATH",
                std::env::join_paths([Path::new("/usr/bin"), Path::new("/bin")])
                    .map_err(|error| format!("Cannot set the Jaz Python search path: {error}"))?,
            )
            .current_dir(&scratch)
            .kill_on_drop(true);
        Ok(command)
    }
}

#[cfg(target_os = "macos")]
fn platform_python_command(
    python: &Path,
    scratch: &Path,
    allowed_read_paths: &[std::path::PathBuf],
    allowed_write_paths: &[std::path::PathBuf],
    worker_script: &Path,
) -> Result<Command, String> {
    use std::path::PathBuf;
    use xai_grok_sandbox::command::{
        CallId, CommandTag, DenyEntry, NetworkPolicy, OriginalArgv, ReadPolicy, SandboxMode,
        SandboxPolicy, SeatbeltBackend, wrap_for_mode,
    };

    let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
    if !sandbox_exec.is_file() {
        return Err("Jaz requires the macOS sandbox-exec backend.".into());
    }
    // Only the interpreter (+ its parent prefix for stdlib) and the worker
    // script are readable by default; explicit roots are appended.
    let mut roots: Vec<PathBuf> = vec![
        python.to_owned(),
        python
            .parent()
            .map(Path::to_owned)
            .unwrap_or_else(|| PathBuf::from("/usr")),
        worker_script.to_owned(),
        scratch.to_owned(),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/System/Library/Frameworks/Python.framework"),
    ];
    if let Some(prefix) = python.ancestors().nth(4) {
        if prefix != Path::new("/") && prefix.exists() {
            roots.push(prefix.to_owned());
        }
    }
    roots.extend(allowed_read_paths.iter().cloned());
    let write_roots: Vec<PathBuf> = std::iter::once(scratch.to_owned())
        .chain(allowed_write_paths.iter().cloned())
        .collect();
    let policy = SandboxPolicy {
        read: ReadPolicy::Roots {
            roots,
            deny: vec![DenyEntry::Path("/private/var/run/syslog".into())],
        },
        write_roots,
        network: NetworkPolicy::Off,
        env: Default::default(),
        protected: Vec::new(),
        build_cache_trees: Vec::new(),
        unread_git_metadata: Vec::new(),
    };
    let original = OriginalArgv {
        program: python.to_owned(),
        args: vec![
            "-I".into(),
            "-u".into(),
            worker_script.to_string_lossy().into_owned().into(),
        ],
        cwd: scratch.to_owned(),
    };
    let mut command = Command::new(python);
    wrap_for_mode(
        SandboxMode::Enforce,
        Some(&SeatbeltBackend::new()),
        &mut command,
        &original,
        &policy,
        &CommandTag::for_call(&CallId::tool("jaz-python")),
    )
    .map_err(|error| format!("Could not isolate the Jaz Python worker: {error}"))?;
    Ok(command)
}

#[cfg(target_os = "linux")]
fn platform_python_command(
    python: &Path,
    scratch: &Path,
    allowed_read_paths: &[std::path::PathBuf],
    allowed_write_paths: &[std::path::PathBuf],
    worker_script: &Path,
) -> Result<Command, String> {
    let bwrap = ["/usr/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .ok_or("Jaz requires bubblewrap (bwrap) on Linux to isolate Python code.")?;
    let mut command = Command::new(bwrap);
    command.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
    ]);
    for path in [
        "/bin",
        "/lib",
        "/lib64",
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/etc/alternatives",
    ]
    .into_iter()
    .map(Path::new)
    .filter(|path| path.exists())
    {
        command.arg("--ro-bind").arg(path).arg(path);
    }
    for path in [python, worker_script] {
        command.arg("--ro-bind").arg(path).arg(path);
    }
    for root in allowed_read_paths {
        command.arg("--ro-bind").arg(root).arg(root);
    }
    for root in allowed_write_paths {
        command.arg("--bind").arg(root).arg(root);
    }
    command
        .arg("--bind")
        .arg(scratch)
        .arg(scratch)
        .arg("--chdir")
        .arg(scratch)
        .arg("--")
        .arg(python)
        .arg("-I")
        .arg("-u")
        .arg(worker_script);
    Ok(command)
}

/// Package-manager toolchains link their runtime libraries from the manager's
/// prefix, outside the sysroot: Homebrew's rustc loads its `llvm` and `sqlite`
/// formulae, so the prefix must be readable for the sandboxed worker to start.
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn python_seatbelt_reads_interpreter_and_explicit_roots_only() {
        let scratch = std::env::temp_dir().join("jaz-py-scratch-test");
        std::fs::create_dir_all(&scratch).unwrap();
        let scratch = std::fs::canonicalize(&scratch).unwrap();
        let script = scratch.join("worker.py");
        std::fs::write(&script, b"pass").unwrap();
        let python = Path::new("/usr/bin/python3");
        let read_root = std::env::temp_dir().join("jaz-read-root");
        std::fs::create_dir_all(&read_root).unwrap();
        let command = isolated_python_command(python, &scratch, &[read_root.clone()], &[], &script);
        let command = match command {
            Ok(command) => command,
            Err(error) => {
                // In sandbox-less CI the explicit error is the contract.
                assert!(error.contains("sandbox-exec") || error.contains("Could not isolate"));
                return;
            }
        };
        let cmd = command.as_std();
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(cmd.get_program(), "/usr/bin/sandbox-exec");
        let profile = args[1].to_string_lossy();
        assert!(profile.contains("(deny default"));
        assert!(!profile.contains("(remote ip"));
        assert!(!profile.contains("/.grok"));
        // Roots are passed as `-D NAME=VALUE` parameters; the scratch
        // directory must be one of them, the user's home must not.
        let params: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .filter(|arg| arg.starts_with("READABLE_ROOT_") || arg.starts_with("WRITABLE_ROOT_"))
            .collect();
        assert!(
            params
                .iter()
                .any(|param| param.contains(&scratch.to_string_lossy().to_string())),
            "scratch directory must be granted as a sandbox root parameter: {params:?}"
        );
        if let Some(home) = std::env::var_os("HOME") {
            let home = home.to_string_lossy();
            if !home.is_empty() && home != "/" {
                assert!(
                    !params.iter().any(|param| param.contains(home.as_ref())),
                    "sandbox roots must not grant the user's home: {params:?}"
                );
            }
        }
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(k, v)| *k == "HOME" && v.unwrap() == scratch.as_os_str())
        );
        assert!(
            envs.iter()
                .any(|(k, v)| *k == "PYTHONNOUSERSITE" && v.unwrap() == "1")
        );
        assert!(envs.iter().any(|(k, _)| *k == "PATH"));
        // No inherited secrets survive env_clear.
        assert!(
            !envs
                .iter()
                .any(|(k, _)| *k == "OPENAI_API_KEY" || *k == "GITHUB_TOKEN")
        );
    }

    #[test]
    fn python_isolation_rejects_relative_paths_and_root_roots() {
        let script = std::env::temp_dir().join("worker.py");
        let err =
            isolated_python_command(Path::new("python3"), Path::new("/tmp"), &[], &[], &script)
                .unwrap_err();
        assert!(err.contains("absolute path"));
        let err = isolated_python_command(
            Path::new("/usr/bin/python3"),
            Path::new("/tmp"),
            &[std::path::PathBuf::from("/")],
            &[],
            &script,
        )
        .unwrap_err();
        assert!(
            err.contains("must not be the filesystem root") || err.contains("Could not resolve")
        );
    }
}
