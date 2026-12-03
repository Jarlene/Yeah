//! Golden fixtures shared by contract and integration tests.

use xai_desktop_core::contract;
use xai_desktop_core::envelope::Envelope;
use xai_desktop_core::error::DesktopErrorCode;
use xai_desktop_core::registry::{Registry, CORE_TOOL_NAMES};

pub const SUCCESS_ENVELOPE: &str = r#"{
  "version": "2.7",
  "ok": true,
  "command": "snapshot",
  "data": {"snapshot_id": "snap_01", "ref_count": 42, "complete": true, "tree": {}},
  "disposition": {"delivery": "not_delivered", "retry": "safe"}
}"#;

pub const FAILURE_ENVELOPE: &str = r#"{
  "version": "2.7",
  "ok": false,
  "command": "click",
  "error": {
    "code": "STALE_REF",
    "message": "ref no longer resolves in this snapshot",
    "details": {"snapshot_id": "snap_01"},
    "recovery": "take a fresh snapshot and retry with a new ref",
    "requires_fresh_snapshot": true
  },
  "disposition": {"delivery": "not_delivered", "retry": "safe"}
}"#;

pub fn parse_goldens() -> Result<(Envelope, Envelope), String> {
    let success = Envelope::from_json(SUCCESS_ENVELOPE).map_err(|e| e.to_string())?;
    let failure = Envelope::from_json(FAILURE_ENVELOPE).map_err(|e| e.to_string())?;
    success.validate().map_err(|e| e.to_string())?;
    failure.validate().map_err(|e| e.to_string())?;
    Ok((success, failure))
}

pub fn golden_core_tools() -> Vec<&'static str> {
    CORE_TOOL_NAMES.to_vec()
}

pub fn golden_upstream_errors() -> Vec<&'static str> {
    DesktopErrorCode::UPSTREAM
        .iter()
        .map(|code| code.as_str())
        .collect()
}

pub fn assert_all_goldens() -> Result<(), String> {
    let (_, failure) = parse_goldens()?;
    if !failure
        .error
        .as_ref()
        .is_some_and(|e| e.requires_fresh_snapshot)
    {
        return Err("failure golden lost requires_fresh_snapshot".into());
    }
    let report = contract::validate().map_err(|v| format!("{v:?}"))?;
    if !report.matches_contract() {
        return Err(format!("contract counts drifted: {report:?}"));
    }
    let mut actual: Vec<_> = Registry::core().map(|spec| spec.name).collect();
    actual.sort_unstable();
    let mut expected = golden_core_tools();
    expected.sort_unstable();
    if actual != expected {
        return Err("core tool list drifted".into());
    }
    if golden_upstream_errors().len() != 18 {
        return Err("error catalog is not 18 entries".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goldens_are_valid() {
        assert_all_goldens().unwrap();
        let (success, failure) = parse_goldens().unwrap();
        assert!(success.ok);
        assert!(!failure.ok);
        assert_eq!(failure.error.unwrap().code, "STALE_REF");
    }

    #[test]
    fn core_and_error_goldens_match_registry() {
        assert_eq!(golden_core_tools().len(), 15);
        assert_eq!(golden_upstream_errors().len(), 18);
        assert!(golden_core_tools().contains(&"desktop_snapshot"));
        assert!(golden_upstream_errors().contains(&"POLICY_DENIED"));
    }
}
