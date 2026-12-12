//! Internal Evcxr worker protocol. The parent starts this process inside an OS sandbox.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MAX_FRAME: usize = 256 * 1024;
const MAX_OUTPUT: usize = 8 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ParentFrame {
    Eval { source: String },
    Reply { answer: String },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WorkerFrame {
    Ready,
    Fault {
        error: String,
    },
    Input {
        prompt: String,
    },
    Cell {
        value: Value,
        output: Vec<String>,
        variables: BTreeMap<String, Value>,
        error: Option<String>,
    },
}

/// Dispatch both Evcxr's internal child and the Grok worker before CLI or auth setup.
pub fn entry() -> Option<ExitCode> {
    evcxr::runtime_hook();
    if std::env::args_os().nth(1).as_deref() != Some(OsStr::new("--internal-jaz-repl")) {
        return None;
    }
    let result = run(&mut io::stdin().lock(), &mut io::stdout().lock());
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Jaz Evcxr worker: {error}");
            ExitCode::FAILURE
        }
    })
}

fn run(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
    let (context, streams) = match evcxr::EvalContext::new() {
        Ok(parts) => parts,
        Err(error) => {
            return send(
                output,
                &WorkerFrame::Fault {
                    error: error.to_string(),
                },
            );
        }
    };
    let stdout = Drain::start(streams.stdout);
    let stderr = Drain::start(streams.stderr);
    let mut context = evcxr::CommandContext::with_eval_context(context);
    if let Err(error) = context.execute(PRELUDE) {
        return send(
            output,
            &WorkerFrame::Fault {
                error: error.to_string(),
            },
        );
    }
    stdout.take();
    stderr.take();
    send(output, &WorkerFrame::Ready)?;

    while let Some(ParentFrame::Eval { source }) = receive(input)? {
        let variables = |context: &evcxr::CommandContext| {
            context
                .variables_and_types()
                .take(128)
                .map(|(name, ty)| (bounded(name, 256), Value::String(bounded(ty, 256))))
                .collect()
        };
        if source.lines().any(is_console_command) {
            send(
                output,
                &WorkerFrame::Cell {
                    value: Value::Null,
                    output: Vec::new(),
                    variables: variables(&context),
                    error: Some("Enter Rust code in Jaz. Use /jaz clear to reset the REPL.".into()),
                },
            )?;
            continue;
        }
        let (evaluated, disconnected) = {
            let streams = RefCell::new((&mut *input, &mut *output));
            let disconnected = RefCell::new(None);
            let mut callbacks = evcxr::EvalCallbacks {
                input_reader: &|request| {
                    if request.is_password || !request.prompt.starts_with("GROK_JAZ|") {
                        return "ERR:direct input is unavailable".to_owned();
                    }
                    let mut streams = streams.borrow_mut();
                    let (input, output) = &mut *streams;
                    let reply = send(
                        *output,
                        &WorkerFrame::Input {
                            prompt: request.prompt,
                        },
                    )
                    .and_then(|()| receive(*input));
                    match reply {
                        Ok(Some(ParentFrame::Reply { answer })) => answer,
                        Ok(_) => {
                            disconnected.replace(Some(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "Jaz host disconnected",
                            )));
                            "ERR:Jaz host disconnected".to_owned()
                        }
                        Err(error) => {
                            disconnected.replace(Some(error));
                            "ERR:Jaz host disconnected".to_owned()
                        }
                    }
                },
            };
            let result = context.execute_with_callbacks(&source, &mut callbacks);
            (result, disconnected.into_inner())
        };
        if let Some(error) = disconnected {
            return Err(error);
        }
        let mut lines = stdout.take();
        lines.extend(stderr.take());
        let (value, error) = match evaluated {
            Ok(output) => (display_value(output.get("text/plain")), None),
            Err(error) => (Value::Null, Some(bounded(&error.to_string(), MAX_OUTPUT))),
        };
        send(
            output,
            &WorkerFrame::Cell {
                value,
                output: lines,
                variables: variables(&context),
                error,
            },
        )?;
    }
    Ok(())
}

fn is_console_command(line: &str) -> bool {
    line.starts_with('!')
        || line
            .trim_start()
            .strip_prefix(':')
            .is_some_and(|rest| !rest.starts_with(':'))
}

fn receive(input: &mut impl BufRead) -> io::Result<Option<ParentFrame>> {
    let mut line = Vec::new();
    let length = input.take(MAX_FRAME as u64).read_until(b'\n', &mut line)?;
    if length == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Jaz request frame",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(io::Error::other)
}

fn send(output: &mut impl Write, frame: &WorkerFrame) -> io::Result<()> {
    let bytes = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if bytes.len() >= MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Jaz result exceeds the protocol limit",
        ));
    }
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    output.flush()
}

pub(crate) fn display_value(text: Option<&str>) -> Value {
    text.map(|text| {
        let text = bounded(text, MAX_OUTPUT);
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    })
    .unwrap_or(Value::Null)
}

fn bounded(text: &str, bytes: usize) -> String {
    text.get(..text.floor_char_boundary(text.len().min(bytes)))
        .unwrap_or_default()
        .to_owned()
}

#[derive(Default)]
struct Output {
    bytes: usize,
    lines: Vec<String>,
}

impl Output {
    fn push(&mut self, line: String) {
        let remaining = MAX_OUTPUT.saturating_sub(self.bytes);
        if remaining > 0 && self.lines.len() < 128 {
            let line = bounded(&line, remaining);
            self.bytes += line.len() + 1;
            self.lines.push(line);
        }
    }
}

struct Drain {
    buffer: Arc<Mutex<Output>>,
    reader: crossbeam_channel::Receiver<String>,
}

impl Drain {
    fn start(reader: crossbeam_channel::Receiver<String>) -> Self {
        let buffer = Arc::new(Mutex::new(Output::default()));
        // Evcxr waits for its stdout queue to empty before returning a cell.
        let collect = reader.clone();
        let collected = Arc::clone(&buffer);
        std::thread::spawn(move || {
            loop {
                if collect.is_empty() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let mut buffer = collected.lock().unwrap_or_else(|error| error.into_inner());
                for _ in 0..128 {
                    match collect.try_recv() {
                        Ok(line) => buffer.push(line),
                        Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                    }
                }
            }
        });
        Self { buffer, reader }
    }

    fn take(&self) -> Vec<String> {
        // Taking the lock before draining prevents a receiver from popping a final
        // line and publishing it after we have sent the completed cell.
        let mut buffer = self
            .buffer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for line in self.reader.try_iter().take(256) {
            buffer.push(line);
        }
        std::mem::take(&mut *buffer).lines
    }
}

const PRELUDE: &str = r#"
#[derive(Clone, Debug, PartialEq)]
enum JazValue {
    Null,
    Boolean(bool),
    Integer(i64),
    Unsigned(u64),
    Number(f64),
    Text(String),
    Array(Vec<JazValue>),
    Object(std::collections::BTreeMap<String, JazValue>),
}

fn __grok_jaz_hex(input: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for byte in input.bytes() { let _ = write!(encoded, "{byte:02x}"); }
    encoded
}
fn __grok_jaz_request(kind: &str, key: &str, data: &str) -> String {
    use std::io::Write as _;
    println!("EVCXR_INPUT_REQUEST:GROK_JAZ|{}|{}|{}", kind, __grok_jaz_hex(key), __grok_jaz_hex(data));
    let _ = std::io::stdout().flush();
    let mut result = String::new();
    std::io::stdin().read_line(&mut result).expect("Jaz host disconnected");
    let result = result.trim_end_matches(['\r', '\n']);
    if let Some(error) = result.strip_prefix("ERR:") { panic!("{error}"); }
    result.strip_prefix("OK:").expect("Invalid Jaz host response").to_owned()
}
fn finish<T: std::fmt::Debug>(value: T) { drop(__grok_jaz_request("finish", "", &format!("{value:?}"))); }
fn finish_json(value: &str) { drop(__grok_jaz_request("finish_json", "", value)); }
fn tool(name: &str, arguments_json: &str) -> String { __grok_jaz_request("tool", name, arguments_json) }
fn invoke(task: &str, inputs_json: &str) -> String { __grok_jaz_request("invoke", task, inputs_json) }
"#;
