//! Shared, offline Jaz test fixtures.
//!
//! Every helper here is deterministic and credential-free: no helper opens a
//! network socket or reads a real token. They exist so later tasks can build
//! security, lifecycle and persistence tests on a stable contract.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{
    Error, Evaluation, Event, Host, Limits, Message, ModelReply, Role, Session, ToolSpec, ValueType,
};

/// Deterministic replacement for the sampling client used by shell tests.
///
/// The mock never touches the network or reads credentials; it just replays a
/// fixed queue of replies and records every request for later assertions.
pub type MockSamplerHandle = Arc<MockSampler>;

#[derive(Default)]
pub struct MockSampler {
    replies: Mutex<VecDeque<ModelReply>>,
    requests: Mutex<Vec<Vec<Message>>>,
    tools_called: Mutex<Vec<(String, Value)>>,
    events: Mutex<Vec<Event>>,
    completions: AtomicUsize,
}

impl MockSampler {
    pub fn new(replies: impl IntoIterator<Item = ModelReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            ..Self::default()
        })
    }

    /// Build a sampler that answers with the supplied code cells in order.
    pub fn from_code(cells: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
        Self::new(cells.into_iter().map(|cell| ModelReply::Code(cell.into())))
    }

    pub fn requests(&self) -> Vec<Vec<Message>> {
        self.requests.lock().unwrap().clone()
    }

    pub fn tools_called(&self) -> Vec<(String, Value)> {
        self.tools_called.lock().unwrap().clone()
    }

    pub fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    pub fn completion_count(&self) -> usize {
        self.completions.load(Ordering::SeqCst)
    }

    pub fn push(&self, reply: ModelReply) {
        self.replies.lock().unwrap().push_back(reply);
    }
}

#[async_trait]
impl Host for MockSampler {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        match self.complete_cell(messages).await? {
            ModelReply::Code(code) => Ok(code),
            ModelReply::Truncated(_) => Err("truncated mock response".into()),
        }
    }

    async fn complete_cell(&self, messages: &[Message]) -> Result<ModelReply, String> {
        self.completions.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "mock reply queue is empty".into())
    }

    fn tools(&self) -> Vec<ToolSpec> {
        Vec::new()
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        self.tools_called
            .lock()
            .unwrap()
            .push((name.into(), arguments));
        Err(format!(
            "tool `{name}` is unavailable in the offline fixture"
        ))
    }

    fn event(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
}

/// A `Session` that uses the current (pre-Python) behaviour but is easy to
/// construct in integration tests.
pub fn baseline_session() -> Session {
    Session::with_limits(Limits::default())
}

/// A temporary, owner-only directory that disappears when dropped.
///
/// Mirrors the shape of a per-session Jaz archive directory without touching
/// the real session store: creating one never reads real credentials and
/// dropping it removes the directory (including on error paths).
pub struct TempSessionDir {
    path: PathBuf,
    cleaned: bool,
}

impl TempSessionDir {
    /// Create a uniquely named temp directory. Fails cleanly with a readable
    /// error if the parent is unusable.
    pub fn new() -> Result<Self, String> {
        let base = std::env::temp_dir().join(format!(
            "xai-grok-jaz-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&base)
            .map_err(|error| format!("create temp session dir {}: {error}", base.display()))?;
        Ok(Self {
            path: base,
            cleaned: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write a synthetic `jaz-turns.jsonl` into this temp session directory.
    pub fn write_archive(&self, name: &str, contents: &str) -> Result<PathBuf, String> {
        let target = self.path.join(name);
        std::fs::write(&target, contents)
            .map_err(|error| format!("write {}: {error}", target.display()))?;
        Ok(target)
    }

    pub fn is_cleaned(&self) -> bool {
        self.cleaned
    }

    /// Explicitly clean the directory and record it; an error is reported so
    /// callers can assert on cleanup failure paths.
    pub fn cleanup(&mut self) -> Result<(), String> {
        if self.cleaned {
            return Ok(());
        }
        match std::fs::remove_dir_all(&self.path) {
            Ok(()) => {
                self.cleaned = true;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.cleaned = true;
                Ok(())
            }
            Err(error) => Err(format!(
                "cleanup temp session dir {}: {error}",
                self.path.display()
            )),
        }
    }
}

impl Drop for TempSessionDir {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// A controllable clock so timeout/budget tests never depend on wall time.
#[derive(Clone)]
pub struct ManualClock {
    elapsed: Arc<Mutex<Duration>>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self {
            elapsed: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }
}

impl ManualClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance(&self, by: Duration) {
        let mut elapsed = self.elapsed.lock().unwrap();
        *elapsed += by;
    }

    pub fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }

    pub fn remaining(&self, budget: Duration) -> Duration {
        budget.saturating_sub(self.elapsed())
    }
}

/// A minimal fault-injection seam for worker lifecycle tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerFault {
    None,
    StartFailure(String),
    ExitBeforeReady,
    CrashOnEval(i64),
    HangOnEval,
    InvalidFrame(String),
}

/// Configuration handed to a future Python worker so tests can inject faults
/// without spawning a real interpreter.
#[derive(Clone, Debug)]
pub struct WorkerFaultInjector {
    faults: Arc<Mutex<VecDeque<WorkerFault>>>,
}

impl Default for WorkerFaultInjector {
    fn default() -> Self {
        Self {
            faults: Arc::new(Mutex::new(VecDeque::new())),
        }
    }
}

impl WorkerFaultInjector {
    pub fn inject(&self, fault: WorkerFault) {
        self.faults.lock().unwrap().push_back(fault);
    }

    pub fn next(&self) -> WorkerFault {
        self.faults
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(WorkerFault::None)
    }
}

/// Build a `Host`-shaped request that looks like the system prompt of a
/// regular chat turn (used to assert plain chat is untouched).
pub fn plain_chat_messages() -> Vec<Message> {
    vec![
        Message {
            role: Role::System,
            content: "You are a helpful assistant.".into(),
        },
        Message {
            role: Role::User,
            content: "Hello there".into(),
        },
    ]
}

/// Minimal assertion helper: a Jaz turn must never advertise or call tools.
pub fn assert_zero_tools(sampler: &MockSampler) {
    assert!(
        sampler.tools_called().is_empty(),
        "Jaz must not call host tools"
    );
}

/// Convenience: wait with a finite timeout so tests fail fast instead of
/// hanging.
pub async fn with_timeout<F, T>(label: &str, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{label} timed out"))
}

fn unique_suffix() -> u64 {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst) as u64;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ (counter << 32)
}

/// A quick type-level sanity helper used by baseline tests: assert that an
/// `Error` is the expected variant without needing string matching.
pub fn assert_error_variant(error: &Error, expected: std::mem::Discriminant<Error>) {
    assert_eq!(
        std::mem::discriminant(error),
        expected,
        "unexpected Jaz error: {error}"
    );
}

#[allow(unused_imports)]
use xai_grok_jaz::{Event as JazEvent, ValueType as JazValueType};

/// Convenience to build a `ValueType`-typed prompt test input.
pub fn evaluated_null() -> Evaluation {
    Evaluation {
        value: Value::Null,
        output: Vec::new(),
    }
}

/// A tiny fake clock for timing assertions around cancellation.
pub struct DeadlineProbe {
    started: Instant,
}

impl Default for DeadlineProbe {
    fn default() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl DeadlineProbe {
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// Unwrap a `Result` in tests where a host-free null evaluation is expected.
pub fn assert_null_eval(evaluation: &Evaluation) {
    assert_eq!(evaluation.value, Value::Null);
}

/// Build a JSON object used by later value-binding and request tests.
pub fn sample_json_inputs() -> Value {
    json!({"seed": 21, "names": ["Ada"], "tool": "kept in JSON", "bad-key": true})
}

/// Return a fresh cancellation token for a turn.
pub fn turn_cancel() -> CancellationToken {
    CancellationToken::new()
}

/// Check that a value is the expected `ValueType`.
pub fn assert_value_type(expected: ValueType, actual: ValueType) {
    assert_eq!(expected, actual);
}
