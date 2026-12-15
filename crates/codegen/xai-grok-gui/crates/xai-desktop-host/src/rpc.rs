//! Newline-delimited JSON-RPC 2.0 framing.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const JSONRPC_VERSION: &str = "2.0";
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const HANDLER_ERROR: i64 = -32000;
pub const HANDSHAKE_REJECTED: i64 = -32001;
pub const METHOD_NOT_READY: i64 = -32002;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

impl Request {
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }

    pub fn validate(&self) -> Result<(), RpcError> {
        if self.jsonrpc.as_deref() != Some(JSONRPC_VERSION) {
            return Err(RpcError::new(INVALID_REQUEST, "jsonrpc must be \"2.0\""));
        }
        if self.method.is_empty() {
            return Err(RpcError::new(INVALID_REQUEST, "method must not be empty"));
        }
        if let Some(id) = &self.id {
            if !(id.is_string() || id.is_number() || id.is_null()) {
                return Err(RpcError::new(
                    INVALID_REQUEST,
                    "id must be string or number",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Map a desktop error onto a JSON-RPC handler error without losing the
    /// upstream code, recovery hint or disposition metadata.
    pub fn from_desktop(error: &xai_desktop_core::error::DesktopError) -> Self {
        Self::new(HANDLER_ERROR, error.message.clone())
            .with_data(serde_json::to_value(error).unwrap_or_else(|_| json!({})))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn success(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(id: Option<Value>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FramingError {
    Empty,
    TooLarge { bytes: usize },
    EmbeddedNewline,
    Serialize(String),
}

impl std::fmt::Display for FramingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty message"),
            Self::TooLarge { bytes } => {
                write!(f, "message is {bytes} bytes; limit {MAX_MESSAGE_BYTES}")
            }
            Self::EmbeddedNewline => f.write_str("message contains a raw newline"),
            Self::Serialize(err) => write!(f, "serialize failed: {err}"),
        }
    }
}

impl std::error::Error for FramingError {}

pub fn decode_line(line: &str) -> Result<Request, RpcError> {
    if line.trim().is_empty() {
        return Err(RpcError::new(INVALID_REQUEST, "empty message"));
    }
    if line.len() + 1 > MAX_MESSAGE_BYTES {
        return Err(RpcError::new(
            INVALID_REQUEST,
            format!("message exceeds {MAX_MESSAGE_BYTES} bytes"),
        ));
    }
    let request: Request = serde_json::from_str(line)
        .map_err(|err| RpcError::new(PARSE_ERROR, format!("parse error: {err}")))?;
    request.validate()?;
    Ok(request)
}

pub fn encode_response(response: &Response) -> Result<String, FramingError> {
    let mut text =
        serde_json::to_string(response).map_err(|err| FramingError::Serialize(err.to_string()))?;
    text.push('\n');
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(FramingError::TooLarge { bytes: text.len() });
    }
    Ok(text)
}

/// Parse a frame that still carries its trailing newline.
pub fn decode_frame(frame: &str) -> Result<Request, RpcError> {
    let line = frame
        .strip_suffix('\n')
        .ok_or_else(|| RpcError::new(INVALID_REQUEST, "frame must end with a newline"))?;
    if line.contains('\n') || line.contains('\r') {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "frame contains an embedded newline",
        ));
    }
    decode_line(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_request_and_notification() {
        let request = decode_line(r#"{"jsonrpc":"2.0","id":"req-1","method":"health"}"#).unwrap();
        assert_eq!(request.method, "health");
        assert!(!request.is_notification());

        let note =
            decode_line(r#"{"jsonrpc":"2.0","method":"$/cancelRequest","params":{}}"#).unwrap();
        assert!(note.is_notification());
    }

    #[test]
    fn rejects_malformed_and_wrong_versions() {
        assert_eq!(decode_line("{").unwrap_err().code, PARSE_ERROR);
        assert_eq!(
            decode_line(r#"{"jsonrpc":"1.0","id":1,"method":"health"}"#)
                .unwrap_err()
                .code,
            INVALID_REQUEST
        );
        assert_eq!(
            decode_line(r#"{"jsonrpc":"2.0","id":{"bad":true},"method":"health"}"#)
                .unwrap_err()
                .code,
            INVALID_REQUEST
        );
    }

    #[test]
    fn rejects_oversized_and_multiline_frames() {
        let big = "x".repeat(MAX_MESSAGE_BYTES);
        assert_eq!(decode_line(&big).unwrap_err().code, INVALID_REQUEST);
        let multiline = "{\"jsonrpc\":\"2.0\",\"method\":\"health\"}\n{}";
        assert!(decode_frame(multiline).is_err());
        assert!(decode_frame("{\"jsonrpc\":\"2.0\",\"method\":\"health\"}").is_err());
    }

    // IT-001 (framing part): the 4 MiB frame limit is enforced before parse.
    #[test]
    fn it_001_four_mib_framing_limit_is_enforced() {
        assert_eq!(MAX_MESSAGE_BYTES, 4 * 1024 * 1024);
        let exactly = "x".repeat(MAX_MESSAGE_BYTES - 1);
        let too_big = "x".repeat(MAX_MESSAGE_BYTES);
        assert!(
            decode_line(&exactly).is_err(),
            "not JSON, but not oversized"
        );
        assert!(decode_line(&too_big)
            .unwrap_err()
            .message
            .contains("exceeds"));
    }

    #[test]
    fn response_round_trips_with_single_trailing_newline() {
        let response = Response::success(Some(json!("req-1")), json!({"ok": true}));
        let frame = encode_response(&response).unwrap();
        assert!(frame.ends_with('\n'));
        assert_eq!(frame.matches('\n').count(), 1);
        let parsed: Response = serde_json::from_str(frame.trim_end()).unwrap();
        assert_eq!(parsed.result.unwrap()["ok"], true);
    }

    #[test]
    fn error_response_keeps_code_and_data() {
        let response = Response::failure(
            Some(json!(7)),
            RpcError::new(METHOD_NOT_FOUND, "unknown method").with_data(json!({"method":"nope"})),
        );
        let frame = encode_response(&response).unwrap();
        let parsed: Response = serde_json::from_str(frame.trim_end()).unwrap();
        let error = parsed.error.unwrap();
        assert_eq!(error.code, METHOD_NOT_FOUND);
        assert_eq!(error.data.unwrap()["method"], "nope");
    }
}
