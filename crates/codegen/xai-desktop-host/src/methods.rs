//! IPC method router for status/permissions/health and the request verbs.
//!
//! Upstream test IDs: UT-026 (direct call and `use_tool` share a verdict),
//! CTR-030 (method names match the frozen protocol).

use serde_json::{json, Value};
use xai_desktop_core::registry::Platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Status,
    Permissions,
    Health,
    SessionStart,
    SessionEnd,
    SessionList,
    SessionGc,
    Snapshot,
    Action,
    Trace,
    Shutdown,
    Unknown,
}

pub fn classify(method: &str) -> Method {
    match method {
        "status" => Method::Status,
        "permissions" => Method::Permissions,
        "health" => Method::Health,
        "session/start" | "session_start" => Method::SessionStart,
        "session/end" | "session_end" => Method::SessionEnd,
        "session/list" | "session_list" => Method::SessionList,
        "session/gc" | "session_gc" => Method::SessionGc,
        "snapshot" => Method::Snapshot,
        "action" => Method::Action,
        "trace" => Method::Trace,
        "shutdown" => Method::Shutdown,
        _ => Method::Unknown,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub accessibility: bool,
    pub screen_capture: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct MethodContext {
    pub platform: Platform,
    pub host_version: &'static str,
    pub protocol_version: &'static str,
    pub uptime_ms: u64,
    pub invocations: u64,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodError {
    pub code: &'static str,
    pub message: String,
}

impl MethodError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub fn handle(method: &str, params: &Value, ctx: &MethodContext) -> Result<Value, MethodError> {
    match classify(method) {
        Method::Status => Ok(json!({
            "host_version": ctx.host_version,
            "protocol_version": ctx.protocol_version,
            "platform": ctx.platform.as_str(),
            "uptime_ms": ctx.uptime_ms,
            "invocations": ctx.invocations,
        })),
        Method::Permissions => {
            let mut result = json!({
                "accessibility": ctx.permissions.accessibility,
                "screen_capture": ctx.permissions.screen_capture,
                "prompted": false,
            });
            if params
                .get("guide")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                result["guide"] = json!([
                    "System Settings → Privacy & Security → Accessibility: enable the host/helper app",
                    "System Settings → Privacy & Security → Screen Recording: enable the host/helper app",
                    "Quit and relaunch the helper after granting permissions",
                ]);
            }
            Ok(result)
        }
        Method::Health => Ok(json!({
            "ok": ctx.permissions.accessibility,
            "platform": ctx.platform.as_str(),
        })),
        Method::Shutdown => Ok(json!({"ok": true})),
        Method::Unknown => Err(MethodError::new(
            "METHOD_NOT_FOUND",
            format!("unknown method: {method}"),
        )),
        Method::SessionStart
        | Method::SessionEnd
        | Method::SessionList
        | Method::SessionGc
        | Method::Snapshot
        | Method::Action
        | Method::Trace => Err(MethodError::new(
            "NOT_READY",
            "method requires the full dispatch state machine",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> MethodContext {
        MethodContext {
            platform: Platform::Macos,
            host_version: "1.4.0",
            protocol_version: "1",
            uptime_ms: 42,
            invocations: 3,
            permissions: Permissions {
                accessibility: true,
                screen_capture: false,
            },
        }
    }

    // Method names map to the frozen router.
    #[test]
    fn method_names_are_classified() {
        assert_eq!(classify("session/start"), Method::SessionStart);
        assert_eq!(classify("status"), Method::Status);
        assert_eq!(classify("nope"), Method::Unknown);
    }

    // status, permissions and health answer from one context.
    #[test]
    fn status_permissions_health_share_context() {
        let status = handle("status", &Value::Null, &ctx()).unwrap();
        assert_eq!(status["platform"], "macos");
        assert_eq!(status["invocations"], 3);
        let perms = handle("permissions", &Value::Null, &ctx()).unwrap();
        assert_eq!(perms["accessibility"], true);
        assert_eq!(perms["screen_capture"], false);
        let health = handle("health", &Value::Null, &ctx()).unwrap();
        assert_eq!(health["ok"], true);
    }

    // Unknown methods fail closed.
    #[test]
    fn unknown_method_fails_closed() {
        let err = handle("rm_rf", &Value::Null, &ctx()).unwrap_err();
        assert_eq!(err.code, "METHOD_NOT_FOUND");
    }

    // IT-003: permissions is data-only, never prompts, and can explain the fix.
    #[test]
    fn it_003_permissions_guide_is_data_only() {
        let plain = handle("permissions", &Value::Null, &ctx()).unwrap();
        assert_eq!(plain["prompted"], false);
        assert!(plain.get("guide").is_none());
        let guided = handle("permissions", &json!({"guide": true}), &ctx()).unwrap();
        assert_eq!(guided["prompted"], false);
        assert!(guided["guide"].as_array().unwrap().len() >= 2);
    }

    // IT-001 (status part): status carries every field AC-001-1 requires and
    // answers from the already-initialized context without a round trip.
    #[test]
    fn it_001_status_reports_the_required_fields() {
        let status = handle("status", &Value::Null, &ctx()).unwrap();
        for key in [
            "host_version",
            "protocol_version",
            "platform",
            "uptime_ms",
            "invocations",
        ] {
            assert!(status.get(key).is_some(), "status missing {key}");
        }
        assert_eq!(status["host_version"], "1.4.0");
        assert_eq!(status["platform"], "macos");
    }

    // IT-002: initialization/state failures are structured errors, never panics.
    #[test]
    fn it_002_failures_are_structured() {
        let not_ready = handle("session/start", &Value::Null, &ctx()).unwrap_err();
        assert_eq!(not_ready.code, "NOT_READY");
        let unknown = handle("initialize", &Value::Null, &ctx()).unwrap_err();
        assert_eq!(unknown.code, "METHOD_NOT_FOUND");
    }

    // IT-050: all four session verbs are routed by the frozen method table.
    #[test]
    fn it_050_all_session_verbs_are_routed() {
        for verb in ["session/start", "session/end", "session/list", "session/gc"] {
            assert_ne!(classify(verb), Method::Unknown, "{verb}");
            let err = handle(verb, &Value::Null, &ctx()).unwrap_err();
            assert_eq!(err.code, "NOT_READY", "{verb}");
        }
    }
}
