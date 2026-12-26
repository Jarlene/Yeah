//! Root-only adapter for the session's native Task tool.
use super::{ToolSpec, Value};
use serde_json::json;

pub(super) const NAME: &str = "subagent";

pub(super) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.into(),
        description: "Delegate a self-contained task to a native Yeah agent and wait for its final report in .text. The agent uses the session's task policy and workspace, without JS variables. Use invoke for a child JS realm.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "minLength": 1},
                "description": {"type": "string", "minLength": 1}
            },
            "required": ["prompt"],
            "additionalProperties": false
        }),
    }
}

// Rebuild the payload from an allowlist. Task's native wire format also accepts
// resume IDs, model selection, cwd, background mode and other privileged fields.
pub(super) fn arguments(args: Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        prompt: String,
        #[serde(default = "default_description")]
        description: String,
    }
    fn default_description() -> String {
        "Jaz agent task".into()
    }
    if !args.is_object() {
        return Err("subagent expects an object".into());
    }
    let request: Request =
        serde_json::from_value(args).map_err(|err| format!("Invalid subagent arguments: {err}"))?;
    if request.prompt.trim().is_empty() || request.description.trim().is_empty() {
        return Err("subagent prompt and description must be non-empty".into());
    }
    Ok(json!({
        "prompt": request.prompt,
        "description": request.description,
        "run_in_background": false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jaz_subagent_rejects_policy_overrides() {
        for field in [
            "model",
            "task_id",
            "resume_from",
            "run_in_background",
            "cwd",
            "workspace",
            "subagent_type",
            "capability_mode",
            "isolation",
        ] {
            assert!(
                arguments(json!({"prompt":"read", (field):true})).is_err(),
                "{field}"
            );
        }
        for invalid in [
            json!({}),
            json!(["read", "title"]),
            json!({"prompt":" "}),
            json!({"prompt":"read","description":null}),
        ] {
            assert!(arguments(invalid).is_err());
        }
        let parsed: xai_tool_types::TaskToolInput =
            serde_json::from_value(arguments(json!({"prompt":"read"})).unwrap()).unwrap();
        assert!(!parsed.subagent_type_specified);
        assert!(!parsed.run_in_background);
        assert!(parsed.model.is_none());
    }

    #[test]
    fn jaz_subagent_waits_for_native_task_and_isolates_its_report() {
        use super::super::super::{length_salvage_tests::*, support};
        use std::sync::Arc;
        use tokio::sync::mpsc;
        use xai_grok_tools::implementations::grok_build::{
            kill_task::KillTaskTool,
            task::{
                TaskTool,
                backend::{ChannelBackend, SubagentBackendResource},
                types::{SubagentEvent, SubagentResult, SubagentValidateTypeOutcome},
            },
            task_output::TaskOutputTool,
        };
        use xai_grok_tools::registry::types::ToolConfig;

        block_on_session(|| {
            current_thread_local(async {
                let (gateway_tx, gateway_rx) = mpsc::unbounded_channel();
                support::drain_gateway(gateway_rx);
                let (persistence_tx, persistence_rx) = mpsc::unbounded_channel();
                support::drain_persistence(persistence_rx);
                let actor =
                    support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
                *actor.agent.borrow_mut() = support::test_agent_with_tools(vec![
                    ToolConfig::for_tool::<TaskTool>().with_name("spawn_subagent"),
                    ToolConfig::for_tool::<TaskOutputTool>(),
                    ToolConfig::for_tool::<KillTaskTool>(),
                ])
                .await;
                let bridge = actor.tool_bridge_handle();
                actor
                    .workspace_ops
                    .bind_local_session(
                        &actor.session_id_string(),
                        actor.tool_context.cwd.as_path().to_path_buf(),
                        actor.tool_context.hunk_tracker_handle.clone(),
                        bridge.toolset(),
                        None,
                    )
                    .unwrap();
                let (tx, mut events) = mpsc::unbounded_channel();
                bridge
                    .update_resource(SubagentBackendResource(Arc::new(ChannelBackend::new(tx))))
                    .await;
                actor.jaz.skip_save.set(true);
                let before = actor.chat_state_handle.get_conversation().await.len();
                let coordinator = async {
                    let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
                        panic!("expected native type validation");
                    };
                    check
                        .respond_to
                        .send(SubagentValidateTypeOutcome::Ok)
                        .unwrap();
                    let Some(SubagentEvent::Spawn(spawn)) = events.recv().await else {
                        panic!("expected a native spawn");
                    };
                    assert!(spawn.await_to_completion);
                    assert!(!spawn.surface_completion);
                    assert!(!spawn.run_in_background);
                    assert_eq!(spawn.prompt, "Count items");
                    assert_eq!(spawn.description, "Count");
                    spawn
                        .respond_with(|request| SubagentResult {
                            success: true,
                            output: "Found seven items".into(),
                            subagent_id: request.id.clone(),
                            child_session_id: request.id.clone(),
                            ..Default::default()
                        })
                        .unwrap();
                };
                let code = "code finish(subagent({prompt:'Count items',description:'Count'}).text)";
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    tokio::join!(coordinator, async {
                        actor.execute_jaz_command(code).await.unwrap();
                        let trace = serde_json::to_value(actor.jaz.trace.borrow().last()).unwrap();
                        assert!(
                            trace["steps"][0]["outcome"]["value"]
                                .as_str()
                                .is_some_and(|s| s.contains("Found seven items")),
                            "{trace}"
                        );
                    });
                })
                .await
                .expect("Jaz should not deadlock while waiting for its Task");
                assert_eq!(
                    actor.chat_state_handle.get_conversation().await.len(),
                    before
                );
            })
        });
    }
}
