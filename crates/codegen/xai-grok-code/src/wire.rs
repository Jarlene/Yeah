use std::collections::HashMap;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use super::{Bash, Cell, Files, Runtime, execute, state};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use xai_js_repl::Repl;

const FRAME_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_QUEUE: usize = 64;

pub(super) struct Wire {
    pub(super) store: Mutex<state::Store>,
    events: mpsc::Sender<Value>,
    replies: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    pub(super) closed: CancellationToken,
    cells: Mutex<Vec<(String, CancellationToken)>>,
}

impl Wire {
    pub async fn send(&self, event: Value) -> Result<(), String> {
        self.events
            .send(event)
            .await
            .map_err(|_| "protocol closed".into())
    }

    pub async fn host(&self, data: Value) -> Result<Value, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.replies.lock().unwrap().insert(id.clone(), tx);
        // Abandoning an interrupted call must also discard its reply slot.
        struct Pending<'a>(&'a Wire, &'a str);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                self.0.replies.lock().unwrap().remove(self.1);
            }
        }
        let _pending = Pending(self, &id);
        self.send(json!({"event":"host_request","id":id,"data":data}))
            .await?;
        tokio::select! {
            reply = rx => reply.map_err(|_| "host reply dropped".into()),
            _ = self.closed.cancelled() => Err("host disconnected".into()),
        }
    }

    async fn error(&self, id: Option<&str>, name: &str, message: &str) -> Result<(), String> {
        self.send(
            json!({"event":"error","id":id,"ename":name,"evalue":message,"traceback":[message]}),
        )
        .await
    }

    async fn done(&self, id: &str, result: Result<Value, String>) -> Result<(), String> {
        let (status, mut event) = match result {
            Ok(fields) => ("ok", fields),
            Err(reason) => ("error", json!({"reason":reason})),
        };
        event["event"] = "done".into();
        event["id"] = id.into();
        event["status"] = status.into();
        self.send(event).await
    }
}

pub(super) fn unpack(reply: Value) -> Result<Value, String> {
    if reply["status"] == "ok" {
        Ok(reply["result"].clone())
    } else {
        Err(reply["error"]["message"]
            .as_str()
            .or_else(|| reply["error"].as_str())
            .or_else(|| reply["message"].as_str())
            .unwrap_or("host request failed")
            .into())
    }
}

pub(super) async fn mcp_status(wire: &Wire, req: &Value) -> Result<Value, String> {
    let servers = req["servers"]
        .as_array()
        .filter(|s| s.len() <= 128 && s.iter().all(Value::is_string))
        .ok_or("expected up to 128 server names")?;
    let timeout = match req.get("timeout_ms") {
        None => Duration::from_secs(10),
        Some(n) => Duration::from_secs_f64(
            n.as_f64()
                .filter(|v| *v > 0.0)
                .ok_or("timeout_ms must be positive")?
                .clamp(1.0, 300_000.0)
                / 1000.0,
        ),
    };
    let connections = futures::future::join_all(servers.iter().map(|server| async move {
        let data = json!({"type":"mcp.list_tools","server":server});
        let result = tokio::time::timeout(timeout, wire.host(data))
            .await
            .unwrap_or_else(|_| Err("MCP discovery timed out".into()))
            .and_then(unpack);
        match result {
            Ok(result) => {
                let Some(list) = result.get("tools").unwrap_or(&result).as_array() else {
                    return json!({"server":server,"tools":null,"error":"invalid tool list"});
                };
                let tools: Vec<_> = list.iter().map(|t| {
                    json!({"name":t["name"], "description":t["description"].as_str().unwrap_or("")})
                }).collect();
                json!({"server":server,"tools":tools,"error":null})
            }
            Err(e) => json!({"server":server,"tools":null,"error":e}),
        }
    }))
    .await;
    Ok(json!({"connections":connections}))
}

// A fresh realm prevents a guest from replacing a factory method invoked
// by the protocol peer. Only read-only views can run beside a cell.
async fn factory_activity(
    runtime: &Runtime,
    wire: &Wire,
    bash: &Bash,
    data: &Value,
) -> Result<Value, String> {
    let mut repl = Repl::start(super::PRELUDE)
        .await
        .map_err(|e| e.to_string())?;
    let mut files = Files::default();
    let mut cell = Cell {
        runtime,
        wire,
        bash,
        files: &mut files,
        id: data["id"].as_str().unwrap(),
        output_bytes: 0,
    };
    let source = format!(
        "__factoryActivity(JSON.parse({}))",
        Value::String(data.to_string())
    );
    let result = repl
        .evaluate(&source, &mut cell)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({"result":result.value}))
}

struct Request {
    data: Value,
    cancel: CancellationToken,
}

async fn read(
    wire: &Wire,
    bash: &Bash,
    mut input: impl AsyncBufRead + Unpin,
    queue: mpsc::Sender<Request>,
    activity: mpsc::Sender<Value>,
) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = (&mut input)
            .take(FRAME_LIMIT + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| e.to_string())?;
        if size == 0 {
            return Ok(None);
        }
        if size as u64 > FRAME_LIMIT {
            while !line.ends_with(b"\n") {
                line.clear();
                if (&mut input)
                    .take(65536)
                    .read_until(b'\n', &mut line)
                    .await
                    .map_err(|e| e.to_string())?
                    == 0
                {
                    break;
                }
            }
            wire.error(None, "ProtocolError", "request too large")
                .await?;
            continue;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(data) = serde_json::from_slice::<Value>(&line) else {
            wire.error(None, "ProtocolError", "invalid JSON").await?;
            continue;
        };
        let id = data["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512);
        let kind = data["type"].as_str().unwrap_or_default();
        if id.is_none() && !(matches!(kind, "interrupt" | "shutdown") && data["id"].is_null()) {
            wire.error(None, "ProtocolError", "invalid or missing request id")
                .await?;
            continue;
        }
        let valid = match kind {
            "execute" => data["code"].is_string(),
            "host_reply" => data["data"].is_object(),
            "snapshot" => {
                data["path"].is_string()
                    && data["manifest_path"].is_string()
                    && data.get("prune_oversized").is_none_or(Value::is_boolean)
            }
            "restore" => data["path"].is_string(),
            "bash_activity" => match data["action"].as_str() {
                Some("list") => true,
                Some("tail" | "kill") => data["activityId"].is_string(),
                _ => false,
            },
            "factory_activity" => {
                matches!(
                    data["action"].as_str(),
                    Some(
                        "graph"
                            | "peek"
                            | "status"
                            | "watch"
                            | "run"
                            | "stop"
                            | "resume"
                            | "library"
                            | "node"
                    )
                ) && ["runId", "specId"]
                    .iter()
                    .all(|k| data[*k].is_null() || data[*k].is_string())
                    && data
                        .get("timeoutMs")
                        .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 60000))
            }
            _ => true,
        };
        if !valid {
            wire.error(None, "ProtocolError", &format!("invalid {kind} request"))
                .await?;
            continue;
        }
        match kind {
            "shutdown" => return Ok(id.map(str::to_owned)),
            "host_reply" => {
                if let Some(tx) = wire.replies.lock().unwrap().remove(id.unwrap()) {
                    let _ = tx.send(data["data"].clone());
                }
            }
            "interrupt" => {
                if let Some((_, cancel)) = wire
                    .cells
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(name, _)| id.is_none_or(|i| i == name))
                {
                    cancel.cancel();
                }
            }
            "bash_activity" => wire.done(id.unwrap(), bash.activity(&data).await).await?,
            "mcp_status" | "factory_activity"
                if kind == "mcp_status"
                    || matches!(
                        data["action"].as_str(),
                        Some("graph" | "peek" | "library" | "node")
                    ) =>
            {
                if let Ok(slot) = activity.try_reserve() {
                    slot.send(data);
                } else {
                    wire.done(id.unwrap(), Err("activity queue is full".into()))
                        .await?;
                }
            }
            "execute" | "snapshot" | "restore" | "list_names" | "factory_activity" => {
                let id = id.unwrap();
                let Ok(slot) = queue.try_reserve() else {
                    wire.done(id, Err("request queue is full".into())).await?;
                    continue;
                };
                let cancel = CancellationToken::new();
                if kind == "execute" {
                    if wire
                        .cells
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(other, _)| other == id)
                    {
                        wire.error(None, "ProtocolError", "duplicate in-flight cell id")
                            .await?;
                        continue;
                    }
                    wire.cells.lock().unwrap().push((id.into(), cancel.clone()));
                }
                slot.send(Request { data, cancel });
            }
            _ => {
                wire.error(None, "ProtocolError", "unknown request type")
                    .await?
            }
        }
    }
}

async fn run(
    runtime: &Runtime,
    mut repl: Repl,
    bash: &Bash,
    wire: &Wire,
    mut queue: mpsc::Receiver<Request>,
) -> Result<(), String> {
    let mut files = Files::default();
    while let Some(Request { data, cancel }) = queue.recv().await {
        let id = data["id"].as_str().unwrap();
        let result = match data["type"].as_str().unwrap() {
            "execute" => {
                let mut cell = Cell {
                    runtime,
                    wire,
                    bash,
                    files: &mut files,
                    id,
                    output_bytes: 0,
                };
                let result = execute(&mut repl, &mut cell, &data, cancel).await;
                wire.cells.lock().unwrap().remove(0);
                if let Err(e) = &result {
                    let name = if e == "KeyboardInterrupt" {
                        "KeyboardInterrupt"
                    } else {
                        "JavaScriptError"
                    };
                    wire.error(Some(id), name, e).await?;
                }
                result
            }
            "list_names" => Ok(json!({"names":state::names(&repl)})),
            "snapshot" => state::save(&mut repl, &data).await,
            "restore" => state::restore(&mut repl, &data).await,
            "factory_activity" => factory_activity(runtime, wire, bash, &data).await,
            _ => unreachable!(),
        };
        wire.done(id, result).await?;
    }
    Ok(())
}

pub(super) async fn serve(
    runtime: &Runtime,
    repl: Repl,
    bash: &Bash,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let (events, mut frames) = mpsc::channel::<Value>(16);
    let session = async move {
        let wire = Wire {
            store: Mutex::default(),
            events,
            replies: Mutex::default(),
            cells: Mutex::default(),
            closed: CancellationToken::new(),
        };
        wire.send(json!({"event":"ready","protocol":3,"javascript":"JillClimb"}))
            .await?;
        let (tx, rx) = mpsc::channel(MAX_QUEUE);
        let (activity, mut queries) = mpsc::channel::<Value>(8);
        let views = async {
            while let Some(data) = queries.recv().await {
                let result = if data["type"] == "mcp_status" {
                    mcp_status(&wire, &data).await
                } else {
                    factory_activity(runtime, &wire, bash, &data).await
                };
                wire.done(data["id"].as_str().unwrap(), result).await?;
            }
            Ok::<_, String>(())
        };
        let reader = async {
            let end = read(&wire, bash, input, tx, activity).await;
            wire.closed.cancel();
            end
        };
        let (shutdown, (), ()) =
            tokio::try_join!(reader, run(runtime, repl, bash, &wire, rx), views)?;
        if let Some(id) = shutdown {
            wire.done(&id, Ok(json!({}))).await?;
        }
        Ok::<_, String>(())
    };
    let writer = async {
        while let Some(frame) = frames.recv().await {
            let mut line = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
            line.push(b'\n');
            output.write_all(&line).await.map_err(|e| e.to_string())?;
            output.flush().await.map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(())
    };
    tokio::try_join!(session, writer).map_err(io::Error::other)?;
    Ok(())
}
