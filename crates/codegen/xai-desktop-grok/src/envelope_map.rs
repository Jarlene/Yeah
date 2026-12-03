//! Map the desktop v2.7 envelope onto grok's `toolOutput` shape.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use xai_desktop_core::envelope::{Delivery, Disposition, Envelope, Retry};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    Trusted,
    UntrustedScreen,
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArtifactRef {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolResult {
    #[serde(rename = "isError")]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl ToolResult {
    pub fn is_error(&self) -> bool {
        self.is_error
    }

    pub fn error_code(&self) -> Option<&str> {
        self.error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str)
    }

    pub fn requires_fresh_snapshot(&self) -> bool {
        self.error
            .as_ref()
            .and_then(|error| error.get("requires_fresh_snapshot"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

pub fn map_envelope(envelope: Envelope) -> ToolResult {
    map_envelope_with_trust(envelope, None)
}

pub fn map_envelope_with_trust(envelope: Envelope, trust: Option<Trust>) -> ToolResult {
    let raw = serde_json::to_value(&envelope).ok();
    if envelope.ok {
        ToolResult {
            is_error: false,
            data: envelope.data,
            error: None,
            raw,
            artifacts: Vec::new(),
            truncated: false,
            artifact_path: None,
            trust,
        }
    } else {
        let error = envelope.error.as_ref().map(|error| {
            let mut value = error.to_json();
            if let Some(disposition) = raw.as_ref().and_then(|raw| raw.get("disposition")).cloned()
            {
                value["disposition"] = disposition;
            }
            value
        });
        ToolResult {
            is_error: true,
            data: None,
            error,
            raw,
            artifacts: Vec::new(),
            truncated: false,
            artifact_path: None,
            trust,
        }
    }
}

pub fn map_envelope_with_artifacts(
    envelope: Envelope,
    trust: Option<Trust>,
    artifacts: Vec<ArtifactRef>,
) -> ToolResult {
    let artifact_path = artifacts.first().map(|artifact| artifact.path.clone());
    let mut result = map_envelope_with_trust(envelope, trust);
    result.artifacts = artifacts;
    result.artifact_path = artifact_path;
    result
}

/// Map batch steps, preserving one result per step even when the batch fails.
pub fn map_batch_steps(steps: &[Value]) -> Vec<ToolResult> {
    steps
        .iter()
        .map(|step| {
            let envelope = step
                .get("envelope")
                .cloned()
                .and_then(|value| serde_json::from_value::<Envelope>(value).ok());
            match envelope {
                Some(envelope) => map_envelope(envelope),
                None => ToolResult {
                    is_error: true,
                    data: None,
                    error: Some(json!({
                        "code": "INVALID_ARGS",
                        "message": "batch step has no valid envelope",
                    })),
                    raw: Some(step.clone()),
                    artifacts: Vec::new(),
                    truncated: false,
                    artifact_path: None,
                    trust: None,
                },
            }
        })
        .collect()
}

pub fn disposition(envelope: &Envelope) -> Disposition {
    envelope.disposition
}

/// Only `not_delivered + safe` may enter the automatic retry gate.
pub fn auto_retryable(disposition: Disposition) -> bool {
    disposition.delivery == Delivery::NotDelivered && disposition.retry == Retry::Safe
}

pub fn disposition_label(disposition: Disposition) -> &'static str {
    match (disposition.delivery, disposition.retry) {
        (Delivery::NotDelivered, Retry::Safe) => "not_delivered/safe",
        (Delivery::NotDelivered, Retry::Unsafe) => "not_delivered/unsafe",
        (Delivery::NotDelivered, Retry::Unknown) => "not_delivered/unknown",
        (Delivery::DeliveryUncertain, _) => "delivery_uncertain",
        (Delivery::DeliveredUnverified, _) => "delivered_unverified",
        (Delivery::DeliveredVerified, _) => "delivered_verified",
        (Delivery::Unknown, _) => "unknown",
    }
}

pub fn truncated_text(text: &str, limit: usize, artifact_path: Option<&str>) -> ToolResult {
    let truncated = xai_desktop_core::truncate::truncate_text(text, limit, artifact_path);
    ToolResult {
        is_error: false,
        data: Some(json!({ "text": truncated.text })),
        error: None,
        raw: None,
        artifacts: Vec::new(),
        truncated: truncated.truncated,
        artifact_path: truncated.artifact_path,
        trust: Some(Trust::UntrustedScreen),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::error::{DesktopError, DesktopErrorCode};

    #[test]
    fn success_keeps_data_and_raw_envelope() {
        let envelope = Envelope::success(
            "snapshot",
            json!({"snapshot_id":"snap_1","ref_count":2}),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let result = map_envelope(envelope);
        assert!(!result.is_error);
        assert_eq!(result.data.unwrap()["ref_count"], 2);
        assert_eq!(result.raw.unwrap()["version"], "2.7");
        assert!(result.error.is_none());
    }

    #[test]
    fn failure_keeps_code_recovery_and_disposition() {
        let error = DesktopError::new(DesktopErrorCode::StaleRef, "stale")
            .with_details(json!({"snapshot_id":"snap_1"}))
            .fresh_snapshot();
        let envelope = Envelope::failure(
            "click",
            error,
            Disposition {
                delivery: Delivery::Unknown,
                retry: Retry::Unsafe,
            },
        );
        let result = map_envelope(envelope);
        assert!(result.is_error);
        assert_eq!(result.error_code(), Some("STALE_REF"));
        assert!(result.requires_fresh_snapshot());
        assert_eq!(
            result.error.as_ref().unwrap()["disposition"]["delivery"],
            "unknown"
        );
    }

    #[test]
    fn grok_extension_codes_are_preserved() {
        let envelope = Envelope::failure(
            "invoke",
            DesktopError::new(DesktopErrorCode::ConcurrencyLimit, "busy"),
            Disposition::NOT_DELIVERED_SAFE,
        );
        let result = map_envelope(envelope);
        assert_eq!(result.error_code(), Some("CONCURRENCY_LIMIT"));
    }

    #[test]
    fn batch_mapping_keeps_one_result_per_step() {
        let ok = serde_json::to_value(Envelope::success(
            "snapshot",
            json!({}),
            Disposition::NOT_DELIVERED_SAFE,
        ))
        .unwrap();
        let failed = serde_json::to_value(Envelope::failure(
            "click",
            DesktopError::new(DesktopErrorCode::StaleRef, "stale"),
            Disposition::NOT_DELIVERED_SAFE,
        ))
        .unwrap();
        let results = map_batch_steps(&[json!({"envelope": ok}), json!({"envelope": failed})]);
        assert_eq!(results.len(), 2);
        assert!(!results[0].is_error);
        assert_eq!(results[1].error_code(), Some("STALE_REF"));
    }

    #[test]
    fn retry_gate_matches_design() {
        assert!(auto_retryable(Disposition::NOT_DELIVERED_SAFE));
        assert!(!auto_retryable(Disposition::UNKNOWN_UNSAFE));
        assert!(!auto_retryable(Disposition {
            delivery: Delivery::DeliveredVerified,
            retry: Retry::Safe,
        }));
        assert_eq!(
            disposition_label(Disposition::NOT_DELIVERED_SAFE),
            "not_delivered/safe"
        );
    }

    // CTR-034: unknown fields and future error codes degrade safely while the
    // original envelope remains available in `raw`.
    #[test]
    fn ctr_034_unknown_fields_and_codes_degrade_with_raw_preserved() {
        let raw = r#"{
            "version":"2.7",
            "ok":false,
            "command":"desktop_click",
            "error":{
                "code":"BRAND_NEW",
                "message":"future backend error",
                "future_error_field":{"kept":true}
            },
            "disposition":{"delivery":"unknown","retry":"unsafe"},
            "future_envelope_field":{"nested":[1,2,3]}
        }"#;
        let envelope = Envelope::from_json(raw).expect("v2.7 envelope must parse");
        assert_eq!(
            DesktopErrorCode::from_code("BRAND_NEW").map(DesktopErrorCode::category),
            None,
            "BRAND_NEW must stay unknown to this contract version"
        );

        let result = map_envelope(envelope);
        assert!(result.is_error);
        assert_eq!(result.error_code(), Some("BRAND_NEW"));
        assert_eq!(
            result.error.as_ref().unwrap()["message"],
            "future backend error"
        );
        let raw = result.raw.expect("raw envelope must be retained");
        assert_eq!(raw["future_envelope_field"]["nested"][2], 3);
        assert_eq!(
            raw["error"]["future_error_field"]["kept"], true,
            "unknown error fields stay available to the caller"
        );
    }

    #[test]
    fn text_truncation_reports_flag_and_path() {
        let result = truncated_text("abcdefghij", 4, Some("/tmp/out.txt"));
        assert!(result.truncated);
        assert_eq!(result.artifact_path.as_deref(), Some("/tmp/out.txt"));
        assert_eq!(result.trust, Some(Trust::UntrustedScreen));
    }
}
