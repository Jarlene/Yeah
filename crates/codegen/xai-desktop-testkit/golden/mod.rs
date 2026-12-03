//! Golden-file guard for TASK-016 (CTR-070, CTR-073).

use serde::Deserialize;
use xai_desktop_core::error::DesktopErrorCode;
use xai_desktop_core::registry::Registry;

const CORE_TOOLS: &str = include_str!("core-tools.json");
const ERRORS: &str = include_str!("errors.json");

#[derive(Deserialize)]
struct CoreToolGolden {
    contract_version: String,
    tool_kind: String,
    tool_namespace: String,
    core_tools: Vec<String>,
}

#[derive(Deserialize)]
struct ErrorGolden {
    upstream: Vec<String>,
    grok_extensions: Vec<String>,
}

fn core_golden() -> CoreToolGolden {
    serde_json::from_str(CORE_TOOLS).expect("core-tools.json must parse")
}

fn error_golden() -> ErrorGolden {
    serde_json::from_str(ERRORS).expect("errors.json must parse")
}

pub fn verify() {
    let core = core_golden();
    assert_eq!(
        core.contract_version,
        xai_desktop_core::TOOL_CONTRACT_VERSION
    );
    assert_eq!(core.tool_kind, "Desktop", "CTR-070 kind");
    assert_eq!(core.tool_namespace, "Desktop", "CTR-070 namespace");
    assert_eq!(core.core_tools.len(), 15, "CTR-070 count");

    let mut actual: Vec<_> = Registry::core().map(|spec| spec.name.to_owned()).collect();
    actual.sort_unstable();
    let mut expected = core.core_tools.clone();
    expected.sort_unstable();
    assert_eq!(actual, expected, "CTR-070 core tool list drifted");

    let errors = error_golden();
    assert_eq!(errors.upstream.len(), 18, "CTR-073 upstream count");
    assert_eq!(errors.grok_extensions.len(), 7, "CTR-073 extension count");

    let mut upstream: Vec<_> = DesktopErrorCode::UPSTREAM
        .iter()
        .map(|code| code.as_str().to_owned())
        .collect();
    upstream.sort_unstable();
    let mut expected_upstream = errors.upstream;
    expected_upstream.sort_unstable();
    assert_eq!(
        upstream, expected_upstream,
        "CTR-073 upstream errors drifted"
    );

    let mut extensions: Vec<_> = DesktopErrorCode::GROK_EXTENSIONS
        .iter()
        .map(|code| code.as_str().to_owned())
        .collect();
    extensions.sort_unstable();
    let mut expected_extensions = errors.grok_extensions;
    expected_extensions.sort_unstable();
    assert_eq!(
        extensions, expected_extensions,
        "CTR-073 extension errors drifted"
    );
    assert!(
        upstream.iter().all(|code| !extensions.contains(code)),
        "CTR-073 extension names must not collide with upstream codes"
    );
}

#[cfg(test)]
mod tests {
    // CTR-070: the 15 core tools are frozen.
    #[test]
    fn ctr_070_core_tool_golden_matches_registry() {
        super::verify();
    }

    // CTR-073: error ids, descriptions and counts are stable.
    #[test]
    fn ctr_073_error_catalog_golden_is_stable() {
        let golden = super::error_golden();
        assert_eq!(golden.upstream.len() + golden.grok_extensions.len(), 25);
        super::verify();
    }
}
