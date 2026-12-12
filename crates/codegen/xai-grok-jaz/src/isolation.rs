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
}
