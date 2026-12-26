//! A persistent JillClimb realm on its own thread. No filesystem, processes
//! or network access are installed. Host effects go through [Callback].
mod native;
pub mod syntax;

use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

use async_trait::async_trait;
pub use jillclimb::{Limit, Policy, Resource};
pub use native::{ENGINE_LIMIT, Snapshot};
use native::{NativeHost, NativeRepl};
use serde_json::Value;
use tokio::sync::{mpsc as events, oneshot};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("JavaScript execution cancelled")]
    Cancelled,
    #[error("{0}")]
    Evaluation(String),
    #[error("JavaScript worker stopped: {0}")]
    Worker(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    /// Bounded preview. Accessors are never invoked.
    pub value: Value,
    pub is_undefined: bool,
    pub output: Vec<String>,
}

/// Requests are untrusted, including calls made directly to `__dispatch`.
/// Check authorization and validate each payload before acting on it.
#[async_trait]
pub trait Callback: Send {
    async fn request(&mut self, request: Value) -> Result<Value, String>;
}

#[async_trait]
impl Callback for () {
    async fn request(&mut self, _: Value) -> Result<Value, String> {
        Err("No host callback installed".into())
    }
}

type Variables = BTreeMap<String, Value>;
type Request = (Value, oneshot::Sender<Result<Value, String>>);

struct Cell {
    requests: events::UnboundedSender<Request>,
    cancel: CancellationToken,
    json_bytes: Option<usize>,
}

enum Command {
    Evaluate(
        String,
        Cell,
        oneshot::Sender<(Result<Evaluation, Error>, Variables)>,
    ),
    Export(oneshot::Sender<Variables>),
    Snapshot(oneshot::Sender<Result<Snapshot, Error>>),
    Restore(Arc<Snapshot>, oneshot::Sender<Result<Variables, Error>>),
}

pub struct Repl {
    cells: mpsc::Sender<Command>,
    variables: Variables,
}

impl Repl {
    /// Start a standalone JavaScript session with console output and the
    /// previous expression value in `_`. No host operations are enabled.
    pub async fn new() -> Result<Self, Error> {
        Self::start(r#"
            let _;
            const __setResult = value => { _ = value; };
            const console = Object.freeze({
                log(...args) {
                    __log(args.map(x => typeof x === "object" ? JSON.stringify(x) : String(x)).join(" "));
                }
            });
        "#).await
    }

    /// Install the supplied JavaScript once. It can define helpers using
    /// `__log(text)` and `__dispatch(jsonText) -> jsonText`. Dispatch is
    /// available only during subsequent cells. A prelude may opt into saving
    /// the real result via `let _; const __setResult = value => { _ = value; };`.
    pub async fn start(prelude: &str) -> Result<Self, Error> {
        Self::with_policy(prelude, Policy::bounded()).await
    }

    pub async fn with_policy(prelude: &str, policy: Policy) -> Result<Self, Error> {
        let (cells, sources) = mpsc::channel();
        let (ready, started) = oneshot::channel();
        let prelude = prelude.to_owned();
        std::thread::Builder::new()
            .name("jillclimb".into())
            // The engine's statically composed interpreter futures are large in debug builds.
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let host = NativeHost::default();
                let mut realm = match NativeRepl::new(&host, policy, &prelude) {
                    Ok(realm) => realm,
                    Err(error) => {
                        let _ = ready.send(Err(Error::Worker(error)));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(command) = sources.recv() {
                    match command {
                        Command::Evaluate(source, cell, reply) => {
                            let result = realm.evaluate(&source, cell);
                            let fatal = matches!(result, Err(Error::Worker(_)));
                            let _ = reply.send((result, realm.variables()));
                            if fatal {
                                return;
                            }
                        }
                        Command::Export(reply) => {
                            let _ = reply.send(realm.export_data());
                        }
                        Command::Snapshot(reply) => {
                            let _ = reply.send(realm.snapshot());
                        }
                        Command::Restore(snapshot, reply) => {
                            let _ =
                                reply.send(realm.restore(&snapshot).map(|()| realm.variables()));
                        }
                    }
                }
            })
            .map_err(|error| Error::Worker(error.to_string()))?;
        started.await.map_err(stopped)??;
        Ok(Self {
            cells,
            variables: Variables::new(),
        })
    }

    /// Up to 128 user-defined names (120 UTF-16 units each) and their type labels.
    pub fn variables(&self) -> &Variables {
        &self.variables
    }

    /// Copy JSON-compatible data properties only. Skips entire bindings for
    /// unsupported, oversized or cyclic values. Prototypes and non-enumerable
    /// properties are not part of JSON data. Never invokes guest code.
    pub async fn export_data(&self) -> Result<Variables, Error> {
        let (reply, data) = oneshot::channel();
        self.cells.send(Command::Export(reply)).map_err(stopped)?;
        data.await.map_err(stopped)
    }

    pub async fn snapshot(&self) -> Result<Snapshot, Error> {
        let (reply, snapshot) = oneshot::channel();
        self.cells.send(Command::Snapshot(reply)).map_err(stopped)?;
        snapshot.await.map_err(stopped)?
    }

    /// Accept only a trusted snapshot from the same application and prelude.
    pub async fn restore(&mut self, snapshot: Arc<Snapshot>) -> Result<(), Error> {
        let (reply, variables) = oneshot::channel();
        self.cells
            .send(Command::Restore(snapshot, reply))
            .map_err(stopped)?;
        self.variables = variables.await.map_err(stopped)??;
        Ok(())
    }

    /// Evaluate with host requests disabled.
    pub async fn eval(&mut self, source: &str) -> Result<Evaluation, Error> {
        self.evaluate(source, &mut ()).await
    }

    pub async fn evaluate(
        &mut self,
        source: &str,
        callback: &mut dyn Callback,
    ) -> Result<Evaluation, Error> {
        self.evaluate_cancellable(source, callback, CancellationToken::new())
            .await
    }

    /// Cancellation and JavaScript errors roll back guest mutations. Effects
    /// already performed by a host callback cannot be rolled back.
    pub async fn evaluate_cancellable(
        &mut self,
        source: &str,
        callback: &mut dyn Callback,
        cancel: CancellationToken,
    ) -> Result<Evaluation, Error> {
        self.run(source, callback, cancel, None).await
    }

    /// Like evaluate_cancellable, but require a complete JSON result in
    /// Evaluation.value. Reject lossy conversions instead of returning a UI
    /// preview. No getter, proxy trap or toJSON method is invoked for export.
    pub async fn evaluate_json(
        &mut self,
        source: &str,
        callback: &mut dyn Callback,
        cancel: CancellationToken,
        max_bytes: usize,
    ) -> Result<Evaluation, Error> {
        self.run(source, callback, cancel, Some(max_bytes)).await
    }

    async fn run(
        &mut self,
        source: &str,
        callback: &mut dyn Callback,
        cancel: CancellationToken,
        json_bytes: Option<usize>,
    ) -> Result<Evaluation, Error> {
        // Per-cell channels prevent late messages after a dropped future from
        // being handled by a later cell's callback.
        let cancel = cancel.child_token();
        let _guard = cancel.clone().drop_guard();
        let (requests, mut pending) = events::unbounded_channel();
        let (reply, completed) = oneshot::channel();
        let cell = Cell {
            requests,
            cancel: cancel.clone(),
            json_bytes,
        };
        self.cells
            .send(Command::Evaluate(source.to_owned(), cell, reply))
            .map_err(stopped)?;
        while let Some((request, reply)) = pending.recv().await {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err("JavaScript execution cancelled".into()),
                result = callback.request(request) => result,
            };
            let _ = reply.send(result);
        }
        let (result, variables) = completed.await.map_err(stopped)?;
        self.variables = variables;
        result
    }
}

fn stopped<T>(_: T) -> Error {
    Error::Worker("JillClimb interpreter thread stopped".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn standalone_cells_keep_results_without_a_host() {
        let mut repl = Repl::new().await.unwrap();
        let result = repl
            .eval("let x = 6; console.log('x', x); x * 7")
            .await
            .unwrap();
        assert_eq!(result.output, ["x 6"]);
        assert_eq!(repl.eval("_ + x").await.unwrap().value, 48);
        assert_eq!(
            repl.eval("await Promise.resolve(x + 1);")
                .await
                .unwrap()
                .value,
            7
        );
    }

    #[tokio::test]
    async fn results_and_safe_export_survive_restore() {
        let mut repl = Repl::start("let _; const __setResult = v => { _ = v; };")
            .await
            .unwrap();
        let cell = repl
            .eval(
                r#"
            let count = 0;
            let data = {values: [null, true, "文字", 3]};
            let unsafeData = {get secret() { ++count; }};
            const fn = x => x + 1;
            const cyclic = {}; cyclic.me = cyclic;
            __log("hello");
            fn
        "#,
            )
            .await
            .unwrap();
        assert_eq!(cell.output, ["hello"]);
        assert_eq!(repl.variables().len(), 5);
        let saved = Arc::new(repl.snapshot().await.unwrap());
        assert_eq!(repl.eval("_(1)").await.unwrap().value, 2);
        repl.restore(saved).await.unwrap();
        assert_eq!(repl.eval("_(2)").await.unwrap().value, 3);
        let exported = repl.export_data().await.unwrap();
        assert_eq!(exported.len(), 2);
        assert_eq!(exported["data"], json!({"values":[null,true,"文字",3]}));
        assert_eq!(repl.eval("count").await.unwrap().value, 0);
        assert!(repl.eval("void 0").await.unwrap().is_undefined);
        assert!(!repl.eval("null").await.unwrap().is_undefined);
        assert_eq!(repl.eval("Promise.resolve(7)").await.unwrap().value, 7);
    }

    #[tokio::test]
    async fn strict_results_are_complete_or_rejected_without_running_accessors() {
        let mut repl = Repl::new().await.unwrap();
        repl.eval("let reads = 0; let data = []; for (let i=0; i<300; i++) data.push(i);")
            .await
            .unwrap();
        let result = repl
            .evaluate_json("data", &mut (), CancellationToken::new(), 4096)
            .await
            .unwrap();
        assert_eq!(result.value[299], 299);
        assert_eq!(
            repl.evaluate_json("null", &mut (), CancellationToken::new(), 4)
                .await
                .unwrap()
                .value,
            Value::Null
        );
        for (source, size) in [
            ("({get x() { __dispatch('1'); reads++; }})", 128),
            ("({toJSON() { reads++; }})", 128),
            ("({x: NaN})", 128),
            ("9007199254740992", 128),
            ("void 0", 128),
            ("let c = {}; c.c = c; c", 128),
            ("[1,,3]", 128),
            ("'字'", 4),
        ] {
            let err = repl
                .evaluate_json(source, &mut (), CancellationToken::new(), size)
                .await
                .unwrap_err();
            assert!(
                matches!(err, Error::Evaluation(s) if s.contains("JSON")),
                "{source}"
            );
        }
        assert_eq!(repl.eval("reads").await.unwrap().value, 0);
    }

    #[tokio::test]
    async fn failed_javascript_rolls_back_bindings_but_still_costs_fuel() {
        let mut policy = Policy::bounded();
        policy.set(Resource::Fuel, Limit::Finite(10_000));
        let mut repl = Repl::with_policy("", policy).await.unwrap();
        for attempt in 0..32 {
            let error = repl
                .eval("let n = 0; while (n < 100) n++; throw n")
                .await
                .unwrap_err();
            if error == Error::Evaluation(ENGINE_LIMIT.into()) {
                assert!(attempt > 0);
                return;
            }
            assert_eq!(error, Error::Evaluation("Uncaught 100".into()));
        }
        panic!("repeated failed cells refunded the fuel they consumed");
    }

    #[tokio::test]
    async fn interrupted_host_request_rolls_back_and_allows_more_cells() {
        struct Interrupt(CancellationToken);
        #[async_trait]
        impl Callback for Interrupt {
            async fn request(&mut self, request: Value) -> Result<Value, String> {
                assert_eq!(request, 42);
                self.0.cancel();
                std::future::pending().await
            }
        }
        let mut repl = Repl::start("").await.unwrap();
        repl.eval("let n = 3; const __setResult = () => { n++; };")
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let result = repl
            .evaluate_cancellable(
                "n = 9; __dispatch('42')",
                &mut Interrupt(cancel.clone()),
                cancel,
            )
            .await;
        assert_eq!(result, Err(Error::Cancelled));
        assert!(repl.eval("n = 5; throw 1;").await.is_err());
        assert!(repl.eval("n = 2; __dispatch('42')").await.is_err());
        assert_eq!(repl.eval("n").await.unwrap().value, 3);
        assert_eq!(repl.eval("n").await.unwrap().value, 3);
    }
}
