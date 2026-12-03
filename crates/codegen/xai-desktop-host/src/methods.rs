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

pub fn handle(method: &str, _params: &Value, ctx: &MethodContext) -> Result<Value, MethodError> {
    match classify(method) {
        Method::Status => Ok(json!({
            "host_version": ctx.host_version,
            "platform": ctx.platform.as_str(),
            "uptime_ms": ctx.uptime_ms,
            "invocations": ctx.invocations,
        })),
        Method::Permissions => Ok(json!({
            "accessibility": ctx.permissions.accessibility,
            "screen_capture": ctx.permissions.screen_capture,
        })),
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
}
