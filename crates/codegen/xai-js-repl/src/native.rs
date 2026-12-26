//! One native JillClimb realm per REPL. The only guest capabilities are
//! console output and requests authorized by the caller's Rust callback.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io;
use std::ops::ControlFlow;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use jillclimb::{
    CapturedCheckpoint, CompileOptions, ExecutionError, ExtensionHost, ExtensionId, Host,
    HostBinding, HostDispatch, HostFunctionKey, HostInput, HostResult, Immediate, Limit,
    NativeResult, ObjectPreview, OwnValue, Policy, Realm, Resource, Value as Js, ValueHandle,
    compile,
};
use jillclimb_local_storage::implement_storage;
use jillclimb_snapshot_codec::{Encoding, Output};
use serde_json::Value;

use crate::{Cell, Error, Evaluation};
use tokio::sync::oneshot;

const DISPATCH: ExtensionId = ExtensionId::new(1);
const LOG: ExtensionId = ExtensionId::new(2);
const SERVICES: [(&str, HostFunctionKey, ExtensionId); 2] = [
    ("__dispatch", HostFunctionKey(1), DISPATCH),
    ("__log", HostFunctionKey(2), LOG),
];
const MAX_OUTPUT: usize = 16 * 1024;
const MAX_REQUEST: usize = 256 * 1024;

#[derive(Default)]
pub(crate) struct NativeHost {
    cell: Mutex<Option<Cell>>,
    output: Mutex<String>,
}

impl Host for NativeHost {
    type Error = io::Error;

    fn cancelled(&self) -> bool {
        self.cell
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| c.cancel.is_cancelled())
    }
}

implement_storage!(NativeHost);

impl ExtensionHost for NativeHost {
    fn native_service(&self, service: ExtensionId) -> bool {
        service == DISPATCH
    }

    async fn extension(
        request: HostDispatch<'_, Self>,
    ) -> io::Result<Option<HostResult<'_, Self>>> {
        let (host, service, call) = request.into_parts();
        let input = call
            .string(HostInput::Argument(0))
            .map_err(io::Error::other)?;
        if service == LOG {
            let mut output = host.output.lock().expect("console available");
            if output.len() < MAX_OUTPUT {
                let remaining = MAX_OUTPUT - output.len();
                let line = String::from_utf16_lossy(&input[..input.len().min(remaining)]);
                output.push_str(&line[..line.floor_char_boundary(remaining - 1)]);
                output.push('\n');
            }
            return Ok(Some(HostResult::Return(Immediate::Undefined)));
        }
        if service != DISPATCH {
            return Ok(None);
        }
        if input.len() > MAX_REQUEST {
            return Err(io::Error::other("JillClimb request too large"));
        }
        let text = String::from_utf16(input).map_err(io::Error::other)?;
        let request = serde_json::from_str(&text)?;
        let (reply, response) = oneshot::channel();
        host.cell
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(|| io::Error::other("Host requests are disabled in the prelude"))?
            .requests
            .send((request, reply))
            .map_err(|_| io::Error::other("REPL closed"))?;
        let result = response
            .blocking_recv()
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        let mut native = call
            .native()
            .ok_or_else(|| io::Error::other("unbound callback"))?;
        let reply = native
            .intern_str(&result.to_string())
            .await
            .map_err(|_| io::Error::other("failed to allocate guest reply"))?;
        Ok(Some(native.finish(NativeResult::Return(Js::String(reply)))))
    }
}

pub const ENGINE_LIMIT: &str = "JillClimb fuel or memory limit reached";

// The host provides synchronous storage and callbacks. The only suspension
// is a request for additional fuel or memory, which we never grant.
pub(crate) fn drive<T, E: Display>(task: impl Future<Output = Result<T, E>>) -> Result<T, String> {
    match pin!(task).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result.map_err(message),
        Poll::Pending => Err(ENGINE_LIMIT.into()),
    }
}

fn message(error: impl Display) -> String {
    error.to_string()
}

/// Keep the engine's trusted receipt paired with its versioned stream.
/// Neither part can be constructed from guest-provided data.
pub struct Snapshot {
    checkpoint: CapturedCheckpoint,
    stream: Output,
}

pub(crate) struct NativeRepl<'a> {
    host: &'a NativeHost,
    policy: Policy,
    realm: Realm<'a, NativeHost>,
    hidden: BTreeSet<String>,
}

impl<'a> NativeRepl<'a> {
    pub(crate) fn new(host: &'a NativeHost, policy: Policy, prelude: &str) -> Result<Self, String> {
        let realm = Realm::new(host, &policy);
        for (name, key, service) in SERVICES {
            drive(realm.install(
                None,
                name,
                HostBinding::KeyedFunction {
                    arity: 1,
                    service,
                    key,
                },
            ))?;
        }
        let prelude = drive(compile(host, prelude, CompileOptions::default(), &policy))?;
        drive(realm.execute(&prelude))?;
        let mut hidden = BTreeSet::new();
        realm
            .inspect_bindings(|name, _, _| {
                hidden.insert(String::from_utf16_lossy(name));
                ControlFlow::Continue(())
            })
            .map_err(message)?;
        Ok(Self {
            host,
            policy,
            realm,
            hidden,
        })
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot, Error> {
        let mut stream = Output::new(Encoding::Varint);
        let checkpoint = self
            .realm
            .snapshot(&mut stream)
            .map_err(|e| Error::Evaluation(message(e)))?;
        Ok(Snapshot { checkpoint, stream })
    }

    pub(crate) fn restore(&mut self, snapshot: &Snapshot) -> Result<(), Error> {
        // The engine restores usage from the receipt. Tighten the ceiling by
        // the work since capture so repeated rewinds never refund that work.
        let mut policy = self.policy.clone();
        let saved = snapshot.checkpoint.budget();
        let mut limit = policy
            .limit(Resource::Fuel)
            .min(saved.policy().limit(Resource::Fuel));
        if let Limit::Finite(current) = policy.limit(Resource::Fuel) {
            let used = self
                .realm
                .used(Resource::Fuel)
                .map_err(|e| Error::Evaluation(message(e)))?;
            let remaining = current.saturating_sub(used);
            limit = limit.min(Limit::Finite(
                saved.used(Resource::Fuel).saturating_add(remaining),
            ));
        }
        policy.set(Resource::Fuel, limit);
        self.restore_under(snapshot, policy)
    }

    fn restore_under(&mut self, snapshot: &Snapshot, policy: Policy) -> Result<(), Error> {
        // Restore and validate in isolation. Resolve only engine-owned keys,
        // regardless of guest changes to the global object or function aliases.
        let restored = drive(Realm::restore_with_functions(
            self.host,
            &policy,
            &snapshot.checkpoint,
            &mut snapshot.stream.input(),
            |key| {
                Ok(SERVICES
                    .iter()
                    .find(|(_, k, _)| *k == key)
                    .map(|(_, _, id)| *id))
            },
        ))
        .map_err(Error::Evaluation)?;
        self.policy = policy;
        self.realm = restored;
        Ok(())
    }

    pub(crate) fn evaluate(&mut self, source: &str, cell: Cell) -> Result<Evaluation, Error> {
        if cell.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let script = |text: &str| {
            drive(compile(
                self.host,
                text,
                CompileOptions::default(),
                &self.policy,
            ))
        };
        // A script keeps declarations in the session. Only retry compilation
        // for a standalone await expression, never re-run a failing cell.
        let program = script(source)
            .or_else(|error| {
                let expression = source.trim().trim_end_matches(';');
                if expression.starts_with("await ") || expression.starts_with("await(") {
                    script(&format!("(async () => ({expression}\n))()"))
                } else {
                    Err(error)
                }
            })
            .map_err(Error::Evaluation)?;
        let snapshot = self.snapshot()?;
        let json_bytes = cell.json_bytes;
        *self.host.cell.lock().unwrap() = Some(cell);
        self.host.output.lock().expect("console available").clear();
        let result = drive(async {
            let value = match self.realm.execute_owned(&program).await {
                Ok(value) => value,
                Err(ExecutionError::Exception(thrown)) => {
                    let value = self.realm.value_handle(&thrown).map_err(message)?;
                    return Err(self.exception(value));
                }
                Err(error) => return Err(message(error)),
            };
            while self.realm.run_next_job().await.map_err(message)? {}
            if self.realm.has_unhandled_rejection().map_err(message)? {
                return Err("Unhandled JavaScript promise rejection".to_owned());
            }
            let mut value = self.realm.value_handle(&value).map_err(message)?;
            if let ValueHandle::Object(id) = value
                && let Ok((ObjectPreview::Promise, _)) = self
                    .realm
                    .preview_object(id, 0, |_, _| ControlFlow::Break(()))
                && let Ok(Some(resolved)) = self.realm.promise_result(id)
            {
                value = resolved;
            }
            let preview = if let Some(limit) = json_bytes {
                let mut remaining = MAX_REQUEST;
                let data = self.json_data(value, 0, &mut remaining, true).ok_or_else(|| {
                    "Expected JSON data with finite numbers, safe integers and no cycles, accessors or unsupported values".to_owned()
                })?;
                if serde_json::to_vec(&data).map_err(message)?.len() > limit {
                    return Err(format!("JSON result exceeds {limit} bytes"));
                }
                data
            } else {
                self.preview(value)
            };
            if !matches!(value, ValueHandle::Undefined) && self.hidden.contains("__setResult") {
                // Handles belong to a specific realm incarnation. Resolve the
                // prelude's constant again after any rollback or restore.
                let mut setter = None;
                self.realm
                    .inspect_bindings(|name, kind, binding| {
                        if name == b"__setResult".map(u16::from)
                            && matches!(kind, jillclimb::GlobalBinding::Immutable)
                        {
                            setter = binding;
                            return ControlFlow::Break(());
                        }
                        ControlFlow::Continue(())
                    })
                    .map_err(message)?;
                if let Some(ValueHandle::Object(setter)) = setter {
                    self.realm
                        .call(setter, ValueHandle::Undefined, &[value])
                        .await
                        .map_err(message)?;
                }
            }
            let output = self
                .host
                .output
                .lock()
                .expect("console available")
                .lines()
                .map(str::to_owned)
                .collect();
            Ok(Evaluation {
                is_undefined: matches!(value, ValueHandle::Undefined),
                value: preview,
                output,
            })
        });
        let cell = self.host.cell.lock().unwrap().take().unwrap();
        let result = if cell.cancel.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            result.map_err(Error::Evaluation)
        };
        if result.is_err() {
            // A failed rollback must discard the partially mutated realm.
            // Host errors and cancellation can invalidate the execution lease,
            // leaving no final receipt to charge. Recover from the saved one.
            if self.realm.used(Resource::Fuel).is_ok() {
                self.restore(&snapshot)
            } else {
                self.restore_under(&snapshot, self.policy.clone())
            }
            .map_err(|e| Error::Worker(format!("JillClimb rollback failed: {e}")))?;
        }
        result
    }

    fn exception(&self, value: ValueHandle) -> String {
        if let ValueHandle::Object(id) = value
            && let Ok(Some(label)) = self.realm.error_label(value)
        {
            if let Ok(Some(property)) = self.realm.inspect_object(id, &b"message".map(u16::from))
                && let OwnValue::Data(ValueHandle::String(detail)) = property.value()
                && let Ok(text) = self.realm.with_string(detail, preview_text)
            {
                return format!("Uncaught {label}: {text}");
            }
            return format!("Uncaught {label}");
        }
        format!("Uncaught {}", self.preview(value))
    }

    fn preview(&self, value: ValueHandle) -> Value {
        let mut remaining = MAX_OUTPUT;
        self.preview_value(value, 0, &mut remaining)
    }

    // Inspect only data properties. Displaying a cell must never call a
    // getter, proxy trap or toJSON method with ambient access to tools.
    fn preview_value(&self, value: ValueHandle, depth: usize, remaining: &mut usize) -> Value {
        if *remaining == 0 || depth > 8 {
            return Value::Null;
        }
        *remaining -= 1;
        match value {
            ValueHandle::Null | ValueHandle::Undefined => Value::Null,
            ValueHandle::Boolean(v) => v.into(),
            ValueHandle::Number(v) if v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 => {
                Value::from(v as i64)
            }
            ValueHandle::Number(v) if v.is_finite() => v.into(),
            ValueHandle::Number(v) => v.to_string().into(),
            ValueHandle::String(id) => self
                .realm
                .with_string(id, |units| {
                    let len = units.len().min(*remaining);
                    *remaining -= len;
                    Value::from(String::from_utf16_lossy(&units[..len]))
                })
                .unwrap_or_default(),
            ValueHandle::Object(id) => {
                let mut fields = Vec::new();
                let preview = self.realm.preview_object(id, 256, |name, field| {
                    if name.len() >= *remaining {
                        return ControlFlow::Break(());
                    }
                    *remaining -= name.len();
                    if let OwnValue::Data(value) = field {
                        fields.push((String::from_utf16_lossy(name), value));
                    }
                    ControlFlow::Continue(())
                });
                match preview {
                    Ok((ObjectPreview::Array(len), false))
                        if len <= 256 && len as usize <= *remaining =>
                    {
                        *remaining -= len as usize;
                        let mut items = vec![Value::Null; len as usize];
                        for (key, item) in fields {
                            if let Ok(index) = key.parse::<usize>()
                                && index < items.len()
                            {
                                items[index] = self.preview_value(item, depth + 1, remaining);
                            }
                        }
                        Value::Array(items)
                    }
                    Ok((ObjectPreview::Ordinary, false)) => Value::Object(
                        fields
                            .into_iter()
                            .rev()
                            .map(|(key, item)| {
                                (key, self.preview_value(item, depth + 1, remaining))
                            })
                            .collect(),
                    ),
                    _ => "[object]".into(),
                }
            }
            ValueHandle::BigInt(_) => "[bigint]".into(),
            ValueHandle::Symbol(_) => "[symbol]".into(),
        }
    }

    fn bindings(&self) -> BTreeMap<String, Option<ValueHandle>> {
        let mut bindings = BTreeMap::new();
        let _ = self.realm.inspect_bindings(|name, _, value| {
            if bindings.len() >= 128 {
                return ControlFlow::Break(());
            }
            if name.len() <= 120
                && let Ok(name) = String::from_utf16(name)
                && !SERVICES.iter().any(|(service, _, _)| *service == name)
                && !self.hidden.contains(&name)
            {
                bindings.entry(name).or_insert(value);
            }
            ControlFlow::Continue(())
        });
        bindings
    }

    pub(crate) fn export_data(&self) -> BTreeMap<String, Value> {
        self.bindings()
            .into_iter()
            .filter_map(|(name, value)| {
                let mut remaining = MAX_REQUEST;
                Some((name, self.json_data(value?, 0, &mut remaining, false)?))
            })
            .collect()
    }

    // Unlike the UI preview, never substitute a placeholder for a value that
    // cannot survive a JSON round trip. Depth and size also bound cycles.
    fn json_data(
        &self,
        value: ValueHandle,
        depth: usize,
        remaining: &mut usize,
        strict: bool,
    ) -> Option<Value> {
        if depth > 32 {
            return None;
        }
        *remaining = remaining.checked_sub(1)?;
        match value {
            ValueHandle::Null => Some(Value::Null),
            ValueHandle::Boolean(v) => Some(v.into()),
            ValueHandle::Number(v) if strict && v.abs() >= 9_007_199_254_740_992.0 => None,
            ValueHandle::Number(v) if v == 0.0 && v.is_sign_negative() => Some(v.into()),
            ValueHandle::Number(v) if v.is_finite() => Some(self.preview(value)),
            ValueHandle::String(id) => self
                .realm
                .with_string(id, |units| {
                    *remaining = remaining.checked_sub(units.len())?;
                    Some(Value::from(String::from_utf16(units).ok()?))
                })
                .ok()?,
            ValueHandle::Object(id) => {
                let mut fields = Vec::new();
                let (kind, truncated) = self
                    .realm
                    .preview_object(
                        id,
                        if strict { MAX_REQUEST } else { 4096 },
                        |name, field| {
                            let OwnValue::Data(value) = field else {
                                return ControlFlow::Break(());
                            };
                            if name.len() > *remaining {
                                return ControlFlow::Break(());
                            }
                            *remaining -= name.len();
                            let Ok(key) = String::from_utf16(name) else {
                                return ControlFlow::Break(());
                            };
                            fields.push((key, value));
                            ControlFlow::Continue(())
                        },
                    )
                    .ok()?;
                if truncated {
                    return None;
                }
                match kind {
                    ObjectPreview::Array(len) if fields.len() == len as usize => {
                        let mut items = vec![Value::Null; fields.len()];
                        for (key, value) in fields {
                            let index = key.parse::<usize>().ok()?;
                            if index.to_string() != key {
                                return None;
                            }
                            *items.get_mut(index)? =
                                self.json_data(value, depth + 1, remaining, strict)?;
                        }
                        Some(Value::Array(items))
                    }
                    ObjectPreview::Ordinary => {
                        let mut object = serde_json::Map::new();
                        for (name, value) in fields.into_iter().rev() {
                            object
                                .insert(name, self.json_data(value, depth + 1, remaining, strict)?);
                        }
                        Some(Value::Object(object))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(crate) fn variables(&self) -> BTreeMap<String, Value> {
        self.bindings()
            .into_iter()
            .map(|(name, value)| {
                let kind = match value {
                    Some(ValueHandle::Object(id)) => {
                        match self
                            .realm
                            .preview_object(id, 0, |_, _| ControlFlow::Break(()))
                        {
                            Ok((ObjectPreview::Array(_), _)) => "array",
                            Ok((ObjectPreview::Function | ObjectPreview::AsyncFunction, _)) => {
                                "function"
                            }
                            _ => "object",
                        }
                    }
                    Some(ValueHandle::Number(_)) => "number",
                    Some(ValueHandle::String(_)) => "string",
                    Some(ValueHandle::Boolean(_)) => "boolean",
                    Some(ValueHandle::Null) => "null",
                    Some(ValueHandle::Symbol(_)) => "symbol",
                    Some(ValueHandle::BigInt(_)) => "bigint",
                    _ => "undefined",
                };
                (name, Value::from(kind))
            })
            .collect()
    }
}

fn preview_text(units: &[u16]) -> String {
    String::from_utf16_lossy(&units[..units.len().min(MAX_OUTPUT)])
}
