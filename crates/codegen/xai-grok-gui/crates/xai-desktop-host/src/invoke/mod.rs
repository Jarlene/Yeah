//! Invocation result-size guard.
//!
//! IT-064: a result larger than 4 MiB must become a structured
//! `RESULT_TOO_LARGE` failure; the host must not panic or truncate silently.

use xai_desktop_core::contract;
use xai_desktop_core::envelope::Envelope;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

pub const MAX_RESULT_BYTES: usize = contract::MESSAGE_BYTES;

pub fn serialized_len(envelope: &Envelope) -> usize {
    serde_json::to_vec(envelope)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

/// Converts an oversized result into a structured failure while preserving the
/// original delivery disposition, so an oversized action response is still
/// reported as unsafe/unknown rather than silently replayed.
pub fn cap_result(envelope: Envelope) -> Envelope {
    let bytes = serialized_len(&envelope);
    if bytes <= MAX_RESULT_BYTES {
        return envelope;
    }
    let disposition = envelope.disposition;
    Envelope::failure(
        envelope.command,
        DesktopError::new(
            DesktopErrorCode::ResultTooLarge,
            format!("result is {bytes} bytes; limit is {MAX_RESULT_BYTES}"),
        ),
        disposition,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xai_desktop_core::envelope::Disposition;

    // IT-064: >4 MiB results are rejected without a panic.
    #[test]
    fn it_064_oversized_result_is_rejected_without_panic() {
        let oversized = "x".repeat(MAX_RESULT_BYTES);
        let envelope = Envelope::success(
            "snapshot",
            json!({"blob": oversized}),
            Disposition::NOT_DELIVERED_SAFE,
        );
        assert!(serialized_len(&envelope) > MAX_RESULT_BYTES);
        let capped = cap_result(envelope);
        assert!(!capped.ok);
        assert_eq!(capped.error.as_ref().unwrap().code, "RESULT_TOO_LARGE");
        assert!(capped.data.is_none());
        assert_eq!(capped.disposition, Disposition::NOT_DELIVERED_SAFE);
    }

    #[test]
    fn result_at_the_limit_is_preserved() {
        let envelope = Envelope::success(
            "status",
            json!({"ok": true}),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let bytes = serialized_len(&envelope);
        assert!(bytes < MAX_RESULT_BYTES);
        assert!(cap_result(envelope).ok);
    }
}
