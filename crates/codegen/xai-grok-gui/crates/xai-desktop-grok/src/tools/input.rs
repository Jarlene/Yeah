//! Input-plane guards for desktop tool calls.
//!
//! Reserved command families and CLI-style global flags must be rejected before
//! policy evaluation or backend dispatch. The upstream IDs for this card are
//! IT-033, IT-062, CTR-024 and CTR-033; UT-006/UT-028 are covered by the core
//! registry and policy tests.

#[cfg(test)]
mod tests {
    use crate::validation::validate_tool_call;
    use serde_json::{json, Map, Value};
    use xai_desktop_core::registry::RESERVED_TOOL_NAMES;
    use xai_desktop_core::schema_generated::ARG_SCHEMAS;

    /// Arguments that are transport/global controls, not tool inputs. `agent_id`
    /// is a typed argument only for the two session/trace tools, so it is
    /// checked separately below.
    const GLOBAL_ONLY_ARGUMENTS: [&str; 3] = ["headed", "session", "trace"];

    fn object_with(key: &str) -> Value {
        let mut object = Map::new();
        object.insert(key.to_owned(), json!(true));
        Value::Object(object)
    }

    // IT-033: all four reserved commands fail closed with ACTION_NOT_SUPPORTED.
    #[test]
    fn it_033_four_reserved_commands_are_action_not_supported() {
        assert_eq!(RESERVED_TOOL_NAMES.len(), 4);
        for name in RESERVED_TOOL_NAMES {
            let err = validate_tool_call(name, &json!({})).unwrap_err();
            assert_eq!(err.code, "ACTION_NOT_SUPPORTED", "{name}");
        }
    }

    // IT-062: a single global flag on an otherwise valid call is INVALID_ARGS.
    #[test]
    fn it_062_single_global_flag_is_rejected() {
        for flag in ["--json", "-v", "--headed"] {
            let err = validate_tool_call("desktop_snapshot", &object_with(flag)).unwrap_err();
            assert_eq!(err.code, "INVALID_ARGS", "{flag}");
        }
    }

    // CTR-024: no schema declares a global flag. `agent_id` remains a typed
    // argument only where the frozen contract defines it.
    #[test]
    fn ctr_024_schemas_have_no_global_flags() {
        let mut agent_id_tools = Vec::new();
        for schema in ARG_SCHEMAS.iter() {
            for property in schema.properties {
                assert!(
                    !property.name.starts_with('-'),
                    "{} declares global flag {}",
                    schema.tool,
                    property.name
                );
                assert!(
                    !GLOBAL_ONLY_ARGUMENTS.contains(&property.name),
                    "{} declares global-only argument {}",
                    schema.tool,
                    property.name
                );
                if property.name == "agent_id" {
                    agent_id_tools.push(schema.tool);
                }
            }
        }
        agent_id_tools.sort_unstable();
        assert_eq!(
            agent_id_tools,
            vec!["desktop_session_start", "desktop_trace"]
        );
    }

    // CTR-033: global flags surface as INVALID_ARGS and carry the offending key.
    #[test]
    fn ctr_033_global_flag_returns_invalid_args() {
        let err = validate_tool_call("desktop_click", &object_with("--headed")).unwrap_err();
        assert_eq!(err.code, "INVALID_ARGS");
        assert_eq!(err.details.unwrap()["argument"], "--headed");
    }
}
