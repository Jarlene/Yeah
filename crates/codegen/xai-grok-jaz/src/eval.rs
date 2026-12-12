//! Parent-side transport for the isolated Evcxr worker.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use xai_tty_utils::{ProcessGroup, global_process_scope};

use crate::isolation::isolated_command;
use crate::worker::{MAX_FRAME, ParentFrame, WorkerFrame, display_value};
use crate::{Error, Evaluation};

pub(crate) enum HostRequest {
    Finish(Value),
    Tool { name: String, arguments: Value },
    Invoke { task: String, inputs: Value },
}

#[async_trait]
pub(crate) trait Callback {
    async fn request(&mut self, request: HostRequest) -> Result<Value, Error>;
}

pub(crate) struct Repl {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    group: Arc<ProcessGroup>,
    variables: BTreeMap<String, Value>,
    _scratch: tempfile::TempDir,
}

impl Repl {
    pub(crate) async fn start() -> Result<Self, Error> {
        let executable = std::env::current_exe().map_err(worker_error)?;
        let root = rust_sysroot().await?;
        let scratch = tempfile::Builder::new()
            .prefix("grok-jaz-")
            .tempdir()
            .map_err(worker_error)?;
        let mut command =
            isolated_command(&executable, scratch.path(), &root).map_err(Error::Worker)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, group) = global_process_scope()
            .spawn(command)
            .map_err(worker_error)?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| Error::Worker("No worker stdin".into()))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| Error::Worker("No worker stdout".into()))?;
        let mut repl = Self {
            child,
            input,
            output: BufReader::new(output),
            group,
            variables: BTreeMap::new(),
            _scratch: scratch,
        };
        match repl.receive().await? {
            WorkerFrame::Ready => Ok(repl),
            WorkerFrame::Fault { error } => Err(Error::Worker(error)),
            _ => Err(Error::Worker("Unexpected Evcxr startup frame".into())),
        }
    }

    pub(crate) fn variables(&self) -> &BTreeMap<String, Value> {
        &self.variables
    }

    pub(crate) async fn evaluate(
        &mut self,
        source: &str,
        callback: &mut (dyn Callback + Send),
    ) -> Result<Evaluation, Error> {
        self.send(&ParentFrame::Eval {
            source: source.to_owned(),
        })
        .await?;
        let mut host_failure = None;
        loop {
            match self.receive().await? {
                WorkerFrame::Input { prompt } => {
                    let result = match decode_request(&prompt) {
                        Ok(request) => callback.request(request).await,
                        Err(error) => Err(error),
                    };
                    let answer = match result {
                        Ok(value) => format!("OK:{value}"),
                        Err(error) => {
                            let message = error.to_string();
                            let safe_message = message.replace(['\n', '\r'], " ");
                            host_failure.get_or_insert(error);
                            format!("ERR:{safe_message}")
                        }
                    };
                    self.send(&ParentFrame::Reply { answer }).await?;
                }
                WorkerFrame::Cell {
                    value,
                    output,
                    variables,
                    error,
                } => {
                    self.variables = variables;
                    if let Some(error) = host_failure {
                        return Err(error);
                    }
                    if let Some(error) = error {
                        return Err(Error::Evaluation(error));
                    }
                    return Ok(Evaluation { value, output });
                }
                WorkerFrame::Fault { error } => return Err(Error::Worker(error)),
                WorkerFrame::Ready => {
                    return Err(Error::Worker("Unexpected Evcxr cell frame".into()));
                }
            }
        }
    }

    async fn send(&mut self, frame: &ParentFrame) -> Result<(), Error> {
        let mut bytes = serde_json::to_vec(frame).map_err(worker_error)?;
        if bytes.len() >= MAX_FRAME {
            return Err(Error::Worker(
                "Jaz request exceeds the protocol limit".into(),
            ));
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).await.map_err(worker_error)
    }

    async fn receive(&mut self) -> Result<WorkerFrame, Error> {
        let mut bytes = Vec::new();
        (&mut self.output)
            .take(MAX_FRAME as u64)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(worker_error)?;
        if bytes.last() != Some(&b'\n') {
            return Err(Error::Worker(
                "Isolated Evcxr worker exited or emitted an invalid frame".into(),
            ));
        }
        serde_json::from_slice(&bytes).map_err(worker_error)
    }
}

impl Drop for Repl {
    fn drop(&mut self) {
        let _ = self.group.kill();
        let _ = self.child.start_kill();
    }
}

async fn rust_sysroot() -> Result<PathBuf, Error> {
    if let Some(path) = std::env::var_os("GROK_JAZ_RUST_SYSROOT") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(Error::Worker(
                "GROK_JAZ_RUST_SYSROOT must be an absolute path".into(),
            ));
        }
        return validate_sysroot(path);
    }
    let mut command = Command::new("rustc");
    command.args(["--print", "sysroot"]).kill_on_drop(true);
    let result = command.output().await.map_err(|error| {
        Error::Worker(format!("Jaz needs a Rust toolchain with rust-src: {error}"))
    })?;
    if !result.status.success() {
        return Err(Error::Worker(
            "Rust did not report a sysroot for Jaz".into(),
        ));
    }
    let path = String::from_utf8(result.stdout).map_err(worker_error)?;
    let path = PathBuf::from(path.trim());
    if !has_sources(&path)
        && let Some(sibling) = installed_toolchain_with_sources(&path)
    {
        return validate_sysroot(sibling);
    }
    validate_sysroot(path)
}

fn validate_sysroot(path: PathBuf) -> Result<PathBuf, Error> {
    if !path.is_absolute() || !has_sources(&path) {
        return Err(Error::Worker(format!(
            "Rust sources are missing at {}. Run `rustup component add rust-src` or select a toolchain with GROK_JAZ_RUST_SYSROOT.",
            path.display()
        )));
    }
    dunce::canonicalize(path).map_err(worker_error)
}

fn has_sources(path: &Path) -> bool {
    path.join("lib/rustlib/src/rust/library/core/src/lib.rs")
        .is_file()
}

fn installed_toolchain_with_sources(current: &Path) -> Option<PathBuf> {
    // Rustup can pin the repository to a compiler without rust-src even when
    // a compatible host toolchain already has the source component installed.
    let root = current.parent()?;
    if root.file_name()?.to_str()? != "toolchains" {
        return None;
    }
    let arch = format!("-{}-", std::env::consts::ARCH);
    let (_, platform) = current.file_name()?.to_str()?.split_once(&arch)?;
    let host = format!("{arch}{platform}");
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(&host))
        })
        .map(|entry| entry.path())
        .filter(|path| has_sources(path))
        .max()
}

fn worker_error(error: impl std::fmt::Display) -> Error {
    Error::Worker(error.to_string())
}

fn decode_request(prompt: &str) -> Result<HostRequest, Error> {
    let Some(prompt) = prompt.strip_prefix("GROK_JAZ|") else {
        return Err(Error::Evaluation("Invalid Jaz host request".into()));
    };
    let mut fields = prompt.split('|');
    let (Some(kind), Some(key), Some(data), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(Error::Evaluation("Invalid Jaz host request".into()));
    };
    let key = unhex(key)?;
    let data = unhex(data)?;
    let json = || {
        serde_json::from_str::<Value>(&data)
            .map_err(|error| Error::Evaluation(format!("Invalid Jaz JSON: {error}")))
    };
    match kind {
        "finish" => Ok(HostRequest::Finish(display_value(Some(&data)))),
        "finish_json" => Ok(HostRequest::Finish(json()?)),
        "tool" => Ok(HostRequest::Tool {
            name: key,
            arguments: json()?,
        }),
        "invoke" => Ok(HostRequest::Invoke {
            task: key,
            inputs: json()?,
        }),
        _ => Err(Error::Evaluation("Unrecognized Jaz host request".into())),
    }
}

fn unhex(data: &str) -> Result<String, Error> {
    const MAX_PAYLOAD_BYTES: usize = 32 * 1024;
    let invalid = || Error::Evaluation("Invalid Jaz host request data".into());
    if data.len() > MAX_PAYLOAD_BYTES * 2 || !data.len().is_multiple_of(2) {
        return Err(invalid());
    }
    let bytes = data
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let [high, low] = pair else {
                return Err(invalid());
            };
            let digit = |byte: u8| char::from(byte).to_digit(16).ok_or_else(invalid);
            Ok((digit(*high)? * 16 + digit(*low)?) as u8)
        })
        .collect::<Result<Vec<_>, _>>()?;
    String::from_utf8(bytes).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_worker_capability_requests_and_typed_results() {
        let HostRequest::Finish(finished) = decode_request("GROK_JAZ|finish_json||3432").unwrap()
        else {
            panic!("expected result");
        };
        assert_eq!(finished, serde_json::json!(42));
        let HostRequest::Tool { name, arguments } =
            decode_request("GROK_JAZ|tool|72656164|7b7d").unwrap()
        else {
            panic!("expected tool");
        };
        assert_eq!(name, "read");
        assert_eq!(arguments, serde_json::json!({}));
        assert!(decode_request("GROK_JAZ|tool|0|7b7d").is_err());
        assert!(decode_request("GROK_JAZ|exec||").is_err());
    }
}
