//! TASK-048 host observation integration: snapshot size and screenshots.

use serde_json::{json, Value};
use std::sync::Mutex;
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::Platform;
use xai_desktop_core::session::RefEntry;
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig};
use xai_desktop_host::rpc::decode_line;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;
use xai_desktop_platform::traits::{
    ActResult, AppInfo, Observation, PlatformBackend, PlatformError, Screenshot, SemanticAction,
    WindowInfo,
};

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cos1967-task048-image-{tag}-{}",
        std::process::id()
    ))
}

struct ThousandRefBackend {
    inner: InMemoryBackend,
    refs: Mutex<Vec<(String, RefEntry)>>,
}

impl ThousandRefBackend {
    fn new() -> Self {
        let refs = (0..1_000)
            .map(|index| {
                (
                    format!("ref-{index}"),
                    RefEntry {
                        element_index: index,
                        role: "button".into(),
                        name: format!("Button {index}"),
                        bounds: [0, 0, 10, 10],
                        states: vec!["enabled".into()],
                        identity_unproven: false,
                    },
                )
            })
            .collect();
        Self {
            inner: InMemoryBackend::new(Platform::Macos),
            refs: Mutex::new(refs),
        }
    }
}

impl PlatformBackend for ThousandRefBackend {
    fn platform(&self) -> Platform {
        Platform::Macos
    }

    fn variant(&self) -> &'static str {
        "thousand-ref-test"
    }

    fn observe(
        &self,
        _app: Option<&str>,
        _window_id: Option<&str>,
    ) -> Result<Observation, PlatformError> {
        Ok(Observation {
            snapshot_id: "snap-thousand".into(),
            refs: self.refs.lock().unwrap().clone(),
            complete: true,
        })
    }

    fn act(&self, action: &SemanticAction) -> Result<ActResult, PlatformError> {
        self.inner.act(action)
    }

    fn screenshot(&self, path: Option<&str>) -> Result<Screenshot, PlatformError> {
        self.inner.screenshot(path)
    }

    fn launch(&self, app: &str) -> Result<AppInfo, PlatformError> {
        self.inner.launch(app)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, PlatformError> {
        self.inner.list_windows()
    }

    fn clipboard_get(&self) -> Result<String, PlatformError> {
        self.inner.clipboard_get()
    }

    fn clipboard_set(&self, value: &str) -> Result<(), PlatformError> {
        self.inner.clipboard_set(value)
    }
}

fn host_with(
    tag: &str,
    backend: Box<dyn PlatformBackend>,
) -> (Host, std::path::PathBuf, String, String) {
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
        backend,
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
    host.handle(&request).unwrap();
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

// IT-010: a 1,000-node snapshot is complete and reports the right ref count.
#[test]
fn it_010_thousand_node_snapshot_is_complete() {
    let (mut host, root, token, nonce) = host_with("it010", Box::new(ThousandRefBackend::new()));
    initialize(&mut host, &token, &nonce);
    let result = invoke(&mut host, 2, "desktop_snapshot", json!({}));
    assert_eq!(result["envelope"]["ok"], true);
    assert_eq!(result["envelope"]["data"]["ref_count"], 1_000);
    assert_eq!(result["envelope"]["data"]["complete"], true);
    let _ = std::fs::remove_dir_all(root);
}

// IT-012: screenshot returns a hash + path when requested, and never repeats
// raw base64 pixels in a second field.
#[test]
fn it_012_screenshot_returns_image_or_path_without_duplicate_base64() {
    let (mut host, root, token, nonce) =
        host_with("it012", Box::new(InMemoryBackend::new(Platform::Macos)));
    initialize(&mut host, &token, &nonce);
    let with_path = invoke(
        &mut host,
        2,
        "desktop_screenshot",
        json!({"path": "/tmp/cos1967-task048.png"}),
    );
    let data = &with_path["envelope"]["data"];
    assert_eq!(data["artifact_path"], "/tmp/cos1967-task048.png");
    assert_eq!(data["png_sha256"].as_str().unwrap().len(), 64);
    assert!(!data["png_sha256"].as_str().unwrap().starts_with("iVBOR"));
    assert!(data.get("base64").is_none());

    let without_path = invoke(&mut host, 3, "desktop_screenshot", json!({}));
    assert_eq!(without_path["envelope"]["ok"], true);
    assert!(without_path["envelope"]["data"]["artifact_path"].is_null());
    let _ = std::fs::remove_dir_all(root);
}
