//! `state.*` — authoritative state hashing, checkpoints, atomic restore, and field diffs (ADR-0009).

use std::path::Path;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use pure_spec::{
    EngineError,
    registry::Danger,
    replay::{CheckpointV1, StateDiff, diff_checkpoints},
};

use crate::{
    caps::Result,
    ctx::EngineCtx,
    path_guard,
    state_manager::{self, RestoreReport},
};

fn default_true() -> bool {
    true
}

fn default_max_changes() -> usize {
    128
}

// ------------------------------------------------------------------ state.hash

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HashParams {
    /// Include script `on_snapshot` hook outputs in the hash (default `true`).
    #[serde(default = "default_true")]
    pub include_scripts: bool,
}

#[derive(Debug, serde::Serialize, JsonSchema)]
pub struct StateHashResult {
    pub session_id: String,
    pub sim_step: u64,
    pub frame: u64,
    pub world_rev: u64,
    pub state_hash: String,
    pub hashes: pure_spec::replay::StateHashBreakdown,
}

fn hash(ctx: &mut EngineCtx, params: HashParams) -> Result<StateHashResult> {
    let cp = state_manager::capture_checkpoint(ctx, params.include_scripts)?;
    Ok(StateHashResult {
        session_id: ctx.session().session_id.clone(),
        sim_step: cp.sim_step,
        frame: cp.frame,
        world_rev: cp.world_rev,
        state_hash: cp.hashes.combined.clone(),
        hashes: cp.hashes,
    })
}

// ------------------------------------------------------------------ state.checkpoints

fn checkpoints(ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    let s = ctx.session();
    let stats = s.checkpoints.stats();
    let slots: Vec<_> = s.checkpoints.slots().iter().cloned().collect();
    Ok(json!({
        "stats": stats,
        "limits": {
            "max_checkpoint_slots": s.limits.max_checkpoint_slots,
            "max_checkpoint_bytes": s.limits.max_checkpoint_bytes,
        },
        "slots": slots,
    }))
}

// ------------------------------------------------------------------ state.checkpoint

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointParams {
    /// Optional label for the memory ring slot.
    #[serde(default)]
    pub label: Option<String>,
    /// Pin this slot so rolling eviction never drops it (default `false`).
    #[serde(default)]
    pub pinned: bool,
    /// Optional file path under `.pure/replays/` (or `.pure/saves/` if prefixed) to persist the checkpoint.
    #[serde(default)]
    pub path: Option<String>,
    /// Include the full checkpoint JSON inline in the response (default `false`).
    #[serde(default)]
    pub inline: bool,
    /// Include script `on_snapshot` hook outputs (default `true`).
    #[serde(default = "default_true")]
    pub include_scripts: bool,
}

fn checkpoint(ctx: &mut EngineCtx, params: CheckpointParams) -> Result<Value> {
    let cp = state_manager::capture_checkpoint(ctx, params.include_scripts)?;
    let (max_slots, max_bytes) = {
        let l = &ctx.session().limits;
        (l.max_checkpoint_slots, l.max_checkpoint_bytes)
    };
    let (slot, _) = ctx.session().checkpoints.insert(
        cp.clone(),
        0,
        params.pinned,
        params.label,
        max_slots,
        max_bytes,
    )?;

    let saved_path = if let Some(raw) = &params.path {
        let root = path_guard::project_root(ctx);
        let p = Path::new(raw);
        let kind = if p.starts_with(".pure/saves") {
            "saves"
        } else {
            "replays"
        };
        let target = path_guard::resolve_output(&root, p, kind)?;
        let bytes = serde_json::to_vec_pretty(&cp)
            .map_err(|e| EngineError::internal(format!("encode checkpoint: {e}")))?;
        path_guard::atomic_write(&target, &bytes)?;
        Some(target.to_string_lossy().into_owned())
    } else {
        None
    };

    let mut out = json!({
        "slot_id": slot.slot_id,
        "sim_step": cp.sim_step,
        "frame": cp.frame,
        "world_rev": cp.world_rev,
        "state_hash": cp.hashes.combined,
        "hashes": cp.hashes,
        "entities": cp.entities.len(),
        "runtime_assets": cp.runtime_assets.entries.len(),
        "bytes": slot.bytes,
        "pinned": slot.pinned,
        "warnings": cp.warnings,
    });
    if let Some(p) = saved_path {
        out["path"] = json!(p);
    }
    if params.inline {
        out["checkpoint"] = serde_json::to_value(&cp).unwrap_or(Value::Null);
    }
    Ok(out)
}

// ------------------------------------------------------------------ state.restore

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateRestoreParams {
    /// Memory ring slot id (from `state.checkpoint` / `state.checkpoints`).
    #[serde(default)]
    pub slot_id: Option<String>,
    /// File path under `.pure/replays/` or `.pure/saves/` containing a `CheckpointV1` JSON.
    #[serde(default)]
    pub path: Option<String>,
    /// Inline `CheckpointV1` JSON object.
    #[serde(default)]
    pub checkpoint: Option<Value>,
    /// Emit warnings when loaded scripts lack a `restore` hook (default `false`).
    #[serde(default)]
    pub strict: bool,
}

fn load_checkpoint_from_source(
    ctx: &mut EngineCtx,
    slot_id: Option<&str>,
    path: Option<&str>,
    inline: Option<&Value>,
) -> Result<CheckpointV1> {
    let sources = usize::from(slot_id.is_some())
        + usize::from(path.is_some())
        + usize::from(inline.is_some());
    if sources != 1 {
        return Err(EngineError::param_error(
            "slot_id",
            "provide exactly one of `slot_id`, `path`, or `checkpoint`",
            None,
        ));
    }
    if let Some(id) = slot_id {
        return ctx
            .session()
            .checkpoints
            .get_slot(id)
            .map(|(_, cp)| cp.clone())
            .ok_or_else(|| {
                EngineError::not_found("checkpoint slot", id)
                    .with_hint("list available slots with `state.checkpoints`")
            });
    }
    if let Some(raw_path) = path {
        let root = path_guard::project_root(ctx);
        let p = Path::new(raw_path);
        let kind = if p.starts_with(".pure/saves") {
            "saves"
        } else {
            "replays"
        };
        let target = path_guard::resolve_domain_read(&root, p, kind)?;
        let text =
            std::fs::read_to_string(&target).map_err(|e| EngineError::io(target.display(), &e))?;
        return serde_json::from_str::<CheckpointV1>(&text).map_err(|e| {
            EngineError::param_error("path", format!("invalid checkpoint JSON: {e}"), None)
        });
    }
    let val = inline.expect("checked sources == 1");
    serde_json::from_value::<CheckpointV1>(val.clone()).map_err(|e| {
        EngineError::param_error(
            "checkpoint",
            format!("invalid CheckpointV1 object: {e}"),
            None,
        )
    })
}

fn restore(ctx: &mut EngineCtx, params: StateRestoreParams) -> Result<RestoreReport> {
    let cp = load_checkpoint_from_source(
        ctx,
        params.slot_id.as_deref(),
        params.path.as_deref(),
        params.checkpoint.as_ref(),
    )?;
    state_manager::restore_checkpoint(ctx, &cp, "state.restore", params.strict)
}

// ------------------------------------------------------------------ state.diff

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateDiffParams {
    /// Expected checkpoint memory slot id.
    #[serde(default)]
    pub expected_slot_id: Option<String>,
    /// Expected checkpoint file path under `.pure/replays/` or `.pure/saves/`.
    #[serde(default)]
    pub expected_path: Option<String>,
    /// Expected inline `CheckpointV1` JSON.
    #[serde(default)]
    pub expected_checkpoint: Option<Value>,
    /// Actual checkpoint memory slot id (omit all `actual_*` to diff against live world).
    #[serde(default)]
    pub actual_slot_id: Option<String>,
    /// Actual checkpoint file path.
    #[serde(default)]
    pub actual_path: Option<String>,
    /// Actual inline `CheckpointV1` JSON.
    #[serde(default)]
    pub actual_checkpoint: Option<Value>,
    /// Max field-level changes to return (default 128).
    #[serde(default = "default_max_changes")]
    pub max_changes: usize,
}

fn diff(ctx: &mut EngineCtx, params: StateDiffParams) -> Result<StateDiff> {
    let expected = load_checkpoint_from_source(
        ctx,
        params.expected_slot_id.as_deref(),
        params.expected_path.as_deref(),
        params.expected_checkpoint.as_ref(),
    )?;
    let has_actual = params.actual_slot_id.is_some()
        || params.actual_path.is_some()
        || params.actual_checkpoint.is_some();
    let actual = if has_actual {
        load_checkpoint_from_source(
            ctx,
            params.actual_slot_id.as_deref(),
            params.actual_path.as_deref(),
            params.actual_checkpoint.as_ref(),
        )?
    } else {
        state_manager::capture_checkpoint(ctx, true)?
    };
    Ok(diff_checkpoints(&expected, &actual, params.max_changes))
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<HashParams, StateHashResult>(
            "state.hash",
            "Compute canonical SHA-256 hashes of authoritative simulation state (control bypass)",
        )
        .danger(Danger::ReadOnly)
        .handler(hash);

    registry
        .capability::<(), Value>(
            "state.checkpoints",
            "List in-memory checkpoint ring slots and memory quota usage (control bypass)",
        )
        .danger(Danger::ReadOnly)
        .handler(checkpoints);

    registry
        .capability::<CheckpointParams, Value>(
            "state.checkpoint",
            "Capture a lossless authoritative checkpoint into memory and optionally persist it",
        )
        .example(
            "capture pinned baseline",
            json!({ "label": "start", "pinned": true }),
        )
        .control_plane_only()
        .handler(checkpoint);

    registry
        .capability::<StateRestoreParams, RestoreReport>(
            "state.restore",
            "Atomically restore the full game scene and authoritative state from a checkpoint",
        )
        .danger(Danger::Destructive)
        .example("restore from slot", json!({ "slot_id": "cp-1" }))
        .control_plane_only()
        .handler(restore);

    registry
        .capability::<StateDiffParams, StateDiff>(
            "state.diff",
            "Compare two checkpoints (or live world vs a checkpoint) at field-path granularity",
        )
        .danger(Danger::ReadOnly)
        .example(
            "diff live world against cp-1",
            json!({ "expected_slot_id": "cp-1" }),
        )
        .handler(diff);
}
