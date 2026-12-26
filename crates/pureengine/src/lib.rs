//! PureEngine core: an Agent-friendly layer on top of Bevy.
//!
//! Everything the engine can do is a *capability* registered in [`caps`]. The same
//! registry drives the CLI, the JSON-RPC server, the MCP server and the script runtimes.
//!
//! ```text
//! engine      building the Bevy app and the per-frame stage
//! ctx         EngineCtx / Session: what a capability handler sees
//! rpc         the JSON-RPC pump (requests answered in order, pending work)
//! caps        one module per capability group
//! reflect_json + type_index   components ⇄ JSON, type names
//! script + bridge             the script-host contract and the callback bridge
//! ```
#![deny(unsafe_code)]
// `Result<T, EngineError>` is the handler return type across ~76 capabilities;
// `EngineError` is 128B by design (see pure_spec lib.rs). Allowing
// `result_large_err` crate-wide keeps `-D warnings` meaningful for real issues.
#![allow(clippy::result_large_err)]

pub mod assets;
pub mod bridge;
pub mod caps;
pub mod ctx;
pub mod data_store;
pub mod engine;
pub mod entity_id;
pub mod events;
pub mod experiments;
pub mod gameplay;
pub mod headless;
pub mod log_buffer;
pub mod path_guard;
pub mod project;
pub mod reflect_json;
pub mod replay;
pub mod rpc;
pub mod runtime_assets;
pub mod screenshot;
pub mod script;
pub mod script_components;
pub mod simulator;
pub mod state_manager;
pub mod type_index;
pub mod verify;

pub use engine::{Engine, EngineConfig, Mode};
