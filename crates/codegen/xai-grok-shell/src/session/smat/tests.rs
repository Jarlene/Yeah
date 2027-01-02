use super::*;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use xai_grok_tools::implementations::grok_build::task::types::SubagentEvent;

#[tokio::test]
async fn smat_desktop_is_scoped_to_shared_activations_and_revoked_on_resume() {
    let repo = tempfile::tempdir().unwrap();
    let cwd = dunce::canonicalize(repo.path()).unwrap();
    git2::Repository::init(&cwd).unwrap();
    let sessions = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let (tx, mut events) = mpsc::unbounded_channel();
    let input = ToolInput::Desktop(xai_grok_tools::desktop::DesktopInput {
        argv: vec!["snapshot".into()],
        stdin: None,
    });
    let mut resume = String::new();
    for (goal, desktop) in [
        ("start --read-only inspect", false),
        ("start --isolated inspect", false),
        ("start inspect", true),
        ("resume", false),
    ] {
        let mut tools = vec![ToolKind::Read, ToolKind::Write, ToolKind::Execute];
        if goal != "resume" {
            tools.push(ToolKind::Desktop);
        }
        let launch = host.launch(
            if goal == "resume" { &resume } else { goal },
            "root".into(),
            sessions.path().into(),
            cwd.clone(),
            ChannelBackend::for_session(tx.clone(), "root"),
            tools,
        );
        let validate = async {
            let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
                panic!("expected type check")
            };
            check
                .respond_to
                .send(SubagentValidateTypeOutcome::Ok)
                .unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(launch, validate)
        })
        .await
        .unwrap();
        let (message, mut driver) = result.unwrap();
        assert_eq!(message.contains("computer_use"), desktop);
        let member = driver.data.run.dispatch(1).unwrap();
        let (sender, _) = mpsc::channel(1);
        let (request, _) = driver.prepare(&member, sender).await.unwrap();
        let activation = host.activation(&request.id).unwrap();
        assert_eq!(activation.allows(&input), desktop);
        assert_eq!(request.prompt.contains("resource/desktop"), desktop);
        if desktop {
            resume = format!("resume {}", driver.data.run.run_id);
            let failure = SubagentResult::failed(&request.id, &request.id, "429: 余额不足");
            driver.finished(request.id, Ok(failure)).await.unwrap();
        }
        drop(driver);
        assert!(!activation.allows(&input));
    }
}

#[tokio::test]
async fn preflight_and_provider_interrupt_do_not_lose_progress() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let (tx, mut events) = mpsc::unbounded_channel();
    let launch = async |input: &str| {
        host.launch(
            input,
            "root".into(),
            dir.path().into(),
            dir.path().into(),
            ChannelBackend::for_session(tx.clone(), "root"),
            vec![ToolKind::Read],
        )
        .await
    };
    assert!(matches!(launch("start 开发一个网站").await, Err(e) if e.contains("--read-only")));
    for detail in ["429 Too Many Requests", "403 Forbidden", "timeout"] {
        assert!(quota_block(detail).is_none());
    }
    assert!(quota_block("403: token quota is not enough").is_some());
    let validate = async {
        for _ in 0..2 {
            let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
                panic!()
            };
            check
                .respond_to
                .send(SubagentValidateTypeOutcome::Ok)
                .unwrap();
        }
    };
    let exercise = async {
        let (_, mut driver) = launch("start --read-only 开发调研").await.unwrap();
        let id = driver.data.run.run_id.clone();
        assert!(host.stop_id("other").is_err());
        assert!(!driver.cancel.is_cancelled());
        let a = driver.data.run.dispatch(1).unwrap();
        let (sender, _) = mpsc::channel(2);
        driver.prepare(&a, sender).await.unwrap();
        driver
            .event(Event::Usage(a.session_id.clone(), 42))
            .await
            .unwrap();
        assert!(host.inspect("topology").contains("42 tokens"));
        let result = SubagentResult::failed(&a.session_id, &a.session_id, "429: 余额不足");
        driver
            .finished(a.session_id.clone(), Ok(result))
            .await
            .unwrap();
        assert_eq!(driver.data.run.status, RunStatus::Interrupted);
        assert!(driver.data.run.dispatch(2).is_none());
        drop(driver);
        let (_, mut driver) = launch(&format!("resume {id}")).await.unwrap();
        assert!(driver.probe);
        assert_eq!(driver.data.run.members["A1"].tokens, 42);
        assert_eq!(
            driver.data.run.members["A1"].resume_from.as_ref(),
            Some(&a.session_id)
        );
        let retry = driver.data.run.dispatch(3).unwrap();
        let (sender, _) = mpsc::channel(2);
        driver.prepare(&retry, sender).await.unwrap();
        host.activation(&retry.session_id)
            .unwrap()
            .record_turn_outcome(&Err(agent_client_protocol::Error::auth_required()));
        let failure = SubagentResult::failed(&retry.session_id, &retry.session_id, "Session error");
        driver
            .finished(retry.session_id, Ok(failure))
            .await
            .unwrap();
        assert!(driver.data.run.reason.contains("authentication failed"));
        host.stop_id(&id).unwrap();
        assert!(driver.cancel.is_cancelled());
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(exercise, validate);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn isolated_candidate_check_and_apply_are_separate_user_actions() {
    let dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let cwd = dunce::canonicalize(repo.path()).unwrap();
    git2::Repository::init(&cwd).unwrap();
    let host = Host::new(Limits::default());
    let id = Uuid::now_v7().to_string();
    let path = dir.path().join("smat").join(&id);
    std::fs::create_dir_all(&path).unwrap();
    let integration = Integration::open(&path, &cwd, false).await.unwrap();
    let copy = integration.workspace("A1").await.unwrap();
    std::fs::write(copy.join("result"), "ready\n").unwrap();
    integration.integrate("A1").await.unwrap();
    integration.finish().await.unwrap();
    let mut run = Run::new(id.clone(), "root".into(), "goal".into(), Limits::default()).unwrap();
    run.status = RunStatus::Partial;
    run.delivery = Some(state::Delivery::Candidate);
    Checkpoint {
        run,
        cwd: cwd.clone(),
        isolated: true,
        tools: Some(vec![ToolKind::Write]),
        inherited: HashMap::new(),
    }
    .save(&path)
    .await
    .unwrap();
    let ctx = crate::tools::ToolContext::new_local_context(
        xai_grok_paths::AbsPathBuf::new(cwd.clone()).unwrap(),
        Arc::new(xai_grok_workspace::file_system::LocalFs::new(cwd.clone())),
        Arc::new(crate::terminal::LocalTerminalRunner),
    );
    let command = async |op: &str, check: Option<&str>| {
        host.saved_command(
            op,
            &id,
            "root",
            dir.path(),
            &cwd,
            &[ToolKind::Execute, ToolKind::Write],
            check.map(|s| (s, &ctx)),
        )
        .await
    };
    let preview = command("verify", None).await.unwrap();
    assert!(preview.contains("Project tests not run"));
    if super::super::gad::isolated_check_command(&cwd, "true").is_ok() {
        assert!(
            command("verify", Some("exit 3"))
                .await
                .unwrap_err()
                .contains("failed")
        );
        assert!(
            command("status", None)
                .await
                .unwrap()
                .contains("Candidate check: failed")
        );
        let report = command("verify", Some("test -f result && echo updated > result"))
            .await
            .unwrap();
        assert!(report.contains("passed"));
        assert!(
            command("status", None)
                .await
                .unwrap()
                .contains("Candidate check: passed")
        );
    }
    assert!(!cwd.join("result").exists());
    assert!(command("apply", None).await.unwrap().contains("Applied"));
    assert_eq!(
        std::fs::read_to_string(cwd.join("result")).unwrap(),
        "ready\n"
    );
    assert!(
        command("status", None)
            .await
            .unwrap()
            .contains("Applied to working tree")
    );
}

#[tokio::test]
async fn stale_checkpoint_requires_terminal_receipts_and_retains_workspace_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dunce::canonicalize(dir.path()).unwrap();
    let id = Uuid::now_v7().to_string();
    let path = cwd.join("smat").join(&id);
    std::fs::create_dir_all(&path).unwrap();
    let host = Host::new(Limits::default());
    let mut run = Run::new(id.clone(), "root".into(), "goal".into(), Limits::default()).unwrap();
    let a = run.dispatch(1).unwrap();
    let mut data = Checkpoint {
        run,
        cwd: cwd.clone(),
        isolated: false,
        tools: None,
        inherited: HashMap::new(),
    };
    data.save(&path).await.unwrap();
    let saved = async |op: &str| {
        host.saved_command(op, &id, "root", &cwd, &cwd, &[], None)
            .await
    };
    let lock = lock_run(&path).unwrap();
    let duplicate = lock.0.try_clone().unwrap();
    assert!(saved("status").await.is_err());
    drop(lock);
    assert!(saved("status").await.unwrap().contains("Interrupted"));
    drop(duplicate);
    assert!(saved("reconcile").await.is_err());
    let meta = cwd.join("subagents").join(&a.session_id);
    std::fs::create_dir_all(&meta).unwrap();
    let receipt = json!({"subagent_id":a.session_id,"child_session_id":a.session_id,
        "parent_session_id":"root","subagent_type":"general-purpose","description":"SMAT A1",
        "prompt":"goal","status":"cancelled","started_at":"2026-12-31T00:00:00Z","completed_at":"2026-12-31T01:00:00Z"});
    std::fs::write(meta.join("meta.json"), receipt.to_string()).unwrap();
    assert!(saved("reconcile").await.unwrap().contains("Reconciled"));
    assert!(Checkpoint::load(&path, "other", &cwd).await.is_err());
    assert!(Checkpoint::load(&path, "root", &path).await.is_err());
    data.run.status = RunStatus::Partial;
    data.isolated = true;
    data.save(&path).await.unwrap();
    assert!(saved("apply").await.unwrap_err().contains("write access"));
}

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
        "a/.NPMRC",
        ".env.example",
        "a/id_ed25519",
        ".netrc",
        "sub/id_rsa",
        "a/secret.pem",
        "secret.KEY",
        ".omx/state.json",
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
async fn typed_truncation_resumes_the_owner_once_without_replaying_the_failed_attempt() {
    use crate::sampling::error::{SamplingError, map_sampling_err_to_acp};
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let (tx, mut events) = mpsc::unbounded_channel();
    let launch = host.launch(
        "start verify",
        "root".into(),
        dir.path().into(),
        dir.path().into(),
        ChannelBackend::for_session(tx, "root"),
        vec![ToolKind::Read],
    );
    let validate = async {
        let Some(SubagentEvent::ValidateType(check)) = events.recv().await else {
            panic!("missing type check")
        };
        check
            .respond_to
            .send(SubagentValidateTypeOutcome::Ok)
            .unwrap();
    };
    let (started, _) = tokio::join!(launch, validate);
    let (_, mut driver) = started.unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let first = driver.data.run.dispatch(1).unwrap();
    let (req, _) = driver.prepare(&first, tx.clone()).await.unwrap();
    driver
        .data
        .run
        .apply(
            "A1",
            first.generation,
            "claim",
            "post",
            json!({"kind":"claim","key":"work","body":"verify"}),
            1,
        )
        .unwrap();
    host.activation(&req.id)
        .unwrap()
        .record_turn_outcome(&Err(map_sampling_err_to_acp(
            SamplingError::MaxTokensTruncation,
        )));
    let failure = SubagentResult::failed(&req.id, &req.id, "Session error");
    driver.finished(req.id.clone(), Ok(failure)).await.unwrap();
    let retry = driver.data.run.dispatch(2).unwrap();
    assert_eq!(retry.resume_from.as_ref(), Some(&req.id));
    assert!(driver.data.run.summary().contains("Claim #1 v1 · owner A1"));
    let (req, _) = driver.prepare(&retry, tx).await.unwrap();
    assert!(req.prompt.contains("Previous output hit max_tokens"));
    let mut turn = crate::session::commands::ok_end_turn(1, None).unwrap();
    turn.stop_reason = agent_client_protocol::StopReason::MaxTokens;
    host.activation(&req.id)
        .unwrap()
        .record_turn_outcome(&Ok(turn));
    driver
        .finished(
            req.id,
            Ok(SubagentResult {
                success: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(driver.data.run.members["A1"].state, MemberState::Failed);
    assert_eq!(driver.data.run.attempts, 2);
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
        assert!(second.take_notification().is_none());
        for id in ["one", "two"] {
            tool(&first, id, json!({"op":"send","target":"A2","body":id})).await;
        }
        assert!(first.take_notification().is_none());
        let preview = second.take_notification().unwrap();
        assert!(preview.contains(r#""preview":"one""#) && preview.contains(r#""preview":"two""#));
        assert!(second.take_notification().is_none());
        let mail = tool(&second, "read", json!({"op":"inbox"})).await;
        assert_eq!(mail["messages"].as_array().unwrap().len(), 2);
        let warned = |peer: &Activation, turn| {
            peer.capacity_reminder(turn)
                .unwrap()
                .contains("Coordination load is high")
        };
        assert!(!warned(&second, 6)); // Two messages are too small a sample.
        for id in ["three", "four"] {
            tool(&first, id, json!({"op":"send","target":"A2","body":id})).await;
        }
        for id in ["a", "b", "c", "d"] {
            tool(&second, id, json!({"op":"send","target":"A1","body":id})).await;
        }
        assert!(!warned(&second, 6)); // Exactly 50% of eight messages.
        tool(
            &first,
            "five",
            json!({"op":"send","target":"A2","body":"five"}),
        )
        .await;
        assert!(warned(&second, 6));
        assert!(!warned(&second, 7));
        tool(&first, "read", json!({"op":"inbox"})).await;
        tool(&second, "more", json!({"op":"inbox"})).await;

        first.record_tool_calls(
            ["team_member", "team_board", "team_member"]
                .into_iter()
                .map(|name| (name, "{}")),
        );
        assert!(!warned(&first, 6));
        first.record_tool_calls([("read_file", "{}"); 5].into_iter());
        first.record_tool_calls(
            [
                ("team_member", r#"{"op":"list_skills"}"#),
                ("team_member", r#"{"op":"load_skill","name":"qa"}"#),
            ]
            .into_iter(),
        );
        assert!(!warned(&first, 6)); // Exactly 30% of ten calls.
        first.record_tool_calls([("team_board", "{}")].into_iter());
        assert!(warned(&first, 6));
        assert!(!warned(&first, 7));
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
                "team_member(op=list_skills)",
                "team_member(op=load_skill,name=<exact listed name>)",
                "Reassess on a new assignment, accepted transfer",
                "Reuse instructions in context on routine wakes",
                "Skills cannot grant tools, permissions or ownership",
                "shares A1's responsibility to split work and recruit peers",
                "On each assignment, first identify independently verifiable subtasks",
                "after every message, task change, blocker or wake",
                "recruit one peer per task by default",
                "Start with 2-3 group leads",
                "take an open offer without asking A1",
                "never reply to team_board",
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
                    assert!(
                        activation
                            .take_notification()
                            .unwrap()
                            .contains("please confirm")
                    );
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
                    assert!(activation.take_notification().unwrap().contains("done"));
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
