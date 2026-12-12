//! Diagnostics for the host `status` response.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use xai_desktop_core::error::{DesktopErrorCode, ErrorCategory};
use xai_desktop_core::path::StateLayout;
use xai_desktop_core::registry::Platform;
use xai_desktop_core::{
    ENVELOPE_VERSION, HOST_PROTOCOL_VERSION, STATE_LAYOUT_VERSION, TOOL_CONTRACT_VERSION,
};
use xai_desktop_platform::matrix;
use xai_desktop_platform::traits::Capability;

pub const UPSTREAM_TAG: &str = "v1.4.0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_contract_version: Option<String>,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn failed(&self) -> Vec<&DoctorCheck> {
        self.checks.iter().filter(|check| !check.ok).collect()
    }

    pub fn codes(&self) -> Vec<&str> {
        self.failed()
            .into_iter()
            .filter_map(|check| check.code.as_deref())
            .collect()
    }

    pub fn render(&self) -> String {
        let mut lines = vec![format!(
            "desktop doctor: {} ({})",
            if self.ok { "ok" } else { "failed" },
            self.platform
        )];
        for check in &self.checks {
            let code = check
                .code
                .as_deref()
                .map(|code| format!(" [{code}]"))
                .unwrap_or_default();
            lines.push(format!(
                "  {} {}{code}: {}",
                if check.ok { "PASS" } else { "FAIL" },
                check.name,
                check.detail
            ));
        }
        lines.join("\n")
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|error| {
            json!({
                "ok": false,
                "platform": self.platform,
                "checks": [{
                    "name": "serialize",
                    "ok": false,
                    "code": DesktopErrorCode::Internal.as_str(),
                    "detail": error.to_string()
                }]
            })
        })
    }
}

pub fn diagnose_status(status: &Value) -> DoctorReport {
    let platform_text = status
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let host_version = status
        .get("host_version")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let protocol_version = status
        .get("protocol_version")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let tool_contract_version = status
        .get("tool_contract_version")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let checks = vec![
        check_required("host_version", host_version.as_deref(), "host version"),
        check_protocol(protocol_version),
        check_versions(status),
        check_platform(&platform_text),
        check_state_root(status),
        check_helper(status),
        check_permissions(status),
        check_surfaces(status),
    ];
    let ok = checks.iter().all(|check| check.ok);
    DoctorReport {
        ok,
        platform: platform_text,
        host_version,
        protocol_version,
        tool_contract_version,
        checks,
    }
}

pub fn diagnose_json(raw: &str) -> Result<DoctorReport, serde_json::Error> {
    let status: Value = serde_json::from_str(raw)?;
    Ok(diagnose_status(&status))
}

fn check_required(name: &str, value: Option<&str>, label: &str) -> DoctorCheck {
    match value.filter(|value| !value.trim().is_empty()) {
        Some(value) => pass(name, format!("{label}: {value}")),
        None => fail(
            name,
            DesktopErrorCode::VersionMismatch,
            format!("missing {label}"),
        ),
    }
}

fn check_protocol(actual: Option<u32>) -> DoctorCheck {
    match actual {
        Some(value) if value == HOST_PROTOCOL_VERSION => pass(
            "protocol",
            format!("protocol {value} matches host {HOST_PROTOCOL_VERSION}"),
        ),
        Some(value) => fail(
            "protocol",
            DesktopErrorCode::ProtocolMismatch,
            format!("protocol {value} does not match host {HOST_PROTOCOL_VERSION}"),
        ),
        None => fail(
            "protocol",
            DesktopErrorCode::ProtocolMismatch,
            "status did not report protocol_version".to_owned(),
        ),
    }
}

fn check_versions(status: &Value) -> DoctorCheck {
    let contract = status
        .get("tool_contract_version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let envelope = status
        .get("envelope_version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let layout = status
        .get("state_layout_version")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let upstream = status
        .get("upstream_tag")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let contract_ok = contract_major(contract).is_some()
        && contract_major(contract) == contract_major(TOOL_CONTRACT_VERSION);
    let ok = contract_ok
        && envelope == ENVELOPE_VERSION
        && layout == Some(STATE_LAYOUT_VERSION)
        && upstream == UPSTREAM_TAG;
    let detail = format!(
        "contract {contract} / envelope {envelope} / layout {} / upstream {upstream}",
        layout.map_or_else(|| "missing".to_owned(), |value| value.to_string())
    );
    if ok {
        pass("versions", detail)
    } else {
        fail("versions", DesktopErrorCode::VersionMismatch, detail)
    }
}

fn contract_major(version: &str) -> Option<u64> {
    xai_desktop_core::contract::SemVer::parse(version).map(|parsed| parsed.major)
}

fn check_platform(platform: &str) -> DoctorCheck {
    let parsed = match platform {
        "macos" => Some(Platform::Macos),
        "windows" => Some(Platform::Windows),
        "linux_x11" => Some(Platform::LinuxX11),
        "linux_wayland" => Some(Platform::LinuxWayland),
        _ => None,
    };
    let Some(platform) = parsed else {
        return fail(
            "platform",
            DesktopErrorCode::PlatformNotSupported,
            format!("unrecognized platform: {platform}"),
        );
    };
    let matrix = matrix::for_platform(platform);
    let observe_ok = matrix.supports(Capability::Observe);
    let action_ok = platform == Platform::LinuxWayland || matrix.supports(Capability::Act);
    let detail = if platform == Platform::LinuxWayland {
        format!(
            "{} priority {}; observe/screenshot only",
            platform.as_str(),
            matrix.priority
        )
    } else {
        format!(
            "{} priority {} min {}",
            platform.as_str(),
            matrix.priority,
            matrix.min_version
        )
    };
    DoctorCheck {
        name: "platform".to_owned(),
        ok: observe_ok && action_ok,
        code: (!observe_ok || !action_ok)
            .then(|| DesktopErrorCode::PlatformNotSupported.as_str().to_owned()),
        detail,
    }
}

fn check_state_root(status: &Value) -> DoctorCheck {
    let Some(root) = status.get("state_root").and_then(Value::as_str) else {
        return fail(
            "state_root",
            DesktopErrorCode::StateRootUnsafe,
            "status did not report state_root".to_owned(),
        );
    };
    let layout = StateLayout::new(root);
    match layout.check_permissions() {
        Ok(()) => pass("state_root", format!("{root} is private")),
        Err(error) => fail(
            "state_root",
            DesktopErrorCode::StateRootUnsafe,
            error.message,
        ),
    }
}

fn check_helper(status: &Value) -> DoctorCheck {
    let Some(helper) = status.get("helper") else {
        return fail(
            "helper",
            DesktopErrorCode::VersionMismatch,
            "status did not report helper metadata".to_owned(),
        );
    };
    let actual = helper.get("sha256").and_then(Value::as_str);
    let expected = helper.get("expected_sha256").and_then(Value::as_str);
    let bundled = helper
        .get("bundled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !bundled {
        return fail(
            "helper",
            DesktopErrorCode::VersionMismatch,
            "helper binary is not bundled".to_owned(),
        );
    }
    match (actual, expected) {
        (Some(actual), Some(expected)) if actual == expected && !actual.is_empty() => {
            pass("helper", format!("helper hash {}", short_hash(actual)))
        }
        (Some(actual), Some(expected)) => fail(
            "helper",
            DesktopErrorCode::VersionMismatch,
            format!(
                "helper hash {} does not match {}",
                short_hash(actual),
                short_hash(expected)
            ),
        ),
        _ => fail(
            "helper",
            DesktopErrorCode::VersionMismatch,
            "helper sha256/expected_sha256 missing".to_owned(),
        ),
    }
}

fn check_permissions(status: &Value) -> DoctorCheck {
    let Some(permissions) = status.get("permissions") else {
        return fail(
            "permissions",
            DesktopErrorCode::PermDenied,
            "status did not report permissions".to_owned(),
        );
    };
    let count = match permissions {
        Value::Object(map) => map.len(),
        Value::Array(values) => values.len(),
        _ => 0,
    };
    if count == 0 {
        fail(
            "permissions",
            DesktopErrorCode::PermDenied,
            "permission report is empty".to_owned(),
        )
    } else {
        pass(
            "permissions",
            format!("{count} permission surfaces reported"),
        )
    }
}

fn check_surfaces(status: &Value) -> DoctorCheck {
    let Some(surfaces) = status.get("surfaces").and_then(Value::as_array) else {
        return fail(
            "surfaces",
            DesktopErrorCode::ProtocolMismatch,
            "status did not report surfaces".to_owned(),
        );
    };
    let observe = surfaces
        .iter()
        .filter_map(Value::as_str)
        .any(|surface| surface == "observe" || surface == "ax" || surface == "uia");
    if observe {
        pass(
            "surfaces",
            format!("{} surfaces; observe available", surfaces.len()),
        )
    } else {
        fail(
            "surfaces",
            DesktopErrorCode::PlatformNotSupported,
            "no observe-capable surface reported".to_owned(),
        )
    }
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

fn pass(name: &str, detail: String) -> DoctorCheck {
    DoctorCheck {
        name: name.to_owned(),
        ok: true,
        code: None,
        detail,
    }
}

fn fail(name: &str, code: DesktopErrorCode, detail: String) -> DoctorCheck {
    DoctorCheck {
        name: name.to_owned(),
        ok: false,
        code: Some(code.as_str().to_owned()),
        detail,
    }
}

pub fn code_category(code: &str) -> ErrorCategory {
    DesktopErrorCode::from_code(code)
        .map(DesktopErrorCode::category)
        .unwrap_or(ErrorCategory::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use xai_desktop_core::path::StateLayout;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "xai-desktop-doctor-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn status(root: &Path) -> Value {
        json!({
            "host_version": "0.1.0",
            "protocol_version": HOST_PROTOCOL_VERSION,
            "tool_contract_version": TOOL_CONTRACT_VERSION,
            "envelope_version": ENVELOPE_VERSION,
            "state_layout_version": STATE_LAYOUT_VERSION,
            "upstream_tag": UPSTREAM_TAG,
            "platform": "macos",
            "state_root": root.display().to_string(),
            "helper": {
                "bundled": true,
                "sha256": "0123456789abcdef0123456789abcdef",
                "expected_sha256": "0123456789abcdef0123456789abcdef"
            },
            "permissions": {
                "accessibility": "granted",
                "screen_capture": "unknown"
            },
            "surfaces": ["ax", "screen_capture"]
        })
    }

    #[test]
    fn healthy_status_passes() {
        let root = temp_root("healthy");
        StateLayout::new(&root).ensure().unwrap();
        let report = diagnose_status(&status(&root));
        assert!(report.ok, "{:?}", report.failed());
        assert_eq!(report.checks.len(), 8);
        assert!(report.render().contains("desktop doctor: ok (macos)"));
        assert!(report.to_json()["ok"].as_bool().unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wrong_protocol_fails_closed() {
        let root = temp_root("protocol");
        StateLayout::new(&root).ensure().unwrap();
        let mut value = status(&root);
        value["protocol_version"] = json!(2);
        let report = diagnose_status(&value);
        assert!(!report.ok);
        assert_eq!(report.codes(), vec!["PROTOCOL_MISMATCH"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_state_root_reports_unsafe() {
        let root = temp_root("missing");
        let report = diagnose_json(&status(&root).to_string()).unwrap();
        assert!(!report.ok);
        assert!(report.codes().contains(&"STATE_ROOT_UNSAFE"));
        assert!(!root.exists());
    }

    #[test]
    fn helper_or_upstream_mismatch_reports_version_mismatch() {
        let root = temp_root("version");
        StateLayout::new(&root).ensure().unwrap();
        let mut value = status(&root);
        value["helper"]["sha256"] = json!("ffffffffffffffffffffffffffffffff");
        value["upstream_tag"] = json!("v1.5.0");
        let report = diagnose_status(&value);
        assert!(!report.ok);
        assert!(report.codes().contains(&"VERSION_MISMATCH"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wayland_is_healthy_but_observe_only() {
        let root = temp_root("wayland");
        StateLayout::new(&root).ensure().unwrap();
        let mut value = status(&root);
        value["platform"] = json!("linux_wayland");
        value["surfaces"] = json!(["observe", "screen_capture"]);
        let report = diagnose_status(&value);
        assert!(report.ok, "{:?}", report.failed());
        let platform = report
            .checks
            .iter()
            .find(|check| check.name == "platform")
            .unwrap();
        assert!(platform.detail.contains("observe/screenshot only"));
        let _ = fs::remove_dir_all(&root);
    }

    // IT-123 / TC-013: doctor names the failing area and its category so a
    // denial can be correlated with the trace/metric record without a second
    // lookup.
    #[test]
    fn it_123_doctor_failure_carries_area_code_and_category() {
        let root = temp_root("denied");
        StateLayout::new(&root).ensure().unwrap();
        let mut value = status(&root);
        value["protocol_version"] = json!(2);
        let report = diagnose_status(&value);
        assert!(!report.ok);
        let failed = report.failed();
        assert!(failed.iter().any(|check| check.name == "protocol"));
        assert!(report.codes().contains(&"PROTOCOL_MISMATCH"));
        assert_eq!(
            code_category("PERM_DENIED"),
            ErrorCategory::Permission,
            "doctor category must match the observability mapping"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
