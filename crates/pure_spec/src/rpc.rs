//! JSON-RPC 2.0 message types for the engine's line-delimited stdio transport.
//!
//! The wire format is *newline-delimited*: one JSON-RPC message per line on stdin/stdout.
//! Logs and engine output never go to stdout — only protocol messages do.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// JSON-RPC reserved error codes (plus the engine's application range at `-32000`).
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestId::Number(n) => write!(f, "{n}"),
            RequestId::String(s) => write!(f, "{s}"),
        }
    }
}

/// An incoming request. `id: None` marks a notification (no response expected).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Request {
    #[serde(default = "default_version")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<RequestId>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

fn default_version() -> String {
    "2.0".to_string()
}

fn static_version() -> &'static str {
    "2.0"
}

impl Request {
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }

    /// `params` as an object (or `null`).
    pub fn params_or_null(&self) -> Value {
        self.params.clone().unwrap_or(Value::Null)
    }
}

/// The `error` object of a JSON-RPC response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A JSON-RPC response (success or error).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(skip_deserializing, default = "static_version")]
    pub jsonrpc: &'static str,
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn success(id: Option<RequestId>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(
        id: Option<RequestId>,
        code: i64,
        message: impl Into<String>,
        data: Option<Value>,
    ) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }

    /// An error from a protocol-level problem (not an engine capability).
    pub fn protocol_error(code: i64, message: impl Into<String>) -> Self {
        Self::error(None, code, message, None)
    }

    /// One line of JSON, terminated by `\n`, ready for stdout.
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_else(|_| {
            serde_json::to_string(&Self::protocol_error(
                codes::INTERNAL,
                "response not serialisable",
            ))
            .unwrap()
        });
        line.push('\n');
        line
    }
}

/// Parse one line of input into a request. `Ok(None)` means an empty line (ignored).
pub fn parse_request(line: &str) -> Result<Option<Request>, Response> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<Request>(line) {
        Ok(req) => Ok(Some(req)),
        Err(err) => Err(Response::protocol_error(
            codes::PARSE_ERROR,
            format!("invalid JSON-RPC message: {err}"),
        )),
    }
}

/// A server-to-client notification (`{"jsonrpc":"2.0","method":..., "params":...}`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notification {
    #[serde(skip_deserializing, default = "static_version")]
    pub jsonrpc: &'static str,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            method: method.into(),
            params: Some(params),
        }
    }

    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        line
    }
}

/// Convenience for building error data from an engine error value.
pub fn error_data(error: &crate::error::EngineError) -> Value {
    json!({ "error": error.to_value() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests_and_notifications() {
        let req = parse_request(
            r#"{"jsonrpc":"2.0","id":1,"method":"call","params":{"capability":"system.ping"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(req.method, "call");
        assert_eq!(req.id, Some(RequestId::Number(1)));

        let note = parse_request(r#"{"method":"app.quit"}"#).unwrap().unwrap();
        assert!(note.is_notification());

        assert!(parse_request("   ").unwrap().is_none());
        assert_eq!(
            parse_request("{not json").unwrap_err().error.unwrap().code,
            codes::PARSE_ERROR
        );
    }

    #[test]
    fn responses_are_single_line() {
        let line = Response::success(Some(RequestId::Number(7)), json!({ "a": 1 })).to_line();
        assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
        let back: Response = serde_json::from_str(&line).unwrap();
        assert_eq!(back.result.unwrap()["a"], 1);
    }
}
