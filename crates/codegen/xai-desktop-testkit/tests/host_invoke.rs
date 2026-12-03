//! TASK-048 host invoke integration: semantic actions, sandbox and policy.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};
use xai_desktop_core::policy::{AllowAll, PolicyContext, PolicyDecision, ToolPolicy};
use xai_desktop_core::registry::{ListContext, Platform, Registry, ToolSpec};
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig, SandboxOutput, SandboxRunner};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task048-invoke-{tag}-{}",
        std::process::id()
    ))
}

fn host(tag: &str) -> (Host, std::path::PathBuf, String, String) {
    let root = temp_root(tag);
    let _ = std::fs::remove_dir_all(&root);
    let state = HostState::open(&root).unwrap();
    let token = "task048-token".to_owned();
    let nonce = "task048-nonce".to_owned();
    let config = HostConfig {
        platform: Platform::Macos,
        token: token.clone(),
        nonce: nonce.clone(),
        max_concurrency: 8,
    };
    let host = Host::new(
        config,
        state,
        Box::new(InMemoryBackend::new(Platform::Macos)),
        Box::new(AllowAll),
        Box::new(AllowApprovals),
    );
    (host, root, token, nonce)
}

fn initialize(host: &mut Host, token: &str, nonce: &str) {
    let request = decode_line(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"{nonce}","token":"{token}"}}}}"#
    ))
    .unwrap();
    let response = host.handle(&request).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
}

fn invoke(host: &mut Host, id: u64, tool: &str, args: Value) -> Value {
    let request = decode_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "invoke",
            "params": {"request_id": format!("req-{id}"), "tool": tool, "args": args},
        }))
        .unwrap(),
    )
    .unwrap();
    host.handle(&request)
        .unwrap()
        .result
        .expect("invoke result")
}

// IT-020: twelve headless semantic action classes all return structured results.
#[test]
fn it_020_twelve_semantic_actions_succeed_with_structure() {
    let (mut host, root, token, nonce) = host("it020");
    initialize(&mut host, &token, &nonce);
    let snapshot = invoke(
        &mut host,
        2,
        "desktop_snapshot",
        json!({"app": "TextEdit", "window_id": "win-1"}),
    );
    assert_eq!(snapshot["envelope"]["ok"], true);

    let actions: [(&str, Value); 12] = [
        ("desktop_click", json!({"ref": "ref-save"})),
        ("desktop_double_click", json!({"ref": "ref-save"})),
        ("desktop_triple_click", json!({"ref": "ref-save"})),
        ("desktop_right_click", json!({"ref": "ref-save"})),
        ("desktop_type", json!({"text": "hello"})),
        (
            "desktop_set_value",
            json!({"ref": "ref-title", "value": "hello"}),
        ),
        ("desktop_clear", json!({"ref": "ref-title"})),
        ("desktop_focus", json!({"ref": "ref-title"})),
        (
            "desktop_select",
            json!({"ref": "ref-title", "value": "hello"}),
        ),
        ("desktop_toggle", json!({"ref": "ref-save"})),
        ("desktop_scroll", json!({"ref": "ref-save", "dy": 3})),
        ("desktop_press", json!({"key": "return"})),
    ];
    for (offset, (tool, args)) in actions.iter().enumerate() {
        let result = invoke(&mut host, 10 + offset as u64, tool, args.clone());
        let envelope = &result["envelope"];
        assert_eq!(envelope["ok"], true, "{tool}: {envelope}");
        assert_eq!(envelope["data"]["delivered"], true, "{tool}");
        assert_eq!(envelope["data"]["verified"], true, "{tool}");
        assert!(envelope["data"]["evidence"].is_string(), "{tool}");
    }
    let _ = std::fs::remove_dir_all(root);
}

struct ProcessSandbox;

impl SandboxRunner for ProcessSandbox {
    fn exec(
        &self,
        _sandbox_id: &str,
        argv: &[String],
        cwd: Option<&str>,
        stdin: Option<&str>,
    ) -> Result<SandboxOutput, xai_desktop_core::error::DesktopError> {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, _group) = xai_tty_utils::global_process_scope()
            .spawn_std(command)
            .map_err(|err| {
                xai_desktop_core::error::DesktopError::new(
                    xai_desktop_core::error::DesktopErrorCode::Internal,
                    format!("spawn sandbox process: {err}"),
                )
            })?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input.as_bytes()).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        Ok(SandboxOutput {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            exit_code: output.status.code().unwrap_or(-1),
            is_error: !output.status.success(),
        })
    }
}

fn host_with_sandbox(tag: &str) -> (Host, std::path::PathBuf, String, String) {
    let (host, root, token, nonce) = host(tag);
    (
        host.with_sandbox(Box::new(ProcessSandbox)),
        root,
        token,
        nonce,
    )
}

// IT-060: stdout is passed through verbatim, exit 7 maps to isError:true and
// the host never falls back to executing the command itself.
#[test]
fn it_060_sandbox_stdout_and_exit_seven_are_verbatim() {
    let (mut sandboxed, root, token, nonce) = host_with_sandbox("it060");
    initialize(&mut sandboxed, &token, &nonce);
    let echoed = invoke(
        &mut sandboxed,
        2,
        "desktop_sandbox_exec",
        json!({"sandbox_id": "test", "argv": ["/bin/echo", "cos1967"]}),
    );
    assert_eq!(echoed["envelope"]["ok"], true);
    assert_eq!(echoed["envelope"]["data"]["stdout"], "cos1967\n");
    assert_eq!(echoed["envelope"]["data"]["exit_code"], 0);
    assert_eq!(echoed["envelope"]["data"]["isError"], false);

    let failed = invoke(
        &mut sandboxed,
        3,
        "desktop_sandbox_exec",
        json!({"sandbox_id": "test", "argv": ["/bin/sh", "-c", "exit 7"]}),
    );
    assert_eq!(failed["envelope"]["ok"], true);
    assert_eq!(failed["envelope"]["data"]["exit_code"], 7);
    assert_eq!(failed["envelope"]["data"]["isError"], true);
    let _ = std::fs::remove_dir_all(root);

    let (mut unconfigured, root2, token2, nonce2) = host("it060-fallback");
    initialize(&mut unconfigured, &token2, &nonce2);
    let refused = invoke(
        &mut unconfigured,
        4,
        "desktop_sandbox_exec",
        json!({"sandbox_id": "test", "argv": ["/bin/echo", "must-not-run"]}),
    );
    assert_eq!(refused["envelope"]["ok"], false);
    assert_eq!(refused["envelope"]["error"]["code"], "ACTION_NOT_SUPPORTED");
    let _ = std::fs::remove_dir_all(root2);
}

struct DenyClick;

impl ToolPolicy for DenyClick {
    fn decide(&self, spec: &ToolSpec, _ctx: &PolicyContext) -> PolicyDecision {
        if spec.name == "desktop_click" {
            PolicyDecision::Deny(xai_desktop_core::policy::PolicyReason::UserDenied)
        } else {
            PolicyDecision::Allow
        }
    }
}

// IT-070: a denied tool is absent from the list; the rest stay visible.
#[test]
fn it_070_policy_denied_tool_is_hidden_from_the_list() {
    let ctx = ListContext::new(Platform::Macos);
    let listed = xai_desktop_core::registry::listed(&ctx, &DenyClick);
    assert!(!listed.iter().any(|spec| spec.name == "desktop_click"));
    assert!(listed.iter().any(|spec| spec.name == "desktop_snapshot"));
    assert!(!listed.is_empty());
    assert!(Registry::get("desktop_click").is_some());
}
