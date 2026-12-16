//! `log.*` — the structured log an agent can read back.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use pure_spec::{json, registry::Danger};

use crate::{
    ctx::EngineCtx,
    log_buffer::{LogEntry, LogLevel},
    project::permission,
};

use super::{OkResult, Result, ok};

fn default_limit() -> usize {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TailParams {
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Lowest level to return (default `info`).
    #[serde(default)]
    pub min_level: Option<LogLevel>,
    /// Only entries whose message contains this text (case-insensitive).
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Tail {
    /// Newest last.
    pub entries: Vec<LogEntry>,
    /// Entries evicted from the ring since start.
    pub dropped: u64,
}

fn tail(ctx: &mut EngineCtx, params: TailParams) -> Result<Tail> {
    let (entries, dropped) = ctx.session().log.tail(
        params.limit,
        params.min_level.unwrap_or_default(),
        params.filter.as_deref(),
    );
    Ok(Tail { entries, dropped })
}

fn errors(ctx: &mut EngineCtx, (): ()) -> Result<Tail> {
    let (entries, dropped) = ctx.session().log.tail(200, LogLevel::Warn, None);
    Ok(Tail { entries, dropped })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    /// Level of the entry (default `info`).
    #[serde(default)]
    pub level: Option<LogLevel>,
    pub message: String,
}

/// Goes straight into the log buffer, so it is readable whatever the terminal level is.
fn write(ctx: &mut EngineCtx, params: WriteParams) -> Result<OkResult> {
    let level = params.level.unwrap_or_default();
    let origin = match &ctx.session().origin {
        crate::ctx::Origin::Script { language, script } => Some(format!("{language}:{script}")),
        _ => None,
    };
    ctx.session()
        .log
        .log(level, origin.as_deref(), params.message);
    Ok(ok())
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Cleared {
    pub removed: usize,
}

fn clear(ctx: &mut EngineCtx, (): ()) -> Result<Cleared> {
    Ok(Cleared {
        removed: ctx.session().log.clear(),
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<TailParams, Tail>("log.tail", "Read recent engine and script log entries")
        .description(
            "Every `WARN` / `ERROR` the engine prints ends up here, together with script output.",
        )
        .danger(Danger::ReadOnly)
        .example("warnings and errors only", json!({ "min_level": "warn" }))
        .example("search", json!({ "filter": "texture" }))
        .handler(tail);

    registry
        .capability::<(), Tail>("log.errors", "Read only warnings and errors")
        .danger(Danger::ReadOnly)
        .handler(errors);

    registry
        .capability::<WriteParams, OkResult>("log.write", "Add an entry to the log")
        .handler(write);

    registry
        .capability::<(), Cleared>("log.clear", "Empty the log buffer")
        .permission(permission::ENGINE_CONTROL)
        .handler(clear);
}
