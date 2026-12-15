use super::common::*;
use xai_grok_pager_pty_harness::inference_requests;

const REPLY: &str = "NATIVE_DESKTOP_TOOL_DONE";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn computer_use_tool_in_tui() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    verify_computer_use(&content, &mut harness);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn computer_use_tool_in_orchestrator_tui() {
    let content = ContentController::start_with_models(vec![MockModel::with_agent_type(
        "test-model",
        "grok-build-orchestrator",
    )])
    .await
    .expect("start content");
    let mut harness = spawn_tui(&content, "--no-leader");
    verify_computer_use(&content, &mut harness);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "PTY e2e; run the owning pty_e2e_* Cargo test with --ignored"]
async fn computer_use_tool_in_leader_tui() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_tui(&content, "--leader");
    verify_computer_use(&content, &mut harness);
    assert!(
        std::fs::read_dir(content.sandbox().grok_home())
            .expect("read isolated Grok home")
            .filter_map(Result::ok)
            .any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("leader-desktop") && name.ends_with(".sock")
            }),
        "TUI did not use the desktop-enabled leader's default socket"
    );
}

fn spawn_tui(content: &ContentController, leader_flag: &str) -> PtyHarness {
    let binary = pager_binary().expect("resolve pager binary");
    PtyHarness::spawn_with_content_env_ops_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        content,
        &[leader_flag, "--trust", "--yolo"],
        &[],
        Some(content.home()),
    )
    .expect("spawn pager")
}

fn verify_computer_use(content: &ContentController, harness: &mut PtyHarness) {
    let _tool = expect_tool_turn(
        content,
        "call_native_desktop",
        "computer_use",
        json!({"argv": ["version"]}).to_string(),
    );
    let _reply = content.expect_agent_turn("native desktop tool result", REPLY);
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(b"Use the desktop tool to read its version.\r")
        .expect("submit prompt");
    harness
        .wait_for_text(REPLY, Duration::from_secs(60))
        .unwrap_or_else(|error| panic!("{error}\n{}", harness.screen_contents()));

    let requests = inference_requests(content);
    let definitions = requests
        .iter()
        .filter_map(|request| request.body.as_ref()?.get("tools")?.as_array())
        .find(|tools| {
            tools
                .iter()
                .any(|tool| tool_name(tool) != Some("session_title"))
        })
        .expect("the agent turn sent tool definitions");
    assert!(
        definitions
            .iter()
            .any(|tool| tool_name(tool) == Some("computer_use")),
        "computer_use is missing from the agent request: {:?}\nscreen:\n{}",
        definitions.iter().map(tool_name).collect::<Vec<_>>(),
        harness.screen_contents(),
    );
    assert!(
        requests.iter().any(|request| {
            request
                .body
                .as_ref()
                .is_some_and(|body| body.to_string().contains(r#"\"version\":\"1.4.0\""#))
        }),
        "native tool result did not reach the model"
    );
    assert!(
        harness
            .full_text()
            .contains("Computer use · version · completed"),
        "native desktop card missing from TUI:\n{}",
        harness.full_text(),
    );
}

fn tool_name(tool: &serde_json::Value) -> Option<&str> {
    tool["name"].as_str().or(tool["function"]["name"].as_str())
}
