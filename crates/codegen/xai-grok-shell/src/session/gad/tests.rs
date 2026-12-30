use super::*;
use xai_grok_tools::implementations::grok_build::task::types::SubagentEvent;

#[test]
fn only_one_valid_mailbox_query_may_accompany_reads() {
    use serde_json::json;

    let list = ("gad_control", &json!({"op":"list"}), false);
    let inbox = ("gad_control", &json!({"op":"inbox"}), false);
    let dir = ("list_dir", &Value::Null, true);
    let read = ("read_file", &Value::Null, true);
    assert!(query_with_reads([dir, list, read]));
    assert!(query_with_reads([inbox, read]));
    assert!(!query_with_reads([dir, list, inbox]));
    assert!(!query_with_reads([list, ("write", &Value::Null, false)]));
    assert!(!query_with_reads([
        dir,
        ("gad_control", &json!({"op":"list","extra":true}), false)
    ]));
    assert!(!query_with_reads([
        read,
        (
            "gad_control",
            &json!({"op":"verify","summary":"ok","evidence_steps":["E1"]}),
            false
        )
    ]));
}

#[test]
fn gad_repairs_only_unambiguous_missing_operations() {
    use crate::sampling::types::ToolCallFunction;
    use crate::session::smat::prepare_team_call;
    use serde_json::json;
    use xai_grok_tools::implementations::grok_build::gad::GadControlInput;

    for (op, args) in [
        (
            "send",
            json!({"body":"我是 N2，请提供 foundation 的稳定契约摘要：User/Post、目录和 API。","target":"N4"}),
        ),
        (
            "wake",
            json!({"target":"N1","reason":"ready","refs":["result"]}),
        ),
        (
            "wait",
            json!({"reason":"waiting","timeout_s":30,"seen_signal_seq":2}),
        ),
        ("inbox", json!({"after_id":2})),
        ("search", json!({"query":"contract"})),
        (
            "decompose",
            json!({"children":[{"local_id":"a","goal":"test","acceptance":["passes"]}],"evidence_steps":["E1"],"reason":"split"}),
        ),
        (
            "publish",
            json!({"kind":"observed","description":"ready","evidence_steps":["E1"]}),
        ),
        ("verify", json!({"summary":"ready","evidence_steps":["E1"]})),
    ] {
        let mut call = ToolCallFunction::from_json("gad_control", &args);
        assert!(!prepare_team_call(&mut call));
        let mut actual: Value = serde_json::from_str(&call.arguments).unwrap();
        assert_eq!(
            actual.as_object_mut().unwrap().remove("op"),
            Some(json!(op))
        );
        assert_eq!(actual, args);
        let once = call.arguments.clone();
        prepare_team_call(&mut call);
        assert_eq!(call.arguments, once);
    }
    for args in [
        json!({}),
        json!({"reason":"blocked","evidence_steps":["E1"]}),
        json!({"op":"typo","target":"N4","body":"text"}),
        json!({"op":null,"target":"N4","body":"text"}),
        json!({"target":"N4","body":"text","reason":"conflict"}),
        json!({"target":"N4","body":"text","from":"R"}),
        json!({"target":"N4","body":42}),
    ] {
        let mut call = ToolCallFunction::from_json("gad_control", &args);
        let original = call.arguments.clone();
        prepare_team_call(&mut call);
        assert_eq!(call.arguments, original);
        assert!(serde_json::from_str::<GadControlInput>(&call.arguments).is_err());
    }
}

async fn launch(host: &Arc<Host>, dir: &Path, input: &str) -> Result<Driver, String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let check = async {
        if let Some(SubagentEvent::ValidateType(v)) = rx.recv().await {
            let _ = v.respond_to.send(SubagentValidateTypeOutcome::Ok);
        }
    };
    let admission = host.launch(
        input,
        "root".into(),
        dir.join("state"),
        dir.into(),
        ChannelBackend::for_session(tx, "root"),
        vec![ToolKind::Read, ToolKind::Write, ToolKind::Execute],
    );
    let (result, ()) = tokio::join!(admission, check);
    result.map(|(_, driver)| driver)
}

#[tokio::test]
async fn file_planner_retries_rejected_routes_and_dispatches_independent_workers() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("req.md"), "implement and test").unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let mut driver = launch(&host, dir.path(), "start 实现需求 @req.md")
        .await
        .unwrap();
    let (events, _rx) = mpsc::channel(8);
    let root = driver.data.run.dispatch().unwrap();
    assert!(root.prompt.contains("Reserve builds"));
    let generation = root.generation;
    let (req, _) = driver.prepare(root, events.clone()).await.unwrap();
    assert!(req.description.contains("planner"));
    assert_eq!(
        host.activation(&req.id).unwrap().client.allowed,
        vec![ToolKind::Read]
    );
    let (tx, rx) = oneshot::channel();
    driver
        .event(Event::Record(
            req.id,
            Evidence {
                invocation: "read".into(),
                tool: "read_file".into(),
                read_path: Some("req.md".into()),
                detail: "requirements".into(),
                ok: true,
            },
            tx,
        ))
        .await
        .unwrap();
    let e = rx.await.unwrap().unwrap();
    let run = &mut driver.data.run;
    let split = |count: usize| {
        json!({"reason":"separate requirements","evidence_steps":[e],
        "children":(0..count).map(|i|json!({"local_id":format!("p{i}"),"goal":format!("inspect section {i}"),"acceptance":["evidence"]})).collect::<Vec<_>>()})
    };
    let mut bad = split(2);
    bad["evidence_steps"] = json!(["E1 read_file req.md"]);
    let error = run
        .apply("R", generation, "bad", "decompose", bad)
        .unwrap_err();
    assert!(
        error.contains("bare ID") && error.contains(r#"["E1"]"#),
        "{error}"
    );
    for n in [6, 1] {
        assert!(
            run.apply("R", generation, "reject", "decompose", split(n))
                .unwrap_err()
                .contains("2..=4")
        );
        assert!(run.planning("R"));
    }
    run.apply("R", generation, "retry", "decompose", split(2))
        .unwrap();
    assert!(run.dispatch().is_none());
    run.complete("R", generation, true, String::new()).unwrap();
    let a = run.dispatch().unwrap();
    let b = run.dispatch().unwrap();
    assert_ne!(a.id, b.id);
    let mut workers = Vec::new();
    for attempt in [a, b] {
        assert!(attempt.prompt.contains("Omit checks"));
        let (req, _) = driver.prepare(attempt, events.clone()).await.unwrap();
        assert!(req.description.contains("worker"));
        assert_eq!(
            host.activation(&req.id).unwrap().client.allowed,
            vec![ToolKind::Read]
        );
        workers.push(host.activation(&req.id).unwrap());
    }
    let [sender, peer] = workers.as_slice() else {
        panic!("expected two workers")
    };
    let (reply, result) = oneshot::channel();
    driver
        .event(Event::Control(
            sender.sid.clone(),
            GadRequest {
                op: "verify".into(),
                call_id: "child-check".into(),
                args: json!({"summary":"built","evidence_steps":["E1"],"checks":["npm run build"]}),
                reply,
            },
        ))
        .await
        .unwrap();
    let error = result.await.unwrap().unwrap_err();
    assert!(
        error.contains("Only R") && error.contains("block"),
        "{error}"
    );
    assert!(!sender.ending.load(Ordering::Acquire));
    for call_id in ["first", "second"] {
        let (reply, result) = oneshot::channel();
        driver
            .event(Event::Control(
                sender.sid.clone(),
                GadRequest {
                    op: "send".into(),
                    call_id: call_id.into(),
                    args: json!({"target":"N2","body":"private note"}),
                    reply,
                },
            ))
            .await
            .unwrap();
        result.await.unwrap().unwrap();
    }
    assert!(peer.take_notification());
    assert!(!peer.take_notification());
    assert!(!sender.take_notification());
    assert!(!host.inspect("graph").contains("private note"));
}

#[tokio::test]
async fn cold_resume_preserves_read_only_access_and_cancellation_is_final() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let run = launch(&host, dir.path(), "start --read-only inspect")
        .await
        .unwrap();
    let resume = format!("resume {}", run.data.run.run_id);
    assert!(!host.writable());
    drop(run);
    std::fs::write(dir.path().join("changed"), "new").unwrap();
    let run = launch(&host, dir.path(), &resume).await.unwrap();
    assert_eq!(run.data.tools, vec![ToolKind::Read]);
    assert_eq!(run.data.run.epoch, 1);
    host.stop();
    assert!(run.run().await.contains("Cancelled"));
    assert!(launch(&host, dir.path(), &resume).await.is_err());
}

#[tokio::test]
async fn worker_tool_calls_continue_past_the_old_limit() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let mut run = launch(&host, dir.path(), "start edit").await.unwrap();
    let attempt = run.data.run.dispatch().unwrap();
    let (events, _) = mpsc::channel(1);
    let (request, _) = run.prepare(attempt, events).await.unwrap();
    run.data.calls = 999;
    for count in [1000, 1001] {
        let (tx, rx) = oneshot::channel();
        run.event(Event::Reserve(
            request.id.clone(),
            count.to_string(),
            false,
            tx,
        ))
        .await
        .unwrap();
        rx.await.unwrap().unwrap();
        assert_eq!(run.data.calls, count);
        assert_eq!(run.data.run.status, RunStatus::Running);
    }
}

#[tokio::test]
async fn max_tokens_restarts_from_saved_evidence_instead_of_pausing() {
    use crate::sampling::error::{SamplingError, map_sampling_err_to_acp};
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let mut driver = launch(&host, dir.path(), "start --read-only inspect")
        .await
        .unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let a = driver.data.run.dispatch().unwrap();
    let saved = driver
        .data
        .run
        .record(
            "R",
            a.generation,
            "file",
            "read_file",
            "saved progress".into(),
            true,
        )
        .unwrap();
    let (req, _) = driver.prepare(a, tx.clone()).await.unwrap();
    let member = host.activation(&req.id).unwrap();
    member.record_turn_outcome(&Err(map_sampling_err_to_acp(
        SamplingError::MaxTokensTruncation,
    )));
    let failure = SubagentResult::failed(&req.id, &req.id, "Session error");
    driver.finished(req.id, Ok(failure)).await.unwrap();
    assert_eq!(
        driver.data.run.status,
        RunStatus::Running,
        "{}",
        driver.data.run.reason
    );
    let retry = driver.data.run.dispatch().unwrap();
    assert!(retry.prompt.contains("max_tokens") && retry.prompt.contains(&saved));
    let (req, _) = driver.prepare(retry, tx).await.unwrap();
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
    assert_eq!(driver.data.run.nodes["R"].truncations, 2);
    assert_eq!(driver.data.run.status, RunStatus::Running);
}

#[tokio::test]
async fn unresolved_writes_are_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::new(Limits::default()));
    let mut run = launch(&host, dir.path(), "start edit").await.unwrap();
    let resume = format!("resume {}", run.data.run.run_id);
    let a = run.data.run.dispatch().unwrap();
    let (events, _) = mpsc::channel(1);
    let (request, _) = run.prepare(a, events).await.unwrap();
    let (receipt, _) = oneshot::channel();
    run.event(Event::Reserve(
        request.id,
        "unconfirmed".into(),
        true,
        receipt,
    ))
    .await
    .unwrap();
    drop(run);
    let error = launch(&host, dir.path(), &resume).await.err().unwrap();
    assert!(error.contains("unconfirmed"), "{error}");
}

#[tokio::test]
async fn snapshot_tracks_untracked_content_and_ignores_own_state() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let private = root.join("gad");
    std::fs::create_dir(&private).unwrap();
    let first = workspace::snapshot(root, &private).await.unwrap();
    std::fs::write(private.join("state.json"), "new").unwrap();
    assert_eq!(first, workspace::snapshot(root, &private).await.unwrap());
    let src = root.join("main.rs");
    std::fs::write(&src, "old").unwrap();
    let second = workspace::snapshot(root, &private).await.unwrap();
    assert_ne!(first, second);
    std::fs::write(&src, "new").unwrap();
    assert_ne!(second, workspace::snapshot(root, &private).await.unwrap());
}

#[test]
fn isolated_checks_cannot_write_to_the_parent_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path())
        .unwrap()
        .join("worker's copy");
    std::fs::create_dir(&root).unwrap();
    let Ok(command) = isolation::check_command(
        &root,
        "echo 'inside' > result && ! (echo outside > ../escape)",
    ) else {
        return;
    };
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", &command])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(root.join("result").is_file());
    assert!(!temp.path().join("escape").exists());
}
