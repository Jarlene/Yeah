//! Build-time/CI contract checks and shared limits.

use crate::error::{DesktopError, DesktopErrorCode};
use crate::registry::{
    self, derive_name, AccessClass, CommandGroup, HeadedPolicy, Platform, Registry,
    CORE_TOOL_COUNT, FAMILY_COUNT, RESERVED_FAMILY_COUNT, RESERVED_TOOL_NAMES, TOOL_NAME_COUNT,
};
use crate::schema_generated::{ArgSchema, ARG_SCHEMAS};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub mod generated {
    include!(concat!(env!("OUT_DIR"), "/contract_generated.rs"));
}

pub const USABLE_FAMILY_COUNT: usize = generated::CONTRACT_USABLE_FAMILY_COUNT;
pub const USABLE_TOOL_NAME_COUNT: usize = generated::CONTRACT_USABLE_TOOL_NAME_COUNT;
pub const GROUP_COUNT: usize = 12;

pub const MAX_CONCURRENCY: usize = 8;
pub const CONCURRENCY_REJECT_MS: u64 = 100;
pub const MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub const REFMAP_BYTES: usize = 1024 * 1024;
pub const TEXT_OUTPUT_BYTES: usize = 256 * 1024;
pub const SNAPSHOTS_PER_SESSION: usize = 128;
pub const SNAPSHOTS_AFTER_PRUNE: usize = 96;
pub const BATCH_ITEMS: usize = 32;
pub const OBSERVE_TIMEOUT_MS: u64 = 10_000;
pub const ACT_TIMEOUT_MS: u64 = 10_000;
pub const WAIT_DEFAULT_MS: u64 = 30_000;
pub const WAIT_MAX_MS: u64 = 600_000;
pub const CANCEL_PROPAGATION_MS: u64 = 1_000;
pub const CANCEL_RELEASE_MS: u64 = 3_000;
pub const HOST_RESTART_BUDGET_MS: u64 = 30_000;
pub const IDLE_EXIT_SECONDS: u64 = 600;

/// Minimal semantic version used for contract/doctor comparisons (UT-010).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let core = raw.split(['-', '+']).next()?.trim();
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }

    pub fn is_major_compatible_with(self, required: Self) -> bool {
        self.major == required.major
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractReport {
    pub families: usize,
    pub usable_families: usize,
    pub reserved_families: usize,
    pub tool_names: usize,
    pub usable_tool_names: usize,
    pub core_tools: usize,
    pub groups: usize,
}

impl ContractReport {
    pub fn matches_contract(&self) -> bool {
        self.families == FAMILY_COUNT
            && self.families == generated::CONTRACT_FAMILY_COUNT
            && self.usable_families == USABLE_FAMILY_COUNT
            && self.reserved_families == RESERVED_FAMILY_COUNT
            && self.reserved_families == generated::CONTRACT_RESERVED_FAMILY_COUNT
            && self.tool_names == TOOL_NAME_COUNT
            && self.tool_names == generated::CONTRACT_TOOL_NAME_COUNT
            && self.usable_tool_names == USABLE_TOOL_NAME_COUNT
            && self.usable_tool_names == generated::CONTRACT_USABLE_TOOL_NAME_COUNT
            && self.core_tools == CORE_TOOL_COUNT
            && self.core_tools == generated::CONTRACT_CORE_TOOL_COUNT
            && self.groups == GROUP_COUNT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractViolation {
    pub rule: &'static str,
    pub detail: String,
}

impl std::fmt::Display for ContractViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.rule, self.detail)
    }
}

pub fn report() -> ContractReport {
    let families: BTreeSet<_> = Registry::all().iter().map(|spec| spec.family).collect();
    let reserved_families: BTreeSet<_> = Registry::all()
        .iter()
        .filter(|spec| spec.reserved)
        .map(|spec| spec.family)
        .collect();
    let groups: BTreeSet<CommandGroup> = Registry::all().iter().map(|spec| spec.group).collect();
    ContractReport {
        families: families.len(),
        usable_families: families.len() - reserved_families.len(),
        reserved_families: reserved_families.len(),
        tool_names: Registry::all().len(),
        usable_tool_names: Registry::usable().count(),
        core_tools: Registry::core().count(),
        groups: groups.len(),
    }
}

pub fn validate() -> Result<ContractReport, Vec<ContractViolation>> {
    let mut violations = Vec::new();
    let report = report();
    if !report.matches_contract() {
        violations.push(ContractViolation {
            rule: "counts",
            detail: format!("{report:?}"),
        });
    }

    let mut names = BTreeSet::new();
    let mut family_tool_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for spec in Registry::all() {
        if !names.insert(spec.name) {
            violations.push(ContractViolation {
                rule: "unique_name",
                detail: spec.name.to_owned(),
            });
        }
        *family_tool_counts.entry(spec.family).or_insert(0) += 1;
        if spec.name != derive_name(spec.family, spec.subcommand) {
            violations.push(ContractViolation {
                rule: "naming",
                detail: spec.name.to_owned(),
            });
        }
        if spec.reserved && spec.core {
            violations.push(ContractViolation {
                rule: "reserved_core",
                detail: spec.name.to_owned(),
            });
        }
        if spec.core && !spec.platforms.contains(Platform::Macos) {
            violations.push(ContractViolation {
                rule: "core_platform",
                detail: spec.name.to_owned(),
            });
        }
        if spec.headed == HeadedPolicy::Always && spec.access != AccessClass::Headed {
            violations.push(ContractViolation {
                rule: "headed_access",
                detail: spec.name.to_owned(),
            });
        }
    }
    if Registry::usable().any(|spec| RESERVED_TOOL_NAMES.contains(&spec.name)) {
        violations.push(ContractViolation {
            rule: "reserved_usable",
            detail: "reserved tool in usable set".into(),
        });
    }
    let _ = family_tool_counts;
    if violations.is_empty() {
        Ok(report)
    } else {
        Err(violations)
    }
}

pub fn core_specs() -> Vec<&'static registry::ToolSpec> {
    Registry::core().collect()
}

pub fn group_counts() -> BTreeMap<CommandGroup, usize> {
    let mut counts = BTreeMap::new();
    for spec in Registry::all() {
        *counts.entry(spec.group).or_insert(0) += 1;
    }
    counts
}

pub fn arg_schema(tool: &str) -> Option<&'static ArgSchema> {
    ARG_SCHEMAS.iter().find(|schema| schema.tool == tool)
}

/// Validate arguments against the frozen per-tool schema.
///
/// `additionalProperties: false`, `required`, `anyOf`/`oneOf` required groups,
/// primitive types, enum values and length/numeric bounds are enforced. This is
/// deliberately a narrow subset of JSON Schema and fails closed on anything it
/// does not understand.
pub fn validate_args(tool: &str, args: &Value) -> Result<(), DesktopError> {
    let schema = arg_schema(tool).ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            format!("no argument schema registered for {tool}"),
        )
    })?;
    let object = args.as_object().ok_or_else(|| {
        DesktopError::new(
            DesktopErrorCode::InvalidArgs,
            "arguments must be a JSON object",
        )
    })?;

    if !schema.additional_properties {
        for key in object.keys() {
            if !schema.properties.iter().any(|prop| prop.name == key) {
                return Err(invalid_argument(
                    tool,
                    format!("unknown argument `{key}`"),
                    serde_json::json!({ "argument": key }),
                ));
            }
        }
    }
    for key in schema.required {
        if !object.contains_key(*key) {
            return Err(invalid_argument(
                tool,
                format!("missing required argument `{key}`"),
                serde_json::json!({ "argument": key }),
            ));
        }
    }
    if !schema.required_any_of.is_empty()
        && !schema
            .required_any_of
            .iter()
            .any(|group| group.iter().all(|key| object.contains_key(*key)))
    {
        return Err(invalid_argument(
            tool,
            format!("one of {:?} is required", schema.required_any_of),
            serde_json::json!({ "required_any_of": schema.required_any_of }),
        ));
    }

    for (key, value) in object {
        let Some(prop) = schema.properties.iter().find(|prop| prop.name == key) else {
            continue;
        };
        check_type(tool, prop, value)?;
        if let Some(text) = value.as_str() {
            let len = text.chars().count();
            if let Some(min) = prop.min_len {
                if len < min {
                    return Err(invalid_argument(
                        tool,
                        format!("`{key}` is shorter than {min}"),
                        serde_json::json!({ "argument": key }),
                    ));
                }
            }
            if let Some(max) = prop.max_len {
                if len > max {
                    return Err(invalid_argument(
                        tool,
                        format!("`{key}` is longer than {max}"),
                        serde_json::json!({ "argument": key }),
                    ));
                }
            }
            if !prop.enum_values.is_empty() && !prop.enum_values.contains(&text) {
                return Err(invalid_argument(
                    tool,
                    format!("`{key}` is not one of {:?}", prop.enum_values),
                    serde_json::json!({ "argument": key }),
                ));
            }
        }
        if let Some(number) = value.as_f64() {
            if let Some(min) = prop.min_num {
                if number < min {
                    return Err(invalid_argument(
                        tool,
                        format!("`{key}` is below {min}"),
                        serde_json::json!({ "argument": key }),
                    ));
                }
            }
            if let Some(max) = prop.max_num {
                if number > max {
                    return Err(invalid_argument(
                        tool,
                        format!("`{key}` is above {max}"),
                        serde_json::json!({ "argument": key }),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_type(
    tool: &str,
    prop: &crate::schema_generated::PropSchema,
    value: &Value,
) -> Result<(), DesktopError> {
    let ok = match prop.ty {
        "any" => true,
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => {
            return Err(invalid_argument(
                tool,
                format!("`{}` has unsupported schema type {other}", prop.name),
                serde_json::json!({ "argument": prop.name }),
            ))
        }
    };
    if ok {
        Ok(())
    } else {
        Err(invalid_argument(
            tool,
            format!("`{}` must be {}", prop.name, prop.ty),
            serde_json::json!({ "argument": prop.name, "expected": prop.ty }),
        ))
    }
}

fn invalid_argument(tool: &str, message: String, details: Value) -> DesktopError {
    DesktopError::new(DesktopErrorCode::InvalidArgs, format!("{tool}: {message}"))
        .with_details(details)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_passes_on_checked_in_contract() {
        let report = validate().expect("contract must validate");
        assert_eq!(report.families, 61);
        assert_eq!(report.usable_families, 57);
        assert_eq!(report.reserved_families, 4);
        assert_eq!(report.tool_names, 70);
        assert_eq!(report.usable_tool_names, 66);
        assert_eq!(report.core_tools, 15);
        assert_eq!(report.groups, 12);
    }

    #[test]
    fn group_counts_total_to_seventy() {
        let counts = group_counts();
        assert_eq!(counts.len(), 12);
        assert_eq!(counts.values().sum::<usize>(), 70);
    }

    #[test]
    fn limits_match_design() {
        assert_eq!(MAX_CONCURRENCY, 8);
        assert_eq!(MESSAGE_BYTES, 4 * 1024 * 1024);
        assert_eq!(TEXT_OUTPUT_BYTES, 256 * 1024);
        assert_eq!(SNAPSHOTS_PER_SESSION, 128);
        assert_eq!(SNAPSHOTS_AFTER_PRUNE, 96);
        assert_eq!(BATCH_ITEMS, 32);
        assert_eq!(WAIT_MAX_MS, 600_000);
    }

    #[test]
    fn core_specs_are_fifteen_and_never_reserved() {
        let specs = core_specs();
        assert_eq!(specs.len(), 15);
        assert!(specs.iter().all(|spec| spec.core && !spec.reserved));
    }

    #[test]
    fn every_tool_has_an_argument_schema() {
        assert_eq!(ARG_SCHEMAS.len(), 70);
        for spec in Registry::all() {
            assert!(arg_schema(spec.name).is_some(), "{}", spec.name);
        }
    }

    #[test]
    fn valid_args_pass_and_defaults_are_not_required() {
        validate_args("desktop_snapshot", &serde_json::json!({})).unwrap();
        validate_args(
            "desktop_snapshot",
            &serde_json::json!({"app":"TextEdit","interactive_only":false}),
        )
        .unwrap();
        validate_args("desktop_click", &serde_json::json!({"ref":"ax:1"})).unwrap();
        validate_args("desktop_click", &serde_json::json!({"x":10,"y":20})).unwrap();
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        let err = validate_args("desktop_snapshot", &serde_json::json!({"bogus":1}))
            .expect_err("unknown argument must fail");
        assert_eq!(err.code, "INVALID_ARGS");
        assert_eq!(err.details.unwrap()["argument"], "bogus");
    }

    #[test]
    fn missing_required_and_any_of_groups_are_rejected() {
        assert_eq!(
            validate_args("desktop_close_app", &serde_json::json!({}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
        assert_eq!(
            validate_args("desktop_click", &serde_json::json!({"button":"left"}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
    }

    #[test]
    fn types_enums_and_bounds_are_enforced() {
        assert_eq!(
            validate_args(
                "desktop_click",
                &serde_json::json!({"ref":"r","click_count":"2"})
            )
            .unwrap_err()
            .code,
            "INVALID_ARGS"
        );
        assert_eq!(
            validate_args(
                "desktop_click",
                &serde_json::json!({"ref":"r","click_count":9})
            )
            .unwrap_err()
            .code,
            "INVALID_ARGS"
        );
        assert_eq!(
            validate_args("desktop_screenshot", &serde_json::json!({"format":"gif"}))
                .unwrap_err()
                .code,
            "INVALID_ARGS"
        );
        let err = validate_args("desktop_session_start", &serde_json::json!({"id":""}))
            .expect_err("empty id");
        assert_eq!(err.code, "INVALID_ARGS");
        assert_eq!(err.details.unwrap()["argument"], "id");
    }

    #[test]
    fn no_args_tool_rejects_every_property() {
        assert!(validate_args("desktop_status", &serde_json::json!({})).is_ok());
        assert!(validate_args("desktop_status", &serde_json::json!({"x":1})).is_err());
    }
}
