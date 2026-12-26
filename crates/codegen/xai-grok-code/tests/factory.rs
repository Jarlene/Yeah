use async_trait::async_trait;
use serde_json::{Value, json};
use xai_grok_code::PRELUDE;
use xai_js_repl::{Callback, Repl};

#[derive(Default)]
struct Host {
    store: Value,
    started: Vec<String>,
    killed: Vec<String>,
    fail: bool,
}

#[async_trait]
impl Callback for Host {
    async fn request(&mut self, request: Value) -> Result<Value, String> {
        let data = &request["data"];
        if request["kind"] == "clock" {
            return Ok(json!(12345));
        }
        if request["kind"] == "store" {
            let key = data["key"].as_str().unwrap();
            if let Some(value) = data.get("value") {
                self.store[key] = value.clone();
            }
            return Ok(self.store[key].clone());
        }
        let result = match data["type"].as_str().unwrap() {
            "factory.validate" => json!({"errors":[],"max_transitions":100}),
            "factory.compile" => json!({"spec":{"nodes":[
                {"id":"review","depends_on":["draft"],"subagent":{"prompt":"check"}},
                {"id":"draft","subagent":{"prompt":"write"}}
            ]}}),
            "rlm.run" => {
                self.started.push(data["prompt"].as_str().unwrap().into());
                json!({"rlm_child_id":format!("c{}",self.started.len()),"name":data["kwargs"]["name"],
                    "session_dir":"/tmp/child","model":"test"})
            }
            "rlm.collect" => json!({"results":[{"rlm_child_id":data["targets"][0],
                "status":if self.fail {"error"} else {"done"}, "settled":true}]}),
            "rlm.delete_subagent" => {
                self.killed.push(data["target"].as_str().unwrap().into());
                json!({"subagent":{"rlm_child_id":data["target"],"session_name":"name",
                    "session_dir":"/tmp/child","status":"cancelled"}})
            }
            other => panic!("unexpected host request {other}"),
        };
        Ok(json!({"status":"ok","result":result}))
    }
}

impl Host {
    async fn eval(&mut self, source: &str) -> Value {
        // Each call starts a fresh realm to exercise resumption from host storage.
        Repl::start(PRELUDE)
            .await
            .unwrap()
            .evaluate(source, self)
            .await
            .unwrap()
            .value
    }
}

#[tokio::test]
async fn dependency_order_failure_and_recovery_survive_restarts() {
    let mut host = Host::default();
    let run = host.eval("rlm.factory.run('draft-review')").await;
    assert_eq!(run["started"], json!(["draft"]));
    assert_eq!(run["pending"], json!(["review"]));
    host.fail = true;
    let paused = host.eval("rlm.factory.status('run-1')").await;
    assert_eq!(paused["state"], "paused");
    assert_eq!(host.started, ["write"]);
    host.fail = false;
    host.eval("rlm.factory.resume('run-1')").await;
    let poll = host.eval("rlm.factory.watch('run-1', 1)").await;
    assert_eq!(poll["changed"], true);
    assert_eq!(poll["active_nodes"], json!(["review"]));
    assert_eq!(host.started, ["write", "write", "check"]);
    assert_eq!(host.eval("rlm.factory.status('run-1').state").await, "done");
}

#[tokio::test]
async fn stored_dags_reject_cycles_and_cancel_live_children_only() {
    let mut host = Host::default();
    host.eval(
        r#"
        rlm.harness.create_subagent("Author","write");
        rlm.harness.create_factory("cycle","", {dag:{nodes:[
            {id:"x",subagent:"author",depends_on:["x"]}
        ]}});
        rlm.harness.create_factory("work","", {dag:{run:{max_parallel:1},nodes:[
            {id:"x",subagent:"author"},{id:"y",subagent:"author"}
        ]}}); true
    "#,
    )
    .await;
    let mut repl = Repl::start(PRELUDE).await.unwrap();
    let err = repl
        .evaluate("rlm.factory.run('cycle')", &mut host)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cycle"), "{err}");
    assert!(host.started.is_empty());
    let run = host.eval("rlm.factory.run('work')").await;
    assert_eq!(run["started"], json!(["x"]));
    host.eval("rlm.factory.stop('run-1')").await;
    assert_eq!(host.killed, ["c1"]);
    assert_eq!(
        host.eval("rlm.factory.graph('run-1').state").await,
        "stopped"
    );
}
