//! Deterministic replay engine, content-addressed bundle I/O, bounded flight recorder,
//! arbitrary-step seek, and automated divergence localization (ADR-0009).
//!
//! Frame-level pipeline integration (ADR-0005):
//! - Phase 1 (`engine_stage`): `phase1_prepare_frame` drives exact `ManualDuration` +
//!   replays `external_ops` and `window_inputs` during playback/seek.
//! - Phase 1 (`EngineCtx::call_as`): `before_capability_call` prevents conflicting
//!   external writes during playback; `on_capability_succeeded` captures external ops
//!   and suppresses duplicate Phase 3 window-input capture.
//! - Phase 3 (`events::dispatch`): `observe_events` records genuine window inputs.
//! - Phase 4 (`script_update`): `phase4_record_timing` captures exact `Time<Real>` nanos.
//! - Phase 6 (`phase6_settle`): `phase6_settle` writes `JournalFrame`, captures periodic
//!   keyframes, maintains coherent rolling eviction, verifies playback hashes, triggers
//!   auto crash freeze, and settles `Pending::Replay`.

#![deny(unsafe_code)]

use std::{
    collections::{BTreeMap, VecDeque},
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use bevy::{ecs::name::Name, time::TimeUpdateStrategy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{
    EngineError,
    experiment::sha256_hex,
    replay::{
        CheckpointV1, IncidentDiagnostics, JournalFrame, KeyframeIndexEntry, ProjectFingerprint,
        REPLAY_FORMAT, REPLAY_VERSION, RecordedOp, RecordedWindowInput, ReplayBundleV1,
        ReplayManifest, StateDiff, diff_checkpoints, parse_journal_jsonl,
    },
};

use crate::{
    ctx::{EngineCtx, Origin},
    engine::{BEVY_VERSION, ENGINE_VERSION, PureEntityKey},
    entity_id,
    log_buffer::LogLevel,
    path_guard,
    project::LoadedProject,
    rpc::{self, Pending},
    state_manager::{self, CheckpointRingStats},
};

// ------------------------------------------------------------------ Public Report Types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackKind {
    Play,
    Seek,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DivergenceReport {
    pub step: u64,
    pub frame: u64,
    pub journal_index: usize,
    pub expected_hash: String,
    pub actual_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<StateDiff>,
}

/// A replay source loaded into memory (from either a layered directory bundle or a
/// self-contained `*.purereplay.json` file).
#[derive(Debug, Clone)]
pub struct LoadedReplay {
    pub source: String,
    pub manifest: ReplayManifest,
    pub blobs: BTreeMap<String, CheckpointV1>,
    pub journal: Vec<JournalFrame>,
    pub diagnostics: Option<IncidentDiagnostics>,
    pub truncated_tail: bool,
    pub fingerprint_drift: Vec<String>,
}

// ------------------------------------------------------------------ Internal Session State

#[derive(Debug, Default, Clone)]
struct InputSuppression {
    keys: u32,
    mouse_buttons: u32,
    mouse_moves: u32,
    mouse_wheels: u32,
    ui_clicks: u32,
}

#[derive(Debug, Default, Clone)]
struct FrameAccumulator {
    external_ops: Vec<RecordedOp>,
    window_inputs: Vec<RecordedWindowInput>,
    suppression: InputSuppression,
    dt_nanos: u64,
    elapsed_nanos: u64,
    sim_step: u64,
    paused: bool,
    stepping: bool,
    ran_update: bool,
}

struct RecordingSession {
    replay_id: String,
    dir: PathBuf,
    keyframe_interval: u64,
    hash_every_frame: bool,
    auto_freeze_on_error: bool,
    frames_since_keyframe: u64,
    manifest: ReplayManifest,
    journal_file: Mutex<File>,
    journal_lines: usize,
    seen_script_errors: usize,
    frozen_incident_path: Option<String>,
}

impl std::fmt::Debug for RecordingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSession")
            .field("replay_id", &self.replay_id)
            .field("journal_lines", &self.journal_lines)
            .finish()
    }
}

#[derive(Debug)]
struct FlightRecorderSession {
    keyframe_interval: u64,
    hash_every_frame: bool,
    auto_freeze_on_error: bool,
    frames_since_keyframe: u64,
    /// Monotonic journal entries `(seq, frame)` synchronized with `CheckpointRing` slots.
    journal: VecDeque<(usize, JournalFrame)>,
    next_seq: usize,
    seen_script_errors: usize,
    last_incident_path: Option<String>,
}

#[derive(Debug, Clone)]
struct PlaybackSession {
    kind: PlaybackKind,
    target_step: Option<u64>,
    verify_hashes: bool,
    pause_on_divergence: bool,
    /// Index of the next `JournalFrame` in `loaded.journal` to execute.
    cursor: usize,
    /// Index of the `JournalFrame` currently in flight (Phase 1 -> Phase 6).
    in_flight: Option<usize>,
    /// True when the seek/play started already at target (0 frames to replay; settle in Phase 6).
    settle_immediately: bool,
    frames_replayed: u64,
    verified_keyframes: u64,
    divergence: Option<DivergenceReport>,
    /// Recorded entity id -> current live entity id across checkpoint restores and spawned ops.
    entity_map: BTreeMap<String, String>,
    /// Expected hash right after restoring the base keyframe (for immediate-settle verification).
    restored_expected_hash: Option<String>,
}

/// Engine-owned controller for recording, bounded flight recorder, playback, and seek.
#[derive(Debug, Default)]
pub struct ReplayController {
    recording: Option<RecordingSession>,
    flight: Option<FlightRecorderSession>,
    loaded: Option<LoadedReplay>,
    playback: Option<PlaybackSession>,
    in_replay_dispatch: bool,
    current_frame: FrameAccumulator,
    last_divergence: Option<DivergenceReport>,
}

impl ReplayController {
    pub fn is_capturing(&self) -> bool {
        self.recording.is_some() || self.flight.is_some()
    }

    pub fn is_playing(&self) -> bool {
        self.playback.is_some()
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    pub fn is_flight_armed(&self) -> bool {
        self.flight.is_some()
    }

    pub fn last_divergence(&self) -> Option<&DivergenceReport> {
        self.last_divergence.as_ref()
    }

    pub fn mode_str(&self) -> &'static str {
        if let Some(p) = &self.playback {
            match p.kind {
                PlaybackKind::Play => "playing",
                PlaybackKind::Seek => "seeking",
            }
        } else if self.recording.is_some() {
            "recording"
        } else if self.flight.is_some() {
            "flight_recorder"
        } else {
            "idle"
        }
    }

    pub fn status_json(&self, sim_step: u64, ring_stats: &CheckpointRingStats) -> Value {
        let mut out = json!({
            "mode": self.mode_str(),
            "sim_step": sim_step,
            "recording": self.recording.as_ref().map(|r| json!({
                "replay_id": r.replay_id,
                "dir": r.dir.to_string_lossy(),
                "keyframe_interval": r.keyframe_interval,
                "hash_every_frame": r.hash_every_frame,
                "journal_frames": r.journal_lines,
                "keyframes": r.manifest.keyframes.len(),
                "frozen_incident_path": r.frozen_incident_path,
            })),
            "flight_recorder": self.flight.as_ref().map(|f| json!({
                "armed": true,
                "keyframe_interval": f.keyframe_interval,
                "hash_every_frame": f.hash_every_frame,
                "journal_frames": f.journal.len(),
                "last_incident_path": f.last_incident_path,
            })),
            "loaded": self.loaded.as_ref().map(|l| json!({
                "source": l.source,
                "replay_id": l.manifest.replay_id,
                "initial_step": l.manifest.initial_step,
                "final_step": l.manifest.final_step,
                "total_journal_frames": l.journal.len(),
                "keyframes": l.manifest.keyframes.len(),
                "truncated_tail": l.truncated_tail,
                "fingerprint_drift": l.fingerprint_drift,
                "incident": l.manifest.incident,
            })),
            "playback": self.playback.as_ref().map(|p| json!({
                "kind": p.kind,
                "cursor": p.cursor,
                "target_step": p.target_step,
                "frames_replayed": p.frames_replayed,
                "verified_keyframes": p.verified_keyframes,
                "verify_hashes": p.verify_hashes,
                "diverged": p.divergence.is_some(),
            })),
            "checkpoints": ring_stats,
        });
        if let Some(div) = &self.last_divergence {
            out["last_divergence"] = serde_json::to_value(div).unwrap_or(Value::Null);
        }
        out
    }
}

// ------------------------------------------------------------------ Content-Addressed Storage & Pack/Unpack

/// Relative path inside a replay directory bundle for a `sha256:<hex>` checkpoint hash.
pub fn blob_rel_path(blob_hash: &str) -> PathBuf {
    let hex = blob_hash.strip_prefix("sha256:").unwrap_or(blob_hash);
    let prefix = if hex.len() >= 2 { &hex[..2] } else { "00" };
    PathBuf::from("blobs")
        .join("sha256")
        .join(prefix)
        .join(format!("{hex}.json"))
}

fn write_blob_if_missing(dir: &Path, cp: &CheckpointV1) -> Result<PathBuf, EngineError> {
    let rel = blob_rel_path(&cp.hashes.combined);
    let target = dir.join(rel);
    if target.is_file() {
        return Ok(target);
    }
    let bytes = serde_json::to_vec_pretty(cp)
        .map_err(|e| EngineError::internal(format!("encode checkpoint blob: {e}")))?;
    path_guard::atomic_write(&target, &bytes)?;
    Ok(target)
}

fn write_manifest(dir: &Path, manifest: &ReplayManifest) -> Result<PathBuf, EngineError> {
    let target = dir.join("manifest.json");
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| EngineError::internal(format!("encode replay manifest: {e}")))?;
    path_guard::atomic_write(&target, &bytes)?;
    Ok(target)
}

/// Hash `project.toml`, loaded script entries + recursive relative modules, and `assets/`.
pub fn compute_project_fingerprint(project: Option<&LoadedProject>) -> ProjectFingerprint {
    let Some(project) = project else {
        return ProjectFingerprint::default();
    };
    let mut fp = ProjectFingerprint {
        project_name: Some(project.config.project.name.clone()),
        manifest_sha256: std::fs::read(project.root.join("project.toml"))
            .ok()
            .map(|bytes| format!("sha256:{}", sha256_hex(&bytes))),
        scripts_sha256: BTreeMap::new(),
        assets_sha256: BTreeMap::new(),
    };

    for entry in project.config.script_entries() {
        let entry_id = entry.to_string_lossy().replace('\\', "/");
        if let Ok(resolved) = crate::project::resolve_script_path(&project.root, &entry)
            && let Ok(src) = std::fs::read_to_string(&resolved)
        {
            fp.scripts_sha256.insert(
                entry_id.clone(),
                format!("sha256:{}", sha256_hex(src.as_bytes())),
            );
            let modules = crate::script::collect_modules(&project.root, &entry_id, &src);
            for (spec, mod_src) in modules {
                fp.scripts_sha256.insert(
                    format!("{entry_id}::{spec}"),
                    format!("sha256:{}", sha256_hex(mod_src.as_bytes())),
                );
            }
        }
    }

    let assets_dir = project.root.join("assets");
    if assets_dir.is_dir() {
        collect_asset_hashes(&assets_dir, &assets_dir, &mut fp.assets_sha256);
    }
    fp
}

fn collect_asset_hashes(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_asset_hashes(base, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(base)
            && let Ok(bytes) = std::fs::read(&path)
        {
            let key = rel.to_string_lossy().replace('\\', "/");
            out.insert(key, format!("sha256:{}", sha256_hex(&bytes)));
        }
    }
}

/// Compare recorded project fingerprint against current project files.
pub fn diff_fingerprints(
    recorded: &ProjectFingerprint,
    current: &ProjectFingerprint,
) -> Vec<String> {
    let mut drift = Vec::new();
    if recorded.manifest_sha256.is_some() && recorded.manifest_sha256 != current.manifest_sha256 {
        drift.push("project.toml differs from recorded manifest".to_string());
    }
    for (k, v) in &recorded.scripts_sha256 {
        match current.scripts_sha256.get(k) {
            Some(cur) if cur == v => {}
            Some(_) => drift.push(format!("script `{k}` changed since recording")),
            None => drift.push(format!("script `{k}` missing in current project")),
        }
    }
    for (k, v) in &recorded.assets_sha256 {
        match current.assets_sha256.get(k) {
            Some(cur) if cur == v => {}
            Some(_) => drift.push(format!("asset `{k}` changed since recording")),
            None => drift.push(format!("asset `{k}` missing in current project")),
        }
    }
    drift
}

/// Load a replay from either a directory bundle (`.pure/replays/<id>/`) or a single-file
/// `*.purereplay.json` bundle. Verifies format, version, integrity hashes, and tolerates
/// crash-truncated journal tails.
pub fn load_replay_from_path(
    path: &Path,
    current_project: Option<&LoadedProject>,
) -> Result<LoadedReplay, EngineError> {
    if path.is_dir() {
        let manifest_path = path.join("manifest.json");
        let manifest_text = std::fs::read_to_string(&manifest_path)
            .map_err(|e| EngineError::io(manifest_path.display(), &e))?;
        let manifest: ReplayManifest = serde_json::from_str(&manifest_text).map_err(|e| {
            EngineError::param_error("path", format!("invalid replay manifest.json: {e}"), None)
        })?;
        if manifest.format != REPLAY_FORMAT || manifest.version != REPLAY_VERSION {
            return Err(EngineError::unsupported(format!(
                "unsupported replay format `{}` v{} (expected `{REPLAY_FORMAT}` v{REPLAY_VERSION})",
                manifest.format, manifest.version
            )));
        }

        // Load all referenced blobs and verify each blob's internal integrity.
        let mut needed_hashes = std::collections::BTreeSet::new();
        if let Some(h) = &manifest.initial_blob_hash {
            needed_hashes.insert(h.clone());
        }
        if let Some(h) = &manifest.final_blob_hash {
            needed_hashes.insert(h.clone());
        }
        for kf in &manifest.keyframes {
            needed_hashes.insert(kf.blob_hash.clone());
        }

        let mut blobs = BTreeMap::new();
        for hash in needed_hashes {
            let blob_path = path.join(blob_rel_path(&hash));
            let text = std::fs::read_to_string(&blob_path)
                .map_err(|e| EngineError::io(blob_path.display(), &e))?;
            let cp: CheckpointV1 = serde_json::from_str(&text).map_err(|e| {
                EngineError::param_error(
                    "path",
                    format!("corrupt checkpoint blob `{hash}`: {e}"),
                    None,
                )
            })?;
            if cp.hashes.combined != hash || !cp.verify_integrity() {
                return Err(EngineError::param_error(
                    "path",
                    format!("checkpoint blob `{hash}` failed SHA-256 integrity check"),
                    None,
                ));
            }
            blobs.insert(hash, cp);
        }

        let journal_path = path.join("journal.jsonl");
        let (journal, truncated_tail) = if journal_path.is_file() {
            let text = std::fs::read_to_string(&journal_path)
                .map_err(|e| EngineError::io(journal_path.display(), &e))?;
            parse_journal_jsonl(&text).map_err(|msg| EngineError::param_error("path", msg, None))?
        } else {
            (Vec::new(), false)
        };

        let diag_path = path.join("diagnostics.json");
        let diagnostics = if diag_path.is_file() {
            let text = std::fs::read_to_string(&diag_path)
                .map_err(|e| EngineError::io(diag_path.display(), &e))?;
            Some(
                serde_json::from_str::<IncidentDiagnostics>(&text).map_err(|e| {
                    EngineError::param_error("path", format!("invalid diagnostics.json: {e}"), None)
                })?,
            )
        } else {
            None
        };

        let fingerprint_drift = match current_project {
            Some(proj) => diff_fingerprints(
                &manifest.fingerprint,
                &compute_project_fingerprint(Some(proj)),
            ),
            None => Vec::new(),
        };

        return Ok(LoadedReplay {
            source: path.to_string_lossy().into_owned(),
            manifest,
            blobs,
            journal,
            diagnostics,
            truncated_tail,
            fingerprint_drift,
        });
    }

    if path.is_file() {
        let text =
            std::fs::read_to_string(path).map_err(|e| EngineError::io(path.display(), &e))?;
        let bundle: ReplayBundleV1 = serde_json::from_str(&text).map_err(|e| {
            EngineError::param_error("path", format!("invalid replay bundle JSON: {e}"), None)
        })?;
        if !bundle.verify_integrity() {
            return Err(EngineError::param_error(
                "path",
                "replay bundle failed top-level `integrity_sha256` verification",
                None,
            ));
        }
        for (hash, cp) in &bundle.blobs {
            if cp.hashes.combined != *hash || !cp.verify_integrity() {
                return Err(EngineError::param_error(
                    "path",
                    format!("embedded checkpoint blob `{hash}` failed SHA-256 integrity check"),
                    None,
                ));
            }
        }
        let fingerprint_drift = match current_project {
            Some(proj) => diff_fingerprints(
                &bundle.manifest.fingerprint,
                &compute_project_fingerprint(Some(proj)),
            ),
            None => Vec::new(),
        };
        return Ok(LoadedReplay {
            source: path.to_string_lossy().into_owned(),
            manifest: bundle.manifest,
            blobs: bundle.blobs,
            journal: bundle.journal,
            diagnostics: bundle.diagnostics,
            truncated_tail: false,
            fingerprint_drift,
        });
    }

    Err(EngineError::not_found("replay", path.display().to_string()))
}

/// Pack a directory bundle into a self-contained single-file `*.purereplay.json`.
pub fn pack_replay_dir(dir: &Path, out_file: &Path) -> Result<ReplayBundleV1, EngineError> {
    if !dir.is_dir() {
        return Err(EngineError::param_error(
            "dir",
            format!("`{}` is not a replay directory", dir.display()),
            None,
        ));
    }
    let loaded = load_replay_from_path(dir, None)?;
    let bundle = ReplayBundleV1::seal(
        loaded.manifest,
        loaded.blobs,
        loaded.journal,
        loaded.diagnostics,
    );
    let bytes = serde_json::to_vec_pretty(&bundle)
        .map_err(|e| EngineError::internal(format!("encode replay bundle: {e}")))?;
    path_guard::atomic_write(out_file, &bytes)?;
    Ok(bundle)
}

/// Unpack a single-file `*.purereplay.json` into a layered directory bundle.
pub fn unpack_replay_bundle(
    bundle_file: &Path,
    out_dir: &Path,
) -> Result<ReplayManifest, EngineError> {
    let loaded = load_replay_from_path(bundle_file, None)?;
    std::fs::create_dir_all(out_dir).map_err(|e| EngineError::io(out_dir.display(), &e))?;
    for cp in loaded.blobs.values() {
        write_blob_if_missing(out_dir, cp)?;
    }
    let mut journal_bytes = Vec::new();
    for frame in &loaded.journal {
        let line = serde_json::to_string(frame)
            .map_err(|e| EngineError::internal(format!("encode journal frame: {e}")))?;
        journal_bytes.extend_from_slice(line.as_bytes());
        journal_bytes.push(b'\n');
    }
    path_guard::atomic_write(&out_dir.join("journal.jsonl"), &journal_bytes)?;
    if let Some(diag) = &loaded.diagnostics {
        let diag_bytes = serde_json::to_vec_pretty(diag)
            .map_err(|e| EngineError::internal(format!("encode diagnostics: {e}")))?;
        path_guard::atomic_write(&out_dir.join("diagnostics.json"), &diag_bytes)?;
    }
    write_manifest(out_dir, &loaded.manifest)?;
    Ok(loaded.manifest)
}

// ------------------------------------------------------------------ Recordable External Ops

/// Deterministic external mutating capabilities captured into `JournalFrame::external_ops`.
///
/// Script-origin calls are NEVER recorded (scripts reproduce them deterministically when replayed).
/// Read-only queries, meta/replay/state control capabilities, and host frame stepping are excluded.
pub fn is_recordable_external_op(name: &str) -> bool {
    matches!(
        name,
        "world.spawn"
            | "world.set"
            | "world.remove"
            | "world.despawn"
            | "world.reparent"
            | "world.clear"
            | "world.set_resource"
            | "world.batch"
            | "input.key"
            | "input.mouse_move"
            | "input.mouse_button"
            | "input.mouse_wheel"
            | "input.release_all"
            | "ui.label"
            | "ui.button"
            | "ui.click"
            | "time.set_scale"
            | "time.set_fixed_delta"
            | "time.set_max_delta"
            | "render.set_clear_color"
            | "render.set_ambient"
            | "asset.create_mesh"
            | "asset.create_texture"
            | "asset.create_material_2d"
            | "asset.create_material_3d"
            | "asset.release"
            | "data.set"
            | "data.delete"
            | "data.rng_seed"
            | "data.rng_next"
            | "experiment.override"
    )
}

fn is_allowed_during_playback(name: &str) -> bool {
    rpc::is_bypass_method(name)
        || matches!(
            name,
            "system.capabilities"
                | "system.describe"
                | "system.schema"
                | "system.ping"
                | "app.quit"
                | "time.info"
                | "world.entities"
                | "world.get"
                | "world.query"
                | "world.resources"
                | "world.get_resource"
                | "data.get"
                | "data.list"
                | "state.diff"
                | "input.state"
                | "script.list"
                | "script.errors"
        )
}

// ------------------------------------------------------------------ Entity Remapping Helpers

fn remap_op_params(cap: &str, params: &Value, entity_map: &BTreeMap<String, String>) -> Value {
    if entity_map.is_empty() {
        return params.clone();
    }
    let mut out = params.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    let remap_field = |map: &mut serde_json::Map<String, Value>, key: &str| {
        if let Some(old) = map.get(key).and_then(Value::as_str)
            && let Some(new_id) = entity_map.get(old)
        {
            map.insert(key.to_string(), Value::String(new_id.clone()));
        }
    };
    remap_field(obj, "entity");
    remap_field(obj, "parent");
    remap_field(obj, "camera");
    if cap == "world.batch"
        && let Some(ops) = obj.get_mut("ops").and_then(Value::as_array_mut)
    {
        for op in ops {
            if let Some(op_obj) = op.as_object_mut() {
                remap_field(op_obj, "entity");
                remap_field(op_obj, "parent");
            }
        }
    }
    out
}

fn resolve_ui_click_target(
    ctx: &mut EngineCtx,
    entity_key: Option<&str>,
    entity_name: Option<&str>,
    recorded_entity: &str,
    entity_map: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(key) = entity_key {
        let world = ctx.world();
        for e in crate::caps::world::agent_entities(world) {
            if world.get::<PureEntityKey>(e).is_some_and(|k| k.0 == key) {
                return Some(entity_id::encode(e));
            }
        }
    }
    if let Some(mapped) = entity_map.get(recorded_entity) {
        return Some(mapped.clone());
    }
    if let Some(name) = entity_name {
        let world = ctx.world();
        for e in crate::caps::world::agent_entities(world) {
            if world.get::<Name>(e).is_some_and(|n| n.as_str() == name) {
                return Some(entity_id::encode(e));
            }
        }
    }
    Some(recorded_entity.to_string())
}

// ------------------------------------------------------------------ Pipeline Hooks

/// Phase 1 start: reset per-frame accumulator.
pub fn begin_frame(ctx: &mut EngineCtx) {
    ctx.session().replay.current_frame = FrameAccumulator::default();
}

/// Guard inside `EngineCtx::call_as`: block conflicting external mutating calls while
/// deterministic playback/seek is active.
pub fn before_capability_call(
    ctx: &mut EngineCtx,
    origin: &Origin,
    name: &str,
) -> Result<(), EngineError> {
    let replay = &ctx.session().replay;
    if !replay.is_playing() || replay.in_replay_dispatch || matches!(origin, Origin::Host) {
        return Ok(());
    }
    if origin.is_script() || is_allowed_during_playback(name) {
        return Ok(());
    }
    Err(EngineError::invalid_state(format!(
        "cannot execute `{name}` while replay playback is active (wait for completion or call `operation.cancel`)"
    )))
}

/// Hook inside `EngineCtx::call_as` after a capability succeeds.
pub fn on_capability_succeeded(
    ctx: &mut EngineCtx,
    origin: &Origin,
    name: &str,
    params: &Value,
    result: &Value,
) {
    if !matches!(origin, Origin::Rpc | Origin::Cli) {
        return;
    }
    let replay = &mut ctx.session().replay;
    if !replay.is_capturing() || replay.in_replay_dispatch {
        return;
    }
    if !is_recordable_external_op(name) {
        return;
    }

    let result_entity = if matches!(name, "world.spawn" | "ui.button" | "ui.label") {
        result
            .get("entity")
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };

    replay.current_frame.external_ops.push(RecordedOp {
        capability: name.to_string(),
        params: params.clone(),
        origin: origin.label(),
        result_entity,
    });

    // Suppress Phase 3 capture of the Bevy message this capability just injected.
    match name {
        "input.key" => replay.current_frame.suppression.keys += 1,
        "input.mouse_button" => replay.current_frame.suppression.mouse_buttons += 1,
        "input.mouse_move" => replay.current_frame.suppression.mouse_moves += 1,
        "input.mouse_wheel" => replay.current_frame.suppression.mouse_wheels += 1,
        "ui.click" => replay.current_frame.suppression.ui_clicks += 1,
        _ => {}
    }
}

/// Phase 1 playback driver: if a replay/seek is active and ready to advance a journal frame,
/// configure exact `ManualDuration(dt_nanos)` + `paused`/`stepping`, replay `external_ops`
/// and `window_inputs`, and return `true` so `run_control` does not override timing.
pub fn phase1_prepare_frame(ctx: &mut EngineCtx) -> bool {
    let next_action = {
        let replay = &mut ctx.session().replay;
        let Some(pb) = replay.playback.as_mut() else {
            return false;
        };
        if pb.settle_immediately {
            // 0-frame seek/play: keep paused so Phase 5 propagates transforms and Phase 6 settles.
            None
        } else {
            let Some(loaded) = replay.loaded.as_ref() else {
                return false;
            };
            if pb.cursor >= loaded.journal.len() {
                pb.settle_immediately = true;
                None
            } else {
                let idx = pb.cursor;
                pb.in_flight = Some(idx);
                pb.cursor += 1;
                Some(loaded.journal[idx].clone())
            }
        }
    };

    let Some(frame) = next_action else {
        // Immediate settle frame: hold zero dt and paused.
        ctx.session().paused = true;
        ctx.session().stepping = false;
        if let Some(mut update) = ctx.world().get_resource_mut::<TimeUpdateStrategy>() {
            *update = TimeUpdateStrategy::ManualDuration(Duration::ZERO);
        }
        return true;
    };

    // Configure exact frame timing and transport flags to match the recording.
    {
        let session = ctx.session();
        session.frame = frame.frame;
        session.paused = frame.paused;
        session.stepping = frame.stepping;
        session.actions.steps = 0;
    }
    if let Some(mut update) = ctx.world().get_resource_mut::<TimeUpdateStrategy>() {
        *update = TimeUpdateStrategy::ManualDuration(Duration::from_nanos(frame.dt_nanos));
    }

    // Replay external ops & window inputs under `in_replay_dispatch = true`.
    ctx.session().replay.in_replay_dispatch = true;
    for op in &frame.external_ops {
        let entity_map = ctx
            .session()
            .replay
            .playback
            .as_ref()
            .map(|p| p.entity_map.clone())
            .unwrap_or_default();
        let params = remap_op_params(&op.capability, &op.params, &entity_map);
        match ctx.call_as(Origin::Host, &op.capability, params) {
            Ok(res) => {
                if let Some(old_id) = &op.result_entity
                    && let Some(new_id) = res.get("entity").and_then(Value::as_str)
                    && let Some(pb) = ctx.session().replay.playback.as_mut()
                {
                    pb.entity_map.insert(old_id.clone(), new_id.to_string());
                }
            }
            Err(err) => {
                ctx.log(
                    LogLevel::Warn,
                    format!(
                        "replay op `{}` at step {} failed: {err}",
                        op.capability, frame.sim_step
                    ),
                );
            }
        }
    }

    for input in &frame.window_inputs {
        match input {
            RecordedWindowInput::Key { key, down, text } => {
                let mut params = json!({ "key": key, "down": down });
                if let Some(t) = text {
                    params["text"] = json!(t);
                }
                let _ = ctx.call_as(Origin::Host, "input.key", params);
            }
            RecordedWindowInput::MouseButton { button, down } => {
                let _ = ctx.call_as(
                    Origin::Host,
                    "input.mouse_button",
                    json!({ "button": button, "down": down }),
                );
            }
            RecordedWindowInput::MouseMove { x, y, delta } => {
                let _ = ctx.call_as(
                    Origin::Host,
                    "input.mouse_move",
                    json!({ "x": x, "y": y, "delta": delta }),
                );
            }
            RecordedWindowInput::MouseWheel { x, y, unit } => {
                let _ = ctx.call_as(
                    Origin::Host,
                    "input.mouse_wheel",
                    json!({ "x": x, "y": y, "unit": unit }),
                );
            }
            RecordedWindowInput::UiClick {
                entity_key,
                entity_name,
                entity,
            } => {
                let entity_map = ctx
                    .session()
                    .replay
                    .playback
                    .as_ref()
                    .map(|p| p.entity_map.clone())
                    .unwrap_or_default();
                if let Some(target) = resolve_ui_click_target(
                    ctx,
                    entity_key.as_deref(),
                    entity_name.as_deref(),
                    entity,
                    &entity_map,
                ) {
                    let _ = ctx.call_as(Origin::Host, "ui.click", json!({ "entity": target }));
                }
            }
        }
    }
    ctx.session().replay.in_replay_dispatch = false;

    true
}

/// Phase 3 hook: capture genuine window-originated inputs (skipping messages that match
/// Phase 1 injected `input.*` / `ui.click` suppression counts).
pub fn observe_events(ctx: &mut EngineCtx, events: &[(String, Value)]) {
    if !ctx.session().replay.is_capturing() || ctx.session().replay.is_playing() {
        return;
    }
    let mut captured = Vec::new();
    for (kind, payload) in events {
        match kind.as_str() {
            "KeyboardInput" => {
                let sup = &mut ctx.session().replay.current_frame.suppression;
                if sup.keys > 0 {
                    sup.keys -= 1;
                    continue;
                }
                if let Some(key) = payload.get("key_code").and_then(Value::as_str) {
                    let down = payload.get("state").and_then(Value::as_str) == Some("Pressed");
                    let text = payload
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    captured.push(RecordedWindowInput::Key {
                        key: key.to_string(),
                        down,
                        text,
                    });
                }
            }
            "MouseButtonInput" => {
                let sup = &mut ctx.session().replay.current_frame.suppression;
                if sup.mouse_buttons > 0 {
                    sup.mouse_buttons -= 1;
                    continue;
                }
                if let Some(button) = payload.get("button").and_then(Value::as_str) {
                    let down = payload.get("state").and_then(Value::as_str) == Some("Pressed");
                    captured.push(RecordedWindowInput::MouseButton {
                        button: button.to_string(),
                        down,
                    });
                }
            }
            "CursorMoved" => {
                let sup = &mut ctx.session().replay.current_frame.suppression;
                if sup.mouse_moves > 0 {
                    sup.mouse_moves -= 1;
                    continue;
                }
                let x = payload
                    .get("position")
                    .and_then(|p| p.get("x"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let y = payload
                    .get("position")
                    .and_then(|p| p.get("y"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let dx = payload
                    .get("delta")
                    .and_then(|d| d.get("x"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let dy = payload
                    .get("delta")
                    .and_then(|d| d.get("y"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                captured.push(RecordedWindowInput::MouseMove {
                    x,
                    y,
                    delta: [dx, dy],
                });
            }
            "MouseWheel" => {
                let sup = &mut ctx.session().replay.current_frame.suppression;
                if sup.mouse_wheels > 0 {
                    sup.mouse_wheels -= 1;
                    continue;
                }
                let x = payload.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let y = payload.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                let unit = payload
                    .get("unit")
                    .and_then(Value::as_str)
                    .unwrap_or("Pixel")
                    .to_string();
                captured.push(RecordedWindowInput::MouseWheel { x, y, unit });
            }
            "ui_click" => {
                let sup = &mut ctx.session().replay.current_frame.suppression;
                if sup.ui_clicks > 0 {
                    sup.ui_clicks -= 1;
                    continue;
                }
                if let Some(ent_str) = payload.get("entity").and_then(Value::as_str) {
                    let (entity_key, entity_name) =
                        entity_id::resolve(ctx.world(), &json!(ent_str))
                            .ok()
                            .map(|e| {
                                let world = ctx.world();
                                let k = world
                                    .get::<PureEntityKey>(e)
                                    .map(|pk| pk.0.clone())
                                    .filter(|s| !s.is_empty());
                                let n = world.get::<Name>(e).map(|nm| nm.as_str().to_string());
                                (k, n)
                            })
                            .unwrap_or((None, None));
                    captured.push(RecordedWindowInput::UiClick {
                        entity_key,
                        entity_name,
                        entity: ent_str.to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    ctx.session()
        .replay
        .current_frame
        .window_inputs
        .extend(captured);
}

/// Phase 4 hook: record exact frame `Time<Real>` delta, virtual elapsed, and step state.
pub fn phase4_record_timing(
    ctx: &mut EngineCtx,
    dt_nanos: u64,
    elapsed_nanos: u64,
    sim_step: u64,
    paused: bool,
    stepping: bool,
    ran_update: bool,
) {
    let acc = &mut ctx.session().replay.current_frame;
    acc.dt_nanos = dt_nanos;
    acc.elapsed_nanos = elapsed_nanos;
    acc.sim_step = sim_step;
    acc.paused = paused;
    acc.stepping = stepping;
    acc.ran_update = ran_update;
}

/// Phase 6 hook (after `TransformSystems::Propagate`): settle recording / flight recorder
/// frames, capture periodic keyframes, auto-freeze crashes, verify playback hashes, and
/// settle `Pending::Replay`.
pub fn phase6_settle(ctx: &mut EngineCtx) {
    if ctx.session().replay.is_playing() {
        settle_playback_phase6(ctx);
        return;
    }
    if ctx.session().replay.is_capturing() {
        settle_capture_phase6(ctx);
    }
}

fn settle_capture_phase6(ctx: &mut EngineCtx) {
    let acc = std::mem::take(&mut ctx.session().replay.current_frame);
    let active = acc.ran_update || !acc.external_ops.is_empty() || !acc.window_inputs.is_empty();
    let frame_num = ctx.session().frame;
    let sim_step = ctx.session().sim_step;

    let mut journal_frame = JournalFrame {
        frame: frame_num,
        sim_step,
        dt_nanos: acc.dt_nanos,
        elapsed_nanos: acc.elapsed_nanos,
        paused: acc.paused,
        stepping: acc.stepping,
        external_ops: acc.external_ops,
        window_inputs: acc.window_inputs,
        state_hash: None,
    };

    if active {
        // Determine if recording or flight recorder wants a keyframe or frame hash this frame.
        let (rec_wants_kf, rec_wants_hash) = ctx
            .session()
            .replay
            .recording
            .as_mut()
            .map(|r| {
                if acc.ran_update {
                    r.frames_since_keyframe += 1;
                }
                let kf = acc.ran_update
                    && r.keyframe_interval > 0
                    && r.frames_since_keyframe >= r.keyframe_interval;
                (kf, r.hash_every_frame)
            })
            .unwrap_or((false, false));

        let (flt_wants_kf, flt_wants_hash) = ctx
            .session()
            .replay
            .flight
            .as_mut()
            .map(|f| {
                if acc.ran_update {
                    f.frames_since_keyframe += 1;
                }
                let kf = acc.ran_update
                    && f.keyframe_interval > 0
                    && f.frames_since_keyframe >= f.keyframe_interval;
                (kf, f.hash_every_frame)
            })
            .unwrap_or((false, false));

        let need_checkpoint = rec_wants_kf || flt_wants_kf || rec_wants_hash || flt_wants_hash;
        let captured_cp = if need_checkpoint {
            match state_manager::capture_checkpoint(ctx, true) {
                Ok(cp) => {
                    journal_frame.state_hash = Some(cp.hashes.combined.clone());
                    Some(cp)
                }
                Err(err) => {
                    ctx.log(
                        LogLevel::Warn,
                        format!("replay keyframe capture failed: {err}"),
                    );
                    None
                }
            }
        } else {
            None
        };

        // Update disk Recording session.
        if ctx.session().replay.recording.is_some() {
            let encoded_line = serde_json::to_string(&journal_frame).ok();
            let mut written_dir: Option<PathBuf> = None;
            let mut next_journal_line: usize = 0;
            if let Some(rec) = ctx.session().replay.recording.as_mut() {
                if let Some(line) = &encoded_line
                    && let Ok(mut f) = rec.journal_file.lock()
                {
                    let _ = f.write_all(line.as_bytes());
                    let _ = f.write_all(b"\n");
                    let _ = f.flush();
                }
                rec.journal_lines += 1;
                next_journal_line = rec.journal_lines;
                rec.manifest.total_journal_frames = rec.journal_lines;
                rec.manifest.final_step = sim_step;
                if rec_wants_kf {
                    rec.frames_since_keyframe = 0;
                    written_dir = Some(rec.dir.clone());
                }
            }
            if let (Some(dir), Some(cp)) = (written_dir, captured_cp.as_ref()) {
                let _ = write_blob_if_missing(&dir, cp);
                let (max_slots, max_bytes) = {
                    let l = &ctx.session().limits;
                    (l.max_checkpoint_slots, l.max_checkpoint_bytes)
                };
                let _ = ctx.session().checkpoints.insert(
                    cp.clone(),
                    next_journal_line,
                    false,
                    Some(format!("keyframe@{sim_step}")),
                    max_slots,
                    max_bytes,
                );
                if let Some(rec) = ctx.session().replay.recording.as_mut() {
                    rec.manifest.keyframes.push(KeyframeIndexEntry {
                        sim_step: cp.sim_step,
                        frame: cp.frame,
                        state_hash: cp.hashes.combined.clone(),
                        blob_hash: cp.hashes.combined.clone(),
                        journal_line: next_journal_line,
                        pinned: false,
                    });
                    let _ = write_manifest(&rec.dir, &rec.manifest);
                }
            }
        }

        // Update in-memory FlightRecorder session.
        if ctx.session().replay.flight.is_some() {
            let max_events = ctx.session().limits.max_replay_journal_events;
            let mut next_seq_after = 0usize;
            if let Some(flt) = ctx.session().replay.flight.as_mut() {
                let seq = flt.next_seq;
                flt.next_seq = flt.next_seq.saturating_add(1);
                next_seq_after = flt.next_seq;
                flt.journal.push_back((seq, journal_frame.clone()));
                while flt.journal.len() > max_events {
                    flt.journal.pop_front();
                }
                if flt_wants_kf {
                    flt.frames_since_keyframe = 0;
                }
            }
            if flt_wants_kf && let Some(cp) = captured_cp {
                let (max_slots, max_bytes) = {
                    let l = &ctx.session().limits;
                    (l.max_checkpoint_slots, l.max_checkpoint_bytes)
                };
                let _ = ctx.session().checkpoints.insert(
                    cp,
                    next_seq_after,
                    false,
                    Some(format!("flight@{sim_step}")),
                    max_slots,
                    max_bytes,
                );
                // Maintain coherent rolling window: drop journal frames older than earliest ring slot.
                let min_ring_seq = ctx
                    .session()
                    .checkpoints
                    .slots()
                    .iter()
                    .map(|s| s.journal_line)
                    .min();
                if let (Some(min_seq), Some(flt)) =
                    (min_ring_seq, ctx.session().replay.flight.as_mut())
                {
                    while flt.journal.front().is_some_and(|(seq, _)| *seq < min_seq) {
                        flt.journal.pop_front();
                    }
                }
            }
        }
    }

    // Auto crash freeze on script error or world_tainted.
    let err_count = ctx.session().script_errors().len();
    let tainted = ctx.session().world_tainted;
    let should_auto_freeze = {
        let r = &ctx.session().replay;
        let rec_trigger = r.recording.as_ref().is_some_and(|rec| {
            rec.auto_freeze_on_error
                && rec.frozen_incident_path.is_none()
                && (tainted || err_count > rec.seen_script_errors)
        });
        let flt_trigger = r.flight.as_ref().is_some_and(|flt| {
            flt.auto_freeze_on_error
                && flt.last_incident_path.is_none()
                && (tainted || err_count > flt.seen_script_errors)
        });
        rec_trigger || flt_trigger
    };
    if should_auto_freeze {
        let reason = if tainted {
            "auto_freeze: world_tainted".to_string()
        } else {
            format!("auto_freeze: script_error (total={err_count})")
        };
        let incident_rel =
            format!("incidents/auto-step-{sim_step}-frame-{frame_num}.purereplay.json");
        match dump_incident(ctx, Some(incident_rel), true, Some(reason)) {
            Ok(val) => {
                let path_str = val.get("path").and_then(Value::as_str).map(str::to_string);
                if let Some(rec) = ctx.session().replay.recording.as_mut() {
                    rec.seen_script_errors = err_count;
                    rec.frozen_incident_path = path_str.clone();
                }
                if let Some(flt) = ctx.session().replay.flight.as_mut() {
                    flt.seen_script_errors = err_count;
                    flt.last_incident_path = path_str;
                }
            }
            Err(err) => {
                ctx.log(
                    LogLevel::Warn,
                    format!("auto crash freeze dump failed: {err}"),
                );
                if let Some(rec) = ctx.session().replay.recording.as_mut() {
                    rec.seen_script_errors = err_count;
                }
                if let Some(flt) = ctx.session().replay.flight.as_mut() {
                    flt.seen_script_errors = err_count;
                }
            }
        }
    }
}

fn settle_playback_phase6(ctx: &mut EngineCtx) {
    // Update pending progress timestamp so long replays do not hit PENDING_TIMEOUT.
    if let Some(Pending::Replay { last_progress, .. }) = &mut ctx.session().pending {
        *last_progress = Instant::now();
    }

    let (
        settle_immediately,
        in_flight,
        verify_hashes,
        pause_on_divergence,
        target_step,
        cursor,
        journal_len,
        restored_expected_hash,
    ) = {
        let replay = &ctx.session().replay;
        let Some(pb) = &replay.playback else {
            return;
        };
        let journal_len = replay.loaded.as_ref().map_or(0, |l| l.journal.len());
        (
            pb.settle_immediately,
            pb.in_flight,
            pb.verify_hashes,
            pb.pause_on_divergence,
            pb.target_step,
            pb.cursor,
            journal_len,
            pb.restored_expected_hash.clone(),
        )
    };

    let current_step = ctx.session().sim_step;
    let current_frame = ctx.session().frame;

    // 1. Check hash verification for this frame (if expected hash or keyframe exists).
    let expected_check: Option<(String, Option<CheckpointV1>, usize)> = if settle_immediately {
        if verify_hashes {
            restored_expected_hash.map(|h| {
                let blob = ctx
                    .session()
                    .replay
                    .loaded
                    .as_ref()
                    .and_then(|l| l.blobs.get(&h).cloned());
                (h, blob, cursor)
            })
        } else {
            None
        }
    } else if let Some(idx) = in_flight {
        if let Some(pb) = ctx.session().replay.playback.as_mut() {
            pb.in_flight = None;
            pb.frames_replayed = pb.frames_replayed.saturating_add(1);
        }
        if verify_hashes {
            let next_line = idx + 1;
            ctx.session().replay.loaded.as_ref().and_then(|loaded| {
                let kf_match = loaded
                    .manifest
                    .keyframes
                    .iter()
                    .find(|kf| kf.journal_line == next_line);
                if let Some(kf) = kf_match {
                    let blob = loaded.blobs.get(&kf.blob_hash).cloned();
                    Some((kf.state_hash.clone(), blob, idx))
                } else {
                    loaded
                        .journal
                        .get(idx)
                        .and_then(|f| f.state_hash.as_ref())
                        .map(|h| (h.clone(), loaded.blobs.get(h).cloned(), idx))
                }
            })
        } else {
            None
        }
    } else {
        None
    };

    let mut hit_divergence = false;
    if let Some((expected_hash, expected_blob, j_idx)) = expected_check {
        match state_manager::capture_checkpoint(ctx, true) {
            Ok(actual_cp) => {
                if actual_cp.hashes.combined == expected_hash {
                    if let Some(pb) = ctx.session().replay.playback.as_mut() {
                        pb.verified_keyframes = pb.verified_keyframes.saturating_add(1);
                    }
                } else {
                    let diff = expected_blob
                        .as_ref()
                        .map(|exp| diff_checkpoints(exp, &actual_cp, 64));
                    let report = DivergenceReport {
                        step: current_step,
                        frame: current_frame,
                        journal_index: j_idx,
                        expected_hash,
                        actual_hash: actual_cp.hashes.combined,
                        diff,
                    };
                    ctx.session().replay.last_divergence = Some(report.clone());
                    if let Some(pb) = ctx.session().replay.playback.as_mut()
                        && pb.divergence.is_none()
                    {
                        pb.divergence = Some(report);
                    }
                    hit_divergence = true;
                }
            }
            Err(err) => {
                ctx.log(
                    LogLevel::Warn,
                    format!("replay hash verification failed to capture state: {err}"),
                );
            }
        }
    }

    // 2. Check whether playback/seek should terminate now.
    let reached_target = target_step.is_some_and(|t| current_step >= t);
    let reached_end = cursor >= journal_len;
    let should_finish = settle_immediately
        || reached_target
        || reached_end
        || (hit_divergence && pause_on_divergence);

    if !should_finish {
        return;
    }

    let finished_pb = ctx.session().replay.playback.take();
    // Leave the engine paused at the settled simulation point for clean inspection.
    ctx.session().paused = true;
    ctx.session().stepping = false;

    let final_hash = state_manager::capture_checkpoint(ctx, true)
        .map(|cp| cp.hashes.combined)
        .unwrap_or_default();

    let Some(pb) = finished_pb else {
        return;
    };

    let mut summary = json!({
        "kind": pb.kind,
        "status": if pb.divergence.is_some() { "diverged" } else { "completed" },
        "sim_step": current_step,
        "frame": current_frame,
        "state_hash": final_hash,
        "frames_replayed": pb.frames_replayed,
        "verified_keyframes": pb.verified_keyframes,
        "diverged": pb.divergence.is_some(),
    });
    if let Some(div) = &pb.divergence {
        summary["divergence"] = serde_json::to_value(div).unwrap_or(Value::Null);
    }

    rpc::settle_replay_phase6(ctx, Ok(summary));
}

// ------------------------------------------------------------------ High-Level Operations (used by caps/replay.rs)

/// Start recording a deterministic replay into `.pure/replays/<replay_id>/`.
pub fn start_recording(
    ctx: &mut EngineCtx,
    replay_id: Option<String>,
    keyframe_interval: u64,
    hash_every_frame: bool,
    auto_freeze_on_error: bool,
    notes: Option<String>,
) -> Result<Value, EngineError> {
    if ctx.session().replay.is_recording() {
        return Err(EngineError::invalid_state(
            "a replay recording is already active; call `replay.stop` first",
        ));
    }
    if ctx.session().replay.is_playing() {
        return Err(EngineError::invalid_state(
            "cannot start recording while replay playback is active",
        ));
    }

    let id = replay_id.unwrap_or_else(|| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("rec-{}-{}", ts, ctx.session().frame)
    });
    if id.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(EngineError::param_error(
            "replay_id",
            "replay_id must be a single safe directory name without path separators",
            None,
        ));
    }

    let root = path_guard::project_root(ctx);
    let dir = path_guard::resolve_output(&root, Path::new(&id), "replays")?;
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::io(dir.display(), &e))?;

    // Capture initial authoritative keyframe at current sim_step (journal_line = 0).
    let initial_cp = state_manager::capture_checkpoint(ctx, true)?;
    write_blob_if_missing(&dir, &initial_cp)?;
    let (max_slots, max_bytes) = {
        let l = &ctx.session().limits;
        (l.max_checkpoint_slots, l.max_checkpoint_bytes)
    };
    let _ = ctx.session().checkpoints.insert(
        initial_cp.clone(),
        0,
        false,
        Some(format!("rec-start@{id}")),
        max_slots,
        max_bytes,
    );

    let journal_path = dir.join("journal.jsonl");
    let journal_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&journal_path)
        .map_err(|e| EngineError::io(journal_path.display(), &e))?;

    let fingerprint = compute_project_fingerprint(ctx.session().project.as_ref());
    let mode_str = ctx.session().mode.as_str().to_string();
    let seen_script_errors = ctx.session().script_errors().len();
    let initial_hash = initial_cp.hashes.combined.clone();
    let initial_step = initial_cp.sim_step;

    let manifest = ReplayManifest {
        format: REPLAY_FORMAT.to_string(),
        version: REPLAY_VERSION,
        replay_id: id.clone(),
        engine_version: ENGINE_VERSION.to_string(),
        bevy_version: BEVY_VERSION.to_string(),
        mode: mode_str,
        keyframe_interval,
        initial_step,
        final_step: initial_step,
        total_journal_frames: 0,
        initial_blob_hash: Some(initial_hash.clone()),
        final_blob_hash: Some(initial_hash.clone()),
        keyframes: vec![KeyframeIndexEntry {
            sim_step: initial_cp.sim_step,
            frame: initial_cp.frame,
            state_hash: initial_hash.clone(),
            blob_hash: initial_hash.clone(),
            journal_line: 0,
            pinned: false,
        }],
        fingerprint,
        incident: false,
        notes,
    };
    write_manifest(&dir, &manifest)?;

    ctx.session().replay.recording = Some(RecordingSession {
        replay_id: id.clone(),
        dir: dir.clone(),
        keyframe_interval,
        hash_every_frame,
        auto_freeze_on_error,
        frames_since_keyframe: 0,
        manifest,
        journal_file: Mutex::new(journal_file),
        journal_lines: 0,
        seen_script_errors,
        frozen_incident_path: None,
    });

    Ok(json!({
        "recording": true,
        "replay_id": id,
        "dir": dir.to_string_lossy(),
        "initial_step": initial_step,
        "initial_state_hash": initial_hash,
        "keyframe_interval": keyframe_interval,
        "hash_every_frame": hash_every_frame,
    }))
}

/// Stop active recording, capture and persist the final keyframe + `manifest.json`.
pub fn stop_recording(ctx: &mut EngineCtx) -> Result<Value, EngineError> {
    if !ctx.session().replay.is_recording() {
        return Err(EngineError::invalid_state("no replay recording is active"));
    }

    let final_cp = state_manager::capture_checkpoint(ctx, true)?;
    let mut rec = ctx
        .session()
        .replay
        .recording
        .take()
        .expect("checked recording active");

    write_blob_if_missing(&rec.dir, &final_cp)?;
    if let Ok(mut f) = rec.journal_file.lock() {
        let _ = f.flush();
    }

    let final_hash = final_cp.hashes.combined.clone();
    rec.manifest.final_step = final_cp.sim_step;
    rec.manifest.final_blob_hash = Some(final_hash.clone());
    rec.manifest.total_journal_frames = rec.journal_lines;

    let already_indexed = rec
        .manifest
        .keyframes
        .last()
        .is_some_and(|kf| kf.journal_line == rec.journal_lines && kf.blob_hash == final_hash);
    if !already_indexed {
        rec.manifest.keyframes.push(KeyframeIndexEntry {
            sim_step: final_cp.sim_step,
            frame: final_cp.frame,
            state_hash: final_hash.clone(),
            blob_hash: final_hash.clone(),
            journal_line: rec.journal_lines,
            pinned: false,
        });
    }
    write_manifest(&rec.dir, &rec.manifest)?;

    Ok(json!({
        "recording": false,
        "replay_id": rec.replay_id,
        "dir": rec.dir.to_string_lossy(),
        "initial_step": rec.manifest.initial_step,
        "final_step": rec.manifest.final_step,
        "total_journal_frames": rec.manifest.total_journal_frames,
        "keyframes": rec.manifest.keyframes.len(),
        "final_state_hash": final_hash,
        "frozen_incident_path": rec.frozen_incident_path,
    }))
}

/// Arm or disarm the low-overhead in-memory Flight Recorder (ADR-0009 §3).
pub fn arm_flight_recorder(
    ctx: &mut EngineCtx,
    enabled: bool,
    keyframe_interval: u64,
    hash_every_frame: bool,
    auto_freeze_on_error: bool,
) -> Result<Value, EngineError> {
    if !enabled {
        ctx.session().replay.flight = None;
        return Ok(json!({ "armed": false }));
    }
    let initial_cp = state_manager::capture_checkpoint(ctx, true)?;
    let (max_slots, max_bytes) = {
        let l = &ctx.session().limits;
        (l.max_checkpoint_slots, l.max_checkpoint_bytes)
    };
    let (slot, _) = ctx.session().checkpoints.insert(
        initial_cp.clone(),
        0,
        false,
        Some(format!("flight-init@{}", initial_cp.sim_step)),
        max_slots,
        max_bytes,
    )?;
    let seen_script_errors = ctx.session().script_errors().len();
    ctx.session().replay.flight = Some(FlightRecorderSession {
        keyframe_interval: keyframe_interval.max(1),
        hash_every_frame,
        auto_freeze_on_error,
        frames_since_keyframe: 0,
        journal: VecDeque::new(),
        next_seq: 0,
        seen_script_errors,
        last_incident_path: None,
    });
    Ok(json!({
        "armed": true,
        "keyframe_interval": keyframe_interval.max(1),
        "hash_every_frame": hash_every_frame,
        "auto_freeze_on_error": auto_freeze_on_error,
        "initial_slot_id": slot.slot_id,
        "initial_step": initial_cp.sim_step,
        "initial_state_hash": initial_cp.hashes.combined,
    }))
}

fn collect_diagnostics(ctx: &mut EngineCtx, reason: Option<String>) -> IncidentDiagnostics {
    let s = ctx.session();
    let recent_logs: Vec<Value> = s
        .log
        .tail(200, LogLevel::Trace, None)
        .0
        .into_iter()
        .filter_map(|entry| serde_json::to_value(entry).ok())
        .collect();
    let script_errors: Vec<Value> = s
        .script_errors()
        .iter()
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    let call_stats = serde_json::to_value(&s.stats).ok();
    IncidentDiagnostics {
        reason,
        world_tainted: s.world_tainted,
        frame: s.frame,
        sim_step: s.sim_step,
        world_rev: s.world_rev,
        script_errors,
        recent_logs,
        call_stats,
    }
}

/// Build an in-memory replay snapshot from the active FlightRecorder + CheckpointRing.
fn build_flight_bundle(
    ctx: &mut EngineCtx,
    replay_id: String,
    diagnostics: Option<IncidentDiagnostics>,
    incident: bool,
    notes: Option<String>,
) -> Result<ReplayBundleV1, EngineError> {
    let current_cp = state_manager::capture_checkpoint(ctx, true)?;
    let mut blobs = BTreeMap::new();
    let mut keyframes = Vec::new();
    let mut journal = Vec::new();

    {
        let s = ctx.session();
        if let Some(flt) = s.replay.flight.as_ref() {
            let slots: Vec<_> = s.checkpoints.slots().iter().cloned().collect();
            let base_seq = slots
                .iter()
                .map(|slot| slot.journal_line)
                .min()
                .unwrap_or_else(|| flt.journal.front().map_or(0, |(seq, _)| *seq));

            for (seq, jf) in &flt.journal {
                if *seq >= base_seq {
                    journal.push(jf.clone());
                }
            }
            let total_len = journal.len();
            for slot in slots {
                if slot.journal_line < base_seq {
                    continue;
                }
                let rel_line = (slot.journal_line - base_seq).min(total_len);
                if let Some(cp) = s.checkpoints.get_blob(&slot.blob_hash) {
                    blobs.insert(slot.blob_hash.clone(), cp.clone());
                    keyframes.push(KeyframeIndexEntry {
                        sim_step: cp.sim_step,
                        frame: cp.frame,
                        state_hash: cp.hashes.combined.clone(),
                        blob_hash: slot.blob_hash.clone(),
                        journal_line: rel_line,
                        pinned: slot.pinned,
                    });
                }
            }
            keyframes.sort_by_key(|k| (k.journal_line, k.sim_step));
        }
    }

    let final_hash = current_cp.hashes.combined.clone();
    blobs.insert(final_hash.clone(), current_cp.clone());
    let final_line = journal.len();
    if !keyframes
        .last()
        .is_some_and(|kf| kf.journal_line == final_line && kf.blob_hash == final_hash)
    {
        keyframes.push(KeyframeIndexEntry {
            sim_step: current_cp.sim_step,
            frame: current_cp.frame,
            state_hash: final_hash.clone(),
            blob_hash: final_hash.clone(),
            journal_line: final_line,
            pinned: false,
        });
    }

    let initial_step = keyframes
        .first()
        .map_or(current_cp.sim_step, |k| k.sim_step);
    let initial_blob_hash = keyframes
        .first()
        .map(|k| k.blob_hash.clone())
        .or_else(|| Some(final_hash.clone()));

    let fingerprint = compute_project_fingerprint(ctx.session().project.as_ref());
    let mode = ctx.session().mode.as_str().to_string();
    let keyframe_interval = ctx
        .session()
        .replay
        .flight
        .as_ref()
        .map_or(60, |f| f.keyframe_interval);

    let manifest = ReplayManifest {
        format: REPLAY_FORMAT.to_string(),
        version: REPLAY_VERSION,
        replay_id,
        engine_version: ENGINE_VERSION.to_string(),
        bevy_version: BEVY_VERSION.to_string(),
        mode,
        keyframe_interval,
        initial_step,
        final_step: current_cp.sim_step,
        total_journal_frames: journal.len(),
        initial_blob_hash,
        final_blob_hash: Some(final_hash),
        keyframes,
        fingerprint,
        incident,
        notes,
    };

    Ok(ReplayBundleV1::seal(manifest, blobs, journal, diagnostics))
}

/// Export a self-contained incident replay bundle (`.purereplay.json` or directory) from
/// the current active recording, flight recorder window, or live checkpoint + diagnostics.
pub fn dump_incident(
    ctx: &mut EngineCtx,
    path: Option<String>,
    single_file: bool,
    reason: Option<String>,
) -> Result<Value, EngineError> {
    let diagnostics = collect_diagnostics(ctx, reason.clone());
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    let default_name = format!(
        "incidents/incident-step-{sim_step}-frame-{frame}{}",
        if single_file { ".purereplay.json" } else { "" }
    );
    let raw_rel = path.unwrap_or(default_name);
    let root = path_guard::project_root(ctx);
    let target = path_guard::resolve_output(&root, Path::new(&raw_rel), "replays")?;

    let replay_id = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("incident")
        .trim_end_matches(".purereplay")
        .to_string();

    // If a disk recording is active, flush and pack its current contents + live crash state;
    // otherwise construct from the flight recorder + CheckpointRing.
    let bundle = if let Some(rec_dir) = ctx
        .session()
        .replay
        .recording
        .as_ref()
        .map(|r| r.dir.clone())
    {
        if let Some(rec) = ctx.session().replay.recording.as_mut()
            && let Ok(mut f) = rec.journal_file.lock()
        {
            let _ = f.flush();
        }
        let current_cp = state_manager::capture_checkpoint(ctx, true)?;
        let mut loaded = load_replay_from_path(&rec_dir, None)?;
        let final_hash = current_cp.hashes.combined.clone();
        loaded.blobs.insert(final_hash.clone(), current_cp.clone());
        loaded.manifest.final_step = current_cp.sim_step;
        loaded.manifest.final_blob_hash = Some(final_hash.clone());
        loaded.manifest.total_journal_frames = loaded.journal.len();
        loaded.manifest.incident = true;
        loaded.manifest.notes = reason.clone();
        let final_line = loaded.journal.len();
        if !loaded
            .manifest
            .keyframes
            .last()
            .is_some_and(|kf| kf.journal_line == final_line && kf.blob_hash == final_hash)
        {
            loaded.manifest.keyframes.push(KeyframeIndexEntry {
                sim_step: current_cp.sim_step,
                frame: current_cp.frame,
                state_hash: final_hash.clone(),
                blob_hash: final_hash,
                journal_line: final_line,
                pinned: false,
            });
        }
        ReplayBundleV1::seal(
            loaded.manifest,
            loaded.blobs,
            loaded.journal,
            Some(diagnostics),
        )
    } else {
        build_flight_bundle(ctx, replay_id, Some(diagnostics), true, reason.clone())?
    };

    if single_file {
        let bytes = serde_json::to_vec_pretty(&bundle)
            .map_err(|e| EngineError::internal(format!("encode incident bundle: {e}")))?;
        path_guard::atomic_write(&target, &bytes)?;
    } else {
        std::fs::create_dir_all(&target).map_err(|e| EngineError::io(target.display(), &e))?;
        for cp in bundle.blobs.values() {
            write_blob_if_missing(&target, cp)?;
        }
        let mut journal_bytes = Vec::new();
        for jf in &bundle.journal {
            let line = serde_json::to_string(jf)
                .map_err(|e| EngineError::internal(format!("encode journal frame: {e}")))?;
            journal_bytes.extend_from_slice(line.as_bytes());
            journal_bytes.push(b'\n');
        }
        path_guard::atomic_write(&target.join("journal.jsonl"), &journal_bytes)?;
        if let Some(diag) = &bundle.diagnostics {
            let bytes = serde_json::to_vec_pretty(diag)
                .map_err(|e| EngineError::internal(format!("encode diagnostics: {e}")))?;
            path_guard::atomic_write(&target.join("diagnostics.json"), &bytes)?;
        }
        write_manifest(&target, &bundle.manifest)?;
    }

    Ok(json!({
        "path": target.to_string_lossy(),
        "single_file": single_file,
        "replay_id": bundle.manifest.replay_id,
        "initial_step": bundle.manifest.initial_step,
        "final_step": bundle.manifest.final_step,
        "journal_frames": bundle.journal.len(),
        "keyframes": bundle.manifest.keyframes.len(),
        "integrity_sha256": bundle.integrity_sha256,
        "reason": reason,
    }))
}

/// Load a replay directory or single-file bundle from `.pure/replays/` into `ReplayController`.
pub fn load_replay(ctx: &mut EngineCtx, raw_path: &str) -> Result<Value, EngineError> {
    if ctx.session().replay.is_playing() {
        return Err(EngineError::invalid_state(
            "cannot load a replay while playback is active",
        ));
    }
    let root = path_guard::project_root(ctx);
    let target = path_guard::resolve_domain_read(&root, Path::new(raw_path), "replays")?;
    let loaded = load_replay_from_path(&target, ctx.session().project.as_ref())?;
    let summary = json!({
        "loaded": true,
        "source": loaded.source,
        "replay_id": loaded.manifest.replay_id,
        "initial_step": loaded.manifest.initial_step,
        "final_step": loaded.manifest.final_step,
        "total_journal_frames": loaded.journal.len(),
        "keyframes": loaded.manifest.keyframes.len(),
        "truncated_tail": loaded.truncated_tail,
        "fingerprint_drift": loaded.fingerprint_drift,
        "incident": loaded.manifest.incident,
    });
    ctx.session().replay.loaded = Some(loaded);
    ctx.session().replay.last_divergence = None;
    Ok(summary)
}

/// Start asynchronous deterministic playback (`replay.play`) or time-travel seek (`replay.seek`).
pub fn start_playback(
    ctx: &mut EngineCtx,
    kind: PlaybackKind,
    target_step: Option<u64>,
    verify_hashes: bool,
    pause_on_divergence: bool,
) -> Result<Value, EngineError> {
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    if ctx.session().replay.is_recording() {
        return Err(EngineError::invalid_state(
            "stop the active recording (`replay.stop`) before starting playback or seek",
        ));
    }

    // If seeking with no external replay loaded, materialize from the in-memory FlightRecorder.
    if ctx.session().replay.loaded.is_none()
        && kind == PlaybackKind::Seek
        && ctx.session().replay.is_flight_armed()
    {
        let bundle = build_flight_bundle(ctx, "flight-memory".to_string(), None, false, None)?;
        ctx.session().replay.loaded = Some(LoadedReplay {
            source: "<flight_recorder>".to_string(),
            manifest: bundle.manifest,
            blobs: bundle.blobs,
            journal: bundle.journal,
            diagnostics: bundle.diagnostics,
            truncated_tail: false,
            fingerprint_drift: Vec::new(),
        });
    }

    let (base_cp, start_cursor, initial_step, final_step, journal_len) = {
        let Some(loaded) = ctx.session().replay.loaded.as_ref() else {
            return Err(EngineError::invalid_state(
                "no replay is loaded; call `replay.load` first",
            ));
        };

        let chosen_kf: Option<&KeyframeIndexEntry> = match kind {
            PlaybackKind::Play => loaded.manifest.keyframes.first(),
            PlaybackKind::Seek => {
                let target = target_step.ok_or_else(|| {
                    EngineError::param_error("sim_step", "seek requires `sim_step`", None)
                })?;
                if target < loaded.manifest.initial_step {
                    return Err(EngineError::param_error(
                        "sim_step",
                        format!(
                            "sim_step {target} is before replay start ({})",
                            loaded.manifest.initial_step
                        ),
                        None,
                    ));
                }
                loaded
                    .manifest
                    .keyframes
                    .iter()
                    .filter(|kf| kf.sim_step <= target)
                    .max_by_key(|kf| (kf.sim_step, kf.journal_line))
            }
        };

        let (blob_hash, cursor) = if let Some(kf) = chosen_kf {
            (kf.blob_hash.clone(), kf.journal_line)
        } else if let Some(init_hash) = &loaded.manifest.initial_blob_hash {
            (init_hash.clone(), 0)
        } else {
            return Err(EngineError::invalid_state(
                "loaded replay contains no initial keyframe checkpoint",
            ));
        };

        let cp = loaded
            .blobs
            .get(&blob_hash)
            .cloned()
            .ok_or_else(|| EngineError::not_found("checkpoint blob", blob_hash))?;
        (
            cp,
            cursor,
            loaded.manifest.initial_step,
            loaded.manifest.final_step,
            loaded.journal.len(),
        )
    };

    let reason = match kind {
        PlaybackKind::Play => "replay.play",
        PlaybackKind::Seek => "replay.seek",
    };
    let report = state_manager::restore_checkpoint(ctx, &base_cp, reason, false)?;

    let already_at_target = match kind {
        PlaybackKind::Seek => {
            target_step.is_some_and(|t| report.sim_step >= t) || start_cursor >= journal_len
        }
        PlaybackKind::Play => {
            target_step.is_some_and(|t| report.sim_step >= t) || start_cursor >= journal_len
        }
    };

    let id = ctx.session().current_request.clone();
    let op_id = ctx.session().next_op_id();
    let now = Instant::now();

    ctx.session().paused = true;
    ctx.session().stepping = false;
    ctx.session().actions.steps = 0;
    if let Some(mut update) = ctx.world().get_resource_mut::<TimeUpdateStrategy>() {
        *update = TimeUpdateStrategy::ManualDuration(Duration::ZERO);
    }
    ctx.session().replay.last_divergence = None;
    ctx.session().replay.playback = Some(PlaybackSession {
        kind,
        target_step,
        verify_hashes,
        pause_on_divergence,
        cursor: start_cursor,
        in_flight: None,
        settle_immediately: already_at_target,
        frames_replayed: 0,
        verified_keyframes: 0,
        divergence: None,
        entity_map: report.entity_map,
        restored_expected_hash: Some(base_cp.hashes.combined),
    });

    ctx.session().set_pending(Pending::Replay {
        id,
        op_id: op_id.clone(),
        kind,
        target_step,
        started: now,
        last_progress: now,
    });

    let cap_name = match kind {
        PlaybackKind::Play => "replay.play",
        PlaybackKind::Seek => "replay.seek",
    };

    Ok(json!({
        "op_id": op_id,
        "capability": cap_name,
        "status": "accepted",
        "restored_step": report.sim_step,
        "initial_step": initial_step,
        "final_step": final_step,
        "target_step": target_step,
    }))
}

/// Cancel an active playback/seek (called from `operation.cancel`).
pub fn cancel_playback(ctx: &mut EngineCtx) {
    ctx.session().replay.playback = None;
    ctx.session().replay.in_replay_dispatch = false;
    ctx.session().paused = true;
    ctx.session().stepping = false;
}
