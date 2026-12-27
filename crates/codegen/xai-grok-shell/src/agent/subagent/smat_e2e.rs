//! Exercise the real driver, child, sampler, capability filter and tool call path on loopback.
use super::*;
use crate::session::smat::{Host, state::Limits};
use std::{sync::Arc, time::Duration};
use xai_grok_test_support::sse::responses_api_reasoning_then_tool_call_events;
use xai_grok_test_support::{
    InferenceEndpoint, InferenceRequestMatcher, MockInferenceServer, ScriptedResponse,
};
use xai_grok_tools::implementations::grok_build::task::{
    backend::ChannelBackend,
    coordinator::{CoordinatorConfig, SubagentCoordinator},
};

#[tokio::test(flavor = "current_thread")]
async fn smat_native_child_exchanges_messages_across_a_cold_wake_without_shell_access() {
    exercise_child(true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn smat_native_child_inherits_workspace_write_and_terminal() {
    exercise_child(false).await;
}

async fn exercise_child(read_only: bool) {
    tokio::task::LocalSet::new()
        .run_until(async {
            let temp = tempfile::tempdir().unwrap();
            let root = dunce::canonicalize(temp.path()).unwrap();
            let parent_agent = crate::session::agent_rebuild::test_rebuild_spec_default()
                .build_agent(
                    xai_grok_agent::config::AgentDefinition::general_purpose(),
                    xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL,
                )
                .await
                .unwrap();
            let allowed = crate::session::smat::root_tools(parent_agent.tool_bridge(), false);
            let plan = crate::session::smat::root_tools(parent_agent.tool_bridge(), true);
            use xai_grok_tools::types::tool::ToolKind;
            for kind in [ToolKind::Edit, ToolKind::Write, ToolKind::Execute] {
                assert!(allowed.contains(&kind), "missing {kind:?} in {allowed:?}");
                assert!(!plan.contains(&kind));
            }
            let server = MockInferenceServer::start().await.unwrap();
            let mut expected = Vec::new();
            let evidence = "长文本验证".repeat(2048);
            let post = serde_json::json!({"op":"post","kind":"result","body":evidence}).to_string();
            let file = root.join("smat-check.js");
            let write =
                serde_json::json!({"file_path":file, "content":"console.log('SMAT-' + (6 * 7))"})
                    .to_string();
            let command = if std::process::Command::new("node")
                .arg("--version")
                .output()
                .is_ok()
            {
                "node smat-check.js"
            } else {
                "echo SMAT-42"
            };
            let execute =
                serde_json::json!({"command":command, "description":"Verify the workspace file"})
                    .to_string();
            let mut calls = vec![];
            if read_only {
                // One execution slot forces A1 to park, A2 to answer, then A1 to cold-resume.
                calls.extend([
                    ("recruit", "team_member", r#"{"op":"recruit","handoff":"Check the interface"}"#),
                    ("roster", "team_member", r#"{"op":"list"}"#),
                    ("question", "team_member", r#"{"op":"send","target":"A2","body":"interface-question"}"#),
                    ("wait", "team_member", r#"{"op":"wait","reason":"await answer","seen_signal_seq":0,"timeout_s":300}"#),
                    ("receive", "team_member", r#"{"op":"inbox"}"#),
                    ("reply", "team_member", r#"{"op":"send","target":"A1","body":"interface-answer"}"#),
                    ("exit", "team_member", r#"{"op":"retire","outcome":"completed","summary":"replied"}"#),
                    ("answer", "team_member", r#"{"op":"inbox"}"#),
                ]);
            } else {
                calls.push(("smat-write", "write", write.as_str()));
                calls.push(("smat-exec", "run_terminal_command", execute.as_str()));
            }
            calls.extend([
                ("smat-post", "team_board", post.as_str()),
                (
                    "smat-retire",
                    "team_member",
                    r#"{"op":"retire","outcome":"completed","summary":"board updated"}"#,
                ),
            ]);
            for (call_id, name, args) in calls {
                expected.push(server.expect_response(
                    call_id,
                    InferenceRequestMatcher::foreground(InferenceEndpoint::Responses),
                    ScriptedResponse::sse(responses_api_reasoning_then_tool_call_events(
                        "Record the result",
                        call_id,
                        name,
                        args,
                        "test-model",
                    )),
                ));
            }
            let host = Arc::new(Host::new(Limits { max_active: 1, ..Default::default() }));
            let parent = uuid::Uuid::now_v7().to_string();
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let contexts = (0..if read_only { 3 } else { 1 }).map(|_| {
                let mut ctx = ctx_with_toggle(HashMap::new());
                configure_completion_harness(
                    &mut ctx,
                    &server,
                    RunShellChildHarnessConfig::new(root.join("meta"), InitialAttemptBehavior::Normal),
                );
                // Use the real per-child metadata paths so ownership is checked on resume.
                ctx.run_shell_child_harness = None;
                ctx.smat = Some(host.clone());
                ctx.write_file_enabled = true;
                ctx.yolo_mode = true;
                ctx.parent_session_id = parent.clone();
                ctx.parent_cwd = root.clone();
                ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                ctx
            });
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (tx, rx) = SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(tx, parent.as_str());
            let summary = tokio::time::timeout(Duration::from_secs(60), async {
                let (_, driver) = host
                    .launch(
                        if read_only {
                            "start --read-only Post a result to the team board"
                        } else {
                            "start Write and run a check"
                        },
                        parent,
                        root.join("sessions"),
                        root,
                        backend,
                        allowed,
                    )
                    .await
                    .expect("team driver admission");
                let summary = driver.run().await;
                coordinator.await.unwrap();
                summary
            })
            .await
            .expect("native child did not complete the board exchange");
            usage_ack.abort();
            assert!(!host.busy());
            assert!(
                summary.contains("Succeeded") && summary.contains("board updated"),
                "{summary}"
            );
            let bodies = server.request_bodies();
            let turns = bodies
                .iter()
                .filter(|body| {
                    body.get("tools")
                        .and_then(|v| v.as_array())
                        .is_some_and(|tools| {
                            tools.iter().any(|t| {
                                t.get("function")
                                    .unwrap_or(t)
                                    .get("name")
                                    .is_some_and(|v| v == "team_member")
                            })
                        })
                })
                .collect::<Vec<_>>();
            assert!(
                expected.iter().all(|e| e.is_satisfied()),
                "{}",
                server.request_log_summary()
            );
            assert_eq!(
                turns.len(),
                expected.len(),
                "{}",
                server.request_log_summary()
            );
            assert!(host.inspect("board").contains(&evidence));
            // Each scripted response bills 30 tokens. Retire must end the turn immediately.
            assert!(
                summary.contains(&format!("{} tokens", expected.len() * 30))
                    && !summary.contains("reserved"),
                "{summary}"
            );
            let names = turns
                .iter()
                .find_map(|body| body.get("tools")?.as_array())
                .expect("model request must expose SMAT tools")
                .iter()
                .filter_map(|tool| tool.get("function").unwrap_or(tool).get("name")?.as_str())
                .collect::<Vec<_>>();
            for required in ["team_board", "team_member"] {
                assert!(names.contains(&required), "missing {required} in {names:?}");
            }
            for tool in ["write", "search_replace", "run_terminal_command"] {
                assert_eq!(names.contains(&tool), !read_only, "{names:?}");
            }
            let outputs: Vec<_> = turns
                    .iter()
                    .filter_map(|b| b.get("input")?.as_array())
                    .flatten()
                    .filter_map(|item| item.get("output"))
                    .collect();
            if read_only {
                assert!(summary.contains("2 members · 3 attempts"), "{summary}");
                for marker in ["can_send", "interface-question", "interface-answer"] {
                    assert!(outputs.iter().any(|value| value.to_string().contains(marker)), "missing {marker}");
                }
            } else {
                assert_eq!(
                    std::fs::read_to_string(file).unwrap(),
                    "console.log('SMAT-' + (6 * 7))"
                );
                assert!(
                    outputs
                        .iter()
                        .any(|value| value.to_string().contains("SMAT-42")),
                    "{outputs:?}"
                );
            }
            for forbidden in ["task", "spawn_subagent", "run_terminal_cmd", "write_file"] {
                assert!(
                    !names.contains(&forbidden),
                    "unexpected {forbidden} in {names:?}"
                );
            }
            assert!(
                bodies
                    .iter()
                    .filter_map(|body| body.get("input")?.as_array())
                    .flatten()
                    .any(|item| item
                        .get("output")
                        .is_some_and(|value| value.to_string().contains("note_id"))),
                "board receipt missing from next sample"
            );
        })
        .await;
}
