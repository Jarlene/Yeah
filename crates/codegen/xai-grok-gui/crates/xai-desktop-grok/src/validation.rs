//! Pre-flight validation for grok-side tool calls.

use serde_json::Value;
use xai_desktop_core::contract;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::{Registry, ToolSpec, RESERVED_TOOL_NAMES};

pub fn is_reserved(name: &str) -> bool {
    RESERVED_TOOL_NAMES.contains(&name)
}

/// Reject CLI-style global flags that must never be forwarded as tool
/// arguments. The frozen schemas already deny unknown keys; this gives a
/// clearer diagnostic for accidental `--json`/`-v` forwarding.
pub fn reject_global_flags(args: &Value) -> Result<(), DesktopError> {
    let Some(object) = args.as_object() else {
        return Err(DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            "arguments must be a JSON object",
        ));
    };
    for key in object.keys() {
        if key.starts_with('-') {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("global flag `{key}` must not be passed as a tool argument"),
            )
            .with_details(serde_json::json!({"argument": key})));
        }
    }
    Ok(())
}

pub fn validate_tool_call(name: &str, args: &Value) -> Result<&'static ToolSpec, DesktopError> {
    let spec = Registry::get(name).ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("unknown desktop tool: {name}"),
        )
    })?;
    if spec.reserved {
        return Err(DesktopError::new(
            DesktopErrorCode::ActionNotSupported,
            format!("{name} is a reserved command and never accepts input"),
        ));
    }
    reject_global_flags(args)?;
    contract::validate_args(name, args)?;
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_four_reserved_commands_are_rejected() {
        for name in RESERVED_TOOL_NAMES {
            let err = validate_tool_call(name, &json!({})).unwrap_err();
            assert_eq!(err.code, "ACTION_NOT_SUPPORTED", "{name}");
        }
        assert!(is_reserved("desktop_key_down"));
        assert!(!is_reserved("desktop_press"));
    }

    #[test]
    fn valid_calls_return_the_spec() {
        let spec = validate_tool_call("desktop_snapshot", &json!({"app":"TextEdit"})).unwrap();
        assert_eq!(spec.name, "desktop_snapshot");
    }

    #[test]
    fn unknown_tools_and_bad_args_are_invalid_args() {
        assert_eq!(
            validate_tool_call("desktop_nope", &json!({}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
        assert_eq!(
            validate_tool_call("desktop_snapshot", &json!({"bogus":1}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
    }

    #[test]
    fn global_cli_flags_are_rejected_with_argument_detail() {
        let err = validate_tool_call("desktop_snapshot", &json!({"--json":true})).unwrap_err();
        assert_eq!(err.code, "INVALID_ARGS");
        assert_eq!(err.details.unwrap()["argument"], "--json");
        assert_eq!(
            reject_global_flags(&json!({"-v":true})).unwrap_err().code,
            "INVALID_ARGS"
        );
    }

    #[test]
    fn non_object_args_are_rejected() {
        assert_eq!(
            validate_tool_call("desktop_snapshot", &json!([]))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
    }
}
