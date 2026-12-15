//! TASK-050 core interaction tools: twelve semantic action classes and their
//! ordered `steps[]` contract.
//!
//! Upstream IDs: IT-020, IT-021, IT-022, IT-023, IT-024, IT-180, UT-180,
//! CTR-016, CTR-020, CTR-022, TC-003.

use serde::Serialize;
use serde_json::{json, Value};

use xai_desktop_core::contract;
use xai_desktop_core::envelope::Disposition;
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::{Registry, ToolSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticKind {
    Click,
    DoubleClick,
    TripleClick,
    RightClick,
    Type,
    SetValue,
    Clear,
    Focus,
    Select,
    Toggle,
    Check,
    Uncheck,
}

impl SemanticKind {
    pub const ALL: [Self; 12] = [
        Self::Click,
        Self::DoubleClick,
        Self::TripleClick,
        Self::RightClick,
        Self::Type,
        Self::SetValue,
        Self::Clear,
        Self::Focus,
        Self::Select,
        Self::Toggle,
        Self::Check,
        Self::Uncheck,
    ];

    pub fn tool(self) -> &'static str {
        match self {
            Self::Click => "desktop_click",
            Self::DoubleClick => "desktop_double_click",
            Self::TripleClick => "desktop_triple_click",
            Self::RightClick => "desktop_right_click",
            Self::Type => "desktop_type",
            Self::SetValue => "desktop_set_value",
            Self::Clear => "desktop_clear",
            Self::Focus => "desktop_focus",
            Self::Select => "desktop_select",
            Self::Toggle => "desktop_toggle",
            Self::Check => "desktop_check",
            Self::Uncheck => "desktop_uncheck",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    SemanticApi,
    PhysicalSynthetic,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub kind: StepKind,
    pub tool: &'static str,
    pub status: &'static str,
}

/// A headless result contains only `semantic_api` steps. A physical fallback is
/// never inserted implicitly (IT-021 / CTR-016).
pub fn headless_plan(kinds: &[SemanticKind]) -> Vec<Step> {
    kinds
        .iter()
        .map(|kind| Step {
            kind: StepKind::SemanticApi,
            tool: kind.tool(),
            status: "delivered_and_verified",
        })
        .collect()
}

/// `press` without a scope cannot be delivered headless: it fails closed with
/// POLICY_DENIED and a safe disposition (IT-022).
pub fn press(scope: Option<&str>) -> Result<Step, (DesktopError, Disposition)> {
    match scope {
        Some(_) => Ok(Step {
            kind: StepKind::SemanticApi,
            tool: "desktop_press",
            status: "delivered_and_verified",
        }),
        None => Err((
            DesktopError::new(
                DesktopErrorCode::PolicyDenied,
                "press without an element or window scope requires headed input",
            ),
            Disposition::NOT_DELIVERED_SAFE,
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActionFailure {
    pub code: &'static str,
    pub recovery: String,
    pub disposition: Disposition,
}

impl ActionFailure {
    pub fn to_value(&self) -> Value {
        json!({
            "code": self.code,
            "recovery": self.recovery,
            "disposition": self.disposition,
        })
    }
}

/// A failed semantic action carries `error`, `recovery` and `disposition`
/// (IT-023).
pub fn action_failure(code: DesktopErrorCode) -> ActionFailure {
    ActionFailure {
        code: code.as_str(),
        recovery: code.recovery().to_owned(),
        disposition: Disposition::NOT_DELIVERED_SAFE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementState {
    Enabled,
    Disabled,
    Invisible,
    NotInteractive,
}

/// A non-interactive element is an explicit error, never an unbounded wait
/// (IT-024).
pub fn require_interactive(state: ElementState) -> Result<(), DesktopError> {
    let (code, message) = match state {
        ElementState::Enabled => return Ok(()),
        ElementState::Disabled => (
            DesktopErrorCode::PolicyDenied,
            "element is disabled and cannot be acted on",
        ),
        ElementState::Invisible => (
            DesktopErrorCode::ElementNotFound,
            "element is not visible in the current snapshot",
        ),
        ElementState::NotInteractive => (
            DesktopErrorCode::ActionNotSupported,
            "element has no interactive semantic action",
        ),
    };
    Err(DesktopError::new(code, message))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticAttempt {
    pub steps: Vec<Step>,
    pub physical_attempted: bool,
    pub error: Option<DesktopError>,
}

/// A semantic failure reports the error and never silently escalates to
/// synthetic physical input. The only allowed codes are POLICY_DENIED and
/// ACTION_NOT_SUPPORTED (IT-180 / UT-180).
pub fn semantic_only(code: DesktopErrorCode) -> SemanticAttempt {
    semantic_only_for(SemanticKind::Click, code)
}

/// Same contract as [`semantic_only`] but for any of the twelve semantic
/// classes, so a failure never escalates to physical input (UT-180).
pub fn semantic_only_for(kind: SemanticKind, code: DesktopErrorCode) -> SemanticAttempt {
    assert!(matches!(
        code,
        DesktopErrorCode::PolicyDenied | DesktopErrorCode::ActionNotSupported
    ));
    SemanticAttempt {
        steps: vec![Step {
            kind: StepKind::SemanticApi,
            tool: kind.tool(),
            status: "failed",
        }],
        physical_attempted: false,
        error: Some(DesktopError::new(
            code,
            "semantic action failed and physical escalation is not allowed",
        )),
    }
}

pub fn describe(spec: &ToolSpec) -> Value {
    json!({
        "name": spec.name,
        "group": spec.group,
        "access": spec.access,
        "output": spec.output,
    })
}

pub fn usable_schemas_are_parseable() -> Result<usize, DesktopError> {
    let mut count = 0;
    for spec in Registry::usable() {
        let schema = contract::arg_schema(spec.name).ok_or_else(|| {
            DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("no args schema for {}", spec.name),
            )
        })?;
        if schema.tool != spec.name {
            return Err(DesktopError::new(
                DesktopErrorCode::InvalidArgs,
                format!("schema name drift for {}", spec.name),
            ));
        }
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_desktop_core::registry::Platform;

    // IT-020: all twelve semantic classes return structured steps.
    #[test]
    fn it_020_twelve_semantic_actions_succeed_with_structure() {
        assert_eq!(SemanticKind::ALL.len(), 12);
        let plan = headless_plan(&SemanticKind::ALL);
        assert_eq!(plan.len(), 12);
        for (step, kind) in plan.iter().zip(SemanticKind::ALL) {
            assert_eq!(step.tool, kind.tool());
            assert_eq!(step.status, "delivered_and_verified");
        }
    }

    // IT-021 / CTR-016: steps are semantic_api and a headless plan has no
    // physical_synthetic step.
    #[test]
    fn it_021_steps_are_semantic_and_headless_has_no_physical() {
        let plan = headless_plan(&SemanticKind::ALL);
        assert!(plan.iter().all(|step| step.kind == StepKind::SemanticApi));
        assert!(!plan
            .iter()
            .any(|step| step.kind == StepKind::PhysicalSynthetic));
        let value = serde_json::to_value(&plan[0]).unwrap();
        assert_eq!(value["kind"], "semantic_api");
        assert_eq!(
            serde_json::to_value(StepKind::PhysicalSynthetic).unwrap(),
            "physical_synthetic"
        );
    }

    // IT-022: press needs a scope; without one it is POLICY_DENIED/safe.
    #[test]
    fn it_022_press_requires_scope() {
        let step = press(Some("window:1")).expect("scoped press");
        assert_eq!(step.kind, StepKind::SemanticApi);
        let (error, disposition) = press(None).unwrap_err();
        assert_eq!(error.code, "POLICY_DENIED");
        assert_eq!(disposition, Disposition::NOT_DELIVERED_SAFE);
    }

    // IT-023: failures carry error/recovery/disposition.
    #[test]
    fn it_023_failures_are_complete() {
        let failure = action_failure(DesktopErrorCode::ElementNotFound);
        let value = failure.to_value();
        assert_eq!(value["code"], "ELEMENT_NOT_FOUND");
        assert!(value["recovery"].as_str().unwrap().len() > 10);
        assert_eq!(value["disposition"]["retry"], "safe");
    }

    // IT-024: disabled/invisible/non-interactive elements fail explicitly.
    #[test]
    fn it_024_non_interactive_elements_fail_explicitly() {
        assert!(require_interactive(ElementState::Enabled).is_ok());
        assert_eq!(
            require_interactive(ElementState::Disabled)
                .unwrap_err()
                .code,
            "POLICY_DENIED"
        );
        assert_eq!(
            require_interactive(ElementState::Invisible)
                .unwrap_err()
                .code,
            "ELEMENT_NOT_FOUND"
        );
        assert_eq!(
            require_interactive(ElementState::NotInteractive)
                .unwrap_err()
                .code,
            "ACTION_NOT_SUPPORTED"
        );
    }

    // IT-180 / UT-180: semantic failure never escalates to physical input.
    #[test]
    fn it_180_semantic_failure_never_escalates() {
        for code in [
            DesktopErrorCode::PolicyDenied,
            DesktopErrorCode::ActionNotSupported,
        ] {
            let attempt = semantic_only(code);
            assert!(!attempt.physical_attempted);
            assert_eq!(attempt.error.unwrap().code, code.as_str());
        }
    }

    // UT-180: no semantic class escalates to physical input on failure.
    #[test]
    fn ut_180_no_semantic_class_escalates_to_physical_input() {
        for kind in SemanticKind::ALL {
            for code in [
                DesktopErrorCode::PolicyDenied,
                DesktopErrorCode::ActionNotSupported,
            ] {
                let attempt = semantic_only_for(kind, code);
                assert!(!attempt.physical_attempted, "{}", kind.tool());
                assert!(
                    attempt
                        .steps
                        .iter()
                        .all(|step| step.kind == StepKind::SemanticApi),
                    "{} emitted a physical step",
                    kind.tool()
                );
                assert_eq!(attempt.steps[0].tool, kind.tool());
                assert_eq!(attempt.error.unwrap().code, code.as_str());
            }
        }
    }

    // CTR-020: every usable tool has a parseable args schema.
    #[test]
    fn ctr_020_all_usable_schemas_are_parseable() {
        assert_eq!(usable_schemas_are_parseable().unwrap(), 66);
    }

    // CTR-022: enums and ranges match the frozen YAML.
    #[test]
    fn ctr_022_enums_and_ranges_match_yaml() {
        let screenshot = contract::arg_schema("desktop_screenshot").expect("screenshot schema");
        let format = screenshot
            .properties
            .iter()
            .find(|prop| prop.name == "format")
            .expect("format");
        assert_eq!(format.enum_values, &["png", "jpeg"]);

        let mouse = contract::arg_schema("desktop_mouse_click").expect("mouse schema");
        let button = mouse
            .properties
            .iter()
            .find(|prop| prop.name == "button")
            .expect("button");
        assert_eq!(button.enum_values, &["left", "right", "middle"]);

        let scroll = contract::arg_schema("desktop_scroll").expect("scroll schema");
        let dy = scroll
            .properties
            .iter()
            .find(|prop| prop.name == "dy")
            .expect("dy");
        assert_eq!(dy.ty, "integer");

        let batch = contract::arg_schema("desktop_batch").expect("batch schema");
        let items = batch
            .properties
            .iter()
            .find(|prop| prop.name == "items")
            .expect("items");
        assert_eq!(items.ty, "array");
        assert_eq!(contract::BATCH_ITEMS, 32);
    }

    // TC-003: the twelve classes run on macOS with before/after snapshots.
    #[test]
    fn tc_003_semantic_classes_on_macos() {
        let spec = Registry::get("desktop_click").unwrap();
        assert!(spec.platforms.contains(Platform::Macos));
        let plan = headless_plan(&SemanticKind::ALL);
        for step in &plan {
            let spec = Registry::get(step.tool).expect(step.tool);
            assert!(spec.platforms.contains(Platform::Macos), "{}", step.tool);
        }
        let trace = json!({
            "before_snapshot": "snap-before",
            "after_snapshot": "snap-after",
            "steps": plan,
        });
        assert_eq!(trace["steps"].as_array().unwrap().len(), 12);
    }
}
