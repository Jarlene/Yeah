//! Prime Agent protocol v3 on an embedded, persistent JillClimb realm.
//! The protocol peer is trusted (it can select snapshot paths). Guest code
//! has no direct access to the protocol streams or to the local machine.
mod bash;
mod state;
mod wire;

use async_trait::async_trait;
use serde_json::{Value, json};
use std::io;
use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio_util::sync::CancellationToken;
use xai_js_repl::{Callback, Error, Repl};

use bash::Bash;
use state::Files;
use wire::Wire;

pub const PRELUDE: &str = concat!(
    include_str!("prelude.js"),
    "\n",
    include_str!("rlm.js"),
    "\n",
    include_str!("bash.js"),
    "\n",
    include_str!("harness.js"),
    "\n",
    include_str!("factory.js"),
);

/// Local process and filesystem access are opt-in. By default the outer
/// agent decides whether to grant each operation through host_request.
#[derive(Default)]
pub struct Runtime {
    pub allow_bash: bool,
    pub allow_files: bool,
    /// Trusted session directory for harness records and factory runs.
    pub session_dir: Option<std::path::PathBuf>,
}

impl Runtime {
    /// Run an isolated session until shutdown or EOF. Use a new call per client.
    pub async fn serve(
        &self,
        input: impl AsyncBufRead + Unpin,
        output: impl AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let repl = Repl::start(PRELUDE).await.map_err(io::Error::other)?;
        let bash = Bash::default();
        let result = wire::serve(self, repl, &bash, input, output).await;
        bash.shutdown().await;
        result
    }
}

struct Cell<'a> {
    runtime: &'a Runtime,
    wire: &'a Wire,
    bash: &'a Bash,
    files: &'a mut Files,
    id: &'a str,
    output_bytes: usize,
}

impl Cell<'_> {
    async fn dispatch(&mut self, request: Value) -> Result<Value, String> {
        let mut data = request["data"].clone();
        match request["kind"].as_str().unwrap_or_default() {
            "clock" => Ok(json!(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_millis()
            )),
            channel @ ("stdout" | "stderr") => {
                let text = data.as_str().ok_or("expected text")?;
                self.output_bytes += text.len();
                if self.output_bytes > 1024 * 1024 {
                    return Err("cell output limit reached".into());
                }
                let mut rest = text;
                while !rest.is_empty() {
                    let (chunk, tail) = rest.split_at(rest.floor_char_boundary(64 * 1024));
                    self.wire
                        .send(json!({"event":channel, "id":self.id, "text":chunk}))
                        .await?;
                    rest = tail;
                }
                Ok(Value::Null)
            }
            "display" => {
                if !data
                    .as_object()
                    .is_some_and(|map| !map.is_empty() && map.keys().all(|k| !k.is_empty()))
                {
                    return Err("display expects a nonempty MIME object".into());
                }
                self.wire
                    .send(json!({"event":"display", "id":self.id, "data":data}))
                    .await?;
                Ok(Value::Null)
            }
            "host_request" if data.is_object() => {
                if data["type"] == "rlm.end_turn" {
                    data["cell"] = self.id.into();
                }
                if data["type"] == "factory.emit" {
                    data["cwd"] = std::env::current_dir()
                        .map_err(|e| e.to_string())?
                        .to_string_lossy()
                        .into_owned()
                        .into();
                }
                self.wire.host(data).await
            }
            "store" => self
                .wire
                .store
                .lock()
                .unwrap()
                .request(self.runtime.session_dir.as_deref(), &data),
            "mcp_status" => wire::mcp_status(self.wire, &data).await,
            "bash" if self.runtime.allow_bash => tokio::select! {
                biased;
                result = self.bash.request(&data) => result,
                _ = async {
                    self.wire.closed.cancelled().await;
                    // Permit short piped commands to drain after stdin EOF.
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                } => Err("host disconnected".into()),
            },
            "files" if self.runtime.allow_files => self.files.request(&data),
            kind @ ("bash" | "files") if data.is_object() => {
                data["type"] = kind.into();
                wire::unpack(self.wire.host(data).await?)
            }
            _ => Err("invalid kernel request".into()),
        }
    }
}

#[async_trait]
impl Callback for Cell<'_> {
    async fn request(&mut self, request: Value) -> Result<Value, String> {
        // Deliver expected operation errors as catchable JS exceptions.
        Ok(self
            .dispatch(request)
            .await
            .unwrap_or_else(|e| json!({"__kernel_error":e})))
    }
}

async fn execute(
    repl: &mut Repl,
    cell: &mut Cell<'_>,
    req: &Value,
    cancel: CancellationToken,
) -> Result<Value, String> {
    let source = req["code"].as_str().ok_or("expected code string")?;
    let result = repl
        .evaluate_cancellable(source, cell, cancel)
        .await
        .map_err(|e| match e {
            Error::Cancelled => "KeyboardInterrupt".to_string(),
            _ => e.to_string(),
        })?;
    if !result.is_undefined {
        let text = result.value.to_string();
        cell.wire
            .send(json!({"event":"result", "id":cell.id, "text":text}))
            .await?;
    }
    Ok(json!({}))
}
