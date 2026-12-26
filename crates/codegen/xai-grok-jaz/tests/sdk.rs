//! Script only the model. All cells execute in JillClimb.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{
    Config, ConfigOverride, Error, Event, Invocation, ToolSpec, ValueType, ainvoke,
    hooks::{BudgetPool, Hook, IterationLimit, ReturnType},
    invoke,
    llm::MockLLM,
    scope, with_hooks,
};

#[test]
fn recover_and_reject_wrong_return_type() {
    let replies = [
        "let paid = orders.filter(x => x.paid); console.log(paid.length)",
        "let tmp = 1; missingFunction()",
        "return String(paid.reduce((s, x) => s + x.amount, 0))",
        "return typeof tmp === 'undefined' ? paid.reduce((s, x) => s + x.amount, 0) : -1",
    ];
    let calls = AtomicUsize::new(0);
    let model = MockLLM::new(move |_| replies[calls.fetch_add(1, Ordering::Relaxed)]);
    let call = Invocation::new(json!({
        "orders":[{"paid":true,"amount":30},{"paid":false,"amount":80},{"paid":true,"amount":12}]
    }))
    .config(Config::new(model))
    .hook(IterationLimit::new(4))
    .hook(ReturnType::new(ValueType::Integer));
    assert_eq!(invoke(call).unwrap(), 42);
}

#[test]
fn child_receives_scope_and_explicit_data_but_no_local_return_hook() {
    let children = ConfigOverride::new().llm(MockLLM::new(
        |_| "return {x: typeof privateName === 'undefined' ? n * factor : -1}",
    ));
    let parent = ConfigOverride::new().llm(MockLLM::new(|_| "return invoke({n: 6}).x"));
    let result = children.run(|| {
        scope(json!({"factor": 7}))?.run(|| {
            invoke(
                Invocation::new(json!({"privateName": 1}))
                    .config(parent)
                    .hook(ReturnType::new(ValueType::Integer)),
            )
        })
    });
    assert_eq!(result.unwrap(), 42);
}

#[tokio::test]
async fn sibling_scopes_do_not_leak() {
    async fn in_scope(n: i32) -> Result<Value, Error> {
        scope(json!({"x": n}))?
            .run_async(ainvoke(Invocation::new(json!({}))))
            .await
    }
    let model = ConfigOverride::new().llm(MockLLM::new(|_| "return x"));
    let (left, right) = model
        .run_async(async { tokio::join!(in_scope(1), in_scope(2)) })
        .await;
    assert_eq!(left.unwrap(), 1);
    assert_eq!(right.unwrap(), 2);
}

#[test]
fn host_tool_and_budget_are_shared_across_roots() {
    let pool = Arc::new(BudgetPool::new(1, 1));
    let model = ConfigOverride::new().llm(MockLLM::new(|_| "return tool('double', {n: 21})"));
    let call = || {
        let tool = ToolSpec {
            name: "double".into(),
            description: "Double n".into(),
            parameters: json!({"type":"object"}),
        };
        Invocation::new(json!({})).tool(tool.bind(|args| async move {
            let n = args["n"].as_i64().ok_or("integer required")?;
            Ok(json!(n * 2))
        }))
    };
    model.run(|| {
        with_hooks(vec![pool.clone()]).run(|| {
            assert_eq!(invoke(call()).unwrap(), 42);
            assert_eq!(invoke(call()), Err(Error::ModelBudget));
        })
    });
    assert_eq!(pool.remaining(), (0, 0));
}

#[derive(Default)]
struct Even(AtomicUsize);
impl Hook for Even {
    fn validate_return(&self, value: &Value) -> Result<(), String> {
        if value.as_i64().is_some_and(|x| x % 2 == 0) {
            Ok(())
        } else {
            Err("expected an even integer".into())
        }
    }
    fn on_event(&self, event: &Event) {
        if matches!(event, Event::CodeFinished { .. }) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[test]
fn custom_validation_observes_attempts_and_local_iteration_limit_is_hard() {
    let hook = Arc::new(Even::default());
    let model = MockLLM::new(|_| "return 7");
    let call = Invocation::new(json!({}))
        .config(Config::new(model))
        .hook(IterationLimit::new(2));
    let result = with_hooks(vec![hook.clone()]).run(|| invoke(call));
    assert_eq!(result, Err(Error::IterationLimit));
    assert_eq!(hook.0.load(Ordering::Relaxed), 2);
}

#[test]
fn pre_cancelled_invocation_does_not_sample() {
    let token = CancellationToken::new();
    token.cancel();
    let call = Invocation::new(json!({}))
        .cancel_token(token)
        .config(Config::new(MockLLM::new(|_| -> &'static str {
            panic!("unexpected sample")
        })));
    assert_eq!(invoke(call), Err(Error::Cancelled));
}

#[test]
fn nested_denials_dont_consume_parent_budget_or_expand_limits() {
    use xai_grok_jaz::Limits;
    let pool = Arc::new(BudgetPool::new(1, 1));
    let model = ConfigOverride::new().llm(MockLLM::new(|_| "return 42"));
    model.run(|| {
        with_hooks(vec![pool.clone()]).run(|| {
            let call = Invocation::new(json!({})).hook(BudgetPool::new(0, 0));
            assert_eq!(invoke(call), Err(Error::ModelBudget));
            let denied = ConfigOverride::new().limits(Limits {
                model_calls: 0,
                ..Limits::default()
            });
            denied.run(|| {
                let expanded = ConfigOverride::new().limits(Limits::default());
                let call = Invocation::new(json!({})).config(expanded);
                assert_eq!(invoke(call), Err(Error::ModelBudget));
            });
            assert_eq!(pool.remaining(), (1, 1));
            assert_eq!(invoke(Invocation::new(json!({}))).unwrap(), 42);
        })
    });
}

#[test]
fn children_share_the_budget_even_when_the_parent_catches_the_error() {
    let pool = Arc::new(BudgetPool::new(1, 0));
    let call = Invocation::new(json!({})).config(Config::new(MockLLM::new(
        |_| "try { invoke({n: 7}) } catch(e) {} return 42",
    )));
    let result = with_hooks(vec![pool.clone()]).run(|| invoke(call));
    assert_eq!(result, Err(Error::ModelBudget));
    assert_eq!(pool.remaining(), (0, 0));
}

#[tokio::test]
async fn gather_runs_children_concurrently_and_returns_input_order() {
    use std::time::Duration;
    use tokio::sync::Notify;

    let pool = Arc::new(BudgetPool::new(3, 2));
    let first_started = Arc::new(Notify::new());
    let second_finished = Arc::new(Notify::new());
    let rendezvous = ToolSpec {
        name: "rendezvous".into(),
        description: "Finish in reverse order".into(),
        parameters: json!({"type":"object"}),
    }
    .bind(move |args| {
        let first_started = first_started.clone();
        let second_finished = second_finished.clone();
        async move {
            // A serial implementation would block forever at this handshake.
            if args["n"] == 1 {
                first_started.notify_one();
                second_finished.notified().await;
            } else {
                first_started.notified().await;
                second_finished.notify_one();
            }
            Ok(args["n"].clone())
        }
    });
    let children = ConfigOverride::new().llm(MockLLM::new(|_| "return tool('rendezvous', {n})"));
    let call = Invocation::new(json!({}))
        .config(Config::new(MockLLM::new(
            |_| "return await gather(ainvoke({n:1}), ainvoke({n:2}))",
        )))
        .tool(rendezvous);
    let hooks = with_hooks(vec![pool.clone()]);
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        hooks.run_async(children.run_async(ainvoke(call))),
    )
    .await
    .expect("children did not reach the rendezvous concurrently");
    assert_eq!(result.unwrap(), json!([1, 2]));
    assert_eq!(pool.remaining(), (0, 0));
}
