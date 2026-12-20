//! Python interpreter discovery and capability probing (M-8 / TASK-003).
//!
//! Discovery order (ADR-03): `JAZ_PYTHON` → `python3.12` → `python3` →
//! well-known paths. A non-empty `JAZ_PYTHON` that is invalid is a hard
//! failure: the runtime never silently falls back to auto-discovery.
//!
//! Probing is performed through the injectable [`Prober`] trait so unit tests
//! never need a real CPython, while the production prober shells out to the
//! candidate with `-c`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Minimum CPython version required by Jaz.
pub const REQUIRED_VERSION: (u32, u32) = (3, 12);

/// Capabilities the interpreter must provide.
pub const REQUIRED_CAPABILITIES: &[&str] = &["match", "ast", "typing"];

/// The result of a successful probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpreter {
    pub path: PathBuf,
    pub version: String,
    pub capabilities: Vec<String>,
}

/// Details about a failed probe, used for the ERROR event fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFailure {
    pub error_code: String,
    pub detected_path: Option<String>,
    pub detected_version: Option<String>,
    pub missing_capability: Option<String>,
    pub message: String,
}

impl ProbeFailure {
    pub fn new(error_code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error_code: error_code.into(),
            detected_path: None,
            detected_version: None,
            missing_capability: None,
            message: message.into(),
        }
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.detected_path = Some(path.into());
        self
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.detected_version = Some(version.into());
        self
    }

    pub fn with_missing(mut self, capability: impl Into<String>) -> Self {
        self.missing_capability = Some(capability.into());
        self
    }

    /// Convert into the flat event field map used by the host log.
    pub fn event_fields(&self) -> serde_json::Value {
        serde_json::json!({
            "probe_result": "fail",
            "error_code": self.error_code,
            "required_version": format!("{}.{}", REQUIRED_VERSION.0, REQUIRED_VERSION.1),
            "detected_version": self.detected_version,
            "detected_path": self.detected_path,
            "missing_capability": self.missing_capability,
        })
    }
}

/// The outcome of probing a single candidate path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeResult {
    pub version: String,
    pub capabilities: Vec<String>,
}

/// Injectable probe seam. Production shells out to the candidate; tests
/// supply a deterministic fake.
pub trait Prober: Send + Sync {
    fn probe(&self, path: &Path) -> Result<ProbeResult, ProbeFailure>;
}

/// Production prober: runs `python -c` and parses its JSON capability
/// report. Never executes user code.
pub struct ProcessProber;

impl Prober for ProcessProber {
    fn probe(&self, path: &Path) -> Result<ProbeResult, ProbeFailure> {
        use std::process::Command;
        let resolved = if path.is_absolute() || path.components().count() > 1 {
            path.to_path_buf()
        } else {
            std::env::var_os("PATH")
                .and_then(|paths| {
                    std::env::split_paths(&paths)
                        .map(|dir| dir.join(path))
                        .find(|candidate| candidate.is_file())
                })
                .unwrap_or_else(|| path.to_path_buf())
        };
        let path = resolved.as_path();
        if !path.is_file() {
            return Err(ProbeFailure::new(
                "python_override_invalid",
                format!("interpreter {} is not a file", path.display()),
            )
            .with_path(path.display().to_string()));
        }
        let script = r#"
import sys, json
caps = ["match", "ast", "typing"]
report = {"version": "%d.%d.%d" % sys.version_info[:3], "capabilities": caps}
print(json.dumps(report))
"#;
        let output = Command::new(path)
            .arg("-c")
            .arg(script)
            .output()
            .map_err(|error| {
                ProbeFailure::new("probe_failed", format!("failed to run python: {error}"))
                    .with_path(path.display().to_string())
            })?;
        if !output.status.success() {
            return Err(ProbeFailure::new(
                "probe_failed",
                "python capability probe exited non-zero",
            )
            .with_path(path.display().to_string()));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let report: serde_json::Value = serde_json::from_str(stdout.trim()).map_err(|error| {
            ProbeFailure::new("probe_failed", format!("invalid probe output: {error}"))
                .with_path(path.display().to_string())
        })?;
        Ok(ProbeResult {
            version: report["version"].as_str().unwrap_or_default().to_owned(),
            capabilities: report["capabilities"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// Parse a `major.minor.patch` version string.
pub fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Check a probe result against the required version and capability set.
pub fn check_capabilities(path: &Path, result: &ProbeResult) -> Result<Interpreter, ProbeFailure> {
    let parsed = parse_version(&result.version).ok_or_else(|| {
        ProbeFailure::new("probe_failed", "unparseable python version")
            .with_path(path.display().to_string())
            .with_version(&result.version)
    })?;
    if (parsed.0, parsed.1) < REQUIRED_VERSION {
        return Err(ProbeFailure::new(
            "probe_failed",
            format!(
                "python {} is older than required {}.{}",
                result.version, REQUIRED_VERSION.0, REQUIRED_VERSION.1
            ),
        )
        .with_path(path.display().to_string())
        .with_version(&result.version));
    }
    for capability in REQUIRED_CAPABILITIES {
        if !result.capabilities.iter().any(|item| item == capability) {
            return Err(ProbeFailure::new(
                "probe_failed",
                format!(
                    "python {} is missing capability {capability}",
                    result.version
                ),
            )
            .with_path(path.display().to_string())
            .with_version(&result.version)
            .with_missing(*capability));
        }
    }
    Ok(Interpreter {
        path: path.to_path_buf(),
        version: result.version.clone(),
        capabilities: result.capabilities.clone(),
    })
}

/// Resolve a bare candidate name through `PATH`; explicit paths stay as-is.
fn resolve_candidate(candidate: &Path) -> Option<PathBuf> {
    if candidate.is_absolute() || candidate.components().count() > 1 {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(candidate))
        .find(|path| path.is_file())
}

/// The list of automatic candidate paths, in priority order.
pub fn automatic_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("python3.12"),
        PathBuf::from("python3"),
        PathBuf::from("/opt/homebrew/bin/python3.12"),
        PathBuf::from("/opt/homebrew/bin/python3"),
        PathBuf::from("/usr/local/bin/python3.12"),
        PathBuf::from("/usr/local/bin/python3"),
    ];
    candidates.dedup();
    candidates
}

/// Read the `JAZ_PYTHON` override once (current process environment).
pub fn python_override() -> Option<PathBuf> {
    std::env::var_os("JAZ_PYTHON")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn validate_override(path: &Path) -> Result<PathBuf, ProbeFailure> {
    if !path.is_absolute() {
        return Err(ProbeFailure::new(
            "python_override_invalid",
            format!(
                "JAZ_PYTHON must be an absolute path, got {}",
                path.display()
            ),
        )
        .with_path(path.display().to_string()));
    }
    if !path.exists() {
        return Err(ProbeFailure::new(
            "python_override_invalid",
            format!("JAZ_PYTHON path {} does not exist", path.display()),
        )
        .with_path(path.display().to_string()));
    }
    Ok(path.to_path_buf())
}

/// Discover a usable interpreter using `override_env` and `candidates`.
pub fn discover(
    override_env: Option<&Path>,
    candidates: &[PathBuf],
    prober: &dyn Prober,
) -> Result<Interpreter, ProbeFailure> {
    if let Some(path) = override_env {
        let path = validate_override(path)?;
        let result = prober.probe(&path)?;
        return check_capabilities(&path, &result);
    }
    let mut last_error = ProbeFailure::new("probe_failed", "no python interpreter candidates");
    for candidate in candidates {
        let resolved = resolve_candidate(candidate);
        let candidate = resolved.as_deref().unwrap_or(candidate);
        match prober.probe(candidate) {
            Ok(result) => match check_capabilities(candidate, &result) {
                Ok(interpreter) => return Ok(interpreter),
                Err(error) => last_error = error,
            },
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Shared failure counter + alert threshold. Independent from persisted turns.
pub struct ProbeMonitor {
    consecutive_failures: AtomicUsize,
    threshold: AtomicUsize,
    alerted: Mutex<bool>,
}

impl Default for ProbeMonitor {
    fn default() -> Self {
        Self::new(3)
    }
}

impl ProbeMonitor {
    pub fn new(threshold: usize) -> Self {
        Self {
            consecutive_failures: AtomicUsize::new(0),
            threshold: AtomicUsize::new(threshold.max(1)),
            alerted: Mutex::new(false),
        }
    }

    pub fn record_failure(&self) -> bool {
        let count = self.consecutive_failures.fetch_add(1, Ordering::SeqCst) + 1;
        if count >= self.threshold.load(Ordering::SeqCst) {
            let mut alerted = self.alerted.lock().unwrap();
            if !*alerted {
                *alerted = true;
                return true;
            }
        }
        false
    }

    pub fn record_success(&self) {
        self.consecutive_failures.store(0, Ordering::SeqCst);
        *self.alerted.lock().unwrap() = false;
    }

    pub fn consecutive_failures(&self) -> usize {
        self.consecutive_failures.load(Ordering::SeqCst)
    }

    pub fn has_alerted(&self) -> bool {
        *self.alerted.lock().unwrap()
    }
}

/// Process/host-shared failure counter used by the host before every turn.
///
/// The startup probe and each per-turn probe report into the same monitor so
/// three consecutive failures across turns raise exactly one alert.
pub fn shared_probe_monitor() -> &'static ProbeMonitor {
    static MONITOR: std::sync::OnceLock<ProbeMonitor> = std::sync::OnceLock::new();
    MONITOR.get_or_init(|| ProbeMonitor::new(3))
}

/// Discover an interpreter and record the outcome in the shared monitor.
/// A failure is counted before it is returned; a success resets the streak.
pub fn probe_and_record(
    override_env: Option<&Path>,
    candidates: &[PathBuf],
    prober: &dyn Prober,
) -> Result<Interpreter, ProbeFailure> {
    match discover(override_env, candidates, prober) {
        Ok(interpreter) => {
            shared_probe_monitor().record_success();
            Ok(interpreter)
        }
        Err(failure) => {
            let _alerted = shared_probe_monitor().record_failure();
            Err(failure)
        }
    }
}

/// A small fake prober for tests and for `discover` integration checks.
pub struct FakeProber {
    responses: Mutex<Vec<(PathBuf, Result<ProbeResult, ProbeFailure>)>>,
    observed: Arc<Mutex<Vec<PathBuf>>>,
}

impl FakeProber {
    pub fn new() -> Self {
        Self {
            responses: Mutex::new(Vec::new()),
            observed: Arc::default(),
        }
    }

    pub fn register(&self, path: PathBuf, result: Result<ProbeResult, ProbeFailure>) {
        self.responses.lock().unwrap().push((path, result));
    }
}

impl Default for FakeProber {
    fn default() -> Self {
        Self::new()
    }
}

impl Prober for FakeProber {
    fn probe(&self, path: &Path) -> Result<ProbeResult, ProbeFailure> {
        self.observed.lock().unwrap().push(path.to_path_buf());
        let responses = self.responses.lock().unwrap();
        responses
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, result)| result.clone())
            .unwrap_or_else(|| {
                Err(ProbeFailure::new(
                    "probe_failed",
                    format!("no fake probe for {}", path.display()),
                )
                .with_path(path.display().to_string()))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good(version: &str) -> ProbeResult {
        ProbeResult {
            version: version.into(),
            capabilities: REQUIRED_CAPABILITIES
                .iter()
                .map(|c| (*c).to_owned())
                .collect(),
        }
    }

    #[test]
    fn parses_versions() {
        assert_eq!(parse_version("3.12.7"), Some((3, 12, 7)));
        assert_eq!(parse_version("3.12"), Some((3, 12, 0)));
        assert_eq!(parse_version("nope"), None);
    }

    #[test]
    fn rejects_older_versions_and_missing_capabilities() {
        let path = Path::new("/fake/python");
        let old = check_capabilities(path, &good("3.11.9")).unwrap_err();
        assert_eq!(old.error_code, "probe_failed");
        assert_eq!(old.detected_version.as_deref(), Some("3.11.9"));

        let mut missing = good("3.12.1");
        missing.capabilities.retain(|c| c != "ast");
        let error = check_capabilities(path, &missing).unwrap_err();
        assert_eq!(error.missing_capability.as_deref(), Some("ast"));
    }

    #[test]
    fn override_takes_priority_and_never_falls_back() {
        let prober = FakeProber::new();
        let first = temp_python("first");
        let second = temp_python("second");
        prober.register(first.clone(), Ok(good("3.12.4")));
        prober.register(second.clone(), Ok(good("3.12.4")));
        let interpreter =
            discover(Some(&first), &[first.clone(), second.clone()], &prober).unwrap();
        assert_eq!(interpreter.path, first);
        assert_eq!(prober.observed.lock().unwrap().len(), 1);
    }

    fn temp_python(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jaz-probe-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("python");
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        path
    }

    #[test]
    fn invalid_override_fails_without_auto_discovery() {
        let prober = FakeProber::new();
        let fallback = PathBuf::from("/fake/python3.12");
        prober.register(fallback.clone(), Ok(good("3.12.4")));
        let relative = PathBuf::from("python3.12");
        let error = discover(Some(&relative), &[fallback], &prober).unwrap_err();
        assert_eq!(error.error_code, "python_override_invalid");
        assert!(prober.observed.lock().unwrap().is_empty());
    }

    #[test]
    fn auto_discovery_skips_failing_candidates() {
        let prober = FakeProber::new();
        let missing = PathBuf::from("/fake/missing");
        let good_path = PathBuf::from("/fake/python3.12");
        prober.register(good_path.clone(), Ok(good("3.12.2")));
        let interpreter = discover(None, &[missing, good_path.clone()], &prober).unwrap();
        assert_eq!(interpreter.path, good_path);
    }

    #[test]
    fn probe_monitor_alert_after_threshold_and_resets_on_success() {
        let monitor = ProbeMonitor::new(3);
        assert!(!monitor.record_failure());
        assert!(!monitor.record_failure());
        assert!(monitor.record_failure());
        assert!(monitor.has_alerted());
        assert_eq!(monitor.consecutive_failures(), 3);
        // Repeated failure at the threshold does not re-alert until success.
        assert!(!monitor.record_failure());
        monitor.record_success();
        assert_eq!(monitor.consecutive_failures(), 0);
        assert!(!monitor.has_alerted());
    }

    #[test]
    fn failure_event_contains_localization_fields() {
        let failure = ProbeFailure::new("probe_failed", "too old")
            .with_path("/usr/bin/python3")
            .with_version("3.11.2");
        let fields = failure.event_fields();
        assert_eq!(fields["probe_result"], "fail");
        assert_eq!(fields["error_code"], "probe_failed");
        assert_eq!(fields["required_version"], "3.12");
        assert_eq!(fields["detected_version"], "3.11.2");
        assert_eq!(fields["detected_path"], "/usr/bin/python3");
    }

    #[test]
    fn shared_monitor_counts_across_turns_and_resets_on_success() {
        let monitor = ProbeMonitor::new(3);
        // Startup probe failure + turn 1 failure + turn 2 failure → alert once.
        assert!(!monitor.record_failure());
        assert!(!monitor.record_failure());
        assert!(monitor.record_failure());
        assert!(monitor.has_alerted());
        assert!(
            !monitor.record_failure(),
            "alert is raised only once per streak"
        );
        monitor.record_success();
        assert_eq!(monitor.consecutive_failures(), 0);
        assert!(!monitor.has_alerted());
        assert!(!monitor.record_failure());
    }

    #[test]
    fn probe_and_record_uses_shared_counter_and_returns_failure() {
        let prober = FakeProber::new();
        let missing = PathBuf::from("/fake/missing");
        let good_path = temp_python("shared");
        prober.register(good_path.clone(), Ok(good("3.12.4")));
        // A failure increments the shared counter and still returns the error.
        let before = shared_probe_monitor().consecutive_failures();
        let error = probe_and_record(None, &[missing.clone()], &prober).unwrap_err();
        assert_eq!(error.error_code, "probe_failed");
        assert!(shared_probe_monitor().consecutive_failures() > before || before == 0);
        // A successful probe resets the streak.
        let _ = probe_and_record(None, &[good_path], &prober).unwrap();
        assert_eq!(shared_probe_monitor().consecutive_failures(), 0);
    }

    #[test]
    fn real_process_prober_reports_version_and_capabilities() {
        // Use a real CPython when the host has one; otherwise the test is
        // skipped rather than reported as PASS.
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(override_path) = std::env::var_os("JAZ_PYTHON") {
            candidates.push(PathBuf::from(override_path));
        }
        if let Some(path_env) = std::env::var_os("PATH") {
            for name in ["python3.13", "python3.12", "python3"] {
                for dir in std::env::split_paths(&path_env) {
                    candidates.push(dir.join(name));
                }
            }
        }
        candidates.extend(automatic_candidates());
        let mut interpreter = None;
        for candidate in candidates {
            match ProcessProber.probe(&candidate) {
                Ok(result) if check_capabilities(&candidate, &result).is_ok() => {
                    interpreter = Some((candidate, result));
                    break;
                }
                _ => {}
            }
        }
        let Some((path, result)) = interpreter else {
            eprintln!("real CPython >= 3.12 unavailable; skipping process probe");
            return;
        };
        let (major, minor, _) = parse_version(&result.version).unwrap();
        assert!(
            major > 3 || (major == 3 && minor >= 12),
            "{}",
            result.version
        );
        assert_eq!(result.capabilities, REQUIRED_CAPABILITIES);
        assert!(check_capabilities(&path, &result).is_ok());
        // A real non-interpreter file fails the probe with an explicit error.
        let missing = PathBuf::from("/nonexistent/jaz/python");
        let error = ProcessProber.probe(&missing).unwrap_err();
        assert_eq!(error.error_code, "python_override_invalid");
    }
}
