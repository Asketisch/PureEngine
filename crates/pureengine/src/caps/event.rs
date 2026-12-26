//! `event.*` — custom gameplay event bus & bounded event history for blind agents and tests (ADR-0013).
//!
//! - `event.emit`: emit a named gameplay event with structured JSON payload; immediately recorded
//!   in `EventHistory` and the `step_until` verifier, and delivered to subscribed script `engine.on`
//!   handlers in Phase 3.
//! - `event.recent`: query the bounded ring buffer of recent input, UI, audio, and custom events.

#![deny(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::Result,
    ctx::EngineCtx,
    events::{EventHistory, EventRecord},
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmitParams {
    /// Custom event name (e.g. `"boss_defeated"`, `"quest_completed"`).
    /// Reserved engine lifecycle names (`init`, `update`, `restore`) are rejected.
    pub name: String,
    /// Structured JSON payload attached to the event.
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EmitResult {
    pub ok: bool,
    pub seq: u64,
    pub name: String,
    pub sim_step: u64,
    pub frame: u64,
}

fn emit(ctx: &mut EngineCtx, params: EmitParams) -> Result<EmitResult> {
    let name = params.name.trim();
    if name.is_empty() {
        return Err(EngineError::param_error(
            "name",
            "event name must not be empty",
            None,
        ));
    }
    if matches!(name, "init" | "update" | "restore") {
        return Err(EngineError::param_error(
            "name",
            format!("`{name}` is a reserved engine lifecycle event"),
            Some("choose a domain event name such as `level_cleared` or `damage_dealt`".into()),
        ));
    }
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    let seq = crate::events::emit_custom(ctx, name.to_string(), params.payload);
    Ok(EmitResult {
        ok: true,
        seq,
        name: name.to_string(),
        sim_step,
        frame,
    })
}

fn default_limit() -> usize {
    50
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecentParams {
    /// Maximum number of most-recent matching events to return (1..=256, default 50).
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Optional exact event name filter (e.g. `"ui_click"`, `"boss_defeated"`).
    #[serde(default)]
    pub name: Option<String>,
    /// Return only events with `seq > since_seq` (incremental polling cursor).
    #[serde(default)]
    pub since_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RecentResult {
    pub events: Vec<EventRecord>,
    pub count: usize,
    pub latest_seq: u64,
}

fn recent(ctx: &mut EngineCtx, params: RecentParams) -> Result<RecentResult> {
    let limit = params.limit.clamp(1, 256);
    let (latest_seq, matched): (u64, Vec<EventRecord>) =
        match ctx.world().get_resource::<EventHistory>() {
            Some(hist) => {
                let since = params.since_seq.unwrap_or(0);
                let mut rows: Vec<EventRecord> = hist
                    .entries
                    .iter()
                    .filter(|r| r.seq > since)
                    .filter(|r| params.name.as_deref().is_none_or(|n| r.name == n))
                    .cloned()
                    .collect();
                if rows.len() > limit {
                    let start = rows.len() - limit;
                    rows = rows.split_off(start);
                }
                (hist.next_seq, rows)
            }
            None => (0, Vec::new()),
        };
    let count = matched.len();
    Ok(RecentResult {
        events: matched,
        count,
        latest_seq,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<EmitParams, EmitResult>(
            "event.emit",
            "Emit a named gameplay event with structured JSON payload",
        )
        .description("Records the event in `event.recent`, notifies `app.step_until` immediately, and dispatches it to subscribed `engine.on(name, fn)` script handlers.")
        .example(
            "emit boss defeated",
            json!({ "name": "boss_defeated", "payload": { "boss": "dragon", "score": 500 } }),
        )
        .handler(emit);

    registry
        .capability::<RecentParams, RecentResult>(
            "event.recent",
            "Inspect recent engine, UI, audio, and custom gameplay events",
        )
        .description("Reads the bounded session event history ring buffer without consuming it. Safe to call during Pending operations.")
        .danger(Danger::ReadOnly)
        .example("last 20 events", json!({ "limit": 20 }))
        .example(
            "filter by name",
            json!({ "name": "ui_click", "since_seq": 0 }),
        )
        .handler(recent);
}
