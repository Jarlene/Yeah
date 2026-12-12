use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;

use super::*;

#[derive(Default)]
struct MockHost {
    code: Mutex<VecDeque<&'static str>>,
    messages: Mutex<Vec<Vec<Message>>>,
    tools_called: Mutex<Vec<(String, Value)>>,
    events: Mutex<Vec<Event>>,
}

impl MockHost {
    fn new(code: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
        Arc::new(Self {
            code: Mutex::new(code.into_iter().collect()),
            ..Self::default()
        })
    }
}

#[async_trait]
impl Host for MockHost {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        self.messages.lock().unwrap().push(messages.to_vec());
        self.code
            .lock()
            .unwrap()
            .pop_front()
            .map(String::from)
            .ok_or_else(|| "mock response queue is empty".into())
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "example".into(),
            description: "Return the supplied value".into(),
            parameters: json!({"type": "object"}),
        }]
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        self.tools_called
            .lock()
            .unwrap()
            .push((name.into(), arguments.clone()));
        Ok(arguments)
    }

    fn event(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
}

#[tokio::test]
async fn observes_intermediate_code_and_shares_scope_and_history_with_local_code() {
    let host = MockHost::new([
        "let base = 40; print(base);",
        "finish(base + 2);",
        "finish(base + 3);",
    ]);
    let mut session = Session::default();
    assert_eq!(
        session
            .prompt("Make a value", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42,
    );
    assert_eq!(session.variables().get("base"), Some(&json!(40)));
    let evaluation = session
        .eval(
            "base += 5; print(base); base",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(evaluation.value, 45);
    assert_eq!(evaluation.output, ["45"]);
    assert_eq!(
        session
            .prompt("Use the new value", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        48,
    );
    let calls = host.messages.lock().unwrap();
    assert!(calls[1].iter().any(
        |message| message.role == Role::User && message.content.contains(r#""output":["40"]"#)
    ));
    assert!(
        calls[2]
            .iter()
            .any(|message| message.content.contains(r#""user_repl":{"output":["45"]"#))
    );
    assert!(
        calls[2]
            .iter()
            .any(|message| message.role == Role::Assistant
                && message.content.contains("finish(base + 2)"))
    );
    assert!(
        !calls[2]
            .iter()
            .any(|message| message.content.contains("base += 5"))
    );
    session.clear_history();
    assert_eq!(session.variables().get("base"), Some(&json!(45)));
    session.clear();
    assert!(session.variables().is_empty());
}

#[tokio::test]
async fn keeps_rhai_functions_and_constants_without_rerunning_prior_cells() {
    let host = MockHost::new([]);
    let mut session = Session::default();
    session
        .eval(
            "let count = 1; const offset = 2; fn add(x, y) { x + y }",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result = session
        .eval(
            "count += 1; add(count, offset)",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.value, 4);
    let error = session
        .eval("count += 1; offset = 4;", host, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Evaluation(_)));
    assert_eq!(session.variables().get("count"), Some(&json!(2)));
}

#[tokio::test]
async fn repairs_syntax_and_wrong_return_type_before_finishing() {
    let host = MockHost::new(["let =;", "finish(\"wrong type\");", "finish(42);"]);
    let value = Session::default()
        .prompt_typed(
            "Integer please",
            ValueType::Integer,
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(value, 42);
    let calls = host.messages.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls[1].last().unwrap().content.contains(r#""error":""#));
    assert!(
        calls[2]
            .last()
            .unwrap()
            .content
            .contains("finish() expected integer")
    );
}

#[tokio::test]
async fn nested_invocation_uses_isolated_variables_and_shares_the_model_budget() {
    let replies = [
        "let answer = invoke(\"Solve it\", #{seed: 21}); finish(answer);",
        "let child_only = 5; finish(seed * 2);",
    ];
    let host = MockHost::new(replies);
    let mut session = Session::default();
    assert_eq!(
        session
            .prompt("Delegate", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42
    );
    assert!(!session.variables().contains_key("child_only"));
    assert_eq!(session.variables().get("answer"), Some(&json!(42)));
    assert!(
        host.events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::InvokeFinished { depth: 1 }))
    );
    let host = MockHost::new(replies);
    let mut limited = Session::with_limits(Limits {
        model_calls: 1,
        ..Limits::default()
    });
    assert_eq!(
        limited
            .prompt("Delegate", host.clone(), CancellationToken::new())
            .await
            .unwrap_err(),
        Error::ModelBudget
    );
    assert_eq!(host.messages.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn calls_only_advertised_tools_and_exposes_output_to_model() {
    let host = MockHost::new([
        "let result = tool(\"example\", #{value: 42}); print(result);",
        "finish(result.value);",
    ]);
    let mut session = Session::default();
    assert_eq!(
        session
            .prompt("Use the tool", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42
    );
    assert_eq!(
        *host.tools_called.lock().unwrap(),
        [("example".into(), json!({"value": 42}))]
    );
    let error = session
        .eval(
            "tool(\"not-advertised\", #{});",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not available"));
    assert_eq!(host.tools_called.lock().unwrap().len(), 1);
    assert!(
        host.messages.lock().unwrap()[0][0]
            .content
            .contains("example")
    );
}

#[tokio::test]
async fn rejects_imports_and_stops_expensive_cells_without_committing_state() {
    let host = MockHost::new([]);
    let mut session = Session::with_limits(Limits {
        operations_per_cell: 100,
        ..Limits::default()
    });
    let error = session
        .eval(
            "let probe = 1; loop { probe += 1; }",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("operations"));
    assert!(session.variables().is_empty());
    assert!(
        session
            .eval("import \"module\";", host.clone(), CancellationToken::new())
            .await
            .is_err()
    );
    assert!(
        session
            .eval("eval(\"40 + 2\")", host, CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cancellation_interrupts_an_in_flight_model_request() {
    struct WaitingHost(tokio::sync::Notify);
    #[async_trait]
    impl Host for WaitingHost {
        async fn complete(&self, _: &[Message]) -> Result<String, String> {
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let host = Arc::new(WaitingHost(tokio::sync::Notify::new()));
    let cancel = CancellationToken::new();
    let mut session = Session::default();
    let prompt = session.prompt("Wait", host.clone(), cancel.clone());
    let stop = async {
        host.0.notified().await;
        cancel.cancel();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(prompt, stop) })
            .await
            .expect("cancellation woke the run");
    assert_eq!(result.unwrap_err(), Error::Cancelled);
}
