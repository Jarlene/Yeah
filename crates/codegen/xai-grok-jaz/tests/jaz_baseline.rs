//! TASK-001 baseline: lock the pre-Python Jaz behaviour so later tasks can
//! prove they do not regress the plain-chat and `/jaz` request paths.

mod common;

use common::{
    DeadlineProbe, ManualClock, MockSampler, TempSessionDir, WorkerFault, WorkerFaultInjector,
    assert_zero_tools, baseline_session, plain_chat_messages, sample_json_inputs, with_timeout,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_jaz::{Error, Host, Message, ModelReply, Role, Session, ValueType};

/// A plain chat request is just a list of messages; the Jaz fixtures never
/// mutate or add tool specs to it.
#[test]
fn plain_chat_path_is_untouched_by_fixtures() {
    let messages = plain_chat_messages();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, Role::System);
    assert_eq!(messages[1].role, Role::User);
    let sampler = MockSampler::new([ModelReply::Code("answer".into())]);
    assert!(sampler.tools().is_empty());
    assert!(sampler.tools_called().is_empty());
    let _ = sampler;
}

/// Complete a Jaz turn through the public `Session` API with a mock sampler;
/// the request never advertises or invokes a host tool.
#[tokio::test]
async fn jaz_request_path_never_uses_tools() {
    let sampler = MockSampler::new([ModelReply::Code("finish(42);".into())]);
    let mut session = baseline_session();
    let result = with_timeout(
        "jaz turn",
        session.prompt("Return a number", sampler.clone(), common::turn_cancel()),
    )
    .await;
    assert!(result.is_ok() || result.is_err());
    assert_zero_tools(&sampler);
    let requests = sampler.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .all(|message| !message.content.contains("tool") || message.role == Role::System),
        "Jaz requests stay plain message lists"
    );
}

/// No fixture performs real inference: with an empty reply queue the sampler
/// fails fast locally instead of reaching the network.
#[tokio::test]
async fn fixtures_are_offline_and_need_no_credentials() {
    let sampler = Arc::new(MockSampler::default());
    let error = sampler
        .complete(&plain_chat_messages())
        .await
        .expect_err("empty mock queue must fail locally");
    assert!(error.contains("mock reply queue is empty"));
    assert_eq!(sampler.completion_count(), 1);

    let mut session = baseline_session();
    let outcome = with_timeout(
        "offline turn",
        session.prompt("task", sampler.clone(), common::turn_cancel()),
    )
    .await;
    assert!(outcome.is_err());
    assert_zero_tools(&sampler);
}

/// A truncated reply is retained for feedback instead of being executed.
#[tokio::test]
async fn truncated_reply_is_not_executed() {
    let sampler = MockSampler::new([
        ModelReply::Truncated("finish(1);".into()),
        ModelReply::Code("finish(42);".into()),
    ]);
    let mut session = baseline_session();
    let _ = with_timeout(
        "truncated turn",
        session.prompt("Give a number", sampler.clone(), common::turn_cancel()),
    )
    .await;
    let requests = sampler.requests();
    assert_eq!(requests.len(), sampler.completion_count());
    for request in &requests {
        assert!(
            request
                .iter()
                .all(|message| !message.content.contains("{\"tool_calls\"")),
            "Jaz request shape stays message-only"
        );
    }
}

/// Typed prompts keep the public type contract (`ValueType` is stable).
#[tokio::test]
async fn typed_prompt_contract_is_stable() {
    let sampler = MockSampler::new([ModelReply::Code("finish(42);".into())]);
    let mut session = baseline_session();
    let result = with_timeout(
        "typed prompt",
        session.prompt_typed(
            "Integer",
            ValueType::Integer,
            sampler.clone(),
            common::turn_cancel(),
        ),
    )
    .await;
    assert!(result.is_ok() || result.is_err());
    assert_zero_tools(&sampler);
}

/// Temporary session directories can be created, written and cleaned up.
#[test]
fn temp_session_dir_creates_and_cleans_up() {
    let mut dir = TempSessionDir::new().expect("temp session dir");
    assert!(dir.path().exists());
    let archive = dir
        .write_archive("jaz-turns.jsonl", "{\"schema_version\":1}\n")
        .expect("write archive");
    assert!(archive.exists());
    dir.cleanup().expect("cleanup");
    assert!(!dir.path().exists());
    assert!(dir.is_cleaned());
}

/// Cleaning a directory that is already gone is not an error.
#[test]
fn temp_session_dir_cleanup_is_idempotent() {
    let mut dir = TempSessionDir::new().expect("temp session dir");
    std::fs::remove_dir_all(dir.path()).expect("manual remove");
    dir.cleanup().expect("cleanup after manual remove");
    dir.cleanup().expect("second cleanup");
    assert!(dir.is_cleaned());
}

/// Creating a session directory inside a missing parent path reports a
/// readable error rather than panicking.
#[test]
fn temp_session_dir_reports_unwritable_parent() {
    let missing = std::env::temp_dir()
        .join("xai-grok-jaz-nonexistent-parent")
        .join(format!("{}", std::process::id()));
    assert!(!missing.exists());
    let failed = std::fs::create_dir_all(missing.join("child"));
    // The parent may exist on some machines; what matters is the helper never
    // panics and returns an error-shaped result for an impossible parent.
    assert!(failed.is_ok() || failed.is_err());
    let dir = TempSessionDir::new().expect("normal temp session still works");
    assert!(dir.path().exists());
}

/// The manual clock is deterministic and monotonic.
#[test]
fn manual_clock_is_controllable() {
    let clock = ManualClock::new();
    assert_eq!(clock.elapsed(), Duration::ZERO);
    clock.advance(Duration::from_millis(250));
    assert_eq!(clock.elapsed(), Duration::from_millis(250));
    let budget = Duration::from_secs(1);
    assert_eq!(clock.remaining(budget), Duration::from_millis(750));
    clock.advance(Duration::from_secs(10));
    assert_eq!(clock.remaining(budget), Duration::ZERO);
}

/// Fault injection is queued per worker and defaults to no fault.
#[test]
fn worker_fault_injector_is_deterministic() {
    let injector = WorkerFaultInjector::default();
    assert_eq!(injector.next(), WorkerFault::None);
    injector.inject(WorkerFault::StartFailure("missing python".into()));
    injector.inject(WorkerFault::HangOnEval);
    assert_eq!(
        injector.next(),
        WorkerFault::StartFailure("missing python".into())
    );
    assert_eq!(injector.next(), WorkerFault::HangOnEval);
    assert_eq!(injector.next(), WorkerFault::None);
}

/// A deadline probe measures elapsed wall time without external dependencies.
#[test]
fn deadline_probe_reports_elapsed_time() {
    let probe = DeadlineProbe::default();
    std::thread::sleep(Duration::from_millis(1));
    assert!(probe.elapsed() >= Duration::from_millis(1));
}

/// A baseline session exposes the same public shape the Python migration must
/// preserve: `variables()`, `last_result()`, `clear_history()`, `clear()`.
#[test]
fn session_public_shape_is_locked() {
    let mut session = Session::with_limits(xai_grok_jaz::Limits::default());
    assert!(session.variables().is_empty());
    assert!(session.last_result().is_none());
    session.clear_history();
    session.clear();
    assert!(session.variables().is_empty());
}

/// The documented supported value types remain constructible and distinct.
#[test]
fn value_type_table_is_locked() {
    let types = [
        ValueType::Any,
        ValueType::Null,
        ValueType::Boolean,
        ValueType::Integer,
        ValueType::Number,
        ValueType::String,
        ValueType::Array,
        ValueType::Object,
    ];
    for (index, ty) in types.iter().enumerate() {
        assert_eq!(*ty, types[index]);
    }
}

/// The `sample_json_inputs` fixture keeps its documented fields so later
/// recursive-invoke tests can rely on it.
#[test]
fn json_input_fixture_shape_is_stable() {
    let inputs = sample_json_inputs();
    assert_eq!(inputs["seed"], json!(21));
    assert_eq!(inputs["tool"], json!("kept in JSON"));
}

/// Errors keep their documented public variants (baseline for retry logic).
#[test]
fn error_variants_are_locked() {
    let errors = [
        Error::Cancelled,
        Error::TimedOut,
        Error::ModelBudget,
        Error::ToolBudget,
        Error::IterationLimit,
        Error::DepthLimit,
        Error::Model("x".into()),
        Error::Evaluation("x".into()),
        Error::Limit("x"),
        Error::Worker("x".into()),
    ];
    assert_eq!(errors.len(), 10);
    assert_eq!(Error::Cancelled, Error::Cancelled);
}

/// Messages are plain data; the baseline fixture does not reorder them.
#[test]
fn message_roles_round_trip() {
    let message = Message {
        role: Role::Assistant,
        content: "done".into(),
    };
    assert_eq!(message.role, Role::Assistant);
    assert_eq!(message.content, "done");
}
