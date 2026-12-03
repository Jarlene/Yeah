//! Line-oriented transport abstraction.

use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use xai_desktop_core::path::StateLayout;

pub trait Transport {
    fn recv_line(&mut self) -> io::Result<Option<String>>;
    fn send_line(&mut self, line: &str) -> io::Result<()>;
}

/// In-process transport used by tests and by embedders that do not want a
/// socket. Lines are queued verbatim; framing rules are applied by `rpc`.
#[derive(Default)]
pub struct MemoryTransport {
    inbound: VecDeque<String>,
    outbound: Vec<String>,
    closed: bool,
}

impl MemoryTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, line: impl Into<String>) {
        self.inbound.push_back(line.into());
    }

    pub fn push_request(&mut self, request: &super::rpc::Request) {
        self.inbound
            .push_back(serde_json::to_string(request).expect("request serializes"));
    }

    pub fn outbound(&self) -> &[String] {
        &self.outbound
    }

    pub fn drain_outbound(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbound)
    }

    pub fn close(&mut self) {
        self.closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

impl Transport for MemoryTransport {
    fn recv_line(&mut self) -> io::Result<Option<String>> {
        if self.closed {
            return Ok(None);
        }
        Ok(self.inbound.pop_front())
    }

    fn send_line(&mut self, line: &str) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "transport closed",
            ));
        }
        self.outbound.push(line.to_owned());
        Ok(())
    }
}

/// Real Unix domain socket transport. The socket lives under the 0700 run
/// directory and carries newline-delimited frames.
#[cfg(unix)]
pub struct UnixTransport {
    reader: io::BufReader<std::os::unix::net::UnixStream>,
}

#[cfg(unix)]
impl UnixTransport {
    pub fn connect(path: &std::path::Path) -> io::Result<Self> {
        let stream = std::os::unix::net::UnixStream::connect(path)?;
        Self::from_stream(stream)
    }

    pub fn from_stream(stream: std::os::unix::net::UnixStream) -> io::Result<Self> {
        Ok(Self {
            reader: io::BufReader::new(stream),
        })
    }
}

#[cfg(unix)]
impl Transport for UnixTransport {
    fn recv_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        Ok(Some(line))
    }

    fn send_line(&mut self, line: &str) -> io::Result<()> {
        let mut writer = self.reader.get_ref();
        writer.write_all(line.as_bytes())?;
        if !line.ends_with('\n') {
            writer.write_all(b"\n")?;
        }
        writer.flush()
    }
}

pub fn socket_path(layout: &StateLayout, uid: u32) -> std::path::PathBuf {
    layout.socket_path(uid)
}

#[cfg(unix)]
pub fn bind_socket(layout: &StateLayout, uid: u32) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let path = socket_path(layout, uid);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to replace a symlinked socket",
            ));
        }
        Ok(metadata) if metadata.file_type().is_socket() => {
            std::fs::remove_file(&path)?;
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} is not a socket", path.display()),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = std::os::unix::net::UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(unix)]
pub fn serve_connection(
    listener: &std::os::unix::net::UnixListener,
    host: &mut crate::dispatch::Host,
) -> io::Result<()> {
    let (stream, _) = listener.accept()?;
    let mut transport = UnixTransport::from_stream(stream)?;
    host.serve(&mut transport)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::{AllowApprovals, Host, HostConfig};
    use crate::rpc::{encode_response, Response};
    use crate::state::HostState;
    use serde_json::json;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use xai_desktop_core::path::StateLayout;
    use xai_desktop_core::policy::AllowAll;
    use xai_desktop_core::registry::Platform;
    use xai_desktop_platform::backends::InMemoryBackend;

    #[test]
    fn memory_transport_queues_and_drains_lines() {
        let mut transport = MemoryTransport::new();
        transport.push("one\n");
        transport.push("two");
        assert_eq!(transport.recv_line().unwrap().unwrap(), "one\n");
        assert_eq!(transport.recv_line().unwrap().unwrap(), "two");
        assert!(transport.recv_line().unwrap().is_none());

        let frame = encode_response(&Response::success(Some(json!(1)), json!({}))).unwrap();
        transport.send_line(&frame).unwrap();
        assert_eq!(transport.outbound().len(), 1);
        assert_eq!(transport.drain_outbound().len(), 1);
        assert!(transport.outbound().is_empty());
    }

    #[test]
    fn closed_transport_rejects_writes_and_reads_eof() {
        let mut transport = MemoryTransport::new();
        transport.close();
        assert!(transport.recv_line().unwrap().is_none());
        assert!(transport.send_line("x\n").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_round_trip_uses_real_transport() {
        let root = std::env::temp_dir().join(format!(
            "xai-desktop-ipc-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let layout = StateLayout::new(&root);
        layout.ensure().unwrap();
        let state = HostState::open(&root).unwrap();
        let config = HostConfig {
            platform: Platform::Macos,
            token: "ipc-token".into(),
            nonce: "ipc-nonce".into(),
            max_concurrency: 1,
        };
        let mut host = Host::new(
            config,
            state,
            Box::new(InMemoryBackend::new(Platform::Macos)),
            Box::new(AllowAll),
            Box::new(AllowApprovals),
        );
        let listener = bind_socket(&layout, 501).unwrap();
        let path = socket_path(&layout, 501);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let server = std::thread::spawn(move || serve_connection(&listener, &mut host));

        let mut client = UnixTransport::connect(&path).unwrap();
        client
            .send_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"tool_contract_version":"1.0.0","grok_version":"test","nonce":"ipc-nonce","token":"ipc-token"}}"#,
            )
            .unwrap();
        let initialized = client.recv_line().unwrap().unwrap();
        assert!(initialized.contains("\"protocol_version\":1"));
        client
            .send_line(r#"{"jsonrpc":"2.0","id":2,"method":"health"}"#)
            .unwrap();
        let health = client.recv_line().unwrap().unwrap();
        assert!(health.contains("\"ok\":true"));
        client
            .send_line(r#"{"jsonrpc":"2.0","id":3,"method":"shutdown","params":{"grace_ms":0}}"#)
            .unwrap();
        let shutdown = client.recv_line().unwrap().unwrap();
        assert!(shutdown.contains("\"stopped\":true"));
        server.join().unwrap().unwrap();

        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }
}
