//! TASK-069: frozen argument-schema snapshot and generated-table consistency.
//!
//! Upstream IDs: CTR-020, CTR-021, CTR-022, CTR-023, CTR-024, CTR-025,
//! CTR-026.

use xai_desktop_core::contract;
use xai_desktop_core::registry::Registry;
use xai_desktop_core::schema_generated::{ArgSchema, PropSchema, ARG_SCHEMAS};

const CONTRACT_YAML: &str = include_str!("../../../../contracts/desktop/tool-contract.yaml");
const FROZEN_SCHEMA_FINGERPRINT: u64 = 7_897_053_624_637_505_324;

fn schema(tool: &str) -> &'static ArgSchema {
    contract::arg_schema(tool).unwrap_or_else(|| panic!("missing schema for {tool}"))
}

fn prop<'a>(schema: &'a ArgSchema, name: &str) -> &'a PropSchema {
    schema
        .properties
        .iter()
        .find(|prop| prop.name == name)
        .unwrap_or_else(|| panic!("{} has no property {name}", schema.tool))
}

fn fnv1a(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x100000001b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x100000001b3);
}

fn schema_fingerprint() -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for schema in &ARG_SCHEMAS {
        fnv1a(&mut hash, schema.tool.as_bytes());
        for property in schema.properties {
            fnv1a(&mut hash, property.name.as_bytes());
            fnv1a(&mut hash, property.ty.as_bytes());
            fnv1a(&mut hash, format!("{:?}", property.min_len).as_bytes());
            fnv1a(&mut hash, format!("{:?}", property.max_len).as_bytes());
            fnv1a(&mut hash, format!("{:?}", property.min_num).as_bytes());
            fnv1a(&mut hash, format!("{:?}", property.max_num).as_bytes());
            for value in property.enum_values {
                fnv1a(&mut hash, value.as_bytes());
            }
        }
        for required in schema.required {
            fnv1a(&mut hash, required.as_bytes());
        }
        for group in schema.required_any_of {
            fnv1a(&mut hash, b"|any|");
            for key in *group {
                fnv1a(&mut hash, key.as_bytes());
            }
        }
        fnv1a(&mut hash, &[u8::from(schema.additional_properties)]);
    }
    hash
}

// CTR-020: all 70 argument schemas are present, parseable and internally
// consistent with the runtime registry.
#[test]
fn ctr_020_all_argument_schemas_are_present_and_parseable() {
    assert_eq!(ARG_SCHEMAS.len(), 70);
    for spec in Registry::all() {
        let schema = schema(spec.name);
        let mut property_names = std::collections::BTreeSet::new();
        for property in schema.properties {
            assert!(
                property_names.insert(property.name),
                "{} repeats property {}",
                spec.name,
                property.name
            );
            assert!(
                matches!(
                    property.ty,
                    "any" | "string" | "integer" | "number" | "boolean" | "array" | "object"
                ),
                "{} has unsupported type {}",
                spec.name,
                property.ty
            );
        }
        for required in schema.required {
            assert!(
                property_names.contains(required),
                "{} requires unknown property {required}",
                spec.name
            );
        }
        for group in schema.required_any_of {
            assert!(
                !group.is_empty(),
                "{} has an empty required group",
                spec.name
            );
            for key in *group {
                assert!(
                    property_names.contains(key),
                    "{} anyOf references unknown property {key}",
                    spec.name
                );
            }
        }
    }
    contract::validate().expect("generated and runtime contracts must agree");
}

// CTR-021: required fields match the frozen YAML table.
#[test]
fn ctr_021_required_fields_match_the_contract() {
    assert_eq!(schema("desktop_set_value").required, &["ref", "value"]);
    assert_eq!(schema("desktop_type").required, &["text"]);
    assert_eq!(schema("desktop_get").required, &["ref"]);
    assert_eq!(schema("desktop_batch").required, &["items"]);
    assert_eq!(schema("desktop_session_start").required, &["id"]);
    assert_eq!(schema("desktop_session_end").required, &["id"]);
    assert_eq!(schema("desktop_drag").required, &["from", "to"]);
    assert_eq!(schema("desktop_mouse_wheel").required, &["dy"]);
    assert_eq!(schema("desktop_close_app").required, &["app"]);
    assert!(schema("desktop_snapshot").required.is_empty());
    assert!(schema("desktop_screenshot").required.is_empty());
}

// CTR-022: enums and ranges are propagated into validation.
#[test]
fn ctr_022_enums_and_ranges_match_the_contract() {
    let click = schema("desktop_click");
    assert_eq!(
        prop(click, "button").enum_values,
        &["left", "right", "middle"]
    );
    assert_eq!(prop(click, "click_count").min_num, Some(1.0));
    assert_eq!(prop(click, "click_count").max_num, Some(3.0));
    assert_eq!(
        prop(schema("desktop_screenshot"), "format").enum_values,
        &["png", "jpeg"]
    );
    assert_eq!(prop(schema("desktop_find"), "limit").max_num, Some(200.0));
    assert_eq!(
        prop(schema("desktop_scroll"), "amount").min_num,
        Some(-100.0)
    );
    assert_eq!(
        prop(schema("desktop_scroll"), "amount").max_num,
        Some(100.0)
    );
    assert_eq!(
        prop(schema("desktop_wait"), "condition").enum_values,
        &[
            "time",
            "element",
            "window",
            "text",
            "menu",
            "event",
            "notification"
        ]
    );

    for (tool, args) in [
        (
            "desktop_click",
            serde_json::json!({"ref":"r","button":"back"}),
        ),
        (
            "desktop_click",
            serde_json::json!({"ref":"r","click_count":4}),
        ),
        ("desktop_screenshot", serde_json::json!({"format":"gif"})),
        (
            "desktop_find",
            serde_json::json!({"role":"button","limit":201}),
        ),
        ("desktop_scroll", serde_json::json!({"amount":-101})),
    ] {
        assert_eq!(
            contract::validate_args(tool, &args).unwrap_err().code,
            "INVALID_ARGS",
            "{tool} accepted {args}"
        );
    }
}

// CTR-023: every input schema is closed unless the contract explicitly opens
// an object.
#[test]
fn ctr_023_input_schemas_are_closed() {
    for schema in &ARG_SCHEMAS {
        assert!(
            !schema.additional_properties,
            "{} must set additionalProperties:false",
            schema.tool
        );
    }
    assert_eq!(
        contract::validate_args("desktop_snapshot", &serde_json::json!({"bogus":1}))
            .unwrap_err()
            .code,
        "INVALID_ARGS"
    );
}

// CTR-024: no schema accepts the global headed/session/trace flags. The
// dedicated trace and session tools may keep their typed identifiers.
#[test]
fn ctr_024_global_flags_are_not_arguments() {
    for schema in &ARG_SCHEMAS {
        for property in schema.properties {
            assert!(
                !matches!(property.name, "headed" | "session" | "trace"),
                "{} declares forbidden global flag {}",
                schema.tool,
                property.name
            );
            if property.name == "agent_id" {
                assert!(
                    matches!(schema.tool, "desktop_session_start" | "desktop_trace"),
                    "{} may not take a global agent_id",
                    schema.tool
                );
            }
        }
    }
    for tool in ["desktop_snapshot", "desktop_click", "desktop_batch"] {
        assert_eq!(
            contract::validate_args(tool, &serde_json::json!({"headed":true}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
    }
}

// CTR-025: desktop_batch is capped at 32 items in both YAML and the runtime
// constant used by dispatch.
#[test]
fn ctr_025_batch_item_limit_is_frozen_at_32() {
    assert_eq!(contract::BATCH_ITEMS, 32);
    let batch = CONTRACT_YAML
        .find("desktop_batch.args:")
        .expect("contract must declare desktop_batch.args");
    let tail = &CONTRACT_YAML[batch..];
    let next_schema = tail[1..]
        .find("\n    desktop_")
        .map(|offset| offset + 1)
        .unwrap_or(tail.len());
    assert!(
        tail[..next_schema].contains("maxItems: 32"),
        "desktop_batch.args must keep maxItems: 32"
    );
}

// CTR-026: desktop_find requires at least one search condition and rejects an
// empty query.
#[test]
fn ctr_026_find_requires_a_search_condition() {
    let find = schema("desktop_find");
    assert_eq!(find.required_any_of.len(), 7);
    assert_eq!(
        contract::validate_args("desktop_find", &serde_json::json!({}))
            .unwrap_err()
            .code,
        "INVALID_ARGS"
    );
    contract::validate_args("desktop_find", &serde_json::json!({"name":"Save"})).unwrap();
    contract::validate_args("desktop_find", &serde_json::json!({"role":"button"})).unwrap();
}

// The whole generated table is frozen so an accidental schema edit is visible.
#[test]
fn argument_schema_snapshot_is_stable() {
    assert_eq!(schema_fingerprint(), FROZEN_SCHEMA_FINGERPRINT);
}
