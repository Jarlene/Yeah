//! TASK-055: runtime registration / tool-catalog evidence.
//!
//! Every test here exercises the real `ToolCatalog` built by
//! `ToolCatalog::register_all()`; nothing is hand-built from the static
//! contract. The golden tuples below are the frozen upstream catalog.

use xai_desktop_core::discovery::{prepare, PrepareOutcome};
use xai_desktop_core::policy::{
    AllowAll, ApprovalRequirement, DefaultPolicy, PolicyConfig, PolicyContext,
};
use xai_desktop_core::registry::{ListContext, Platform, Registry, SearchQuery};
use xai_desktop_grok::families::{DesktopAccessKind, DesktopToolKind, ToolNamespace};
use xai_desktop_grok::tools::ToolCatalog;

fn mac() -> ListContext {
    ListContext::new(Platform::Macos)
}

fn policy_ctx() -> PolicyContext {
    PolicyContext::for_visibility(Platform::Macos)
}

/// Frozen upstream golden: (name, summary, args_schema_id, kind, namespace, access).
fn golden() -> Vec<(
    &'static str,
    &'static str,
    &'static str,
    DesktopToolKind,
    ToolNamespace,
    DesktopAccessKind,
)> {
    use DesktopAccessKind as A;
    use DesktopToolKind as K;
    vec![
        (
            "desktop_launch",
            "启动应用；需审批与允许列表",
            "#/components/schemas/desktop_launch.args",
            K::Launch,
            ToolNamespace::Desktop,
            A::Launch,
        ),
        (
            "desktop_list_windows",
            "枚举窗口",
            "#/components/schemas/desktop_list_windows.args",
            K::Window,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_focus_window",
            "聚焦窗口；不合成输入",
            "#/components/schemas/desktop_focus_window.args",
            K::Window,
            ToolNamespace::Desktop,
            A::Act,
        ),
        (
            "desktop_snapshot",
            "快照并返回 ref；complete 标识完整性",
            "#/components/schemas/desktop_snapshot.args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_find",
            "按属性定位元素",
            "#/components/schemas/desktop_find.args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_get",
            "读取元素属性",
            "#/components/schemas/desktop_get.args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_screenshot",
            "截图；无路径返回 image block，有路径落盘",
            "#/components/schemas/desktop_screenshot.args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Screenshot,
        ),
        (
            "desktop_click",
            "语义点击优先；仅物理路径需 headed",
            "#/components/schemas/desktop_click.args",
            K::Act,
            ToolNamespace::Desktop,
            A::Act,
        ),
        (
            "desktop_type",
            "输入文本；优先语义 set-value",
            "#/components/schemas/desktop_type.args",
            K::Act,
            ToolNamespace::Desktop,
            A::Act,
        ),
        (
            "desktop_set_value",
            "设置字段值；headless 语义路径",
            "#/components/schemas/desktop_set_value.args",
            K::Act,
            ToolNamespace::Desktop,
            A::Act,
        ),
        (
            "desktop_press",
            "按键；带作用域可 headless",
            "#/components/schemas/desktop_press.args",
            K::Act,
            ToolNamespace::Desktop,
            A::Act,
        ),
        (
            "desktop_status",
            "自检、版本、平台、状态根、权限摘要",
            "#/components/schemas/no_args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_permissions",
            "无提示报告 OS 权限；guide 打开设置",
            "#/components/schemas/desktop_permissions.args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_version",
            "版本与源码基线",
            "#/components/schemas/no_args",
            K::Observe,
            ToolNamespace::Desktop,
            A::Observe,
        ),
        (
            "desktop_session_start",
            "会话 start/end/list/gc；命名空间隔离",
            "#/components/schemas/desktop_session_start.args",
            K::Session,
            ToolNamespace::Desktop,
            A::Session,
        ),
    ]
}

// IT-004 / CTR-070: after registration `should_list` is exactly the 15 frozen
// core tools and every field (id/description/schema/kind/namespace) matches.
#[test]
fn it_004_registered_catalog_matches_golden() {
    let catalog = ToolCatalog::register_all();
    assert_eq!(catalog.len(), Registry::all().len());

    let listed = catalog.list(&mac(), &AllowAll);
    assert_eq!(listed.len(), 15, "runtime should_list must be 15");

    let golden = golden();
    assert_eq!(listed.len(), golden.len());
    for (tool, want) in listed.iter().zip(golden.iter()) {
        assert_eq!(tool.name, want.0, "id");
        assert_eq!(tool.family.is_empty(), false);
        assert_eq!(tool.kind, want.3, "kind for {}", want.0);
        assert_eq!(tool.namespace, want.4, "namespace for {}", want.0);
        assert_eq!(tool.access, want.5, "access for {}", want.0);
        assert!(tool.core && !tool.reserved);

        // id / description / schema come straight from the registered spec.
        let spec = Registry::get(&tool.name).expect("registered spec exists");
        assert_eq!(spec.summary, want.1, "description for {}", want.0);
        assert_eq!(spec.args_schema_id, want.2, "schema for {}", want.0);
    }
}

// IT-070 / CTR-071: disabled and denied tools never appear in the runtime list.
#[test]
fn it_070_should_list_hides_disabled_and_denied() {
    let catalog = ToolCatalog::register_all();

    let mut disabled_ctx = mac();
    disabled_ctx.enabled = false;
    assert!(catalog.list(&disabled_ctx, &AllowAll).is_empty());

    let mut config = PolicyConfig::enabled();
    config.deny_tools.insert("desktop_snapshot".to_owned());
    let denying = DefaultPolicy::new(config);
    let listed = catalog.list(&mac(), &denying);
    assert_eq!(listed.len(), 14);
    assert!(!listed.iter().any(|tool| tool.name == "desktop_snapshot"));

    // Reserved commands are never listable either.
    assert!(!listed.iter().any(|tool| tool.reserved));
    assert!(catalog.get("desktop_key_down").is_some_and(|t| t.reserved));
}

// IT-071: search and direct invocation both fail closed for denied tools and
// neither leaks the argument schema.
#[test]
fn it_071_search_and_prepare_cannot_bypass_denial() {
    let catalog = ToolCatalog::register_all();
    let mut config = PolicyConfig::enabled();
    config.deny_tools.insert("desktop_click".to_owned());
    let denying = DefaultPolicy::new(config);

    let hits = catalog
        .search(&SearchQuery::new("desktop_click"), &mac(), &denying)
        .expect("valid query");
    assert!(!hits.iter().any(|hit| hit.name == "desktop_click"));

    match prepare(
        "desktop_click",
        serde_json::json!({"ref": "e1"}),
        &policy_ctx(),
        &denying,
    ) {
        Err(PrepareOutcome::Rejected(err)) => {
            assert_eq!(err.code, "POLICY_DENIED");
            assert!(!err.message.contains("#/components/schemas"));
            assert!(err.details.is_none() || !format!("{:?}", err.details).contains("schema"));
        }
        other => panic!("denied tool must not be prepared: {other:?}"),
    }
}

// IT-075: every entrypoint keeps the approval gate; registration never turns an
// act/launch surface into an implicit allow.
#[test]
fn it_075_registration_never_bypasses_approval() {
    let catalog = ToolCatalog::register_all();
    let policy = DefaultPolicy::new(PolicyConfig::enabled());

    for tool in catalog.core() {
        let spec = Registry::get(&tool.name).expect("registered core tool");
        match spec.access {
            xai_desktop_core::registry::AccessClass::Act
            | xai_desktop_core::registry::AccessClass::Launch => {
                let outcome = prepare(&tool.name, serde_json::json!({}), &policy_ctx(), &policy);
                match outcome {
                    Err(PrepareOutcome::NeedsApproval(required)) => {
                        assert_eq!(required.tool, spec.name);
                        let want = if spec.access == xai_desktop_core::registry::AccessClass::Launch
                        {
                            ApprovalRequirement::PerCallLaunch
                        } else {
                            ApprovalRequirement::PerCallAct
                        };
                        assert_eq!(required.requirement, want);
                    }
                    other => panic!("{} bypassed approval: {other:?}", tool.name),
                }
            }
            _ => {}
        }
    }

    // Visibility does not imply use: an allowed visibility decision can still
    // require approval when the tool is actually invoked.
    assert!(catalog
        .list(&mac(), &policy)
        .iter()
        .any(|tool| tool.name == "desktop_click"));
}
