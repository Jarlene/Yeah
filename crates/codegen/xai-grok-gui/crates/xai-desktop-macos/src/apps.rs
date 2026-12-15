//! Running-application discovery through `lsappinfo` (no TCC required).

use std::process::Command;
use std::time::{Duration, Instant};

use xai_desktop_platform::traits::{AppInfo, PlatformError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    pub name: String,
    pub bundle_id: Option<String>,
    pub pid: u32,
}

impl RunningApp {
    pub fn to_app_info(&self) -> AppInfo {
        AppInfo {
            name: self.name.clone(),
            bundle_id: self.bundle_id.clone(),
            pid: self.pid,
        }
    }
}

fn run_lsappinfo(args: &[&str]) -> Result<String, PlatformError> {
    let output = Command::new("lsappinfo")
        .args(args)
        .output()
        .map_err(|error| PlatformError::Internal(format!("run lsappinfo: {error}")))?;
    if !output.status.success() {
        return Err(PlatformError::Internal(format!(
            "lsappinfo {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Real enumeration of every running application known to LaunchServices.
pub fn list_running() -> Result<Vec<RunningApp>, PlatformError> {
    let raw = run_lsappinfo(&["list"])?;
    Ok(parse_list(&raw))
}

pub fn frontmost() -> Result<Option<RunningApp>, PlatformError> {
    let raw = run_lsappinfo(&["front"])?;
    let asn = raw.trim();
    if asn.is_empty() {
        return Ok(None);
    }
    let info = run_lsappinfo(&["info", asn])?;
    Ok(parse_list(&info).into_iter().next())
}

pub fn find(app: &str) -> Result<Option<RunningApp>, PlatformError> {
    let needle = app.to_lowercase();
    Ok(list_running()?
        .into_iter()
        .find(|running| running.matches(&needle)))
}

impl RunningApp {
    /// Match an application query against either the (possibly localized)
    /// display name or the bundle identifier. `open -a TextEdit` resolves via
    /// the bundle, but LaunchServices reports the localized display name
    /// ("文本编辑" on a zh-Hans system), so the bundle's last component is
    /// compared as a name fallback.
    fn matches(&self, needle_lower: &str) -> bool {
        if self.name.to_lowercase() == needle_lower {
            return true;
        }
        self.bundle_id.as_deref().is_some_and(|bundle| {
            let bundle_lower = bundle.to_ascii_lowercase();
            bundle_lower == needle_lower || bundle_lower.rsplit('.').next() == Some(needle_lower)
        })
    }
}

fn parse_list(raw: &str) -> Vec<RunningApp> {
    let mut apps = Vec::new();
    let mut current: Option<RunningApp> = None;
    for line in raw.lines() {
        if let Some(name) = block_name(line) {
            if let Some(previous) = current.take() {
                if previous.pid > 0 {
                    apps.push(previous);
                }
            }
            current = Some(RunningApp {
                name,
                bundle_id: None,
                pid: 0,
            });
            continue;
        }
        let Some(app) = current.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("bundleID=") {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() && value != "[ NULL ]" {
                app.bundle_id = Some(value.to_owned());
            }
        } else if let Some(value) = trimmed.strip_prefix("pid =") {
            if let Some(raw_pid) = value.split_whitespace().next() {
                app.pid = raw_pid.parse().unwrap_or(0);
            }
        }
    }
    if let Some(last) = current {
        if last.pid > 0 {
            apps.push(last);
        }
    }
    apps
}

/// A block header looks like ` 1) "Finder" ASN:0x0-0x...:` or
/// `"Finder" ASN:0x0-0x...:`.
fn block_name(line: &str) -> Option<String> {
    let start = line.find('"')?;
    let end = line[start + 1..].find('"')? + start + 1;
    let rest = &line[end + 1..];
    if !rest.contains("ASN:") {
        return None;
    }
    let name = &line[start + 1..end];
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

/// Launch an application with `open -a` and wait until LaunchServices sees it.
pub fn launch(app: &str, timeout: Duration) -> Result<AppInfo, PlatformError> {
    let output = Command::new("open")
        .arg("-a")
        .arg(app)
        .output()
        .map_err(|error| PlatformError::Internal(format!("open -a {app}: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.contains("Unable to find application") {
            PlatformError::AppNotFound(app.to_owned())
        } else {
            PlatformError::Internal(format!("open -a {app} failed: {}", stderr.trim()))
        });
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(found) = find(app)? {
            return Ok(found.to_app_info());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(PlatformError::Timeout(
        "application did not appear in LaunchServices",
    ))
}

/// Terminate by pid with SIGTERM and wait for LaunchServices to drop it.
pub fn terminate(pid: u32, timeout: Duration) -> Result<(), PlatformError> {
    let output = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .output()
        .map_err(|error| PlatformError::Internal(format!("kill {pid}: {error}")))?;
    if !output.status.success() {
        return Err(PlatformError::Internal(format!(
            "kill {pid} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !list_running()?.iter().any(|app| app.pid == pid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(PlatformError::Timeout("application did not terminate"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsappinfo_blocks() {
        let raw = r#"
 1) "Finder" ASN:0x0-0x1234:
    bundleID="com.apple.finder"
    pid = 501 type="Foreground" flavor=3
 2) "helper" ASN:0x0-0x9999:
    bundleID=[ NULL ]
    pid = 0 type="UIElement"
"#;
        let apps = parse_list(raw);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Finder");
        assert_eq!(apps[0].bundle_id.as_deref(), Some("com.apple.finder"));
        assert_eq!(apps[0].pid, 501);
    }

    #[test]
    fn localized_names_match_by_bundle_component() {
        let localized = RunningApp {
            name: "文本编辑".to_owned(),
            bundle_id: Some("com.apple.TextEdit".to_owned()),
            pid: 42,
        };
        assert!(localized.matches("textedit"));
        assert!(localized.matches("文本编辑"));
        assert!(localized.matches("com.apple.textedit"));
        assert!(!localized.matches("notes"));
    }

    // IT-010: real application enumeration returns bundle id and pid.
    #[test]
    fn it_010_enumerates_running_applications() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let apps = list_running().expect("lsappinfo list");
        assert!(
            !apps.is_empty(),
            "a logged-in macOS session has applications"
        );
        assert!(apps.iter().all(|app| !app.name.is_empty() && app.pid > 0));
        assert!(
            apps.iter()
                .any(|app| app.matches("finder")
                    || app.bundle_id.as_deref() == Some("com.apple.finder")),
            "Finder must be visible to LaunchServices (by name or bundle id)"
        );
        if let Some(front) = frontmost().expect("lsappinfo front") {
            assert!(front.pid > 0);
        }
    }

    // IT-010: launch/terminate is a real lifecycle round-trip.
    #[test]
    fn it_010_launch_and_terminate_round_trip() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let before = find("TextEdit").expect("enumerate").is_some();
        let app = launch("TextEdit", Duration::from_secs(10)).expect("launch TextEdit");
        assert!(app.pid > 0);
        assert!(app.bundle_id.as_deref() == Some("com.apple.TextEdit"));
        if !before {
            terminate(app.pid, Duration::from_secs(10)).expect("terminate TextEdit");
        }
    }
}
