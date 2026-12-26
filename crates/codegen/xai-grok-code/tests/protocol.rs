use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::time::timeout;
use xai_grok_code::Runtime;

struct Client {
    events: Lines<BufReader<ReadHalf<DuplexStream>>>,
    input: WriteHalf<DuplexStream>,
}

impl Client {
    async fn start(runtime: Runtime) -> Self {
        let (server, client) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(server);
        tokio::spawn(async move { runtime.serve(BufReader::new(read), write).await.unwrap() });
        let (read, input) = tokio::io::split(client);
        let mut client = Self {
            events: BufReader::new(read).lines(),
            input,
        };
        let ready = client.event("ready").await;
        assert_eq!(ready["protocol"], 3);
        assert_eq!(ready["javascript"], "JillClimb");
        client
    }

    async fn send(&mut self, data: Value) {
        self.input
            .write_all(format!("{data}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn event(&mut self, kind: &str) -> Value {
        let line = timeout(Duration::from_secs(10), self.events.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["event"], kind, "{event}");
        event
    }

    async fn done(&mut self, id: &str, status: &str) -> Value {
        let event = self.event("done").await;
        assert_eq!(event["id"], id);
        assert_eq!(event["status"], status, "{event}");
        event
    }

    async fn eval(&mut self, code: &str) -> Value {
        self.send(json!({"type":"execute","id":"eval","code":code}))
            .await;
        let result = self.event("result").await;
        self.done("eval", "ok").await;
        serde_json::from_str(result["text"].as_str().unwrap()).unwrap()
    }

    async fn shutdown(mut self) {
        self.send(json!({"type":"shutdown","id":"end"})).await;
        self.done("end", "ok").await;
        assert!(
            timeout(Duration::from_secs(3), self.events.next_line())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn frames_are_ordered_and_guest_failures_roll_back() {
    let mut c = Client::start(Runtime::default()).await;
    c.input.write_all(b"invalid\n").await.unwrap();
    assert_eq!(c.event("error").await["ename"], "ProtocolError");
    c.send(json!({"type":"execute","id":"one","code":r#"
        let x=6; console.log("你好"); console.error("problem");
        emit({"text/plain": "text"}); x*7
    "#}))
        .await;
    assert_eq!(c.event("stdout").await["text"], "你好\n");
    assert_eq!(c.event("stderr").await["text"], "problem\n");
    assert_eq!(c.event("display").await["data"]["text/plain"], "text");
    assert_eq!(c.event("result").await["text"], "42");
    c.done("one", "ok").await;
    c.send(json!({"type":"execute","id":"bad","code":"x=2; throw Error('failed')"}))
        .await;
    assert!(
        c.event("error").await["evalue"]
            .as_str()
            .unwrap()
            .contains("failed")
    );
    c.done("bad", "error").await;
    assert_eq!(c.eval("x+_").await, 48);
    c.send(json!({"type":"list_names","id":"names"})).await;
    assert_eq!(c.done("names", "ok").await["names"], json!(["x"]));
    c.shutdown().await;
}

#[tokio::test]
async fn host_replies_and_interrupts_bypass_queued_cells() {
    let mut c = Client::start(Runtime::default()).await;
    c.send(json!({"type":"execute","id":"a","code":"let x=1; rlm.end_turn()"}))
        .await;
    let a = c.event("host_request").await;
    assert_eq!(a["data"], json!({"type":"rlm.end_turn","cell":"a"}));
    c.send(json!({"type":"execute","id":"b","code":"x=2; bash('exit 1')"}))
        .await;
    c.send(
        json!({"type":"host_reply","id":a["id"],"data":{"status":"ok","result":{"accepted":true}}}),
    )
    .await;
    assert_eq!(c.event("result").await["text"], r#"{"accepted":true}"#);
    c.done("a", "ok").await;
    let b = c.event("host_request").await;
    assert_eq!(b["data"]["type"], "bash");
    c.send(json!({"type":"bash_activity","id":"jobs","action":"list"}))
        .await;
    assert_eq!(c.done("jobs", "ok").await["activities"], json!([]));
    c.send(json!({"type":"factory_activity","id":"overview","action":"peek"}))
        .await;
    assert_eq!(c.done("overview", "ok").await["result"]["runs"], json!([]));
    c.send(json!({"type":"mcp_status","id":"m","servers":["one","two"]}))
        .await;
    let first = c.event("host_request").await;
    let second = c.event("host_request").await;
    c.send(
        json!({"type":"host_reply","id":second["id"],"data":{"status":"error","error":"offline"}}),
    )
    .await;
    c.send(json!({"type":"host_reply","id":first["id"],"data":{"status":"ok","result":{"tools":[{"name":"read"}]}}})).await;
    let m = c.done("m", "ok").await;
    assert_eq!(m["connections"][0]["tools"][0]["name"], "read");
    assert_eq!(m["connections"][1]["error"], "offline");
    c.send(json!({"type":"interrupt","id":"b"})).await;
    assert_eq!(c.event("error").await["ename"], "KeyboardInterrupt");
    c.done("b", "error").await;
    c.send(json!({"type":"host_reply","id":b["id"],"data":{"status":"ok"}}))
        .await;
    assert_eq!(c.eval("x").await, 1);
    c.shutdown().await;
}

#[tokio::test]
async fn interrupt_a_running_script_and_a_queued_cell() {
    let mut c = Client::start(Runtime::default()).await;
    assert_eq!(c.eval("let count = 1; count").await, 1);
    c.send(
        json!({"type":"execute","id":"loop","code":"console.log('started'); while(true) count++"}),
    )
    .await;
    c.event("stdout").await;
    c.send(json!({"type":"execute","id":"next","code":"count=100"}))
        .await;
    c.send(json!({"type":"interrupt","id":"next"})).await;
    c.send(json!({"type":"interrupt","id":"loop"})).await;
    for id in ["loop", "next"] {
        assert_eq!(c.event("error").await["ename"], "KeyboardInterrupt");
        c.done(id, "error").await;
    }
    assert_eq!(c.eval("count").await, 1);
    c.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn local_bash_jobs_survive_between_cells() {
    let mut c = Client::start(Runtime {
        allow_bash: true,
        ..Default::default()
    })
    .await;
    let id = c.eval("const job = bash('printf hello'); job.id").await;
    assert_eq!(c.eval("job.wait().output").await, "hello");
    c.send(json!({"type":"bash_activity","id":"tail","action":"tail","activityId":id}))
        .await;
    assert_eq!(c.done("tail", "ok").await["tail"], "hello");
    c.shutdown().await;
}

#[tokio::test]
async fn portable_snapshots_and_harness_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = || Runtime {
        session_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let mut c = Client::start(runtime()).await;
    let path = dir.path().join("state.json");
    let manifest = dir.path().join("manifest.json");
    assert_eq!(c.eval("const data = {items:[42]}; let f=()=>1; rlm.harness.create_memory('Plan','inspect').version").await,1);
    c.send(json!({"type":"snapshot","id":"save","path":path,"manifest_path":manifest}))
        .await;
    let saved = c.done("save", "ok").await;
    assert_eq!(saved["saved"], json!(["data"]));
    assert_eq!(saved["skipped"][0]["name"], "f");
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        saved["bytes"].as_u64().unwrap()
    );
    c.shutdown().await;
    let mut c = Client::start(runtime()).await;
    c.send(json!({"type":"restore","id":"load","path":path}))
        .await;
    assert_eq!(c.done("load", "ok").await["restored"], json!(["data"]));
    assert_eq!(
        c.eval("[data.items[0],rlm.harness.get('memory','plan').content]")
            .await,
        json!([42, "inspect"])
    );
    std::fs::write(&path, b"broken").unwrap();
    c.send(json!({"type":"restore","id":"broken","path":path}))
        .await;
    c.done("broken", "error").await;
    assert_eq!(c.eval("data.items[0]").await, 42);
    c.shutdown().await;
}

#[tokio::test]
async fn guarded_files_require_a_current_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example");
    let path = json!(file);
    std::fs::write(&file, "original").unwrap();
    let mut c = Client::start(Runtime {
        allow_files: true,
        ..Default::default()
    })
    .await;
    let write = format!("try {{ files.write({path}, 'bad') }} catch(e) {{ e.message }}");
    assert!(c.eval(&write).await.as_str().unwrap().contains("read"));
    assert_eq!(c.eval(&format!("files.read({path})")).await, "original");
    std::fs::write(&file, "external change").unwrap();
    assert!(
        c.eval(&write)
            .await
            .as_str()
            .unwrap()
            .contains("externally")
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "external change");
    assert_eq!(
        c.eval(&format!(
            "files.read({path}); files.edit({path},'external','local').bytes"
        ))
        .await,
        12
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "local change");
    c.shutdown().await;
}
