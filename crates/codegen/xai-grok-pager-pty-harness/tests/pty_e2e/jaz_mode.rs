use super::common::*;
use xai_grok_pager_pty_harness::{
    InferenceEndpoint, InferenceExpectation, InferenceRequestMatcher, MockModel, inference_requests,
};

const TIMEOUT: Duration = Duration::from_secs(90);
const STARTUP: &str = "JAZ_TEST_SESSION_READY";
const PROMPT: &str = "JAZ_TEST_COMPUTE_FROM_SCOPE";
const OBSERVATION: &str = "JAZ_OBSERVATION_41";
const NORMAL_CHAT: &str = "JAZ_TEST_NORMAL_CHAT_RESTORED";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_mode_in_tui() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    verify_jaz_session(&content, &mut harness);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_retries_truncated_model_output_on_responses() {
    verify_jaz_length_recovery("responses", "/responses").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_retries_truncated_model_output_on_chat_completions() {
    verify_jaz_length_recovery("chat_completions", "/chat/completions").await;
}

async fn verify_jaz_length_recovery(backend: &str, path: &str) {
    const LIMIT_OBSERVATION: &str = "The model output was cut off at its token limit";
    const TASK: &str = "JAZ_TEST_OUTPUT_LIMIT";
    let content = ContentController::start_with_models(vec![
        MockModel::new("test-model").with_api_backend(backend),
    ])
    .await
    .expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    start_session(&content, &mut harness);

    let partial = expect_jaz_reply(
        &content,
        "first Jaz reply hits the output limit with code",
        TASK,
        false,
        |endpoint| {
            // The collected prefix is valid JavaScript, but its terminal event says it is incomplete.
            ScriptedResponse::output_limit(
                endpoint,
                r#"finish("JAZ_PREFIX_" + "EXECUTED");"#,
                "test-model",
            )
        },
    );
    let empty = expect_jaz_reply(
        &content,
        "first Jaz retry hits the output limit before writing code",
        LIMIT_OBSERVATION,
        false,
        |endpoint| ScriptedResponse::output_limit(endpoint, "", "test-model"),
    );
    let recovered = expect_jaz_step(
        &content,
        "second Jaz retry returns a complete cell",
        LIMIT_OBSERVATION,
        r#"finish("JAZ_OUTPUT_RETRY_" + "OK");"#,
        false,
    );
    submit(&mut harness, &format!("/jaz {TASK}"));
    wait(&mut harness, "JAZ_OUTPUT_RETRY_OK");
    assert_step(&partial);
    assert_step(&empty);
    assert_step(&recovered);
    let transcript = harness.full_text();
    assert!(transcript.contains("Jaz hit the model output limit"));
    assert!(!transcript.contains("JAZ_PREFIX_EXECUTED"));
    assert!(!transcript.contains("Jaz model request failed"));
    let requests: Vec<_> = inference_requests(&content)
        .into_iter()
        .filter_map(|entry| Some((entry.path, entry.body?)))
        .filter(|(_, body)| body.to_string().contains(TASK))
        .collect();
    assert_eq!(requests.len(), 3);
    for (request_path, body) in requests {
        assert!(
            request_path.ends_with(path),
            "unexpected backend: {request_path}"
        );
        for field in ["max_output_tokens", "max_completion_tokens", "max_tokens"] {
            assert_ne!(
                body.get(field).and_then(serde_json::Value::as_u64),
                Some(4096)
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_queries_an_isolated_rlm_and_returns_cited_text() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    start_session(&content, &mut harness);
    let query = expect_jaz_step(
        &content,
        "read a chunk in the RLM realm",
        "JAZ_RLM_FIND",
        r#"finish({answer:tool("read", {id:0}), citations:[0]});"#,
        false,
    );
    submit(
        &mut harness,
        r#"/jaz code let report = rlm("JAZ_RLM_FIND", "cart 503"); console.log("CITED_" + report.evidence[0].text);"#,
    );
    wait(&mut harness, "CITED_cart 503");
    assert_step(&query);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_console_captures_typed_results_and_keeps_scope_when_cleared() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    start_session(&content, &mut harness);
    submit(&mut harness, "/jaz");
    wait(&mut harness, "Jaz mode active");

    let capture = expect_jaz_step(
        &content,
        "capture a typed JavaScript value",
        "JAZ_CAPTURE_LEAP_YEAR_DAYS",
        "finish(366);",
        false,
    );
    submit(&mut harness, "days: int <- JAZ_CAPTURE_LEAP_YEAR_DAYS");
    wait(&mut harness, "Jaz result stored in");
    assert_step(&capture);
    submit(&mut harness, "?_");
    wait(&mut harness, "Jaz last result");
    submit(&mut harness, "?days");
    wait(&mut harness, "Jaz code result");
    submit(&mut harness, "/jaz steps");
    wait(&mut harness, "Jaz steps");
    assert!(harness.full_text().contains("Out [1]"));

    let session_id = std::fs::read_dir(content.sandbox().grok_home().join("sessions"))
        .expect("list Grok session buckets")
        .filter_map(Result::ok)
        .filter_map(|bucket| std::fs::read_dir(bucket.path()).ok())
        .flatten()
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("jaz-turns.jsonl").is_file())
        .expect("Jaz turn saved alongside the Grok session")
        .file_name();
    submit(&mut harness, "/jaz load");
    wait(&mut harness, "Saved Jaz sessions");
    submit(
        &mut harness,
        &format!("/jaz load {} 1", session_id.to_string_lossy()),
    );
    wait(&mut harness, "Snapshot available as");
    submit(&mut harness, "/jaz vars");
    wait(&mut harness, "Jaz variables");
    assert!(harness.full_text().contains(r#""prev":"#));

    submit(&mut harness, "/jaz clear");
    wait(&mut harness, "JavaScript variables are still available");
    submit(&mut harness, "!");
    wait(&mut harness, "Jaz JavaScript input mode");
    submit(
        &mut harness,
        r#"console.log("JAZ_SCOPE_" + (days + jaz_last));"#,
    );
    wait(&mut harness, "JAZ_SCOPE_732");
    submit(&mut harness, "!");
    wait(&mut harness, "Jaz prompt input mode");

    submit(&mut harness, "/jaz reset");
    wait(&mut harness, "Jaz variables and history cleared");
    submit(&mut harness, "?_");
    wait(&mut harness, "Jaz has no previous task result");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_mode_with_default_leader_in_tui() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--leader");
    verify_jaz_session(&content, &mut harness);
    // Windows maps the socket path to a named pipe, leaving only its lock on disk.
    let endpoint_evidence = if cfg!(windows) { ".lock" } else { ".sock" };
    assert!(
        std::fs::read_dir(content.sandbox().grok_home())
            .expect("read isolated Grok home")
            .filter_map(Result::ok)
            .any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                (name.starts_with("leader-desktop-jaz6") || name.starts_with("leader-jaz6"))
                    && name.ends_with(endpoint_evidence)
            }),
        "TUI did not use the Jaz-enabled leader's default endpoint"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_mode_cancels_and_recovers_in_tui() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    start_session(&content, &mut harness);

    let mut blocked = expect_jaz_step(
        &content,
        "hold a Jaz model step at its terminal event",
        "JAZ_TEST_BLOCKED_STEP",
        r#"finish("JAZ_CANCEL_" + "SHOULD_NOT_COMPLETE");"#,
        true,
    );
    submit(&mut harness, "/jaz JAZ_TEST_BLOCKED_STEP");
    let [response, response_aux, chat, chat_aux] = &mut blocked;
    tokio::time::timeout(TIMEOUT, async {
        tokio::select! {
            _ = response.wait_blocked() => {}
            _ = response_aux.wait_blocked() => {}
            _ = chat.wait_blocked() => {}
            _ = chat_aux.wait_blocked() => {}
        }
    })
    .await
    .expect("Jaz inference reached the cancellation barrier");

    harness.inject_keys(keys::CTRL_C).expect("cancel Jaz turn");
    wait(&mut harness, "Turn cancelled by user");
    for expectation in &blocked {
        expectation.release();
    }

    let recovered = expect_jaz_step(
        &content,
        "new Jaz task after cancellation",
        "JAZ_TEST_RECOVERY_STEP",
        r#"finish("JAZ_RECOVERY_" + "RESULT");"#,
        false,
    );
    submit(&mut harness, "/jaz JAZ_TEST_RECOVERY_STEP");
    wait(&mut harness, "JAZ_RECOVERY_RESULT");
    assert_step(&recovered);
    assert!(
        !harness
            .full_text()
            .contains("JAZ_CANCEL_SHOULD_NOT_COMPLETE")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_mode_uses_native_tool_permissions_and_keeps_chat_history_valid() {
    const FILE_CONTENT: &str = "JAZ_NATIVE_TOOL_FILE_CONTENT\nold edit line\n";
    const CHAT_PROMPT: &str = "JAZ_TEST_CHAT_AFTER_NATIVE_TOOL";
    const CHAT_REPLY: &str = "JAZ_CHAT_AFTER_NATIVE_TOOL_OK";
    const REJECT: &str = "No, reject";

    let content = ContentController::start().await.expect("start content");
    let fixture = content.home().join("jaz_fixture.txt");
    std::fs::write(&fixture, FILE_CONTENT).expect("seed file for the native read tool");
    let mut harness = spawn_tui(&content, "--no-leader");
    start_session(&content, &mut harness);

    submit(
        &mut harness,
        r#"/jaz code console.log("JAZ_DIRECT_FS_" + (typeof require === "undefined" && typeof process === "undefined" ? "DENIED" : "ALLOWED"));"#,
    );
    wait(&mut harness, "JAZ_DIRECT_FS_DENIED");

    submit(
        &mut harness,
        r#"/jaz code console.log(JSON.stringify(tool("read_file", {target_file: "jaz_fixture.txt"})));"#,
    );
    wait(&mut harness, "JAZ_NATIVE_TOOL_FILE_CONTENT");
    assert!(harness.full_text().contains("Jaz code result"));

    submit(
        &mut harness,
        r#"/jaz code tool("search_replace", {file_path:"jaz_fixture.txt",old_string:"old edit line",new_string:"unauthorized edit"});"#,
    );
    harness
        .wait_for_text(REJECT, TIMEOUT)
        .expect("editing from Jaz prompts for regular Grok permission");
    let reject_row = harness
        .screen_contents()
        .lines()
        .find(|row| row.contains(REJECT))
        .and_then(|row| {
            row.split_whitespace()
                .find_map(|value| value.parse::<usize>().ok())
        })
        .expect("permission reject option number");
    assert!((1..=9).contains(&reject_row));
    let navigation = format!("{}{}", "\x1b[A".repeat(9), "\x1b[B".repeat(reject_row - 1));
    harness
        .inject_keys(navigation.as_bytes())
        .expect("select the reject permission option");
    harness
        .wait_until("reject option selected", TIMEOUT, |h| {
            h.screen_contents()
                .lines()
                .any(|row| row.contains(REJECT) && (row.contains("(●)") || row.contains("(•)")))
        })
        .expect("the permission prompt highlights Reject");
    harness.inject_keys(b"\r").expect("reject the file edit");
    harness
        .wait_for_text_absent(REJECT, TIMEOUT)
        .expect("permission prompt closed");
    assert_eq!(std::fs::read_to_string(fixture).unwrap(), FILE_CONTENT);
    harness
        .wait_for_turn_idle(TIMEOUT)
        .expect("rejected Jaz turn completed");

    let normal = content.expect_agent_turn("ordinary chat after Jaz tools", CHAT_REPLY);
    submit(&mut harness, CHAT_PROMPT);
    wait(&mut harness, CHAT_REPLY);
    normal.assert_satisfied();
    let request = inference_requests(&content)
        .into_iter()
        .filter_map(|entry| entry.body.map(|body| body.to_string()))
        .find(|body| body.contains(CHAT_PROMPT))
        .expect("ordinary Grok request after the Jaz tool call");
    assert!(
        !request.contains(r#""role":"tool""#)
            && !request.contains(r#""type":"function_call_output""#)
            && !request.contains("JAZ_NATIVE_TOOL_FILE_CONTENT"),
        "ordinary Grok request retained the Jaz tool result: {request}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn jaz_foreground_task_runs_a_native_child_and_returns_once() {
    use xai_grok_test_support::Conversation;

    let content = ContentController::start().await.unwrap();
    // A real child has a separate provider conversation. The manual cell
    // itself must never sample or enqueue a parent wake after completion.
    content.server().set_conversations(vec![
        Conversation::nth(1).reply(STARTUP).reply(NORMAL_CHAT),
        Conversation::nth(2).reply("NATIVE_CHILD_REPORT_42"),
    ]);
    let mut harness = PtyHarness::spawn_with_content_env_ops_in_dir(
        &pager_binary().unwrap(),
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--no-leader", "--yolo", "--trust"],
        &[],
        Some(content.home()),
    )
    .unwrap();
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .unwrap();
    submit(&mut harness, "Start this session.");
    wait(&mut harness, STARTUP);
    submit(
        &mut harness,
        r#"/jaz code let secret = "PRIVATE_REALM"; let report = subagent({prompt:"JAZ_CHILD_COUNT"}); print("NATIVE_RESULT_" + report.text.includes("REPORT_42"));"#,
    );
    wait(&mut harness, "NATIVE_RESULT_true");
    submit(&mut harness, "JAZ_RESUME_PARENT");
    wait(&mut harness, NORMAL_CHAT);
    let requests = inference_requests(&content);
    let mut parent = Vec::new();
    let mut child = Vec::new();
    for entry in requests {
        let body = entry.body.unwrap().to_string();
        assert!(
            !body.contains("PRIVATE_REALM"),
            "JS source escaped the realm"
        );
        // Count actual foreground conversations, not auxiliary requests
        // containing the same task (e.g. session title generation).
        match entry.conversation {
            Some(1) => parent.push(body),
            Some(2) => child.push(body),
            Some(other) => panic!("unexpected conversation {other}"),
            None => {}
        }
    }
    assert_eq!(child.len(), 1);
    assert!(child[0].contains("JAZ_CHILD_COUNT"));
    assert_eq!(parent.len(), 2);
    assert!(parent[1].contains("JAZ_RESUME_PARENT"));
    assert!(!parent[1].contains("NATIVE_CHILD_REPORT_42"));
    assert!(!parent[1].contains("JAZ_CHILD_COUNT"));
}

fn spawn_tui(content: &ContentController, leader_flag: &str) -> PtyHarness {
    let binary = pager_binary().expect("resolve pager binary");
    PtyHarness::spawn_with_content_env_ops_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        content,
        &[leader_flag, "--trust"],
        &[],
        Some(content.home()),
    )
    .expect("spawn pager")
}

fn start_session(content: &ContentController, harness: &mut PtyHarness) {
    let startup = content.expect_agent_turn("establish pager session", STARTUP);
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    submit(harness, "Start this session.");
    wait(harness, STARTUP);
    startup.assert_satisfied();
}

fn verify_jaz_session(content: &ContentController, harness: &mut PtyHarness) {
    start_session(content, harness);

    harness.inject_keys(b"/ja").expect("type slash prefix");
    harness
        .wait_for_text("Open the Jaz coding console or run a Jaz task", TIMEOUT)
        .expect("ACP slash autocomplete advertises Jaz");
    harness.inject_keys(b"z\r").expect("activate Jaz mode");
    wait(harness, "Jaz mode active");

    submit(
        harness,
        r#"/jaz code let seed = 41; console.log("JAZ_USER_REPL_" + "READY");"#,
    );
    wait(harness, "JAZ_USER_REPL_READY");

    let first = expect_jaz_step(
        content,
        "inspect the user's variable",
        PROMPT,
        r#"console.log("JAZ_OBSERVATION_" + seed);"#,
        true,
    );
    // Narrow the second response to the actual evaluated output. The preceding
    // model message uses an expression, so its source cannot match this marker.
    let second = expect_jaz_step(
        content,
        "use the JavaScript observation",
        OBSERVATION,
        "```javascript\nlet result = seed + 1; finish({calculated: result});\n```",
        false,
    );
    submit(harness, PROMPT);
    // The model's terminal event is still held by the mock. Its source must
    // already be visible in the TUI and the cell must not have run yet.
    harness
        .wait_for_text(r#"console.log("JAZ_OBSERVATION_" + seed);"#, TIMEOUT)
        .expect("model source displayed before the inference response completes");
    let writing = harness.full_text();
    assert!(writing.contains("Jaz is writing JavaScript"));
    assert!(!writing.contains(OBSERVATION));
    for expectation in &first {
        expectation.release();
    }
    wait(harness, r#""calculated": 42"#);
    let transcript = harness.full_text();
    assert!(transcript.contains("Jaz is running JavaScript"));
    assert!(transcript.contains("Jaz observation"));
    assert!(transcript.contains("Jaz result"));
    assert_step(&first);
    assert_step(&second);

    submit(harness, "/jaz vars");
    wait(harness, "Jaz variables");
    assert!(
        harness.full_text().contains(r#""result": "number""#),
        "Jaz did not keep the model's variable in the shared REPL\n{}",
        harness.full_text()
    );

    submit(harness, "/jaz exit");
    wait(harness, "Jaz mode closed");
    let restored = content.expect_agent_turn("normal turn after leaving Jaz", NORMAL_CHAT);
    submit(harness, "Resume ordinary chat.");
    wait(harness, NORMAL_CHAT);
    restored.assert_satisfied();
}

fn submit(harness: &mut PtyHarness, input: &str) {
    harness
        .inject_keys(format!("{input}\r").as_bytes())
        .expect("submit input");
}

fn wait(harness: &mut PtyHarness, marker: &str) {
    harness.wait_for_text(marker, TIMEOUT).expect("Jaz output");
    harness.wait_for_turn_idle(TIMEOUT).expect("idle composer");
}

fn expect_jaz_step(
    content: &ContentController,
    label: &str,
    fragment: &'static str,
    code: &str,
    blocked: bool,
) -> [InferenceExpectation; 4] {
    expect_jaz_reply(content, label, fragment, blocked, |endpoint| {
        ScriptedResponse::sse(match endpoint {
            InferenceEndpoint::Responses => sse::responses_api_script_exact(code, "test-model"),
            InferenceEndpoint::ChatCompletions => {
                sse::chat_completion_script_exact(code, "test-model")
            }
            InferenceEndpoint::Messages => unreachable!("not a Jaz test transport"),
        })
    })
}

fn expect_jaz_reply(
    content: &ContentController,
    label: &str,
    fragment: &'static str,
    blocked: bool,
    response: impl Fn(InferenceEndpoint) -> ScriptedResponse,
) -> [InferenceExpectation; 4] {
    use InferenceEndpoint::{ChatCompletions, Responses};
    use InferenceRequestMatcher as Match;

    // Provider transport and turn-index headers can vary. The request's
    // prompt or observation is sufficient to identify the Jaz step.
    [
        (
            "Responses foreground",
            Responses,
            Match::foreground_containing(Responses, fragment),
        ),
        (
            "Responses auxiliary",
            Responses,
            Match::auxiliary_containing(Responses, fragment),
        ),
        (
            "Chat Completions foreground",
            ChatCompletions,
            Match::foreground_containing(ChatCompletions, fragment),
        ),
        (
            "Chat Completions auxiliary",
            ChatCompletions,
            Match::auxiliary_containing(ChatCompletions, fragment),
        ),
    ]
    .map(|(route, endpoint, matcher)| {
        let label = format!("{label} ({route})");
        let response = response(endpoint);
        if blocked {
            content.expect_response_blocked(label, matcher, response)
        } else {
            content.expect_response(label, matcher, response)
        }
    })
}

fn assert_step(expected: &[InferenceExpectation; 4]) {
    assert!(
        expected.iter().any(InferenceExpectation::is_satisfied),
        "Jaz inference was not satisfied: {}",
        expected[0].diagnostic()
    );
}
