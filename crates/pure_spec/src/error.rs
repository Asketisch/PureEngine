//! Structured errors.
//!
//! Every failure that crosses the capability boundary is an [`EngineError`]: a stable
//! machine-readable [`ErrorCode`] plus a human-readable message, an optional `hint`
//! (what to do next) and structured `details`. Nothing is ever reported as a bare string.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Stable, machine-readable error classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// The params do not match the capability's schema (`details.path` points at the field).
    InvalidParams,
    /// No capability has this name (`details.suggestions` lists close matches).
    UnknownCapability,
    /// A named thing (entity, component, asset, ...) does not exist (`details.kind`).
    NotFound,
    /// The entity id refers to a despawned entity (generation mismatch).
    StaleEntity,
    /// The operation is valid but not right now (e.g. window-only call in headless mode).
    InvalidState,
    /// The caller is not allowed to do this (`details.permission` names the grant).
    PermissionDenied,
    /// The operation is not supported on this platform / build / mode.
    Unsupported,
    /// A script failed to compile or threw at runtime.
    ScriptError,
    /// An operation exceeded its time budget.
    Timeout,
    /// Filesystem / OS failure.
    Io,
    /// GPU / renderer failure.
    Render,
    /// Engine bug. The message contains the panic text — please report it.
    Internal,
    /// A session quota (`[limits]`) would be exceeded (`details` `{limit, used, requested, resource}`).
    QuotaExceeded,
}

impl ErrorCode {
    /// The JSON-RPC 2.0 numeric code used on the wire for this class.
    pub fn json_rpc(&self) -> i64 {
        match self {
            Self::InvalidParams => -32602,
            Self::UnknownCapability => -32601,
            Self::Internal => -32603,
            // Application errors live in the implementation-defined server range.
            _ => -32000,
        }
    }

    /// One-line explanation of the error class, for people (and agents) reading `system.schema`.
    pub fn doc(&self) -> &'static str {
        match self {
            Self::InvalidParams => {
                "Params do not match the schema. Check `details.path` and `details.schema`."
            }
            Self::NotFound => {
                "A named object does not exist. `details.kind` says what kind; `details.suggestions` lists close matches when available."
            }
            Self::UnknownCapability => {
                "No capability with that name. `details.suggestions` lists close matches; call `system.capabilities` to list all."
            }
            Self::StaleEntity => {
                "The entity was despawned. Its index may have been reused — re-query with `world.entities`."
            }
            Self::InvalidState => {
                "Valid operation, wrong moment. E.g. a window-only call in headless mode, or a nested script call."
            }
            Self::PermissionDenied => {
                "Not granted by the project manifest. Add the permission named in `details.permission` to `project.toml`."
            }
            Self::Unsupported => "Not available in this build / platform / mode.",
            Self::ScriptError => {
                "A script failed. `details` carries language, file, line, column and source context."
            }
            Self::Timeout => "The operation exceeded its time budget.",
            Self::Io => "Filesystem or OS error; `details.path` names the file.",
            Self::Render => "GPU or renderer failure.",
            Self::Internal => {
                "Engine bug (a panic was caught). The message contains the panic text — please report it."
            }
            Self::QuotaExceeded => {
                "Session quota exceeded. Release resources (`asset.release` / despawn) or raise `[limits]` in project.toml."
            }
        }
    }
}

/// A structured failure returned by every capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub details: Value,
}

impl EngineError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            details: Value::Null,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_details(self, details: Value) -> Self {
        Self { details, ..self }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    /// A params error at a specific JSON path.
    pub fn param_error(
        path: impl Into<String>,
        message: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        let err =
            Self::new(ErrorCode::InvalidParams, message).with_hint(hint.unwrap_or_else(|| {
                "Compare the params with the capability's schema: `system.describe { name }`."
                    .into()
            }));
        err.with_details(json!({ "path": path.into() }))
    }

    /// A named object of `kind` (e.g. `"component"`, `"asset"`) does not exist.
    pub fn not_found(kind: impl Into<String>, value: impl std::fmt::Display) -> Self {
        let kind: String = kind.into();
        Self::new(
            ErrorCode::NotFound,
            format!("{kind} `{value}` was not found"),
        )
        .with_details(json!({
            "kind": kind,
            "value": value.to_string(),
        }))
    }

    pub fn unknown_capability(name: &str, suggestions: &[String]) -> Self {
        let mut err = Self::new(
            ErrorCode::UnknownCapability,
            format!("unknown capability `{name}`"),
        );
        if !suggestions.is_empty() {
            err = err.with_hint(format!("did you mean `{}`?", suggestions[0]));
        }
        err.with_details(json!({ "suggestions": suggestions }))
    }

    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidState, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unsupported, message)
    }

    pub fn permission_denied(permission: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PermissionDenied, message)
            .with_hint(format!(
                "add `{permission}` to `[permissions] capabilities` in project.toml"
            ))
            .with_details(json!({ "permission": permission }))
    }

    pub fn quota_exceeded(limit: u64, used: u64, requested: u64, resource: &str) -> Self {
        Self::new(
            ErrorCode::QuotaExceeded,
            format!("{resource} quota exceeded: limit {limit}, used {used}, requested {requested}"),
        )
        .with_details(
            json!({ "limit": limit, "used": used, "requested": requested, "resource": resource }),
        )
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Timeout, message)
    }

    pub fn io(path: impl std::fmt::Display, err: &std::io::Error) -> Self {
        Self::new(ErrorCode::Io, format!("{path}: {err}"))
            .with_details(json!({ "path": path.to_string(), "os_error": err.raw_os_error() }))
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// Append an error to the chain, formatted as `message: cause`.
    pub fn caused_by(mut self, cause: impl std::fmt::Display) -> Self {
        self.message = format!("{}: {cause}", self.message);
        self
    }

    /// The wire form: `{"code", "message", "hint", "details"}`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self)
            .unwrap_or_else(|_| json!({ "code": "INTERNAL", "message": self.message }))
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{:?}] {}", self.code, self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, " — {hint}")?;
        }
        Ok(())
    }
}

impl std::error::Error for EngineError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_round_trips_through_json() {
        let err =
            EngineError::param_error("components/Transform/translation", "invalid type", None)
                .with_details(json!({ "path": "a", "expected": "number" }));
        let json = err.to_value();
        assert_eq!(json["code"], "INVALID_PARAMS");
        let back: EngineError = serde_json::from_value(json).unwrap();
        assert_eq!(back, err);
    }

    #[test]
    fn unknown_capability_suggests() {
        let err = EngineError::unknown_capability("world.spwn", &["world.spawn".to_string()]);
        assert_eq!(err.details["suggestions"][0], "world.spawn");
        assert!(err.hint.unwrap().contains("world.spawn"));
    }

    #[test]
    fn json_rpc_codes_are_distinct_for_protocol_errors() {
        assert_eq!(ErrorCode::InvalidParams.json_rpc(), -32602);
        assert_eq!(ErrorCode::UnknownCapability.json_rpc(), -32601);
        assert_eq!(ErrorCode::Internal.json_rpc(), -32603);
    }
}
