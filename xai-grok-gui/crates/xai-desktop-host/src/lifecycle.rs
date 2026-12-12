//! Host handshake and initialization state.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::Platform;
use xai_desktop_core::{HOST_PROTOCOL_VERSION, TOOL_CONTRACT_VERSION};

#[derive(Clone, Debug, Deserialize)]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub tool_contract_version: String,
    #[serde(default)]
    pub grok_version: Option<String>,
    pub nonce: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub platform: String,
    pub surfaces: Vec<String>,
    pub sandbox_providers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub host_version: String,
    pub protocol_version: u32,
    pub upstream_tag: String,
    pub tool_contract_version: String,
    pub state_layout_version: u32,
    pub capabilities: Capabilities,
    pub nonce_echo: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandshakeFailure {
    pub error: DesktopError,
    pub disconnect: bool,
}

impl HandshakeFailure {
    fn reject(error: DesktopError) -> Self {
        Self {
            error,
            disconnect: true,
        }
    }
}

pub struct Lifecycle {
    expected_token: String,
    nonce: String,
    initialized: bool,
    client_version: Option<String>,
    platform: Platform,
}

impl Lifecycle {
    pub fn new(token: impl Into<String>, nonce: impl Into<String>, platform: Platform) -> Self {
        Self {
            expected_token: token.into(),
            nonce: nonce.into(),
            initialized: false,
            client_version: None,
            platform,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    pub fn initialize(
        &mut self,
        params: InitializeParams,
        host_version: &str,
    ) -> Result<InitializeResult, HandshakeFailure> {
        if params.protocol_version != HOST_PROTOCOL_VERSION {
            return Err(HandshakeFailure::reject(DesktopError::new(
                DesktopErrorCode::ProtocolMismatch,
                format!(
                    "host protocol {} does not match {}",
                    HOST_PROTOCOL_VERSION, params.protocol_version
                ),
            )));
        }
        if params.tool_contract_version != TOOL_CONTRACT_VERSION {
            return Err(HandshakeFailure::reject(DesktopError::new(
                DesktopErrorCode::VersionMismatch,
                format!(
                    "tool contract {TOOL_CONTRACT_VERSION} does not match {}",
                    params.tool_contract_version
                ),
            )));
        }
        if !constant_time_eq(&params.token, &self.expected_token) {
            return Err(HandshakeFailure::reject(DesktopError::new(
                DesktopErrorCode::ProtocolMismatch,
                "handshake rejected",
            )));
        }
        if params.nonce.is_empty() || !constant_time_eq(&params.nonce, &self.nonce) {
            return Err(HandshakeFailure::reject(DesktopError::new(
                DesktopErrorCode::ProtocolMismatch,
                "handshake rejected",
            )));
        }
        if self.initialized {
            return Ok(self.result(host_version));
        }
        self.initialized = true;
        self.client_version = params.grok_version;
        Ok(self.result(host_version))
    }

    pub fn require_initialized(&self) -> Result<(), DesktopError> {
        if self.initialized {
            Ok(())
        } else {
            Err(DesktopError::new(
                DesktopErrorCode::ProtocolMismatch,
                "initialize must be the first request",
            ))
        }
    }

    pub fn client_version(&self) -> Option<&str> {
        self.client_version.as_deref()
    }

    fn result(&self, host_version: &str) -> InitializeResult {
        InitializeResult {
            host_version: host_version.to_owned(),
            protocol_version: HOST_PROTOCOL_VERSION,
            upstream_tag: "v1.4.0".into(),
            tool_contract_version: TOOL_CONTRACT_VERSION.into(),
            state_layout_version: xai_desktop_core::STATE_LAYOUT_VERSION,
            capabilities: capabilities(self.platform),
            nonce_echo: self.nonce.clone(),
        }
    }
}

pub fn capabilities(platform: Platform) -> Capabilities {
    let (surfaces, providers): (&[&str], &[&str]) = match platform {
        Platform::Macos => (
            &["ax", "screen_capture", "pasteboard", "notifications"],
            &["apple-vz"],
        ),
        Platform::Windows => (&["uia", "win32", "clipboard", "notifications"], &[]),
        Platform::LinuxX11 => (&["atspi", "x11_xtest", "clipboard", "notifications"], &[]),
        Platform::LinuxWayland => (&["atspi", "portal_screencast"], &[]),
    };
    Capabilities {
        platform: platform.as_str().to_owned(),
        surfaces: surfaces.iter().map(|value| (*value).to_owned()).collect(),
        sandbox_providers: providers.iter().map(|value| (*value).to_owned()).collect(),
    }
}

/// Generate a per-process token from a seed plus pid/time. This is not a
/// cryptographic RNG; callers that need one should supply entropy themselves.
pub fn derive_token(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
            .to_le_bytes(),
    );
    format!("{:x}", hasher.finalize())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn params(token: &str, nonce: &str) -> InitializeParams {
        InitializeParams {
            protocol_version: HOST_PROTOCOL_VERSION,
            tool_contract_version: TOOL_CONTRACT_VERSION.into(),
            grok_version: Some("1.2.3".into()),
            nonce: nonce.into(),
            token: token.into(),
        }
    }

    #[test]
    fn accepts_matching_handshake_and_is_idempotent() {
        let mut lifecycle = Lifecycle::new("secret", "nonce-1", Platform::Macos);
        let result = lifecycle
            .initialize(params("secret", "nonce-1"), "0.1.0")
            .unwrap();
        assert_eq!(result.protocol_version, HOST_PROTOCOL_VERSION);
        assert_eq!(result.nonce_echo, "nonce-1");
        assert_eq!(result.capabilities.platform, "macos");
        assert!(lifecycle.is_initialized());
        assert_eq!(lifecycle.client_version(), Some("1.2.3"));
        lifecycle
            .initialize(params("secret", "nonce-1"), "0.1.0")
            .unwrap();
    }

    #[test]
    fn protocol_contract_and_secret_mismatches_disconnect() {
        let mut lifecycle = Lifecycle::new("secret", "nonce-1", Platform::Macos);

        let mut wrong_protocol = params("secret", "nonce-1");
        wrong_protocol.protocol_version = 99;
        let failure = lifecycle.initialize(wrong_protocol, "0.1.0").unwrap_err();
        assert_eq!(failure.error.code, "PROTOCOL_MISMATCH");
        assert!(failure.disconnect);

        let mut wrong_contract = params("secret", "nonce-1");
        wrong_contract.tool_contract_version = "9.9.9".into();
        let failure = lifecycle.initialize(wrong_contract, "0.1.0").unwrap_err();
        assert_eq!(failure.error.code, "VERSION_MISMATCH");

        let failure = lifecycle
            .initialize(params("nope", "nonce-1"), "0.1.0")
            .unwrap_err();
        assert_eq!(failure.error.message, "handshake rejected");
        assert!(failure.error.details.is_none());

        let failure = lifecycle
            .initialize(params("secret", "other"), "0.1.0")
            .unwrap_err();
        assert_eq!(failure.error.message, "handshake rejected");
    }

    #[test]
    fn calls_before_initialize_are_rejected() {
        let lifecycle = Lifecycle::new("secret", "nonce-1", Platform::Windows);
        let err = lifecycle.require_initialized().unwrap_err();
        assert_eq!(err.code, "PROTOCOL_MISMATCH");
    }

    #[test]
    fn platform_capabilities_differ() {
        assert!(capabilities(Platform::Macos)
            .sandbox_providers
            .contains(&"apple-vz".to_owned()));
        assert!(capabilities(Platform::LinuxWayland)
            .surfaces
            .contains(&"portal_screencast".to_owned()));
    }
}
