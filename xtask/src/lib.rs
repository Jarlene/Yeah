//! Repository checks that CI and developers run through `cargo xtask`.

use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const FAMILIES: usize = 61;
pub const USABLE_FAMILIES: usize = 57;
pub const RESERVED_FAMILIES: usize = 4;
pub const TOOL_NAMES: usize = 70;
pub const USABLE_TOOL_NAMES: usize = 66;
pub const CORE_TOOLS: usize = 15;
pub const UPSTREAM_ERRORS: usize = 18;
pub const GROK_ERRORS: usize = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractFacts {
    pub families: usize,
    pub usable_families: usize,
    pub reserved_families: usize,
    pub tool_names: usize,
    pub usable_tool_names: usize,
    pub core_tools: usize,
    pub upstream_errors: usize,
    pub grok_errors: usize,
}

impl ContractFacts {
    pub fn is_frozen(&self) -> bool {
        *self
            == Self {
                families: FAMILIES,
                usable_families: USABLE_FAMILIES,
                reserved_families: RESERVED_FAMILIES,
                tool_names: TOOL_NAMES,
                usable_tool_names: USABLE_TOOL_NAMES,
                core_tools: CORE_TOOLS,
                upstream_errors: UPSTREAM_ERRORS,
                grok_errors: GROK_ERRORS,
            }
    }
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask must live under the workspace root")
        .to_owned()
}

pub fn load_contract(root: &Path) -> Result<(Value, ContractFacts), String> {
    let path = root.join("contracts/desktop/tool-contract.yaml");
    let source =
        fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let value: Value = serde_yaml::from_str(&source)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    let facts = facts(&value)?;
    if !facts.is_frozen() {
        return Err(format!("contract counts drifted: {facts:?}"));
    }
    Ok((value, facts))
}

pub fn contract_check(root: &Path) -> Result<ContractFacts, String> {
    let (value, facts) = load_contract(root)?;
    let spec = mapping(value.get("spec").ok_or("missing spec")?, "spec")?;
    let families = sequence(spec.get("families").ok_or("missing families")?, "families")?;
    let mut names = BTreeSet::new();
    let mut core = BTreeSet::new();
    for family in families {
        let family = mapping(family, "family")?;
        let family_name = string(
            family.get("name").ok_or("family name missing")?,
            "family.name",
        )?;
        if !names.insert(family_name.to_owned()) {
            return Err(format!("duplicate family {family_name}"));
        }
        let reserved = boolean(family.get("reserved").ok_or("family reserved missing")?)?;
        for tool in sequence(family.get("tools").ok_or("family tools missing")?, "tools")? {
            let tool = mapping(tool, "tool")?;
            let name = string(tool.get("name").ok_or("tool name missing")?, "tool.name")?;
            if !name.starts_with("desktop_")
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(format!("invalid tool name {name}"));
            }
            if !reserved && boolean_optional(tool.get("core"), false)? {
                core.insert(name.to_owned());
            }
        }
    }
    if core.len() != CORE_TOOLS {
        return Err(format!(
            "core tool flag count {} != {CORE_TOOLS}",
            core.len()
        ));
    }

    let registry =
        fs::read_to_string(root.join("crates/codegen/xai-desktop-core/src/registry_generated.rs"))
            .map_err(|error| format!("read registry_generated.rs: {error}"))?;
    for marker in [
        "TOOL_SPECS: [ToolSpec; 70]",
        "FAMILY_COUNT: usize = 61",
        "RESERVED_FAMILY_COUNT: usize = 4",
        "CORE_TOOL_COUNT: usize = 15",
    ] {
        if !registry.contains(marker) {
            return Err(format!("runtime registry drifted: missing {marker}"));
        }
    }
    Ok(facts)
}

pub fn no_latest_check(root: &Path) -> Result<(), String> {
    for relative in ["scripts/desktop", "contracts/desktop"] {
        let path = root.join(relative);
        if !path.exists() {
            continue;
        }
        if path.is_dir() {
            for entry in fs::read_dir(&path).map_err(|error| format!("read {relative}: {error}"))? {
                let entry = entry.map_err(|error| format!("read {relative}: {error}"))?;
                scan_no_latest(&entry.path())?;
            }
        } else {
            scan_no_latest(&path)?;
        }
    }
    Ok(())
}

fn scan_no_latest(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let text =
        fs::read_to_string(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    for (line_number, line) in text.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        let runner_label = lower.trim_start().starts_with("runs-on:")
            && (lower.contains("ubuntu-latest")
                || lower.contains("macos-latest")
                || lower.contains("windows-latest"));
        if lower.contains("latest")
            && !runner_label
            && !lower.contains("not latest")
            && !lower.contains("never latest")
        {
            return Err(format!(
                "CTR-193: unpinned latest reference at {}:{}: {}",
                path.display(),
                line_number + 1,
                line.trim()
            ));
        }
    }
    Ok(())
}

pub fn vendor_check(root: &Path) -> Result<(), String> {
    let status = Command::new("bash")
        .arg(root.join("scripts/desktop/vendor-sync.sh"))
        .arg("--check")
        .current_dir(root)
        .status()
        .map_err(|error| format!("run vendor-sync: {error}"))?;
    if !status.success() {
        return Err(format!("vendor-sync --check exited {status}"));
    }
    Ok(())
}

pub fn run_all(root: &Path) -> Result<(), String> {
    let facts = contract_check(root)?;
    println!("CTR-190 PASS {facts:?}");
    no_latest_check(root)?;
    println!("CTR-193 PASS no unpinned latest reference");
    vendor_check(root)?;
    println!("PKG-022 PASS contract and vendor pin checks");
    Ok(())
}

fn facts(value: &Value) -> Result<ContractFacts, String> {
    let spec = mapping(value.get("spec").ok_or("missing spec")?, "spec")?;
    let families = sequence(spec.get("families").ok_or("missing families")?, "families")?;
    let mut usable_families = 0usize;
    let mut reserved_families = 0usize;
    let mut tool_names = 0usize;
    let mut usable_tool_names = 0usize;
    let mut core_tools = 0usize;
    for family in families {
        let family = mapping(family, "family")?;
        let reserved = boolean(family.get("reserved").ok_or("family reserved missing")?)?;
        if reserved {
            reserved_families += 1;
        } else {
            usable_families += 1;
        }
        let tools = sequence(family.get("tools").ok_or("family tools missing")?, "tools")?;
        tool_names += tools.len();
        if !reserved {
            usable_tool_names += tools.len();
        }
        for tool in tools {
            let tool = mapping(tool, "tool")?;
            if boolean_optional(tool.get("core"), false)? {
                core_tools += 1;
            }
        }
    }
    let components = mapping(
        value.get("components").ok_or("missing components")?,
        "components",
    )?;
    let catalog = mapping(
        components
            .get("errorCatalog")
            .ok_or("missing errorCatalog")?,
        "errorCatalog",
    )?;
    let upstream_errors = sequence(
        catalog.get("upstream").ok_or("missing upstream errors")?,
        "upstream",
    )?
    .len();
    let grok_errors = sequence(
        catalog
            .get("grokExtensions")
            .ok_or("missing grok extensions")?,
        "grokExtensions",
    )?
    .len();
    Ok(ContractFacts {
        families: families.len(),
        usable_families,
        reserved_families,
        tool_names,
        usable_tool_names,
        core_tools,
        upstream_errors,
        grok_errors,
    })
}

fn mapping<'a>(value: &'a Value, what: &str) -> Result<&'a Mapping, String> {
    value
        .as_mapping()
        .ok_or_else(|| format!("{what} must be a mapping"))
}

fn sequence<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_sequence()
        .ok_or_else(|| format!("{what} must be a sequence"))
}

fn string<'a>(value: &'a Value, what: &str) -> Result<&'a str, String> {
    value
        .as_str()
        .ok_or_else(|| format!("{what} must be a string"))
}

fn boolean(value: &Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| "value must be boolean".to_owned())
}

fn boolean_optional(value: Option<&Value>, default: bool) -> Result<bool, String> {
    value.map(boolean).unwrap_or(Ok(default))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctr_190_contract_counts_and_registry_marker_match() {
        let facts = contract_check(&repo_root()).unwrap();
        assert_eq!(facts.families, 61);
        assert_eq!(facts.tool_names, 70);
    }

    #[test]
    fn ctr_193_vendor_script_does_not_follow_latest() {
        no_latest_check(&repo_root()).unwrap();
    }

    #[test]
    fn pkg_022_drift_is_rejected() {
        let mut facts = ContractFacts {
            families: 61,
            usable_families: 57,
            reserved_families: 4,
            tool_names: 70,
            usable_tool_names: 66,
            core_tools: 15,
            upstream_errors: 18,
            grok_errors: 7,
        };
        assert!(facts.is_frozen());
        facts.tool_names = 69;
        assert!(!facts.is_frozen());
    }
}
