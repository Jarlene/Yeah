use async_trait::async_trait;
use serde_json::{Value, json};
use xai_grok_code::PRELUDE;
use xai_js_repl::{Callback, Repl};

#[derive(Default)]
struct Host {
    requests: Vec<Value>,
    displays: Vec<Value>,
}

#[async_trait]
impl Callback for Host {
    async fn request(&mut self, request: Value) -> Result<Value, String> {
        let data = &request["data"];
        if request["kind"] == "display" {
            self.displays.push(data.clone());
            return Ok(Value::Null);
        }
        assert_eq!(request["kind"], "host_request");
        self.requests.push(data.clone());
        let result = match data["type"].as_str().unwrap() {
            "rlm.run" => json!({
                "rlm_child_id": "c1", "name": data["kwargs"]["name"],
                "session_dir": "/sessions/c1", "model": "test"
            }),
            "rlm.collect" => json!({"results": [{
                "rlm_child_id": "c1", "status": "done", "settled": true,
                "answer_text": "done", "tool_use_count": 4
            }]}),
            "rlm.board.claim" => json!({"claimed": true}),
            "agent_observe.session_messages" => json!({
                "agent": "c1", "total": 3, "messages": [
                    {"id": "m", "index": 2, "message": {
                        "role": "assistant", "timestamp": "1970-01-01T00:00:01Z",
                        "content": [{"type":"thinking"}, {"type":"text", "text":"hi"}]
                    }}
                ]
            }),
            "rlm.inbox.read" => json!({"messages": [{
                "id":"i", "class":"notice", "arrivedAtMs":12, "text":"ping", "meta":{}
            }]}),
            "rlm.progress.note" => json!({"accepted": "bad flag"}),
            other => panic!("unexpected request {other}"),
        };
        Ok(json!({"status": "ok", "result": result}))
    }
}

#[tokio::test]
async fn spawn_collect_and_board_keep_host_field_names() {
    let mut repl = Repl::start(PRELUDE).await.unwrap();
    let mut host = Host::default();
    let value = repl
        .evaluate(
            r#"const child = rlm.spawn("inspect", {name:"review", subagent_effort:"low"});
           const result = rlm.collect(child, {timeout_ms:50, wait_any:true})[0];
           const lease = rlm.board.claim("job", {ttl_s:1.25});
           [result.answer_text, result.tool_uses, lease.claimed]"#,
            &mut host,
        )
        .await
        .unwrap()
        .value;
    assert_eq!(value, json!(["done", 4, true]));
    assert_eq!(
        host.requests,
        vec![
            json!({"type":"rlm.run","prompt":"inspect","kwargs":{"name":"review","subagentEffort":"low"}}),
            json!({"type":"rlm.collect","targets":["c1"],"timeout_ms":50,"wait_any":true}),
            json!({"type":"rlm.board.claim","key":"job","ttl_ms":1250,"note":""}),
        ]
    );
}

#[tokio::test]
async fn transcript_and_inbox_emit_the_original_wire_records() {
    let mut repl = Repl::start(PRELUDE).await.unwrap();
    let mut host = Host::default();
    let value = repl
        .evaluate(
            r#"const row = rlm.session.messages({agent:"c1", role:"assistant"})[0];
           const msg = rlm.inbox.read({since_ms:10, inbox_class:"notice"})[0];
           [row.text, row.timestamp, msg.inbox_class, msg.arrived_at_ms]"#,
            &mut host,
        )
        .await
        .unwrap()
        .value;
    assert_eq!(value, json!(["hi", 1000, "notice", 12]));
    assert_eq!(
        host.requests,
        vec![
            json!({"type":"agent_observe.session_messages","target":"c1","roles":["assistant"],"start":-10,"limit":10}),
            json!({"type":"rlm.inbox.read","sinceMs":10,"class":"notice"}),
        ]
    );
    assert_eq!(
        host.displays,
        vec![
            json!({"application/vnd.prime-agent.transcript-read+json": {
                "returned":1,"first":2,"total":3,"roles":["assistant"],"agent":"c1"
            }}),
            json!({"application/vnd.prime-agent.inbox-message+json": {
                "id":"i","class":"notice","arrivedAtMs":12,"text":"ping","meta":{}
            }}),
        ]
    );
}

#[tokio::test]
async fn bad_inputs_fail_before_dispatch_and_malformed_replies_fail_the_cell() {
    let mut repl = Repl::start(PRELUDE).await.unwrap();
    let mut host = Host::default();
    for source in [
        r#"rlm.spawn_many([{name:"a",prompt:"1"},{name:" a ",prompt:"2"}])"#,
        r#"rlm.inbox.read({since_ms:true})"#,
        r#"rlm.board.read(null,{limit:501})"#,
        r#"rlm.collect(null,{timeout_ms:-1})"#,
    ] {
        assert!(repl.evaluate(source, &mut host).await.is_err());
    }
    assert!(host.requests.is_empty());
    assert!(
        repl.evaluate("rlm.progress_note(' work ')", &mut host)
            .await
            .is_err()
    );
    assert_eq!(
        host.requests,
        vec![json!({"type":"rlm.progress.note","message":"work"})]
    );
}
