//! TASK-020: native desktop `AccessKind` / `ToolFilter` policy surface.
//!
//! Upstream test IDs: UT-080, CTR-080, IT-081, IT-083.

use xai_grok_permission_rules::types::{
    DesktopAccessKind, DesktopFilter, PromptPolicy, ToolFilter,
};

// UT-080: the nine frozen access classes exist with stable spellings.
#[test]
fn ut_080_desktop_access_classes_are_frozen() {
    let names: Vec<_> = DesktopAccessKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "observe",
            "act",
            "headed",
            "launch",
            "clipboard",
            "screenshot",
            "session",
            "sandbox",
            "batch",
        ]
    );
    for kind in DesktopAccessKind::ALL {
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{}\"", kind.as_str()));
        let back: DesktopAccessKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, kind);
    }
}

// CTR-080: prompt policy mapping is the frozen table, not an ad-hoc default.
#[test]
fn ctr_080_default_prompt_policy_matches_table() {
    for kind in DesktopAccessKind::ALL {
        let expected = if kind == DesktopAccessKind::Session {
            PromptPolicy::Auto
        } else {
            PromptPolicy::Ask
        };
        assert_eq!(kind.default_prompt_policy(), expected, "{kind:?}");
    }
}

// IT-081: `Core`/`Tool`/`Group`/`Access` filters select exactly their target.
#[test]
fn it_081_desktop_filters_discriminate() {
    let core = DesktopFilter::Core;
    assert!(core.matches(DesktopAccessKind::Observe, "desktop_snapshot", "observe", true));
    assert!(!core.matches(DesktopAccessKind::Observe, "desktop_hover", "interaction", false));

    let tool = DesktopFilter::Tool("desktop_click".to_owned());
    assert!(tool.matches(DesktopAccessKind::Act, "desktop_click", "interaction", true));
    assert!(!tool.matches(DesktopAccessKind::Act, "desktop_type", "interaction", true));

    let group = DesktopFilter::Group("interaction".to_owned());
    assert!(group.matches(DesktopAccessKind::Act, "desktop_type", "interaction", false));
    assert!(!group.matches(DesktopAccessKind::Act, "desktop_snapshot", "observe", true));

    // `Access(Headed)` covers every headed-capable tool, including conditional
    // ones, and no observation tool.
    let headed = DesktopFilter::Access(DesktopAccessKind::Headed);
    assert!(headed.matches(DesktopAccessKind::Headed, "desktop_hover", "interaction", false));
    assert!(!headed.matches(DesktopAccessKind::Observe, "desktop_snapshot", "observe", true));
}

// IT-083: desktop rules are a dedicated filter; they never collapse into `Tool`
// and a desktop access is not an MCP/tool fallback.
#[test]
fn it_083_desktop_filter_is_not_a_generic_tool_fallback() {
    let filter = ToolFilter::Desktop(DesktopFilter::Access(DesktopAccessKind::Act));
    let json = serde_json::to_string(&filter).unwrap();
    assert!(json.contains("desktop"), "{json}");
    let back: ToolFilter = serde_json::from_str(&json).unwrap();
    assert_eq!(back, filter);

    assert_ne!(filter, ToolFilter::Any);
    assert_ne!(filter, ToolFilter::Mcp);
}
