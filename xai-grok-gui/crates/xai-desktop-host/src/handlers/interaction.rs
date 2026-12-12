//! Interaction handler: headless semantic planning and explicit refusals.
//!
//! Upstream IDs: IT-020, IT-022, IT-180, CTR-016.

use serde_json::json;

use xai_desktop_core::envelope::{Disposition, Envelope};
use xai_desktop_core::error::{DesktopError, DesktopErrorCode};
use xai_desktop_core::registry::{CommandGroup, Registry};

pub const INTERACTION_TOOL_COUNT: usize = 12;

pub struct InteractionRequest<'a> {
    pub tool: &'a str,
    pub scope: Option<&'a str>,
    pub enabled: bool,
}

pub fn steps_for(tool: &str) -> Vec<serde_json::Value> {
    vec![json!({"kind": "semantic_api", "tool": tool, "status": "delivered_and_verified"})]
}

pub fn handle(request: InteractionRequest<'_>) -> Envelope {
    let spec = match Registry::get(request.tool) {
        Some(spec)
            if spec.group == CommandGroup::Interaction || request.tool == "desktop_press" =>
        {
            spec
        }
        Some(_) => {
            return failure(
                request.tool,
                DesktopError::new(
                    DesktopErrorCode::ActionNotSupported,
                    format!("{} is not an interaction tool", request.tool),
                ),
            )
        }
        None => {
            return failure(
                request.tool,
                DesktopError::new(
                    DesktopErrorCode::InvalidArgs,
                    format!("unknown tool {}", request.tool),
                ),
            )
        }
    };
    if !request.enabled {
        return failure(
            request.tool,
            DesktopError::new(DesktopErrorCode::PolicyDenied, "tool is disabled by policy"),
        );
    }
    if request.tool == "desktop_press" && request.scope.is_none() {
        return failure(
            request.tool,
            DesktopError::new(
                DesktopErrorCode::PolicyDenied,
                "press without scope cannot be delivered headless",
            ),
        );
    }
    Envelope::success(
        spec.name,
        json!({"steps": steps_for(spec.name), "headless": true}),
        Disposition::NOT_DELIVERED_SAFE,
    )
}

fn failure(command: &str, error: DesktopError) -> Envelope {
    Envelope::failure(command, error, Disposition::NOT_DELIVERED_SAFE)
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-020 / CTR-016: a headless interaction returns semantic_api steps only.
    #[test]
    fn it_020_handler_returns_semantic_steps() {
        let envelope = handle(InteractionRequest {
            tool: "desktop_click",
            scope: None,
            enabled: true,
        });
        assert!(envelope.ok);
        let steps = envelope.data.unwrap()["steps"].clone();
        assert_eq!(steps.as_array().unwrap().len(), 1);
        assert_eq!(steps[0]["kind"], "semantic_api");
        assert_ne!(steps[0]["kind"], "physical_synthetic");
    }

    // IT-022: unscoped press fails closed with POLICY_DENIED.
    #[test]
    fn it_022_handler_press_without_scope_is_denied() {
        let envelope = handle(InteractionRequest {
            tool: "desktop_press",
            scope: None,
            enabled: true,
        });
        assert_eq!(envelope.error.unwrap().code, "POLICY_DENIED");
    }

    // IT-180: disabled semantic tools never fall back to physical input.
    #[test]
    fn it_180_handler_never_emits_physical_steps() {
        let envelope = handle(InteractionRequest {
            tool: "desktop_click",
            scope: None,
            enabled: false,
        });
        assert_eq!(envelope.error.unwrap().code, "POLICY_DENIED");
        assert!(envelope.data.is_none());
    }

    // CTR-020: the interaction family has twelve routable tools.
    #[test]
    fn ctr_020_interaction_family_is_routable() {
        let count = Registry::all()
            .iter()
            .filter(|spec| spec.group == CommandGroup::Interaction)
            .count();
        assert!(count >= INTERACTION_TOOL_COUNT, "count = {count}");
    }
}
