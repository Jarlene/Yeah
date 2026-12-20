use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::eval::{Callback, HostRequest};
use crate::runtime::{Evaluator, StartedRepl};

const CHILD_INPUTS: &str = r#"{"seed":21,"names":["Ada"],"tool":"kept in JSON","bad-key":true}"#;
const DELEGATE: &str = r##"answer = invoke("Solve it", {"seed":21,"names":["Ada"],"tool":"kept in JSON","bad-key":True})\nfinish_json(answer)"##;

#[derive(Default)]
struct MockHost {
    replies: Mutex<VecDeque<ModelReply>>,
    messages: Mutex<Vec<Vec<Message>>>,
    tools_called: Mutex<Vec<(String, Value)>>,
    events: Mutex<Vec<Event>>,
}

impl MockHost {
    fn new(code: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
        Self::with_replies(
            code.into_iter()
                .map(|source| ModelReply::Code(source.into())),
        )
    }

    fn with_replies(replies: impl IntoIterator<Item = ModelReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            ..Self::default()
        })
    }
}

#[async_trait]
impl Host for MockHost {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        match self.complete_cell(messages).await? {
            ModelReply::Code(code) => Ok(code),
            ModelReply::Truncated(_) => Err("truncated test completion".into()),
        }
    }

    async fn complete_cell(&self, messages: &[Message]) -> Result<ModelReply, String> {
        self.messages.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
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
            "base = 40\nprint(base)" => {
                self.base = 40;
                self.variables.insert("base".into(), json!("int"));
                evaluation.output.push(String::from("40"));
            }
            "base += 5\nprint(base)\nbase" => {
                self.base += 5;
                evaluation.value = json!(self.base);
                evaluation.output.push(self.base.to_string());
            }
            "finish(base + 2)" => {
                callback
                    .request(HostRequest::Finish(json!(self.base + 2)))
                    .await?;
            }
            "finish(base + 3)" => {
                callback
                    .request(HostRequest::Finish(json!(self.base + 3)))
                    .await?;
            }
            "finish(42)" => {
                callback.request(HostRequest::Finish(json!(42))).await?;
            }
            "jaz_last = 42\nanswer = jaz_last" => {
                self.variables.insert("jaz_last".into(), json!("int"));
                self.variables.insert("answer".into(), json!("int"));
            }
            "jaz_last = 42" => {
                self.variables.insert("jaz_last".into(), json!("int"));
            }
            "finish(\"wrong type\")" => {
                callback
                    .request(HostRequest::Finish(json!("wrong type")))
                    .await?;
            }
            "let =" => return Err(Error::Evaluation("SyntaxError".into())),
            DELEGATE => {
                let answer = callback
                    .request(HostRequest::Invoke {
                        task: "Solve it".into(),
                        inputs: serde_json::from_str(CHILD_INPUTS).unwrap(),
                    })
                    .await?;
                self.variables.insert("answer".into(), json!("str"));
                callback.request(HostRequest::Finish(answer)).await?;
            }
            "child_only = 5\nfinish(seed * 2)" => {
                assert!(self.variables.contains_key("inputs_json"));
                assert_eq!(self.variables.get("seed"), Some(&json!("int")));
                assert_eq!(self.variables.get("names"), Some(&json!("list")));
                assert_eq!(self.variables.get("tool"), Some(&json!("str")));
                assert!(!self.variables.contains_key("bad-key"));
                self.variables.insert("child_only".into(), json!("int"));
                callback.request(HostRequest::Finish(json!(42))).await?;
            }
            "loop {}" => std::future::pending::<()>().await,
            source if source.starts_with("inputs_json = _jaz_loads(") => {
                let lines: Vec<&str> = source.lines().collect();
                assert!(lines.iter().any(|line| *line == "seed = 21"));
                assert!(lines.iter().any(|line| *line == "names = [\"Ada\"]"));
                self.variables.insert("inputs_json".into(), json!("dict"));
                self.variables.insert("seed".into(), json!("int"));
                self.variables.insert("names".into(), json!("list"));
                self.variables.insert("tool".into(), json!("str"));
            }
            "prev = \"saved transcript\"" => {
                self.variables.insert("prev".into(), json!("str"));
            }
            source => panic!("unexpected simulated Python cell {source:?}"),
        }
        Ok(evaluation)
    }

    fn variables(&self) -> &BTreeMap<String, Value> {
        &self.variables
    }
}

fn start_mock_repl_factory() -> crate::runtime::ReplFactory {
    std::sync::Arc::new(|| {
        Box::pin(async { Ok(Box::<MockRepl>::default() as Box<dyn Evaluator>) }) as StartedRepl
    })
}

fn start_mock_repl() -> StartedRepl {
    Box::pin(async { Ok(Box::<MockRepl>::default() as Box<dyn Evaluator>) })
}

fn session_with_limits(limits: Limits) -> Session {
    Session {
        start_repl: start_mock_repl_factory(),
        ..Session::with_limits(limits)
    }
}

fn test_session() -> Session {
    session_with_limits(Limits::default())
}

#[tokio::test]
async fn retries_partial_and_empty_truncation_without_executing_either_cell() {
    let incomplete = "finish(base + 3)";
    let host = MockHost::with_replies([
        ModelReply::Truncated(incomplete.into()),
        ModelReply::Truncated(String::new()),
        ModelReply::Code("finish(42)".into()),
    ]);
    let value = test_session()
        .prompt("Return a number", host.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(value, 42);
    let calls = host.messages.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(
        calls[1]
            .iter()
            .any(|message| { message.role == Role::Assistant && message.content == incomplete })
    );
    assert!(
        calls[2]
            .iter()
            .all(|message| { message.role != Role::Assistant || !message.content.is_empty() })
    );
    assert_eq!(
        calls[2]
            .iter()
            .filter(|message| message.content.contains("The model output was cut off"))
            .count(),
        2
    );
    let events = host.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::CodeStarted { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn truncated_completions_consume_the_existing_call_budget() {
    let host = MockHost::with_replies([
        ModelReply::Truncated(String::new()),
        ModelReply::Code("finish(42)".into()),
    ]);
    let result = session_with_limits(Limits {
        model_calls: 1,
        ..Limits::default()
    })
    .prompt("Return a number", host.clone(), CancellationToken::new())
    .await;
    assert_eq!(result, Err(Error::ModelBudget));
    assert_eq!(host.messages.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn observes_intermediate_code_and_shares_scope_and_history_with_local_code() {
    let host = MockHost::new([
        "base = 40\nprint(base)",
        "finish(base + 2)",
        "finish(base + 3)",
    ]);
    let mut session = test_session();
    assert_eq!(
        session
            .prompt("Make a value", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42,
    );
    assert_eq!(session.variables().get("base"), Some(&json!("int")));
    let evaluation = session
        .eval(
            "base += 5\nprint(base)\nbase",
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
    assert_eq!(session.variables().get("base"), Some(&json!("int")));
    session.clear();
    assert!(session.variables().is_empty());
}

#[tokio::test]
async fn fenced_python_replies_and_cells_are_stripped_before_execution() {
    let host = MockHost::new([
        "Here is the cell:\n\n```python\nbase = 40\nprint(base)\n```\n",
        "```py\nfinish(42)\n```",
    ]);
    let mut session = test_session();
    assert_eq!(
        session
            .prompt("Return a number", host.clone(), CancellationToken::new())
            .await
            .unwrap(),
        42,
    );
    assert_eq!(session.variables().get("base"), Some(&json!("int")));
    let evaluation = session
        .eval(
            "```python\njaz_last = 42\n```",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(evaluation.value, Value::Null);
    assert_eq!(session.variables().get("jaz_last"), Some(&json!("int")));
    let calls = host.messages.lock().unwrap();
    assert!(
        calls[1]
            .iter()
            .any(|message| message.role == Role::Assistant
                && message.content == "base = 40\nprint(base)")
    );
}

#[tokio::test]
async fn repairs_syntax_and_wrong_return_type_before_finishing() {
    let host = MockHost::new(["let =", "finish(\"wrong type\")", "finish(42)"]);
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
async fn captures_typed_results_and_preserves_them_when_the_conversation_is_cleared() {
    let host = MockHost::new(["finish(\"wrong type\")", "finish(42)"]);
    let mut session = test_session();
    assert!(
        session
            .prompt_capture(
                "Capture the answer",
                ValueType::Integer,
                Some("x; run()"),
                host.clone(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(host.messages.lock().unwrap().is_empty());
    assert_eq!(
        session
            .prompt_capture(
                "Capture the answer",
                ValueType::Integer,
                Some("answer"),
                host,
                CancellationToken::new(),
            )
            .await
            .unwrap(),
        json!(42)
    );
    session.clear_history();
    assert_eq!(session.last_result(), Some(&json!(42)));
    assert_eq!(session.variables().get("jaz_last"), Some(&json!("int")));
    assert_eq!(session.variables().get("answer"), Some(&json!("int")));
    session.clear();
    assert_eq!(session.last_result(), None);
    assert!(session.variables().is_empty());
}

#[tokio::test]
async fn nested_invocation_uses_isolated_variables_and_shares_the_model_budget() {
    let replies = [DELEGATE, "child_only = 5\nfinish(seed * 2)"];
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
    assert!(!session.variables().contains_key("seed"));
    assert_eq!(session.variables().get("answer"), Some(&json!("str")));
    {
        let calls = host.messages.lock().unwrap();
        let child = &calls[1].last().unwrap().content;
        assert!(
            child.contains("<task type=\"str\">\nSolve it\n</task>"),
            "{child}"
        );
        assert!(child.contains("<inputs type=\"dict\">"), "{child}");
        assert!(child.contains(r#""seed": 21"#), "{child}");
        assert!(child.contains(r#""tool": "kept in JSON""#), "{child}");
        assert!(child.contains("<variables type=\"dict\">"), "{child}");
        assert!(child.contains(r#""seed": "int""#), "{child}");
        assert!(child.contains(r#""names": "list""#), "{child}");
    }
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
async fn binding_host_data_preserves_last_result_and_model_history() {
    let host = MockHost::new(["finish(42)", "finish(42)"]);
    let mut session = test_session();
    session
        .prompt_capture(
            "Get an answer",
            ValueType::Integer,
            None,
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let data = json!("saved transcript");
    let error = session
        .bind_data("jaz_last", &data, host.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reserved"));
    session
        .bind_data("prev", &data, host.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(session.last_result(), Some(&json!(42)));
    assert_eq!(session.variables().get("jaz_last"), Some(&json!("int")));
    assert_eq!(session.variables().get("prev"), Some(&json!("str")));
    session
        .prompt("Use prior context", host.clone(), CancellationToken::new())
        .await
        .unwrap();
    let calls = host.messages.lock().unwrap();
    assert!(
        calls[1]
            .last()
            .unwrap()
            .content
            .contains(r#""prev": "str""#)
    );
    assert!(
        !calls[1]
            .iter()
            .any(|message| message.content.contains("saved transcript"))
    );
}

#[tokio::test]
async fn python_cells_never_advertise_or_dispatch_host_tools() {
    let host = MockHost::new(["finish(42)"]);
    let mut session = test_session();
    assert_eq!(
        session
            .prompt(
                "Answer without tools",
                host.clone(),
                CancellationToken::new()
            )
            .await
            .unwrap(),
        42
    );
    assert!(host.tools_called.lock().unwrap().is_empty());
    let messages = host.messages.lock().unwrap();
    assert!(
        !messages[0][0].content.contains("Tool manifest")
            && !messages[0][0].content.contains("call tools"),
        "Jaz system prompt must not advertise a tool manifest: {}",
        messages[0][0].content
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
            "base = 40\nprint(base)",
            host.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(session.variables().get("base"), Some(&json!("int")));
    let error = session
        .eval("loop {}", host.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error, Error::TimedOut);
    assert!(session.variables().is_empty());
    assert_eq!(
        session
            .eval("finish(42)", host.clone(), CancellationToken::new())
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
            "base = 40\nprint(base)",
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
    assert_eq!(session.variables().get("base"), Some(&json!("int")));
}
