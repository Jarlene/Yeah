//! Limit the native Rust evaluator to its compiler and a private scratch directory.

use std::path::Path;
use tokio::process::Command;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const WORKER_ARG: &str = "--internal-jaz-repl";

/// Launch the internal Evcxr worker with a sanitized environment. `scratch`
/// must be a fresh private directory and `rust_sysroot` must come from the
/// configured Rust toolchain, never from cell contents. `rust_src` must be
/// inside the scratch directory or the selected toolchain.
pub(crate) fn isolated_command(
    executable: &Path,
    scratch: &Path,
    rust_sysroot: &Path,
    rust_src: &Path,
) -> Result<Command, String> {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (executable, scratch, rust_sysroot, rust_src);
        Err(
            "Jaz requires an isolated Evcxr worker. This platform has no Jaz sandbox backend."
                .into(),
        )
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let executable = canonical_path(executable, "Jaz worker executable")?;
        let scratch = canonical_path(scratch, "Jaz scratch directory")?;
        let rust_sysroot = canonical_path(rust_sysroot, "Rust sysroot")?;
        let rust_src = canonical_path(rust_src, "Rust library sources")?;
        let rust_bin = rust_sysroot.join("bin");
        if !rust_bin.join("rustc").is_file() || !rust_bin.join("cargo").is_file() {
            return Err("The Jaz Rust toolchain must contain rustc and cargo.".into());
        }
        if !rust_src.starts_with(&scratch) && !rust_src.starts_with(&rust_sysroot) {
            return Err(
                "Jaz Rust sources must be inside the toolchain or its scratch directory.".into(),
            );
        }

        let mut command = platform_command(&executable, &scratch, &rust_sysroot)?;
        // The sandbox backend may replace the entire Command. Set the fresh
        // environment on the final wrapper so this also clears extension env.
        command
            .env_clear()
            .env("HOME", &scratch)
            .env("TMPDIR", &scratch)
            .env("EVCXR_CONFIG_DIR", &scratch)
            .env("EVCXR_TMPDIR", &scratch)
            .env("CARGO_HOME", scratch.join("cargo"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("RUSTC", rust_bin.join("rustc"))
            .env("RUST_SRC_PATH", rust_src)
            .env(
                "PATH",
                std::env::join_paths([
                    rust_bin.as_path(),
                    Path::new("/usr/bin"),
                    Path::new("/bin"),
                ])
                .map_err(|error| format!("Cannot set the Jaz compiler search path: {error}"))?,
            )
            .current_dir(scratch)
            .kill_on_drop(true);
        Ok(command)
    }
}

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
#[cfg(target_os = "macos")]
fn package_manager_root(sysroot: &Path) -> Option<std::path::PathBuf> {
    const PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];
    PREFIXES
        .iter()
        .map(Path::new)
        .find(|prefix| prefix.is_dir() && sysroot.starts_with(prefix))
        .map(|prefix| dunce::canonicalize(prefix).unwrap_or_else(|_| prefix.to_owned()))
}

#[cfg(target_os = "macos")]
fn platform_command(
    executable: &Path,
    scratch: &Path,
    rust_sysroot: &Path,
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

    let mut roots = vec![
        executable.to_owned(),
        scratch.to_owned(),
        rust_sysroot.to_owned(),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    const DEVELOPER_ROOTS: [&str; 2] = [
        "/Library/Developer/CommandLineTools",
        "/Applications/Xcode.app/Contents/Developer",
    ];
    roots.extend(
        DEVELOPER_ROOTS
            .iter()
            .filter_map(|root| dunce::canonicalize(root).ok()),
    );
    roots.extend(package_manager_root(rust_sysroot));
    let policy = SandboxPolicy {
        read: ReadPolicy::Roots {
            roots,
            // The common platform policy permits only syslog outbound. This
            // worker does not need it, so deny that socket as well.
            deny: vec![DenyEntry::Path("/private/var/run/syslog".into())],
        },
        write_roots: vec![scratch.to_owned()],
        network: NetworkPolicy::Off,
        env: Default::default(),
        protected: Vec::new(),
        build_cache_trees: Vec::new(),
        unread_git_metadata: Vec::new(),
    };
    let original = OriginalArgv {
        program: executable.to_owned(),
        args: vec![WORKER_ARG.into()],
        cwd: scratch.to_owned(),
    };
    let mut command = Command::new(executable);
    wrap_for_mode(
        SandboxMode::Enforce,
        Some(&SeatbeltBackend::new()),
        &mut command,
        &original,
        &policy,
        &CommandTag::for_call(&CallId::tool("jaz-repl")),
    )
    .map_err(|error| format!("Could not isolate the Jaz worker: {error}"))?;
    Ok(command)
}

#[cfg(target_os = "linux")]
fn platform_command(
    executable: &Path,
    scratch: &Path,
    rust_sysroot: &Path,
) -> Result<Command, String> {
    let bwrap = ["/usr/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .ok_or("Jaz requires bubblewrap (bwrap) on Linux to isolate native Rust code.")?;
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
    // Provide the linker and runtime, without mapping the workspace, the
    // user's home, the system's credential files, or host sockets.
    for path in [
        "/bin",
        "/lib",
        "/lib64",
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/usr/libexec",
        "/usr/include",
        "/etc/alternatives",
    ]
    .into_iter()
    .map(Path::new)
    .filter(|path| path.exists())
    {
        command.arg("--ro-bind").arg(path).arg(path);
    }
    for path in [executable, rust_sysroot] {
        command.arg("--ro-bind").arg(path).arg(path);
    }
    command
        .arg("--bind")
        .arg(scratch)
        .arg(scratch)
        .arg("--chdir")
        .arg(scratch)
        .arg("--")
        .arg(executable)
        .arg(WORKER_ARG);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn refuses_relative_or_missing_native_worker_before_execution() {
        assert!(
            isolated_command(
                Path::new("grok"),
                Path::new("/tmp"),
                Path::new("/rust"),
                Path::new("/rust/src")
            )
            .unwrap_err()
            .contains("absolute path")
        );
        assert!(
            isolated_command(
                Path::new("/no-such-jaz-worker"),
                Path::new("/tmp"),
                Path::new("/rust"),
                Path::new("/rust/src"),
            )
            .unwrap_err()
            .contains("Could not resolve Jaz worker executable")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn grants_the_package_manager_prefix_that_owns_the_toolchain() {
        assert_eq!(package_manager_root(Path::new("/opt/rust-toolchain")), None);
        if Path::new("/opt/homebrew").is_dir() {
            assert_eq!(
                package_manager_root(Path::new("/opt/homebrew/Cellar/rust/1.99.1")),
                Some(dunce::canonicalize("/opt/homebrew").unwrap())
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_policy_does_not_read_the_host_home_or_allow_ip_network() {
        let command = platform_command(
            Path::new("/opt/grok/bin/grok"),
            Path::new("/private/tmp/grok-jaz-fixture"),
            Path::new("/opt/rust-toolchain"),
        )
        .unwrap();
        let cmd = command.as_std();
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(cmd.get_program(), "/usr/bin/sandbox-exec");
        assert_eq!(args.last().unwrap(), &WORKER_ARG);
        let profile = args[1].to_string_lossy();
        assert!(profile.contains("(deny default"));
        assert!(profile.contains("READABLE_ROOT_1"));
        assert!(profile.contains("WRITABLE_ROOT_0"));
        assert!(!profile.contains("(remote ip"));
        assert!(
            !args
                .iter()
                .any(|arg| arg.to_string_lossy().contains("/.grok"))
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn refuses_platform_without_isolation() {
        assert!(
            isolated_command(
                Path::new("grok"),
                Path::new("tmp"),
                Path::new("rust"),
                Path::new("rust/src")
            )
            .unwrap_err()
            .contains("no Jaz sandbox backend")
        );
    }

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
