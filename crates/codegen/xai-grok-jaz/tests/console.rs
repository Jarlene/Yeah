use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{
    Error, Host, Limits, Message, ModelReply, Session, ToolSpec, ValueType, invoke_with_host,
};

struct Script {
    lines: Mutex<std::vec::IntoIter<&'static str>>,
    calls: AtomicUsize,
}

impl Script {
    fn new(lines: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            lines: Mutex::new(lines.into_iter()),
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl Host for Script {
    async fn complete(&self, _: &[Message]) -> Result<String, String> {
        self.lines
            .lock()
            .unwrap()
            .next()
            .map(str::to_owned)
            .ok_or_else(|| "unexpected extra model request".into())
    }
    async fn complete_cell(&self, m: &[Message]) -> Result<ModelReply, String> {
        let line = self.complete(m).await?;
        Ok(if line == "cut" {
            ModelReply::Truncated("finish(999)".into())
        } else {
            ModelReply::Code(line)
        })
    }
    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "subagent".into(),
                description: "delegate to Yeah".into(),
                parameters: json!({"type":"object"}),
            },
            ToolSpec {
                name: "write".into(),
                description: "count effects".into(),
                parameters: json!({"type":"object"}),
            },
        ]
    }
    async fn call_tool(&self, name: &str, _: Value) -> Result<Value, String> {
        assert_eq!(name, "write");
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(json!(true))
    }
}

fn token() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn fenced_scripts_share_the_same_repl_and_history_as_plain_js() {
    let host = Script::new(vec![
        "```javascript\nfinish(n + 1)\n```",
        "```js/javascript\nreturn amount * 2\n```",
    ]);
    let mut session = Session::default();
    session
        .eval("  ``` JS\r\nlet n = 41;\r\n  ```\n", host.clone(), token())
        .await
        .unwrap();
    assert_eq!(
        session
            .prompt("answer", host.clone(), token())
            .await
            .unwrap(),
        42
    );
    let code = session
        .eval(
            "```\n__history__.map(x => x.llm_response)\n```",
            host.clone(),
            token(),
        )
        .await
        .unwrap();
    assert_eq!(code.value, json!(["let n = 41;", "finish(n + 1)"]));
    let result = invoke_with_host(json!({"amount":21}), host, token())
        .await
        .unwrap();
    assert_eq!(result, 42);
}

#[tokio::test]
async fn host_can_end_a_turn_before_the_next_sample() {
    let host = Script::new(vec!["let answer = 42", "finish(answer)"]);
    let mut session = Session::default();
    let stopped = session
        .prompt_capture_with_driver(
            "calculate",
            ValueType::Integer,
            Some("saved"),
            host.clone(),
            token(),
            async |turn| {
                assert_eq!(turn.step().await?, None);
                Err(Error::IterationLimit)
            },
        )
        .await;
    assert!(matches!(stopped, Err(Error::IterationLimit)));
    assert_eq!(host.lines.lock().unwrap().len(), 1);
    assert!(session.last_result().is_none());
    assert!(!session.variables().contains_key("saved"));
    assert_eq!(session.prompt("resume", host, token()).await.unwrap(), 42);
}

#[tokio::test]
async fn native_delegation_is_never_inherited_or_granted_by_name() {
    let host = Script::new(vec![
        "let denied=false; try { subagent({prompt:'hidden'}) } catch(e) { denied=String(e).includes('unavailable') }; finish(denied)",
    ]);
    let mut session = Session::default();
    let child = session
        .eval("invoke('child')", host.clone(), token())
        .await
        .unwrap();
    assert_eq!(child.value, true);
    let denied = session
        .eval("invoke('child', {}, ['subagent'])", host.clone(), token())
        .await;
    assert!(denied.unwrap_err().to_string().contains("unavailable tool"));
    assert_eq!(host.calls.load(Ordering::Relaxed), 0);
    assert!(xai_grok_jaz::validate_data_name("subagent").is_err());
}

#[tokio::test]
async fn four_children_get_input_copies_in_order() {
    let host = Script::new(vec!["values.push(n); finish(values)"; 4]);
    let mut session = Session::default();
    let result = session.eval(
        "const values=[0]; let result=invoke_parallel([1,2,3,4].map(n=>({task:'append',inputs:{n,values}}))); [values,result]",
        host,token(),
    ).await.unwrap();
    assert_eq!(result.value, json!([[0], [[0, 1], [0, 2], [0, 3], [0, 4]]]));
}

#[tokio::test]
async fn sdk_history_is_available_to_a_child_only_on_explicit_request() {
    let host = Script::new(vec![
        "print('ready')",
        "return await ainvoke(jaz.hooks.ReturnType('string'),{task:task,last:__history__[0].repl_output})",
        "return 23",
        "return task+':'+last+':'+__history__.length",
    ]);
    let value = invoke_with_host(json!({"task":"review"}), host, token())
        .await
        .unwrap();
    assert_eq!(value, "review:ready:1");
}

#[tokio::test]
async fn independent_invokes_and_checkpoints_do_not_replay_mutations() {
    let host = Script::new(vec![
        "cut",
        "finish(7)",
        "return await ainvoke({x:n})",
        "return x*6",
        "cut",
    ]);
    let mut s = Session::default();
    s.prompt_capture(
        "seven",
        ValueType::Integer,
        Some("days"),
        host.clone(),
        token(),
    )
    .await
    .unwrap();
    s.snapshot().await.unwrap();
    assert_eq!(
        invoke_with_host(json!({"n":7}), host.clone(), token())
            .await
            .unwrap(),
        42
    );
    assert!(matches!(
        invoke_with_host(json!({}), host.clone(), token()).await,
        Err(Error::Model(_))
    ));
    assert_eq!(s.last_result(), Some(&json!(7)));
    s.eval("days=42; tool('write',{})", host.clone(), token())
        .await
        .unwrap();
    s.restore().await.unwrap();
    s.clear_history();
    let v = s
        .eval("[days,jaz_last,__history__.length]", host.clone(), token())
        .await
        .unwrap();
    assert_eq!(v.value, json!([7, 7, 0]));
    assert_eq!(host.calls.load(Ordering::Relaxed), 1);
    s.clear();
    assert!(s.restore().await.is_err());
}

#[tokio::test]
async fn failed_cell_retains_external_effect_but_not_local_mutation() {
    let host = Script::new(vec![]);
    let mut s = Session::default();
    s.eval("let n=2", host.clone(), token()).await.unwrap();
    let error = s
        .eval("n=3; tool('write',{}); missing()", host.clone(), token())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("write #0 (completed)"), "{error}");
    let r = s
        .eval("[n,!!__history__[1].repl_exception]", host.clone(), token())
        .await
        .unwrap();
    assert_eq!(r.value, json!([2, true]));
    assert_eq!(host.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn cancelled_host_request_invalidates_the_interrupted_realm() {
    struct Blocking(CancellationToken);
    #[async_trait::async_trait]
    impl Host for Blocking {
        async fn complete(&self, _: &[Message]) -> Result<String, String> {
            unreachable!()
        }
        fn tools(&self) -> Vec<ToolSpec> {
            Script::new(vec![]).tools()
        }
        async fn call_tool(&self, _: &str, _: Value) -> Result<Value, String> {
            self.0.cancel();
            std::future::pending().await
        }
    }
    let cancel = token();
    let host = Arc::new(Blocking(cancel.clone()));
    let mut s = Session::default();
    s.eval("let old = 1", host.clone(), token()).await.unwrap();
    s.snapshot().await.unwrap();
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        s.eval("tool('write',{})", host.clone(), cancel),
    )
    .await
    .unwrap();
    assert_eq!(result, Err(Error::Cancelled));
    eprintln!("cancelled in {:?}", started.elapsed());
    assert!(s.restore().await.is_err());
    assert_eq!(
        s.eval("typeof old", host, token()).await.unwrap().value,
        "undefined"
    );
}

#[tokio::test]
async fn bounded_history_preserves_live_variables() {
    let host = Script::new(vec![]);
    let mut s = Session::default();
    let start = std::time::Instant::now();
    for i in 1..=100 {
        let result = s
            .eval(
                if i == 1 {
                    "let count=1; count"
                } else {
                    "++count"
                },
                host.clone(),
                token(),
            )
            .await
            .unwrap();
        assert_eq!(result.value, i);
        if matches!(i, 1 | 10 | 100) {
            let elapsed = start.elapsed();
            let now = std::time::Instant::now();
            s.snapshot().await.unwrap();
            eprintln!("{i} cells: {elapsed:?}; snapshot {:?}", now.elapsed());
        }
    }
    assert_eq!(
        s.eval("__history__.length", host, token())
            .await
            .unwrap()
            .value,
        32
    );
}

#[tokio::test]
async fn narrowed_child_cannot_bypass_the_host() {
    let host = Script::new(vec![
        "finish(JSON.parse(__dispatch(JSON.stringify({op:'tool',name:'write',args:{}}))).ok)",
    ]);
    let mut s = Session::default();
    let v = s
        .eval("invoke('try write',{},[])", host.clone(), token())
        .await
        .unwrap();
    assert_eq!(v.value, false);
    assert_eq!(host.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn rlm_rejects_unread_citations_and_accepts_child_evidence() {
    let host = Script::new(vec![
        "finish({answer:'forged',citations:[0]})",
        "let r=tool('recurse',{task:'read',start:0,end:1}); finish({answer:r.answer,citations:r.citations})",
        "finish({answer:tool('read',{id:0}),citations:[0]})",
    ]);
    let mut s = Session::default();
    let result = s
        .eval("rlm('find','cart 503')", host, token())
        .await
        .unwrap();
    assert_eq!(result.value["evidence"][0]["text"], "cart 503");
}

#[tokio::test]
async fn tool_budget_is_terminal_even_if_guest_catches_exception() {
    let host = Script::new(vec![]);
    let mut s = Session::with_limits(Limits {
        tool_calls: 1,
        ..Default::default()
    });
    let err = s
        .eval(
            "try{tool('write',{});tool('write',{})}catch(e){};finish(1)",
            host.clone(),
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, Error::ToolBudget);
    assert_eq!(host.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn large_input_and_output_are_not_ui_previews() {
    let host = Script::new(vec!["return [rows.length,rows.slice(0,300)]"]);
    let rows: Vec<u32> = (0..20_000).collect();
    let result = invoke_with_host(json!({"rows":rows}), host, token())
        .await
        .unwrap();
    assert_eq!(result[0], 20000);
    assert_eq!(result[1][299], 299);
}

#[tokio::test]
async fn invalid_data_fails_before_sampling() {
    for data in [
        json!({"n":9_007_199_254_740_992u64}),
        json!({"a);print(1)":0}),
        json!({"__dispatch":"untrusted"}),
    ] {
        assert!(matches!(
            invoke_with_host(data, Script::new(vec![]), token()).await,
            Err(Error::Evaluation(_))
        ));
    }
}
