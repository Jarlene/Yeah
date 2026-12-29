use super::*;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use xai_grok_tools::implementations::grok_build::task::types::SubagentEvent;

#[test]
fn repair_missing_team_operations_before_strict_validation() {
    use crate::sampling::types::ToolCallFunction;
    use xai_grok_tools::implementations::grok_build::smat::{TeamBoardInput, TeamMemberInput};

    let mut call = ToolCallFunction::from_json(
        "team_member",
        &json!({
            "handoff":"Test parser", "body":"Cover errors", "context":"inherit", "claim_key":"parser"
        }),
    );
    assert!(prepare_team_call(&mut call));
    assert_eq!(
        serde_json::from_str::<Value>(&call.arguments).unwrap(),
        json!({
            "op":"recruit", "handoff":"Test parser\n\nCover errors", "context":"inherit", "claim_key":"parser"
        })
    );

    for args in [
        json!({"handoff":"Test parser"}),
        json!({"op":"recruit","body":"Test parser"}),
        json!({"op":"recruit","body":"Test parser","handoff":"Test parser"}),
        json!({"body":"Test parser","context":"fresh"}),
    ] {
        let mut call = ToolCallFunction::from_json("team_member", &args);
        assert!(!prepare_team_call(&mut call));
        assert!(matches!(serde_json::from_str(&call.arguments),
            Ok(TeamMemberInput::Recruit {handoff, ..}) if handoff == "Test parser"));
    }
    let mut call =
        ToolCallFunction::new("team_member", r#"{"outcome":"completed","summary":"Done"}"#);
    prepare_team_call(&mut call);
    assert!(matches!(
        serde_json::from_str(&call.arguments),
        Ok(TeamMemberInput::Retire { .. })
    ));
    let mut call = ToolCallFunction::new(
        "team_board",
        r#"{"kind":"progress","body":"Done","key":"parser","refs":["1"]}"#,
    );
    prepare_team_call(&mut call);
    assert!(matches!(serde_json::from_str(&call.arguments),
        Ok(TeamBoardInput::Post {refs:Some(refs), ..}) if refs == ["1"]));

    for args in [
        json!({"body":"ambiguous"}),
        json!({"op":"typo","handoff":"Test"}),
        json!({"op":null,"handoff":"Test"}),
        json!({"handoff":"Test","body":42}),
        json!({"target":"A2","body":"Test","handoff":"conflict"}),
    ] {
        let mut call = ToolCallFunction::from_json("team_member", &args);
        prepare_team_call(&mut call);
        assert!(
            serde_json::from_str::<TeamMemberInput>(&call.arguments).is_err(),
            "{args}"
        );
    }
}

#[test]
fn settings_and_workspace_boundaries() {
    let cfg: crate::config::SubagentsConfig =
        toml::from_str("[smat]\nenabled=true\nmax_active=2\ntotal_tokens=1\ndeadline_seconds=0")
            .unwrap();
    assert!(cfg.smat.enabled);
    assert_eq!(cfg.smat.limits.max_active, 2);
    cfg.smat.limits.validate().unwrap();
    assert!(
        !toml::to_string(&cfg.smat.limits)
            .unwrap()
            .contains("deadline_seconds")
    );
    assert!(!crate::config::SubagentsConfig::default().smat.enabled);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(contained(root, Path::new("a/b.rs")));
    for bad in [
        "../repo",
        "/etc/passwd",
        "a/../../outside",
        ".git/config",
        ".env",
        "~/.ssh",
    ] {
        assert!(!contained(root, Path::new(bad)));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/", root.join("escape")).unwrap();
        assert!(!contained(root, Path::new("escape/etc")));
    }
}

async fn tool(member: &Activation, call_id: &str, args: Value) -> Value {
    let (reply, rx) = oneshot::channel();
    member
        .events
        .send(Event::Tool(
            member.session_id.clone(),
            TeamRequest {
                call_id: call_id.into(),
                op: args["op"].as_str().unwrap().into(),
                args,
                reply,
            },
        ))
        .await
        .unwrap();
    rx.await.unwrap().unwrap()
}

#[tokio::test]
async fn legacy_checkpoint_preserves_usage_without_enforcing_old_run_limits() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let (tx, mut events) = mpsc::unbounded_channel();
    let launch = async |input: &str, parent: &str| {
        host.launch(
            input,
            parent.to_owned(),
            dir.path().to_owned(),
            dir.path().to_owned(),
            ChannelBackend::for_session(tx.clone(), parent),
            vec![
                ToolKind::Read,
                ToolKind::Edit,
                ToolKind::Write,
                ToolKind::Execute,
            ],
        )
        .await
    };
    let validate = async {
        for _ in 0..2 {
            let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
                panic!("type check missing")
            };
            check
                .respond_to
                .send(SubagentValidateTypeOutcome::Ok)
                .unwrap();
        }
    };
    let exercise = async {
        let (message, driver) = launch("start verify", "root").await.unwrap();
        assert!(!message.contains("tokens"));
        let resume = format!("resume {}", driver.data.run.run_id);
        let mut legacy = serde_json::to_value(&driver.data).unwrap();
        legacy.as_object_mut().unwrap().remove("tools");
        legacy["run"]["limits"]["total_tokens"] = json!(1);
        legacy["run"]["limits"]["deadline_seconds"] = json!(1);
        legacy["run"]["deadline"] = json!(1);
        legacy["run"]["used"] = json!(300_001);
        legacy["run"]["reserved"] = json!(12);
        legacy["reservations"] = json!({"old":12});
        std::fs::write(
            driver.path.join("state.json"),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        drop(driver);
        assert!(launch(&resume, "other").await.is_err());
        let (_, driver) = launch(&resume, "root").await.unwrap();
        assert_eq!(driver.data.run.used, 300_001);
        assert_eq!(driver.data.capability(), SubagentCapabilityMode::ReadOnly);
        let saved = serde_json::to_string(&driver.data).unwrap();
        assert!(!saved.contains("total_tokens"));
        assert!(!saved.contains("deadline"));
        host.stop();
        assert!(driver.run().await.contains("Cancelled"));
        assert!(!host.busy());
        assert!(launch(&resume, "root").await.is_err());
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(exercise, validate)
    })
    .await
    .unwrap();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn active_peer_receives_one_reminder_for_multiple_messages() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits {
        max_active: 2,
        ..Default::default()
    }));
    let (tx, mut events) = mpsc::unbounded_channel();
    let exercise = async {
        let (_, driver) = host
            .launch(
                "start verify",
                "root".into(),
                dir.path().into(),
                dir.path().into(),
                ChannelBackend::for_session(tx, "root"),
                vec![ToolKind::Read],
            )
            .await
            .unwrap();
        driver.run().await
    };
    let mock = async {
        let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
            panic!("missing type check")
        };
        check
            .respond_to
            .send(SubagentValidateTypeOutcome::Ok)
            .unwrap();
        let Some(SubagentEvent::Spawn(a)) = events.recv().await else {
            panic!("missing A1")
        };
        let first = host.activation(&a.id).unwrap();
        assert!(first.capacity_reminder(1).unwrap().contains("1/2 active"));
        tool(&first, "recruit", json!({"op":"recruit","handoff":"check"})).await;
        let Some(SubagentEvent::Spawn(b)) = events.recv().await else {
            panic!("missing A2")
        };
        let second = host.activation(&b.id).unwrap();
        assert!(first.capacity_reminder(2).unwrap().contains("2/2 active"));
        assert_eq!(first.capacity_reminder(2), second.capacity_reminder(1));
        assert!(!second.take_notification());
        for id in ["one", "two"] {
            tool(&first, id, json!({"op":"send","target":"A2","body":id})).await;
        }
        assert!(!first.take_notification());
        assert!(second.take_notification());
        assert!(!second.take_notification());
        let mail = tool(&second, "read", json!({"op":"inbox"})).await;
        assert_eq!(mail["messages"].as_array().unwrap().len(), 2);
        for child in [a, b] {
            child
                .result_tx
                .send(SubagentResult {
                    success: true,
                    output: "exchange complete".into(),
                    ..Default::default()
                })
                .unwrap();
        }
    };
    let (report, _) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(exercise, mock)
    })
    .await
    .unwrap();
    assert!(report.contains("Succeeded"), "{report}");
}

#[tokio::test]
async fn smat_host_runs_one_slot_with_recruiter_retirement_and_cold_wake() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits {
        max_active: 1,
        ..Default::default()
    }));
    let (tx, mut events) = mpsc::unbounded_channel();
    let launch = host.launch(
        "start verify",
        "root".into(),
        dir.path().to_owned(),
        dir.path().to_owned(),
        ChannelBackend::for_session(tx, "root"),
        vec![
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Write,
            ToolKind::Execute,
        ],
    );
    let exercise = async {
        let (_, driver) = launch.await.unwrap();
        driver.run().await
    };
    let mock = async {
        let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
            panic!("type check missing")
        };
        check
            .respond_to
            .send(SubagentValidateTypeOutcome::Ok)
            .unwrap();
        let mut first = String::new();
        for i in 0..4 {
            let Some(SubagentEvent::Spawn(spawn)) = events.recv().await else {
                panic!("no spawn for {i}")
            };
            let activation = host.activation(&spawn.id).unwrap();
            assert!(spawn.prompt.contains("directly to affected peers"));
            for instruction in [
                "shares A1's responsibility to split work and recruit peers",
                "On each assignment, first identify independently verifiable subtasks",
                "after every message, task change, blocker or wake",
                "recruit one peer per task by default",
                "contact the owner and skip duplicate recruitment",
            ] {
                assert!(
                    spawn.prompt.contains(instruction),
                    "spawn {i} missing {instruction}"
                );
            }
            let example = spawn
                .prompt
                .lines()
                .find(|line| line.starts_with(r#"{"op":"recruit""#))
                .unwrap();
            let _: xai_grok_tools::implementations::grok_build::smat::TeamMemberInput =
                serde_json::from_str(example).unwrap();
            assert!(spawn.prompt.contains("team_board accept"));
            assert!(spawn.prompt.contains("cancel_offer"));
            assert_eq!(
                spawn.runtime_overrides.capability_mode,
                Some(SubagentCapabilityMode::All)
            );
            assert!(activation.client.allowed.contains(&ToolKind::Execute));
            assert!(activation.client.allowed.contains(&ToolKind::Write));
            assert!(!activation.stopped());
            activation.record_usage(300_001).await;
            assert_eq!(spawn.parent_session_id, "root");
            match i {
                0 => {
                    first = spawn.id.clone();
                    tool(&activation, "1", json!({"op":"recruit","handoff":"test"})).await;
                    tool(
                        &activation,
                        "ask",
                        json!({"op":"send","target":"A2","body":"please confirm"}),
                    )
                    .await;
                    tool(&activation,"2",json!({"op":"wait","timeout_s":300,"seen_signal_seq":0,"reason":"need evidence"})).await;
                }
                1 => {
                    assert!(activation.take_notification());
                    let received = tool(&activation, "read", json!({"op":"inbox"})).await;
                    assert_eq!(
                        received.pointer("/messages/0/body"),
                        Some(&json!("please confirm"))
                    );
                    activation.snapshot(&[xai_grok_sampling_types::ConversationItem::user(
                        "visible origin",
                    )]);
                    tool(
                        &activation,
                        "1",
                        json!({"op":"recruit","context":"inherit","handoff":"verify"}),
                    )
                    .await;
                    tool(
                        &activation,
                        "2",
                        json!({"op":"retire","summary":"tested","outcome":"completed"}),
                    )
                    .await;
                }
                2 => {
                    assert!(spawn.prompt.contains("visible origin"));
                    tool(
                        &activation,
                        "1",
                        json!({"op":"post","kind":"result","body":"verified"}),
                    )
                    .await;
                    tool(
                        &activation,
                        "2",
                        json!({"op":"send","target":"A1","body":"done"}),
                    )
                    .await;
                }
                _ => {
                    assert_eq!(spawn.resume_from.as_deref(), Some(first.as_str()));
                    assert!(activation.take_notification());
                    let reply = tool(&activation, "inbox", json!({"op":"inbox"})).await;
                    assert_eq!(reply.pointer("/messages/0/from"), Some(&json!("A3")));
                    assert_eq!(reply.pointer("/messages/0/body"), Some(&json!("done")));
                    assert!(!spawn.prompt.contains("visible origin"));
                }
            }
            assert_eq!(activation.ending(), i < 2);
            spawn
                .result_tx
                .send(SubagentResult {
                    success: true,
                    output: "finished".into(),
                    ..Default::default()
                })
                .unwrap();
        }
    };
    let (report, _) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(exercise, mock)
    })
    .await
    .unwrap();
    assert!(report.contains("Succeeded"), "{report}");
    let view = host.view.lock();
    let run = view.latest.as_ref().unwrap();
    assert_eq!((run.members.len(), run.used), (3, 1_200_004));
    let saved: Checkpoint = serde_json::from_slice(
        &std::fs::read(dir.path().join("smat").join(&run.run_id).join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved.run.summary(), report);
    assert!(view.stop.is_none() && view.children.is_empty());
}
