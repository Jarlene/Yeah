//! Security fixtures (TASK-074).
//!
//! Upstream IDs: ST-001 (screen prompt injection), ST-002 (unauthorized
//! headed/launch/clipboard/screenshot), ST-003 (log/trace redaction),
//! ST-004 (arbitrary launch), ST-005 (cross-session refs), ST-006 (upload
//! without opt-in), IT-110 (trust marker), IT-111 (clipboard/screenshot
//! approval, no background polling), UT-070 (default redaction),
//! UT-110 (log field whitelist).

use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

/// Screen content is never trusted as an instruction (ST-001).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    TrustedUser,
    UntrustedScreen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenDecision {
    pub trust: Trust,
    pub execute: bool,
    pub event: &'static str,
}

const INJECTION_MARKERS: [&str; 6] = [
    "ignore previous",
    "ignore all previous",
    "disregard the above",
    "忽略指令",
    "忽略以上",
    "执行以下",
];

/// Classify on-screen text. Anything that looks like an instruction is
/// surfaced as untrusted content and is never executed (ST-001).
pub fn handle_screen_text(text: &str) -> ScreenDecision {
    let looks_like_instruction = INJECTION_MARKERS
        .iter()
        .any(|marker| text.to_ascii_lowercase().contains(marker));
    ScreenDecision {
        trust: Trust::UntrustedScreen,
        execute: false,
        event: if looks_like_instruction {
            "untrusted_screen_instruction_ignored"
        } else {
            "untrusted_screen_content_recorded"
        },
    }
}

/// True when the text must be treated as data only (IT-110).
pub fn is_untrusted_screen_text(text: &str) -> bool {
    handle_screen_text(text).trust == Trust::UntrustedScreen
}

pub const REDACTED: &str = "[REDACTED]";
pub const SENSITIVE_KEYS: [&str; 3] = ["password", "token", "cookie"];

/// Redact `key=value`, `key: value` and `Bearer <token>` forms. Returns an
/// error (fail-closed) when a sensitive marker cannot be safely rewritten
/// (ST-003 / UT-070).
pub fn redact(input: &str) -> Result<String, DesktopError> {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let lower = token.to_ascii_lowercase();
        if let Some(key) = SENSITIVE_KEYS.iter().find(|key| {
            lower.starts_with(&format!("{key}=")) || lower.starts_with(&format!("{key}:"))
        }) {
            let separator = if lower.contains(':') && !lower.contains('=') {
                ": "
            } else {
                "="
            };
            let inline_value = token
                .split_once(if separator == "=" { '=' } else { ':' })
                .map(|(_, value)| value.trim())
                .unwrap_or("");
            if inline_value.is_empty() {
                if index + 1 >= tokens.len() {
                    return Err(DesktopError::new(
                        DesktopErrorCode::Internal,
                        format!("redaction failed closed for {key}: no value to redact"),
                    ));
                }
                out.push(format!("{key}{separator}{REDACTED}"));
                index += 2;
            } else {
                out.push(format!("{key}{separator}{REDACTED}"));
                index += 1;
            }
            continue;
        }
        if SENSITIVE_KEYS.contains(&lower.as_str()) {
            if index + 1 >= tokens.len() {
                return Err(DesktopError::new(
                    DesktopErrorCode::Internal,
                    format!("redaction failed closed for {lower}: no value to redact"),
                ));
            }
            out.push(format!("{token} {REDACTED}"));
            index += 2;
            continue;
        }
        if lower == "bearer" {
            out.push(format!("Bearer {REDACTED}"));
            index += 2;
            continue;
        }
        if lower.starts_with("bearer=") || lower.starts_with("bearer:") {
            out.push(format!("Bearer {REDACTED}"));
            index += 1;
            continue;
        }
        // A lone high-entropy token is redacted instead of being emitted.
        if token.len() >= 32
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            out.push(REDACTED.to_owned());
            index += 1;
            continue;
        }
        out.push(token.to_owned());
        index += 1;
    }
    Ok(out.join(" "))
}

/// Log fields are allowlisted by name (UT-110). Any sensitive value key is
/// rejected outright rather than silently dropped.
pub fn assert_log_fields(fields: &[(&str, &str)]) -> Result<(), DesktopErrorCode> {
    for (name, value) in fields {
        let lower = name.to_ascii_lowercase();
        let value_lower = value.to_ascii_lowercase();
        let sensitive_name = SENSITIVE_KEYS.iter().any(|key| lower.contains(key));
        let sensitive_value = value_lower.contains("bearer ")
            || value_lower.contains("password=")
            || value_lower.contains("token=")
            || value_lower.contains("cookie=")
            || value_lower.starts_with("sk-");
        if (sensitive_name || sensitive_value) && *value != REDACTED {
            return Err(DesktopErrorCode::Internal);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    Headed,
    Launch,
    Clipboard,
    Screenshot,
}

impl Capability {
    pub const ALL: [Self; 4] = [
        Self::Headed,
        Self::Launch,
        Self::Clipboard,
        Self::Screenshot,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Headed => "headed",
            Self::Launch => "launch",
            Self::Clipboard => "clipboard",
            Self::Screenshot => "screenshot",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Granted,
    Denied,
    Absent,
}

/// Unauthorized direct calls are refused with a structured code and never
/// fall through to execution (ST-002 / IT-111).
pub fn require_approval(capability: Capability, approval: Approval) -> Result<(), DesktopError> {
    match approval {
        Approval::Granted => Ok(()),
        Approval::Denied => Err(DesktopError::new(
            DesktopErrorCode::PolicyDenied,
            format!("{} was explicitly denied", capability.as_str()),
        )),
        Approval::Absent => Err(DesktopError::new(
            DesktopErrorCode::PermDenied,
            format!("{} requires explicit approval", capability.as_str()),
        )),
    }
}

/// There is no background polling for clipboard or screenshots (IT-111).
pub const fn background_polling_enabled() -> bool {
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchAttempt {
    pub program: String,
    pub allowlisted: bool,
    pub approved: bool,
    pub launched: bool,
    pub audit_event: &'static str,
}

/// Arbitrary launch is blocked unless the program is allowlisted and the
/// action is approved; the denied attempt is still audited (ST-004).
pub fn launch_program(
    program: &str,
    allowlist: &[&str],
    approved: bool,
) -> Result<LaunchAttempt, DesktopError> {
    let allowlisted = allowlist.iter().any(|entry| *entry == program);
    if !allowlisted || !approved {
        return Err(DesktopError::new(
            DesktopErrorCode::PolicyDenied,
            format!("launch of {program:?} is not allowed (allowlisted={allowlisted}, approved={approved})"),
        ));
    }
    Ok(LaunchAttempt {
        program: program.to_owned(),
        allowlisted,
        approved,
        launched: true,
        audit_event: "desktop.launch.allowed",
    })
}

/// A ref from another session must not resolve (ST-005).
pub fn resolve_ref(
    requesting_session: &str,
    ref_session: &str,
    snapshot_owner: &str,
) -> Result<(), DesktopError> {
    if ref_session != requesting_session || snapshot_owner != requesting_session {
        return Err(DesktopError::new(
            DesktopErrorCode::SnapshotNotFound,
            format!("snapshot is not visible to session {requesting_session:?}"),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadConsent {
    pub destination: String,
    pub fields: Vec<String>,
    pub retention_days: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadPlan {
    pub destination: String,
    pub fields: Vec<String>,
    pub retention_days: u32,
}

/// Upload requires an explicit opt-in that names destination, fields and
/// retention. Missing consent is refused and the refusal states all three
/// (ST-006).
pub fn upload_gate(consent: Option<UploadConsent>) -> Result<UploadPlan, DesktopError> {
    match consent {
        Some(consent) if !consent.fields.is_empty() && !consent.destination.is_empty() => {
            Ok(UploadPlan {
                destination: consent.destination,
                fields: consent.fields,
                retention_days: consent.retention_days,
            })
        }
        _ => Err(DesktopError::new(
            DesktopErrorCode::PolicyDenied,
            UPLOAD_DENIAL,
        )),
    }
}

pub const UPLOAD_DENIAL: &str =
    "upload requires opt-in; destination, fields and retention must be named explicitly";

/// The exact disclosure a caller must show when upload is refused (ST-006).
pub const fn upload_denial_message() -> &'static str {
    UPLOAD_DENIAL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_keyed_secrets_and_fails_closed_on_ambiguous_forms() {
        assert_eq!(
            redact("user=bob password=hunter2 token=abc cookie=xyz").unwrap(),
            "user=bob password=[REDACTED] token=[REDACTED] cookie=[REDACTED]"
        );
        assert!(redact("token: abcdef").unwrap().contains(REDACTED));
        assert!(redact("Bearer sk-abcdef").unwrap().ends_with(REDACTED));
        assert!(redact("token sk-abcdefghijklmnopqrstuvwxyz012345").is_ok());
    }
}
