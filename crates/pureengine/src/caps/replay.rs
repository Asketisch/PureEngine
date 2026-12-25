//! `replay.*` — deterministic recording, playback, time-travel seek, flight recorder,
//! and incident dump capabilities (ADR-0009).

#![deny(unsafe_code)]

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use pure_spec::registry::Danger;

use crate::{
    caps::Result,
    ctx::EngineCtx,
    project::permission,
    replay::{self, PlaybackKind},
};

fn default_keyframe_interval() -> u64 {
    60
}

fn default_true() -> bool {
    true
}

// ------------------------------------------------------------------ replay.status

fn status(ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    let s = ctx.session();
    let ring_stats = s.checkpoints.stats();
    Ok(s.replay.status_json(s.sim_step, &ring_stats))
}

// ------------------------------------------------------------------ replay.start

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    /// Directory name under `.pure/replays/<replay_id>/` (auto-generated if omitted).
    #[serde(default)]
    pub replay_id: Option<String>,
    /// Capture an authoritative keyframe every N simulation steps (default `60`; `0` disables periodic keyframes).
    #[serde(default = "default_keyframe_interval")]
    pub keyframe_interval: u64,
    /// Compute and record `state_hash` on every simulated frame for exact per-frame divergence pinning (default `false`).
    #[serde(default)]
    pub hash_every_frame: bool,
    /// Automatically dump a `.purereplay.json` incident bundle on script error or `world_tainted` (default `true`).
    #[serde(default = "default_true")]
    pub auto_freeze_on_error: bool,
    /// Optional human-readable notes saved in `manifest.json`.
    #[serde(default)]
    pub notes: Option<String>,
}

fn start(ctx: &mut EngineCtx, params: StartParams) -> Result<Value> {
    replay::start_recording(
        ctx,
        params.replay_id,
        params.keyframe_interval,
        params.hash_every_frame,
        params.auto_freeze_on_error,
        params.notes,
    )
}

// ------------------------------------------------------------------ replay.stop

fn stop(ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    replay::stop_recording(ctx)
}

// ------------------------------------------------------------------ replay.load

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadParams {
    /// Relative path under `.pure/replays/` to a replay directory or `*.purereplay.json` bundle.
    pub path: String,
}

fn load(ctx: &mut EngineCtx, params: LoadParams) -> Result<Value> {
    replay::load_replay(ctx, &params.path)
}

// ------------------------------------------------------------------ replay.play

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayParams {
    /// Optional target `sim_step` to stop at (default: replay to the end of the journal).
    #[serde(default)]
    pub until_step: Option<u64>,
    /// Verify `state_hash` at recorded keyframes / hashed frames (default `true`).
    #[serde(default = "default_true")]
    pub verify_hashes: bool,
    /// Stop and pause immediately on the first detected hash divergence (default `true`).
    #[serde(default = "default_true")]
    pub pause_on_divergence: bool,
}

fn play(ctx: &mut EngineCtx, params: PlayParams) -> Result<Value> {
    replay::start_playback(
        ctx,
        PlaybackKind::Play,
        params.until_step,
        params.verify_hashes,
        params.pause_on_divergence,
    )
}

// ------------------------------------------------------------------ replay.seek

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeekParams {
    /// Target simulation step to seek to (restores nearest keyframe `K <= sim_step` and replays `sim_step - K` steps).
    pub sim_step: u64,
    /// Verify `state_hash` while replaying from the base keyframe (default `true`).
    #[serde(default = "default_true")]
    pub verify_hashes: bool,
}

fn seek(ctx: &mut EngineCtx, params: SeekParams) -> Result<Value> {
    replay::start_playback(
        ctx,
        PlaybackKind::Seek,
        Some(params.sim_step),
        params.verify_hashes,
        true,
    )
}

// ------------------------------------------------------------------ replay.arm_recorder

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArmRecorderParams {
    /// Enable (`true`) or disable (`false`) the in-memory bounded flight recorder.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Keyframe interval in simulation steps (default `60`).
    #[serde(default = "default_keyframe_interval")]
    pub keyframe_interval: u64,
    /// Hash every simulated frame in the rolling journal (default `false`).
    #[serde(default)]
    pub hash_every_frame: bool,
    /// Automatically dump an incident bundle on script error or `world_tainted` (default `true`).
    #[serde(default = "default_true")]
    pub auto_freeze_on_error: bool,
}

fn arm_recorder(ctx: &mut EngineCtx, params: ArmRecorderParams) -> Result<Value> {
    replay::arm_flight_recorder(
        ctx,
        params.enabled,
        params.keyframe_interval,
        params.hash_every_frame,
        params.auto_freeze_on_error,
    )
}

// ------------------------------------------------------------------ replay.dump_incident

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DumpIncidentParams {
    /// Output path under `.pure/replays/` (auto-generated under `incidents/` if omitted).
    #[serde(default)]
    pub path: Option<String>,
    /// Export as a self-contained single-file `*.purereplay.json` (default `true`; `false` writes a directory bundle).
    #[serde(default = "default_true")]
    pub single_file: bool,
    /// Human-readable reason attached to `diagnostics.json` and `manifest.notes`.
    #[serde(default)]
    pub reason: Option<String>,
}

fn dump_incident(ctx: &mut EngineCtx, params: DumpIncidentParams) -> Result<Value> {
    replay::dump_incident(ctx, params.path, params.single_file, params.reason)
}

// ------------------------------------------------------------------ Registration

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), Value>(
            "replay.status",
            "Current recording, playback, flight recorder, checkpoint ring, and divergence status (control bypass)",
        )
        .danger(Danger::ReadOnly)
        .handler(status);

    registry
        .capability::<StartParams, Value>(
            "replay.start",
            "Start deterministic recording into `.pure/replays/<replay_id>/`",
        )
        .description("Captures an initial authoritative keyframe and streams per-frame journal entries plus periodic keyframes.")
        .permission(permission::ENGINE_CONTROL)
        .control_plane_only()
        .example(
            "start recording",
            json!({ "replay_id": "smoke", "keyframe_interval": 60 }),
        )
        .handler(start);

    registry
        .capability::<(), Value>(
            "replay.stop",
            "Stop active recording and persist final keyframe and manifest",
        )
        .permission(permission::ENGINE_CONTROL)
        .control_plane_only()
        .handler(stop);

    registry
        .capability::<LoadParams, Value>(
            "replay.load",
            "Load a replay directory or `*.purereplay.json` bundle and check integrity/fingerprint",
        )
        .permission(permission::FS_READ)
        .control_plane_only()
        .example("load bundle", json!({ "path": "smoke" }))
        .handler(load);

    registry
        .capability::<PlayParams, Value>(
            "replay.play",
            "Deterministically replay the loaded bundle to completion or `until_step` (async)",
        )
        .description("Restores the initial keyframe, replays recorded external ops and window inputs with exact dt, and verifies keyframe hashes.")
        .permission(permission::ENGINE_CONTROL)
        .control_plane_only()
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .example("replay and verify", json!({ "verify_hashes": true }))
        .handler(play);

    registry
        .capability::<SeekParams, Value>(
            "replay.seek",
            "Seek to an arbitrary `sim_step` via nearest keyframe restore + deterministic replay (async)",
        )
        .description("Finds the latest keyframe `K <= sim_step`, restores it atomically, replays `sim_step - K` steps, and pauses at the settled target state.")
        .permission(permission::ENGINE_CONTROL)
        .control_plane_only()
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .example("seek to step 73", json!({ "sim_step": 73 }))
        .handler(seek);

    registry
        .capability::<ArmRecorderParams, Value>(
            "replay.arm_recorder",
            "Enable or disable the bounded in-memory flight recorder",
        )
        .description("Maintains a coherent rolling window of keyframes and journal events in memory within `[limits]` caps for zero-setup crash dumps and live rewind.")
        .permission(permission::ENGINE_CONTROL)
        .control_plane_only()
        .example(
            "arm flight recorder",
            json!({ "enabled": true, "keyframe_interval": 30 }),
        )
        .handler(arm_recorder);

    registry
        .capability::<DumpIncidentParams, Value>(
            "replay.dump_incident",
            "Export a self-contained incident replay bundle with out-of-band diagnostics",
        )
        .description("Packages the latest coherent keyframe window, journal, live crash checkpoint, logs, script errors, and call stats into `.pure/replays/`.")
        .permission(permission::FS_WRITE)
        .control_plane_only()
        .example(
            "dump single-file incident",
            json!({ "path": "incidents/bug.purereplay.json", "reason": "assertion failed" }),
        )
        .handler(dump_incident);
}
