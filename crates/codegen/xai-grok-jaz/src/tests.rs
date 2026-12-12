use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::eval::{Callback, HostRequest};
use crate::runtime::{Evaluator, StartedRepl};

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

#[derive(Default)]
struct MockRepl {
    variables: BTreeMap<String, Value>,
    base: i32,
}

#[async_trait]
impl Evaluator for MockRepl {
    async fn evaluate(
        &mut self,
        source: &str,
        callback: &mut (dyn Callback + Send),
    ) -> Result<Evaluation, Error> {
        let mut evaluation = Evaluation {
            value: Value::Null,
            output: Vec::new(),
        };
        match source {
            "let mut base = 40; println!(\"{base}\");" => {
                self.base = 40;
                self.variables.insert("base".into(), json!("i32"));
                evaluation.output.push(String::from("40"));
            }
            "base += 5; println!(\"{base}\"); base" => {
                self.base += 5;
                evaluation.value = json!(self.base);
                evaluation.output.push(self.base.to_string());
            }
            "finish(base + 2);" => {
                callback
                    .request(HostRequest::Finish(json!(self.base + 2)))
                    .await?;
            }
            "finish(base + 3);" => {
                callback
                    .request(HostRequest::Finish(json!(self.base + 3)))
                    .await?;
            }
            "finish(42);" => {
                callback.request(HostRequest::Finish(json!(42))).await?;
            }
            "finish(\"wrong type\");" => {
                callback
                    .request(HostRequest::Finish(json!("wrong type")))
                    .await?;
            }
            "let =;" => return Err(Error::Evaluation("expected identifier".into())),
            r##"let answer = invoke("Solve it", r#"{"seed":21}"#); finish_json(&answer);"## => {
                let answer = callback
                    .request(HostRequest::Invoke {
                        task: "Solve it".into(),
                        inputs: json!({"seed": 21}),
                    })
                    .await?;
                self.variables.insert("answer".into(), json!("String"));
                callback.request(HostRequest::Finish(answer)).await?;
            }
            "let child_only = 5; finish(42);" => {
                assert!(self.variables.contains_key("inputs_json"));
                self.variables.insert("child_only".into(), json!("i32"));
                callback.request(HostRequest::Finish(json!(42))).await?;
            }
            r##"let result = tool("example", r#"{"value":42}"#); println!("{result}");"## => {
                let value = callback
                    .request(HostRequest::Tool {
                        name: "example".into(),
                        arguments: json!({"value": 42}),
                    })
                    .await?;
                evaluation.output.push(value.to_string());
            }
            r#"tool("not-advertised", "{}");"# => {
                callback
                    .request(HostRequest::Tool {
                        name: "not-advertised".into(),
                        arguments: json!({}),
                    })
                    .await?;
            }
            "loop {}" => std::future::pending::<()>().await,
            source if source.starts_with("let inputs_json = ") => {
                self.variables.insert("inputs_json".into(), json!("&str"));
            }
            source => panic!("unexpected simulated Evcxr cell {source:?}"),
        }
        Ok(evaluation)
    }

    fn variables(&self) -> &BTreeMap<String, Value> {
        &self.variables
    }
}

fn start_mock_repl() -> StartedRepl {
    Box::pin(async { Ok(Box::<MockRepl>::default() as Box<dyn Evaluator>) })
}

fn session_with_limits(limits: Limits) -> Session {
    Session {
        start_repl: start_mock_repl,
        ..Session::with_limits(limits)
    }
}

fn test_session() -> Session {
    session_with_limits(Limits::default())
}

#[tokio::test]
async fn observes_intermediate_code_and_shares_scope_and_history_with_local_code() {
    let host = MockHost::new([
        "let mut base = 40; println!(\"{base}\");",
        "finish(base + 2);",
        "finish(base + 3);",
    ]);
    let mut session = test_session();
    assert_eq!(
        session
            .prompt("Make a value", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42,
    );
    assert_eq!(session.variables().get("base"), Some(&json!("i32")));
    let evaluation = session
        .eval(
            "base += 5; println!(\"{base}\"); base",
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
    assert_eq!(session.variables().get("base"), Some(&json!("i32")));
    session.clear();
    assert!(session.variables().is_empty());
}

#[tokio::test]
async fn repairs_syntax_and_wrong_return_type_before_finishing() {
    let host = MockHost::new(["let =;", "finish(\"wrong type\");", "finish(42);"]);
    let value = test_session()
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
        r##"let answer = invoke("Solve it", r#"{"seed":21}"#); finish_json(&answer);"##,
        "let child_only = 5; finish(42);",
    ];
    let host = MockHost::new(replies);
    let mut session = test_session();
    assert_eq!(
        session
            .prompt("Delegate", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42
    );
    assert!(!session.variables().contains_key("child_only"));
    assert_eq!(session.variables().get("answer"), Some(&json!("String")));
    assert!(
        host.events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::InvokeFinished { depth: 1 }))
    );
    let host = MockHost::new(replies);
    let mut limited = session_with_limits(Limits {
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
        r##"let result = tool("example", r#"{"value":42}"#); println!("{result}");"##,
        "finish(42);",
    ]);
    let mut session = test_session();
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
            r#"tool("not-advertised", "{}");"#,
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not available"));
    assert_eq!(host.tools_called.lock().unwrap().len(), 1);
    let messages = host.messages.lock().unwrap();
    assert!(messages[0][0].content.contains("example"));
    assert!(
        messages[1]
            .last()
            .unwrap()
            .content
            .contains(r#"{\"value\":42}"#)
    );
}

#[tokio::test]
async fn timing_out_an_evaluation_discards_its_repl_and_warns_on_recovery() {
    let host = MockHost::new([]);
    let mut session = session_with_limits(Limits {
        timeout: Duration::from_millis(50),
        ..Limits::default()
    });
    session
        .eval(
            "let mut base = 40; println!(\"{base}\");",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(session.variables().get("base"), Some(&json!("i32")));
    let error = session
        .eval("loop {}", host.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error, Error::TimedOut);
    assert!(session.variables().is_empty());
    assert_eq!(
        session
            .eval("finish(42);", host.clone(), CancellationToken::new())
            .await
            .unwrap()
            .value,
        42,
    );
    assert!(
        host.events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::ReplRestarted { depth: 0 }))
    );
}

#[tokio::test]
async fn cancelling_an_in_flight_model_request_keeps_the_repl() {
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
    let mut session = test_session();
    session
        .eval(
            "let mut base = 40; println!(\"{base}\");",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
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
    assert_eq!(session.variables().get("base"), Some(&json!("i32")));
}
