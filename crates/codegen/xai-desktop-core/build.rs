//! Compile-time validation and generation for the frozen desktop contract.
//!
//! The YAML file is the authoring source. Cargo turns it into constants once;
//! the runtime never parses YAML. Any count or identity drift fails the build.

use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::PathBuf;

const EXPECTED_FAMILIES: usize = 61;
const EXPECTED_USABLE_FAMILIES: usize = 57;
const EXPECTED_RESERVED_FAMILIES: usize = 4;
const EXPECTED_TOOL_NAMES: usize = 70;
const EXPECTED_USABLE_TOOL_NAMES: usize = 66;
const EXPECTED_CORE_TOOLS: usize = 15;
const EXPECTED_UPSTREAM_ERRORS: usize = 18;
const EXPECTED_GROK_ERRORS: usize = 7;

fn main() {
    if let Err(error) = run() {
        panic!("desktop contract validation failed: {error}");
    }
}

fn run() -> Result<(), String> {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").map_err(|_| "CARGO_MANIFEST_DIR is missing")?);
    let contract = manifest_dir.join("../../../contracts/desktop/tool-contract.yaml");
    println!("cargo:rerun-if-changed={}", contract.display());
    let source = fs::read_to_string(&contract)
        .map_err(|error| format!("read {}: {error}", contract.display()))?;
    let root: Value =
        serde_yaml::from_str(&source).map_err(|error| format!("parse YAML: {error}"))?;

    validate_api(&root)?;
    let spec = get_mapping(&root, "spec")?;
    let families = get_sequence(spec, "families")?;
    let mut tool_names = Vec::new();
    let mut family_names = BTreeSet::new();
    let mut reserved_families = 0usize;
    let mut usable_families = 0usize;
    let mut usable_tool_names = 0usize;
    let mut core_flag_names = BTreeSet::new();
    let mut group_total = 0usize;

    for family in families {
        let family = as_mapping(family, "family")?;
        let name = get_string(family, "name")?;
        if !family_names.insert(name.to_owned()) {
            return Err(format!("duplicate family {name}"));
        }
        let reserved = get_bool(family, "reserved")?;
        if reserved {
            reserved_families += 1;
        } else {
            usable_families += 1;
        }
        let tools = get_sequence(family, "tools")?;
        group_total += tools.len();
        if !reserved {
            usable_tool_names += tools.len();
        }
        for tool in tools {
            let tool = as_mapping(tool, "tool")?;
            let tool_name = get_string(tool, "name")?;
            if !tool_name.starts_with("desktop_")
                || !tool_name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(format!(
                    "tool name violates desktop_[a-z0-9_]+: {tool_name}"
                ));
            }
            if get_bool_default(tool, "core", false)? {
                core_flag_names.insert(tool_name.to_owned());
            }
            tool_names.push(tool_name.to_owned());
        }
    }

    let unique_tools: BTreeSet<_> = tool_names.iter().collect();
    if unique_tools.len() != tool_names.len() {
        return Err("tool names are not unique".to_owned());
    }
    let core_names = string_set(spec, "coreTools")?;
    if core_names != core_flag_names {
        return Err("spec.coreTools differs from tools[].core=true".to_owned());
    }
    let declared = mapping_field(spec, "counts")?;
    let declared_families = get_usize(declared, "families")?;
    let declared_usable_families = get_usize(declared, "usableFamilies")?;
    let declared_reserved_families = get_usize(declared, "reservedFamilies")?;
    let declared_tool_names = get_usize(declared, "toolNames")?;
    let declared_usable_tool_names = get_usize(declared, "usableToolNames")?;
    let declared_core_tools = get_usize(declared, "coreTools")?;

    expect("families", family_names.len(), EXPECTED_FAMILIES)?;
    expect("usableFamilies", usable_families, EXPECTED_USABLE_FAMILIES)?;
    expect(
        "reservedFamilies",
        reserved_families,
        EXPECTED_RESERVED_FAMILIES,
    )?;
    expect("toolNames", tool_names.len(), EXPECTED_TOOL_NAMES)?;
    expect(
        "usableToolNames",
        usable_tool_names,
        EXPECTED_USABLE_TOOL_NAMES,
    )?;
    expect("coreTools", core_names.len(), EXPECTED_CORE_TOOLS)?;
    expect("declared families", declared_families, EXPECTED_FAMILIES)?;
    expect(
        "declared usableFamilies",
        declared_usable_families,
        EXPECTED_USABLE_FAMILIES,
    )?;
    expect(
        "declared reservedFamilies",
        declared_reserved_families,
        EXPECTED_RESERVED_FAMILIES,
    )?;
    expect(
        "declared toolNames",
        declared_tool_names,
        EXPECTED_TOOL_NAMES,
    )?;
    expect(
        "declared usableToolNames",
        declared_usable_tool_names,
        EXPECTED_USABLE_TOOL_NAMES,
    )?;
    expect(
        "declared coreTools",
        declared_core_tools,
        EXPECTED_CORE_TOOLS,
    )?;
    expect("group tool total", group_total, EXPECTED_TOOL_NAMES)?;

    let components = get_mapping(&root, "components")?;
    let catalog = mapping_field(components, "errorCatalog")?;
    let upstream = get_sequence(catalog, "upstream")?;
    let grok = get_sequence(catalog, "grokExtensions")?;
    expect("upstream errors", upstream.len(), EXPECTED_UPSTREAM_ERRORS)?;
    expect("grok errors", grok.len(), EXPECTED_GROK_ERRORS)?;
    let upstream_codes = error_codes(upstream)?;
    let grok_codes = error_codes(grok)?;
    if upstream_codes.intersection(&grok_codes).next().is_some() {
        return Err("Grok extension error shadows an upstream code".to_owned());
    }
    if upstream_codes
        .iter()
        .chain(grok_codes.iter())
        .collect::<BTreeSet<_>>()
        .len()
        != EXPECTED_UPSTREAM_ERRORS + EXPECTED_GROK_ERRORS
    {
        return Err("error catalog contains duplicates".to_owned());
    }

    let generated = format!(
        "pub const CONTRACT_FAMILY_COUNT: usize = {EXPECTED_FAMILIES};\n\
         pub const CONTRACT_USABLE_FAMILY_COUNT: usize = {EXPECTED_USABLE_FAMILIES};\n\
         pub const CONTRACT_RESERVED_FAMILY_COUNT: usize = {EXPECTED_RESERVED_FAMILIES};\n\
         pub const CONTRACT_TOOL_NAME_COUNT: usize = {EXPECTED_TOOL_NAMES};\n\
         pub const CONTRACT_USABLE_TOOL_NAME_COUNT: usize = {EXPECTED_USABLE_TOOL_NAMES};\n\
         pub const CONTRACT_CORE_TOOL_COUNT: usize = {EXPECTED_CORE_TOOLS};\n\
         pub const CONTRACT_UPSTREAM_ERROR_COUNT: usize = {EXPECTED_UPSTREAM_ERRORS};\n\
         pub const CONTRACT_GROK_ERROR_COUNT: usize = {EXPECTED_GROK_ERRORS};\n"
    );
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(|_| "OUT_DIR is missing")?);
    fs::write(out_dir.join("contract_generated.rs"), generated)
        .map_err(|error| format!("write generated contract: {error}"))?;
    Ok(())
}

fn validate_api(root: &Value) -> Result<(), String> {
    let api = root
        .get("apiVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing apiVersion".to_owned())?;
    if api != "desktop-tool-contract/v1" {
        return Err(format!("unsupported apiVersion {api}"));
    }
    let kind = root
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing kind".to_owned())?;
    if kind != "ToolContract" {
        return Err(format!("unsupported kind {kind}"));
    }
    Ok(())
}

fn get_mapping<'a>(value: &'a Value, key: &str) -> Result<&'a Mapping, String> {
    mapping_field(as_mapping(value, key)?, key)
}

fn mapping_field<'a>(value: &'a Mapping, key: &str) -> Result<&'a Mapping, String> {
    value
        .get(key)
        .and_then(Value::as_mapping)
        .ok_or_else(|| format!("{key} must be a mapping"))
}

fn get_sequence<'a>(value: &'a Mapping, key: &str) -> Result<&'a Vec<Value>, String> {
    value
        .get(key)
        .and_then(Value::as_sequence)
        .ok_or_else(|| format!("{key} must be a sequence"))
}

fn as_mapping<'a>(value: &'a Value, what: &str) -> Result<&'a Mapping, String> {
    value
        .as_mapping()
        .ok_or_else(|| format!("{what} must be a mapping"))
}

fn get_string<'a>(value: &'a Mapping, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}

fn get_bool(value: &Mapping, key: &str) -> Result<bool, String> {
    get_bool_default(value, key, false)
}

fn get_bool_default(value: &Mapping, key: &str, default: bool) -> Result<bool, String> {
    match value.get(key) {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("{key} must be a boolean")),
        None => Ok(default),
    }
}

fn get_usize(value: &Mapping, key: &str) -> Result<usize, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|number| usize::try_from(number).ok())
        .ok_or_else(|| format!("{key} must be a non-negative integer"))
}

fn string_set(value: &Mapping, key: &str) -> Result<BTreeSet<String>, String> {
    get_sequence(value, key)?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} entries must be strings"))
        })
        .collect()
}

fn error_codes(values: &[Value]) -> Result<BTreeSet<String>, String> {
    values
        .iter()
        .map(|item| {
            item.get("code")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| "error code must be a string".to_owned())
        })
        .collect()
}

fn expect(label: &str, actual: usize, expected: usize) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected}, got {actual}"))
    }
}
