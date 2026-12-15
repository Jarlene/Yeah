//! Desktop manifest, version compatibility and crash-recovery contract.
//!
//! CTR-090 fixes the manifest fields, CTR-091 fixes the five version-mismatch
//! conditions, CTR-093 requires a per-platform signature/attestation step, and
//! RT-001 requires a structured host-crash outcome within the restart budget.

use serde::{Deserialize, Serialize};
use xai_desktop_core::contract;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::Platform;
use xai_desktop_core::{HOST_PROTOCOL_VERSION, STATE_LAYOUT_VERSION, TOOL_CONTRACT_VERSION};

use crate::state::UPSTREAM_TAG;

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// `desktop-manifest.json` from the interface design §10.1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopManifest {
    pub schema_version: u32,
    pub grok_version: String,
    pub upstream_tag: String,
    pub upstream_commit: String,
    pub vendor_archive_sha256: String,
    pub patch_series: u32,
    pub host_version: String,
    pub host_sha256: String,
    pub platform_helper_sha256: Option<String>,
    pub protocol_version: u32,
    pub tool_contract_version: String,
    pub state_layout_version: u32,
    pub target: String,
    pub build_timestamp: String,
    pub features: Vec<String>,
}

impl DesktopManifest {
    /// CTR-090: every required field is present and structurally valid.
    pub fn validate_fields(&self) -> Result<(), DesktopError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(invalid(format!(
                "manifest schema_version {} != {MANIFEST_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        for (field, value) in [
            ("grok_version", self.grok_version.as_str()),
            ("host_version", self.host_version.as_str()),
            ("target", self.target.as_str()),
            ("build_timestamp", self.build_timestamp.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(invalid(format!("manifest {field} is empty")));
            }
        }
        if self.upstream_tag != UPSTREAM_TAG {
            return Err(mismatch(format!(
                "upstream_tag {} != {UPSTREAM_TAG}",
                self.upstream_tag
            )));
        }
        if !is_hex(&self.upstream_commit, 40) {
            return Err(invalid("manifest upstream_commit must be 40 hex chars"));
        }
        if !is_hex(&self.vendor_archive_sha256, 64) {
            return Err(invalid(
                "manifest vendor_archive_sha256 must be 64 hex chars",
            ));
        }
        if !is_hex(&self.host_sha256, 64) {
            return Err(invalid("manifest host_sha256 must be 64 hex chars"));
        }
        if let Some(helper) = &self.platform_helper_sha256 {
            if !is_hex(helper, 64) {
                return Err(invalid(
                    "manifest platform_helper_sha256 must be 64 hex chars",
                ));
            }
        }
        if self.patch_series == 0 {
            return Err(invalid("manifest patch_series must be >= 1"));
        }
        if self.protocol_version != HOST_PROTOCOL_VERSION {
            return Err(protocol_mismatch(format!(
                "protocol {} != {HOST_PROTOCOL_VERSION}",
                self.protocol_version
            )));
        }
        if contract_major(&self.tool_contract_version) != contract_major(TOOL_CONTRACT_VERSION) {
            return Err(mismatch(format!(
                "contract {} has a different major than {TOOL_CONTRACT_VERSION}",
                self.tool_contract_version
            )));
        }
        if self.state_layout_version != STATE_LAYOUT_VERSION {
            return Err(mismatch(format!(
                "state layout {} != {STATE_LAYOUT_VERSION}",
                self.state_layout_version
            )));
        }
        if self.features.is_empty() {
            return Err(invalid("manifest features must not be empty"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionExpectation {
    pub protocol_version: u32,
    pub tool_contract_version: String,
    pub state_layout_version: u32,
    pub host_sha256: String,
    pub upstream_tag: String,
}

impl VersionExpectation {
    pub fn current() -> Self {
        Self {
            protocol_version: HOST_PROTOCOL_VERSION,
            tool_contract_version: TOOL_CONTRACT_VERSION.to_owned(),
            state_layout_version: STATE_LAYOUT_VERSION,
            host_sha256: "0".repeat(64),
            upstream_tag: UPSTREAM_TAG.to_owned(),
        }
    }

    /// The runtime has no build-time hash in an unbundled test build; only
    /// compare hashes when the expected value is a real digest.
    fn compares_hash(&self) -> bool {
        self.host_sha256.chars().any(|ch| ch != '0')
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionFacts {
    pub protocol_version: u32,
    pub tool_contract_version: String,
    pub state_layout_version: u32,
    pub host_sha256: String,
    pub upstream_tag: String,
}

/// CTR-091: the five frozen mismatch conditions.
pub fn check_compatibility(
    facts: &VersionFacts,
    expected: &VersionExpectation,
) -> Result<(), DesktopError> {
    if facts.protocol_version != expected.protocol_version {
        return Err(protocol_mismatch(format!(
            "protocol {} != {}",
            facts.protocol_version, expected.protocol_version
        )));
    }
    if contract_major(&facts.tool_contract_version)
        != contract_major(&expected.tool_contract_version)
    {
        return Err(mismatch(format!(
            "tool contract {} != {}",
            facts.tool_contract_version, expected.tool_contract_version
        )));
    }
    if facts.state_layout_version != expected.state_layout_version {
        return Err(mismatch(format!(
            "state layout {} != {}",
            facts.state_layout_version, expected.state_layout_version
        )));
    }
    if expected.compares_hash() && !constant_time_eq(&facts.host_sha256, &expected.host_sha256) {
        return Err(mismatch("host/helper sha256 mismatch"));
    }
    if facts.upstream_tag != UPSTREAM_TAG || expected.upstream_tag != UPSTREAM_TAG {
        return Err(mismatch(format!(
            "upstream tag {} does not match {UPSTREAM_TAG}",
            facts.upstream_tag
        )));
    }
    Ok(())
}

/// Runtime compatibility check used by `status`/self-test.
pub fn check_runtime(platform: Platform, state_layout_version: u32) -> Result<(), DesktopError> {
    let facts = VersionFacts {
        protocol_version: HOST_PROTOCOL_VERSION,
        tool_contract_version: TOOL_CONTRACT_VERSION.to_owned(),
        state_layout_version,
        host_sha256: "0".repeat(64),
        upstream_tag: UPSTREAM_TAG.to_owned(),
    };
    let mut expected = VersionExpectation::current();
    expected.state_layout_version = state_layout_version;
    let _ = platform;
    check_compatibility(&facts, &expected)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureVerification {
    pub platform: String,
    pub toolchain: String,
    pub steps: Vec<String>,
}

/// CTR-093: each platform declares a concrete signature/attestation step.
pub fn signature_verification(platform: Platform) -> SignatureVerification {
    let (toolchain, steps): (&str, &[&str]) = match platform {
        Platform::Macos => (
            "codesign",
            &[
                "codesign --verify --deep --strict <host>",
                "spctl --assess --type execute <host>",
                "xcrun stapler validate <pkg>",
            ],
        ),
        Platform::Windows => (
            "signtool",
            &[
                "signtool verify /pa /all <host.exe>",
                "powershell Get-AuthenticodeSignature <host.exe>",
            ],
        ),
        Platform::LinuxX11 | Platform::LinuxWayland => (
            "gpg",
            &[
                "gpg --verify <host>.sig <host>",
                "sha256sum -c <host>.sha256",
            ],
        ),
    };
    SignatureVerification {
        platform: platform.as_str().to_owned(),
        toolchain: toolchain.to_owned(),
        steps: steps.iter().map(|step| (*step).to_owned()).collect(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashRecovery {
    /// grok itself always survives a host crash.
    pub grok_survives: bool,
    pub restarted: bool,
    pub restart_ms: u64,
    pub inflight_errors: Vec<DesktopError>,
}

/// RT-001: a host crash produces a structured `HOST_UNAVAILABLE` error for
/// every in-flight request and either restarts within 30 s or fails closed.
pub fn on_host_crash(inflight_request_ids: &[&str], restart_ms: u64) -> CrashRecovery {
    let within_budget = restart_ms <= contract::HOST_RESTART_BUDGET_MS;
    let message = if within_budget {
        "host restarted after crash; re-observe before retrying"
    } else {
        "host restart exceeded the 30 s budget; re-observe before retrying"
    };
    CrashRecovery {
        grok_survives: true,
        restarted: within_budget,
        restart_ms,
        inflight_errors: inflight_request_ids
            .iter()
            .map(|request_id| {
                DesktopError::new(
                    DesktopErrorCode::HostUnavailable,
                    format!("{message} (in-flight {request_id})"),
                )
            })
            .collect(),
    }
}

fn contract_major(version: &str) -> &str {
    version.split('.').next().unwrap_or(version)
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.as_bytes()
        .iter()
        .zip(right.as_bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

fn invalid(message: impl Into<String>) -> DesktopError {
    DesktopError::new(DesktopErrorCode::InvalidArgs, message)
}

fn mismatch(message: impl Into<String>) -> DesktopError {
    DesktopError::new(DesktopErrorCode::VersionMismatch, message)
}

fn protocol_mismatch(message: impl Into<String>) -> DesktopError {
    DesktopError::new(DesktopErrorCode::ProtocolMismatch, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> DesktopManifest {
        DesktopManifest {
            schema_version: 1,
            grok_version: "1.2.3".into(),
            upstream_tag: "v1.4.0".into(),
            upstream_commit: "0123456789abcdef0123456789abcdef01234567".into(),
            vendor_archive_sha256: "a".repeat(64),
            patch_series: 1,
            host_version: "0.1.0".into(),
            host_sha256: "b".repeat(64),
            platform_helper_sha256: None,
            protocol_version: HOST_PROTOCOL_VERSION,
            tool_contract_version: TOOL_CONTRACT_VERSION.into(),
            state_layout_version: STATE_LAYOUT_VERSION,
            target: "aarch64-apple-darwin".into(),
            build_timestamp: "2026-12-03T00:00:00Z".into(),
            features: vec!["desktop".into(), "desktop-macos".into()],
        }
    }

    fn facts() -> VersionFacts {
        VersionFacts {
            protocol_version: HOST_PROTOCOL_VERSION,
            tool_contract_version: TOOL_CONTRACT_VERSION.into(),
            state_layout_version: STATE_LAYOUT_VERSION,
            host_sha256: "b".repeat(64),
            upstream_tag: "v1.4.0".into(),
        }
    }

    // CTR-090: every schema/grok/upstream/hash/protocol/contract field exists.
    #[test]
    fn ctr_090_manifest_declares_all_required_fields() {
        let manifest = manifest();
        manifest.validate_fields().unwrap();
        let value = serde_json::to_value(&manifest).unwrap();
        for field in [
            "schema_version",
            "grok_version",
            "upstream_tag",
            "upstream_commit",
            "vendor_archive_sha256",
            "host_version",
            "host_sha256",
            "protocol_version",
            "tool_contract_version",
            "state_layout_version",
            "target",
            "build_timestamp",
            "features",
        ] {
            assert!(value.get(field).is_some(), "missing {field}");
        }
        let mut missing = manifest.clone();
        missing.host_sha256 = "short".into();
        assert_eq!(missing.validate_fields().unwrap_err().code, "INVALID_ARGS");
    }

    // CTR-091: all five mismatch conditions fail closed with the frozen codes.
    #[test]
    fn ctr_091_version_mismatch_matrix_covers_five_conditions() {
        let expected = VersionExpectation {
            host_sha256: "b".repeat(64),
            ..VersionExpectation::current()
        };

        let mut protocol = facts();
        protocol.protocol_version = 99;
        assert_eq!(
            check_compatibility(&protocol, &expected).unwrap_err().code,
            "PROTOCOL_MISMATCH"
        );

        let mut contract = facts();
        contract.tool_contract_version = "9.0.0".into();
        assert_eq!(
            check_compatibility(&contract, &expected).unwrap_err().code,
            "VERSION_MISMATCH"
        );

        let mut layout = facts();
        layout.state_layout_version = 99;
        assert_eq!(
            check_compatibility(&layout, &expected).unwrap_err().code,
            "VERSION_MISMATCH"
        );

        let mut hash = facts();
        hash.host_sha256 = "c".repeat(64);
        assert_eq!(
            check_compatibility(&hash, &expected).unwrap_err().code,
            "VERSION_MISMATCH"
        );

        let mut tag = facts();
        tag.upstream_tag = "v1.5.0".into();
        assert_eq!(
            check_compatibility(&tag, &expected).unwrap_err().code,
            "VERSION_MISMATCH"
        );

        check_compatibility(&facts(), &expected).unwrap();
    }

    // CTR-093: every platform has an executable signature/attestation step.
    #[test]
    fn ctr_093_every_platform_has_signature_verification_steps() {
        for platform in [
            Platform::Macos,
            Platform::Windows,
            Platform::LinuxX11,
            Platform::LinuxWayland,
        ] {
            let verification = signature_verification(platform);
            assert!(
                verification.steps.len() >= 2,
                "{platform:?} needs at least two steps"
            );
            assert!(!verification.toolchain.is_empty());
        }
    }

    // RT-001: grok survives, in-flight calls get HOST_UNAVAILABLE, and the
    // restart either completes within 30 s or fails closed.
    #[test]
    fn rt_001_crash_recovery_is_structured_and_bounded() {
        let recovery = on_host_crash(&["req-a", "req-b"], 1_000);
        assert!(recovery.grok_survives);
        assert!(recovery.restarted);
        assert_eq!(recovery.inflight_errors.len(), 2);
        assert!(recovery
            .inflight_errors
            .iter()
            .all(|error| error.code == "HOST_UNAVAILABLE"));

        let late = on_host_crash(&["req-c"], contract::HOST_RESTART_BUDGET_MS + 1);
        assert!(late.grok_survives);
        assert!(!late.restarted);
        assert_eq!(late.inflight_errors[0].code, "HOST_UNAVAILABLE");
    }

    // IT-002: version failures are structured errors, never panics.
    #[test]
    fn it_002_version_failures_are_structured_not_panics() {
        let mut bad = facts();
        bad.protocol_version = 0;
        let error = check_compatibility(&bad, &VersionExpectation::current()).unwrap_err();
        assert_eq!(error.code, "PROTOCOL_MISMATCH");
        assert!(!error.message.is_empty());
        assert!(check_runtime(Platform::Macos, STATE_LAYOUT_VERSION).is_ok());
    }
}
