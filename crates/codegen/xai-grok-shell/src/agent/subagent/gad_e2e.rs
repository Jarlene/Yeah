//! Native GAD integration tests.
use super::*;
use crate::session::gad::{Host, state::Limits};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use xai_grok_test_support::{
    InferenceEndpoint, InferenceRequestMatcher, MockInferenceServer, ScriptedResponse,
    sse::{responses_api_reasoning_then_tool_call_events, responses_api_script_exact},
};
use xai_grok_tools::implementations::grok_build::task::{
    backend::ChannelBackend,
    coordinator::{CoordinatorConfig, SubagentCoordinator},
};

#[tokio::test(flavor = "current_thread")]
async fn gad_native_decomposes_with_one_slot_and_rechecks_root() {
    exercise("start --read-only verify answer.txt").await
}
#[tokio::test(flavor = "current_thread")]
async fn gad_native_verifies_root_write_with_real_foreground_check() {
    exercise("start Write 42 to answer.txt").await
}

#[tokio::test(flavor = "current_thread")]
async fn gad_native_file_goal_requires_children_before_root_writes() {
    exercise("start 实现需求 @req.md").await
}

#[tokio::test(flavor = "current_thread")]
async fn gad_native_checks_merged_child_and_exports_only_a_patch() {
    if std::path::Path::new("/usr/bin/sandbox-exec").is_file()
        || std::path::Path::new("/usr/bin/bwrap").is_file()
    {
        exercise("start --isolated Write 42 to answer.txt").await
    }
}

async fn exercise(input: &str) {
    tokio::task::LocalSet::new()
        .run_until(run_scenario(input))
        .await;
}

async fn run_scenario(input: &str) {
    let read_only = input.starts_with("start --read-only");
    let isolated = input.starts_with("start --isolated");
    let file_goal = input.contains("@req.md");
    let temp = tempfile::tempdir().unwrap();
    let dir = dunce::canonicalize(temp.path()).unwrap();
    let root = dir.join("work");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("answer.txt");
    if file_goal {
        std::fs::write(
            root.join("req.md"),
            "Write 42 to answer.txt and check its contents.",
        )
        .unwrap();
    } else if read_only {
        std::fs::write(&file, "42").unwrap();
    } else if isolated {
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("seed.txt"), "42").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("seed.txt")).unwrap();
        index.write().unwrap();
    }
    let agent = crate::session::agent_rebuild::test_rebuild_spec_default()
        .build_agent(
            xai_grok_agent::config::AgentDefinition::general_purpose(),
            xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL,
        )
        .await
        .unwrap();
    let allowed = crate::session::gad::root_tools(agent.tool_bridge(), false);
    let server = MockInferenceServer::start().await.unwrap();
    let read = json!({"target_file":file});
    let answer = |key: &str| json!({"op":"verify","summary":"answer is 42","evidence_steps":[key]});
    let verdict =
        |key: &str| json!({"id":"K1","passed":true,"evidence_steps":[key],"reason":"confirmed 42"});
    let script = if file_goal {
        let req = json!({"target_file":"req.md"});
        let child_review = |key: &str| json!({"items":[verdict(key),{"id":"K2","passed":true,"evidence_steps":[key],"reason":"confirmed requirement"}]});
        vec![
            ("read_file", req.clone()),
            ("gad_control", answer("E1")),
            (
                "gad_control",
                json!({"op":"decompose","reason":"inspect requirements","evidence_steps":["E1"],"children":[
                    {"local_id":"a","goal":"identify output file","acceptance":["path"]},
                    {"local_id":"b","goal":"identify required contents","acceptance":["value"]}
                ]}),
            ),
            ("read_file", req.clone()),
            ("gad_control", json!({"op":"list"})),
            (
                "gad_control",
                json!({"op":"send","target":"N2","body":"check the value for answer.txt"}),
            ),
            (
                "gad_control",
                json!({"op":"wait","reason":"need value","timeout_s":120,"seen_signal_seq":0}),
            ),
            ("gad_control", json!({"op":"inbox"})),
            ("read_file", req),
            (
                "gad_control",
                // Missing op on a reply must still wake the parked worker.
                json!({"target":"N1","body":"peer confirms value 42"}),
            ),
            ("gad_control", answer("E3")),
            ("", child_review("E3")),
            ("gad_control", json!({"op":"inbox"})),
            ("gad_control", answer("E2")),
            ("", child_review("E2")),
            ("write", json!({"file_path":file,"content":"42"})),
            (
                "gad_control",
                json!({"op":"verify","summary":"written","evidence_steps":["E4"],"checks":["cat answer.txt"]}),
            ),
            ("", json!({"items":[verdict("E5")]})),
        ]
    } else if isolated {
        vec![
            ("read_file", json!({"target_file":"seed.txt"})),
            (
                "gad_control",
                json!({"op":"decompose","reason":"create the answer","evidence_steps":["E1"],
               "children":[{"local_id":"child","goal":"create answer.txt","acceptance":["42 written"]}]}),
            ),
            ("write", json!({"file_path":"answer.txt","content":"42"})),
            ("gad_control", answer("E2")),
            (
                "",
                json!({"items":[verdict("E2"),{"id":"K2","passed":true,"evidence_steps":["E2"],"reason":"42 written"}]}),
            ),
            ("read_file", json!({"target_file":"answer.txt"})),
            (
                "gad_control",
                json!({"op":"verify","summary":"answer in patch","evidence_steps":["E3"],"checks":["grep -x '42' answer.txt"]}),
            ),
            ("", json!({"items":[verdict("E4")]})),
        ]
    } else if read_only {
        vec![
            ("read_file", read.clone()),
            (
                "gad_control",
                json!({"op":"decompose","reason":"review the answer","evidence_steps":["E1"],
                    "children":[{"local_id":"child","goal":"read answer.txt","acceptance":["42 found"]}]}),
            ),
            ("read_file", read.clone()),
            // Both rejected samples must be regenerated in this same worker.
            ("max_tokens", json!(null)),
            ("max_tokens", json!(null)),
            ("gad_control", answer("E2")),
            (
                "",
                json!({"items":[verdict("E2"),{"id":"K2","passed":true,"evidence_steps":["E2"],"reason":"42 found"}]}),
            ),
            ("read_file", read),
            ("gad_control", answer("E3")),
            ("", json!({"items":[verdict("E3")]})),
        ]
    } else {
        vec![
            ("write", json!({"file_path":file,"content":"42"})),
            (
                "gad_control",
                json!({"op":"verify","summary":"answer written","evidence_steps":["E1"],"checks":["cat answer.txt"]}),
            ),
            ("", json!({"items":[verdict("E2")]})),
        ]
    };
    let expected = script
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            let call = format!("gad-{i}");
            if *name == "max_tokens" {
                return server.expect_response(
                    call,
                    InferenceRequestMatcher::foreground(InferenceEndpoint::Responses),
                    ScriptedResponse::output_limit(
                        InferenceEndpoint::Responses,
                        "discarded-partial-42",
                        "test-model",
                    ),
                );
            }
            let events = if name.is_empty() {
                responses_api_script_exact(&args.to_string(), "test-model")
            } else {
                responses_api_reasoning_then_tool_call_events(
                    "Verify answer",
                    &call,
                    name,
                    &args.to_string(),
                    "test-model",
                )
            };
            server.expect_response(
                call,
                InferenceRequestMatcher::foreground(InferenceEndpoint::Responses),
                ScriptedResponse::sse(events),
            )
        })
        .collect::<Vec<_>>();
    let attempts = if file_goal {
        9
    } else if isolated {
        6
    } else if read_only {
        5
    } else {
        3
    };
    let host = Arc::new(Host::new(Limits {
        max_active: 1,
        max_attempts: attempts,
        ..Default::default()
    }));
    let parent = uuid::Uuid::now_v7().to_string();
    let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
    let contexts = (0..attempts).map(|_| {
        let mut ctx = ctx_with_toggle(HashMap::new());
        configure_completion_harness(
            &mut ctx,
            &server,
            RunShellChildHarnessConfig::new(dir.join("meta"), InitialAttemptBehavior::Normal),
        );
        ctx.run_shell_child_harness = None;
        ctx.gad = Some(host.clone());
        ctx.write_file_enabled = true;
        ctx.yolo_mode = true;
        ctx.parent_session_id = parent.clone();
        ctx.parent_cwd = root.clone();
        ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
        ctx
    });
    let ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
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
    let (_, driver) = host
        .launch(input, parent, dir.join("sessions"), root, backend, allowed)
        .await
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(60), driver.run())
        .await
        .expect("driver stalled");
    coordinator.await.unwrap();
    ack.abort();
    // Session titles also carry the first prompt but do not consume scripted replies.
    let bodies = server
        .requests()
        .into_iter()
        .filter(|r| r.conversation.is_some())
        .filter_map(|r| r.body)
        .collect::<Vec<_>>();
    assert!(
        report.contains("Succeeded"),
        "{report} · {} calls · {}",
        bodies.len(),
        host.inspect("graph")
    );
    assert!(
        expected.iter().all(|e| e.is_satisfied()),
        "{}",
        server.request_log_summary()
    );
    assert!(
        bodies
            .iter()
            .filter_map(|body| body.get("input"))
            .any(|input| input.to_string().contains("GAD evidence E1"))
    );
    if read_only {
        let inputs: Vec<_> = bodies
            .iter()
            .filter_map(|b| b.get("input"))
            .map(|v| v.to_string())
            .collect();
        for cue in [
            "last response exceeded max_tokens",
            "replacement still exceeded max_tokens",
        ] {
            let retries: Vec<_> = inputs.iter().filter(|s| s.contains(cue)).collect();
            assert_eq!(retries.len(), 1, "{cue} must appear only on its retry");
            assert!(retries[0].contains("GAD evidence E2"));
        }
        assert!(!inputs.iter().any(|s| s.contains("discarded-partial-42")));
    }
    let reviews = bodies
        .iter()
        .filter(|b| {
            b.get("input").is_some_and(|v| {
                v.to_string()
                    .contains("Independently verify this candidate")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reviews.len(),
        if file_goal {
            3
        } else if read_only || isolated {
            2
        } else {
            1
        }
    );
    if file_goal {
        assert!(report.contains("3/3 verified"), "{report}");
        assert!(
            bodies.iter().any(|b| {
                b.get("input").is_some_and(|v| {
                    let prompt = v.to_string();
                    prompt.contains("identify output file")
                        && prompt.contains("peer confirms value 42")
                        && !prompt.contains("identify required contents")
                })
            }),
            "waiting N1 should see N2's reply after resuming"
        );
        assert!(bodies.iter().any(|b| {
            b.get("input")
                .is_some_and(|v| v.to_string().contains("before verification"))
        }));
    }
    for review in reviews {
        assert!(
            review
                .get("tools")
                .and_then(|t| t.as_array())
                .is_none_or(|t| t.is_empty())
        );
    }
    if isolated {
        assert!(!file.exists());
        let graph: serde_json::Value = serde_json::from_str(&host.inspect("graph")).unwrap();
        let patch = dir
            .join("sessions/gad")
            .join(graph.get("run_id").unwrap().as_str().unwrap())
            .join("integration/candidate.patch");
        assert!(report.contains(patch.to_str().unwrap()), "{report}");
        assert!(std::fs::read_to_string(patch).unwrap().contains("+42"));
    } else {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "42");
    }
    assert!(!host.busy());
}
