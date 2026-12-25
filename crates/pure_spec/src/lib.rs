//! `pure_spec` — the PureEngine capability specification.
//!
//! PureEngine exposes everything through *capabilities*: named operations with a JSON-Schema
//! contract, documented examples and structured errors. This crate holds that contract and
//! nothing else, so tooling (CLI, MCP server, code generators) can depend on it without
//! pulling in the engine.
//!
//! * [`registry::Registry`] — typed registration, schema export, "did you mean" lookup.
//! * [`error::EngineError`] — the one error type that crosses any boundary.
//! * [`rpc`] — JSON-RPC 2.0 message types for the stdio transport.

#![forbid(unsafe_code)]
// `EngineError` (128B: two Strings + a JSON Value) is the single error type behind
// `Result<T, EngineError>` everywhere in the workspace. Boxing it would ripple
// through every handler signature for a marginal size win, so the lint is allowed
// crate-wide instead. Revisit if `EngineError` grows (e.g. nested causes).
#![allow(clippy::result_large_err)]

pub mod error;
pub mod experiment;
pub mod flow_graph;
pub mod registry;
pub mod replay;
pub mod rpc;

pub use error::{EngineError, ErrorCode};
pub use registry::{
    CapabilityBuilder, CapabilitySpec, Danger, Example, Handler, Registry, Stability,
};
pub use serde_json::{Value, json};
