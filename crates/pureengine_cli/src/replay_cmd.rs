//! `pure replay` subcommand family and offline MCP replay inspection/diff tools (ADR-0009).

use std::path::{Path, PathBuf};

use clap::Subcommand;
use pure_spec::{
    Value, json,
    replay::{CheckpointV1, StateDiff, diff_checkpoints},
    rpc::{Request, RequestId},
};
use pureengine::{
    engine::{Engine, EngineConfig, Hosts, Mode},
    project::LoadedProject,
    replay::{LoadedReplay, load_replay_from_path, pack_replay_dir, unpack_replay_bundle},
};

#[derive(Subcommand)]
pub enum ReplaySub {
    /// Offline static inspection: verify integrity hashes, keyframes, fingerprint drift, and diagnostics.
    Inspect {
        /// Path to a replay directory (`.pure/replays/<id>`) or single-file `*.purereplay.json`.
        path: PathBuf,
    },
    /// Deterministically replay a bundle against the current project and verify hashes.
    Run {
        /// Path to a replay directory or `*.purereplay.json` bundle.
        path: PathBuf,
        #[arg(long, value_parser = ["no_render", "headless", "windowed"], default_value = "no_render")]
        mode: String,
        /// Stop replay at this simulation step instead of running to the end.
        #[arg(long)]
        until_step: Option<u64>,
        /// Verify state hashes at recorded keyframes/frames (default `true`).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        verify: bool,
        /// Optional `STEP:OUTPUT_PNG` to seek and capture a screenshot at a specific step.
        #[arg(long)]
        screenshot_at: Option<String>,
    },
    /// Compare two replay bundles or checkpoint files and report field-level state differences.
    Diff {
        /// First replay bundle/directory or `CheckpointV1` JSON file (expected).
        path_a: PathBuf,
        /// Second replay bundle/directory or `CheckpointV1` JSON file (actual).
        path_b: PathBuf,
        /// Specific simulation step to compare when diffing two replay bundles.
        #[arg(long)]
        step: Option<u64>,
        /// Maximum number of field-level changes to report.
        #[arg(long, default_value_t = 64)]
        max_changes: usize,
    },
    /// Restore a checkpoint or seek a replay bundle to `--step`, verify state, and optionally export a checkpoint.
    Restore {
        /// Path to a `CheckpointV1` JSON file, replay directory, or `*.purereplay.json` bundle.
        path: PathBuf,
        /// Target simulation step when restoring from a replay bundle (defaults to replay `final_step`).
        #[arg(long)]
        step: Option<u64>,
        #[arg(long, value_parser = ["no_render", "headless", "windowed"], default_value = "no_render")]
        mode: String,
        /// Optional path to write the verified restored `CheckpointV1` JSON.
        #[arg(long)]
        out_checkpoint: Option<PathBuf>,
    },
    /// Pack a layered replay directory into a self-contained single-file `*.purereplay.json`.
    Pack {
        /// Replay directory containing `manifest.json`, `blobs/`, and `journal.jsonl`.
        dir: PathBuf,
        /// Destination `*.purereplay.json` file path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Unpack a single-file `*.purereplay.json` back into a layered replay directory.
    Unpack {
        /// Input `*.purereplay.json` file path.
        bundle: PathBuf,
        /// Output directory path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Minimize a failing replay bundle via Delta Debugging to the shortest reproducing input sequence (ADR-0010).
    Shrink {
        /// Path to failing replay directory or `*.purereplay.json` bundle.
        path: PathBuf,
        /// Destination path for the minimized `*.purereplay.json` bundle.
        #[arg(long)]
        out: PathBuf,
        #[arg(long, value_parser = ["no_render", "headless"], default_value = "no_render")]
        mode: String,
    },
}

pub fn run(project_arg: Option<&Path>, sub: ReplaySub, json_mode: bool) -> i32 {
    match sub {
        ReplaySub::Inspect { path } => cmd_inspect(project_arg, &path, json_mode),
        ReplaySub::Run {
            path,
            mode,
            until_step,
            verify,
            screenshot_at,
        } => cmd_run(
            project_arg,
            &path,
            &mode,
            until_step,
            verify,
            screenshot_at.as_deref(),
            json_mode,
        ),
        ReplaySub::Diff {
            path_a,
            path_b,
            step,
            max_changes,
        } => cmd_diff(&path_a, &path_b, step, max_changes, json_mode),
        ReplaySub::Restore {
            path,
            step,
            mode,
            out_checkpoint,
        } => cmd_restore(
            project_arg,
            &path,
            step,
            &mode,
            out_checkpoint.as_deref(),
            json_mode,
        ),
        ReplaySub::Pack { dir, out } => cmd_pack(&dir, &out, json_mode),
        ReplaySub::Unpack { bundle, out } => cmd_unpack(&bundle, &out, json_mode),
        ReplaySub::Shrink { path, out, mode } => {
            cmd_shrink(project_arg, &path, &out, &mode, json_mode)
        }
    }
}

fn parse_mode(raw: &str) -> Mode {
    match raw {
        "headless" => Mode::Headless,
        "windowed" => Mode::Windowed,
        _ => Mode::NoRender,
    }
}

fn resolve_input_path(project: Option<&LoadedProject>, path: &Path) -> PathBuf {
    if path.exists() {
        return path.to_path_buf();
    }
    if let Some(proj) = project {
        let under_root = proj.root.join(path);
        if under_root.exists() {
            return under_root;
        }
        let under_replays = proj.root.join(".pure/replays").join(path);
        if under_replays.exists() {
            return under_replays;
        }
    }
    path.to_path_buf()
}

/// Guard that stages an external replay path into `.pure/replays/_cli_tmp_<pid>` when
/// the user passes a path outside `.pure/replays/` (e.g. a downloaded CI artifact),
/// cleaning up automatically on drop so `replay.load` remains strictly sandboxed.
struct StagedReplay {
    rel_path: String,
    cleanup: Option<PathBuf>,
}

impl Drop for StagedReplay {
    fn drop(&mut self) {
        if let Some(path) = &self.cleanup {
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        }
    }
}

fn stage_replay_for_load(project_root: &Path, source: &Path) -> Result<StagedReplay, String> {
    let replays_dir = project_root.join(".pure/replays");
    let canonical_source = std::fs::canonicalize(source)
        .map_err(|e| format!("cannot locate replay `{}`: {e}", source.display()))?;
    if let Ok(canonical_replays) = std::fs::canonicalize(&replays_dir)
        && let Ok(rel) = canonical_source.strip_prefix(&canonical_replays)
    {
        return Ok(StagedReplay {
            rel_path: rel.to_string_lossy().replace('\\', "/"),
            cleanup: None,
        });
    }

    // External path: validate offline first and stage as a single-file bundle inside `.pure/replays/`.
    let loaded = load_replay_from_path(&canonical_source, None).map_err(|e| e.to_string())?;
    let bundle = pure_spec::replay::ReplayBundleV1::seal(
        loaded.manifest,
        loaded.blobs,
        loaded.journal,
        loaded.diagnostics,
    );
    let tmp_name = format!(
        "_cli_stage_{}_{}.purereplay.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let target = replays_dir.join(&tmp_name);
    let bytes = serde_json::to_vec(&bundle).map_err(|e| format!("encode staged bundle: {e}"))?;
    pureengine::path_guard::atomic_write(&target, &bytes).map_err(|e| e.to_string())?;
    Ok(StagedReplay {
        rel_path: tmp_name,
        cleanup: Some(target),
    })
}

fn build_replay_engine(project: Option<&LoadedProject>, mode: Mode) -> Result<Engine, String> {
    let mut cfg = match mode {
        Mode::Windowed => EngineConfig::windowed(),
        Mode::Headless => EngineConfig::headless(),
        Mode::NoRender => EngineConfig::no_render(),
    };
    if let Some(p) = project {
        let mut p_clone = p.clone();
        p_clone.config.scripts.watch = false;
        cfg.apply_project(&p_clone);
    }
    cfg.rpc = true;
    let config = project
        .map(|p| p.config.scripts.clone())
        .unwrap_or_default();
    let mut hosts = Hosts::default();
    hosts.scripts.push(pureengine_lua::lua_host(&config));
    hosts.scripts.push(pureengine_js::js_host(&config));
    let mut engine = Engine::build(cfg, hosts).map_err(|e| format!("engine build failed: {e}"))?;
    engine.start_manual(true);
    Ok(engine)
}

pub fn send_and_wait(
    engine: &mut Engine,
    id: i64,
    method: &str,
    params: Value,
    max_ticks: usize,
) -> Result<Value, String> {
    engine.push_request(Request {
        jsonrpc: "2.0".to_string(),
        id: Some(RequestId::Number(id)),
        method: method.to_string(),
        params: Some(params),
    });
    for _ in 0..max_ticks.max(16) {
        engine.tick();
        for line in engine.take_output() {
            if let Ok(val) = serde_json::from_str::<Value>(&line)
                && val.get("id") == Some(&json!(id))
            {
                return Ok(val);
            }
        }
    }
    Err(format!(
        "timed out after {max_ticks} ticks waiting for `{method}` (id={id})"
    ))
}

fn inspect_summary(loaded: &LoadedReplay) -> Value {
    json!({
        "ok": true,
        "source": loaded.source,
        "replay_id": loaded.manifest.replay_id,
        "format": loaded.manifest.format,
        "version": loaded.manifest.version,
        "engine_version": loaded.manifest.engine_version,
        "bevy_version": loaded.manifest.bevy_version,
        "mode": loaded.manifest.mode,
        "keyframe_interval": loaded.manifest.keyframe_interval,
        "initial_step": loaded.manifest.initial_step,
        "final_step": loaded.manifest.final_step,
        "total_journal_frames": loaded.journal.len(),
        "keyframes": loaded.manifest.keyframes,
        "blobs_count": loaded.blobs.len(),
        "truncated_tail": loaded.truncated_tail,
        "fingerprint": loaded.manifest.fingerprint,
        "fingerprint_drift": loaded.fingerprint_drift,
        "incident": loaded.manifest.incident,
        "notes": loaded.manifest.notes,
        "diagnostics": loaded.diagnostics,
    })
}

fn cmd_inspect(project_arg: Option<&Path>, raw_path: &Path, json_mode: bool) -> i32 {
    let project = crate::load_project_opt(project_arg).ok().flatten();
    let resolved = resolve_input_path(project.as_ref(), raw_path);
    match load_replay_from_path(&resolved, project.as_ref()) {
        Ok(loaded) => {
            let summary = inspect_summary(&loaded);
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&summary).unwrap());
            } else {
                println!(
                    "replay `{}` ({} -> step {}, {} journal frames, {} keyframes, {} blobs)",
                    loaded.manifest.replay_id,
                    loaded.manifest.initial_step,
                    loaded.manifest.final_step,
                    loaded.journal.len(),
                    loaded.manifest.keyframes.len(),
                    loaded.blobs.len(),
                );
                if loaded.truncated_tail {
                    println!("warning: truncated trailing journal line was dropped safely");
                }
                if !loaded.fingerprint_drift.is_empty() {
                    println!("fingerprint drift:");
                    for d in &loaded.fingerprint_drift {
                        println!("  - {d}");
                    }
                }
                if let Some(diag) = &loaded.diagnostics {
                    println!(
                        "incident diagnostics: reason={:?} world_tainted={} script_errors={}",
                        diag.reason,
                        diag.world_tainted,
                        diag.script_errors.len()
                    );
                }
            }
            0
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err.to_value() }))
                        .unwrap()
                );
            } else {
                eprintln!("inspect failed: {err}");
            }
            1
        }
    }
}

/// Shared replay runner used by both `pure replay run` and `pure test --replay`.
pub fn execute_replay(
    project: Option<&LoadedProject>,
    raw_path: &Path,
    mode: Mode,
    until_step: Option<u64>,
    verify: bool,
    screenshot_at: Option<&str>,
) -> Result<(bool, Value), String> {
    let resolved = resolve_input_path(project, raw_path);
    let loaded_meta = load_replay_from_path(&resolved, project).map_err(|e| e.to_string())?;
    let project_root = project
        .map(|p| p.root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let staged = stage_replay_for_load(&project_root, &resolved)?;
    let max_ticks = loaded_meta.journal.len().saturating_add(120).max(200);

    let mut engine = build_replay_engine(project, mode)?;
    let load_resp = send_and_wait(
        &mut engine,
        1,
        "replay.load",
        json!({ "path": staged.rel_path }),
        64,
    )?;
    if let Some(err) = load_resp.get("error") {
        return Err(format!("replay.load failed: {err}"));
    }

    let mut screenshot_result: Option<Value> = None;
    if let Some(spec) = screenshot_at {
        let Some((step_str, out_str)) = spec.split_once(':') else {
            return Err(format!(
                "invalid --screenshot-at `{spec}` (expected STEP:OUTPUT_PATH)"
            ));
        };
        let step: u64 = step_str
            .parse()
            .map_err(|_| format!("invalid step `{step_str}` in --screenshot-at"))?;
        let seek_resp = send_and_wait(
            &mut engine,
            2,
            "replay.seek",
            json!({ "sim_step": step, "verify_hashes": verify }),
            max_ticks,
        )?;
        if let Some(err) = seek_resp.get("error") {
            return Err(format!("replay.seek failed: {err}"));
        }
        let shot_resp = send_and_wait(
            &mut engine,
            3,
            "app.screenshot",
            json!({ "path": out_str }),
            120,
        )?;
        screenshot_result = Some(shot_resp);
    }

    let mut play_params = json!({
        "verify_hashes": verify,
        "pause_on_divergence": true,
    });
    if let Some(step) = until_step {
        play_params["until_step"] = json!(step);
    }
    let play_resp = send_and_wait(&mut engine, 4, "replay.play", play_params, max_ticks)?;
    if let Some(err) = play_resp.get("error") {
        return Err(format!("replay.play failed: {err}"));
    }

    let errors_resp = send_and_wait(&mut engine, 5, "script.errors", json!({}), 32)?;
    let script_errors = errors_resp["result"]["errors"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let _ = send_and_wait(&mut engine, 6, "app.quit", json!({ "code": 0 }), 16);

    let play_result = play_resp.get("result").cloned().unwrap_or(Value::Null);
    let diverged = play_result
        .get("diverged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let shot_failed = screenshot_result
        .as_ref()
        .is_some_and(|r| r.get("error").is_some());
    let ok = !diverged && script_errors.is_empty() && !shot_failed;

    let mut report = json!({
        "ok": ok,
        "source": resolved.to_string_lossy(),
        "replay_id": loaded_meta.manifest.replay_id,
        "fingerprint_drift": loaded_meta.fingerprint_drift,
        "truncated_tail": loaded_meta.truncated_tail,
        "result": play_result,
        "script_errors": script_errors,
    });
    if let Some(shot) = screenshot_result {
        report["screenshot"] = shot;
    }
    Ok((ok, report))
}

fn cmd_run(
    project_arg: Option<&Path>,
    raw_path: &Path,
    mode_str: &str,
    until_step: Option<u64>,
    verify: bool,
    screenshot_at: Option<&str>,
    json_mode: bool,
) -> i32 {
    let project = match crate::load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mode = parse_mode(mode_str);
    match execute_replay(
        project.as_ref(),
        raw_path,
        mode,
        until_step,
        verify,
        screenshot_at,
    ) {
        Ok((ok, report)) => {
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else if ok {
                println!(
                    "replay `{}` verified OK (sim_step={}, verified_keyframes={}, state_hash={})",
                    report["replay_id"].as_str().unwrap_or(""),
                    report["result"]["sim_step"],
                    report["result"]["verified_keyframes"],
                    report["result"]["state_hash"].as_str().unwrap_or(""),
                );
            } else {
                eprintln!(
                    "replay `{}` FAILED:\n{}",
                    report["replay_id"].as_str().unwrap_or(""),
                    serde_json::to_string_pretty(&report).unwrap()
                );
            }
            if ok { 0 } else { 1 }
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err })).unwrap()
                );
            } else {
                eprintln!("replay run failed: {err}");
            }
            1
        }
    }
}

enum DiffSource {
    Checkpoint(Box<CheckpointV1>),
    Replay(Box<LoadedReplay>),
}

fn load_diff_source(path: &Path) -> Result<DiffSource, String> {
    if path.is_dir() {
        return load_replay_from_path(path, None)
            .map(|r| DiffSource::Replay(Box::new(r)))
            .map_err(|e| e.to_string());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
    if let Ok(cp) = serde_json::from_str::<CheckpointV1>(&text)
        && cp.format == pure_spec::replay::CHECKPOINT_FORMAT
    {
        return Ok(DiffSource::Checkpoint(Box::new(cp)));
    }
    load_replay_from_path(path, None)
        .map(|r| DiffSource::Replay(Box::new(r)))
        .map_err(|e| e.to_string())
}

fn checkpoint_for_step(replay: &LoadedReplay, step: Option<u64>) -> Result<CheckpointV1, String> {
    let kf = match step {
        Some(target) => replay
            .manifest
            .keyframes
            .iter()
            .find(|k| k.sim_step == target)
            .or_else(|| {
                replay
                    .manifest
                    .keyframes
                    .iter()
                    .filter(|k| k.sim_step <= target)
                    .max_by_key(|k| k.sim_step)
            }),
        None => replay.manifest.keyframes.last(),
    };
    let hash = kf
        .map(|k| k.blob_hash.clone())
        .or_else(|| replay.manifest.final_blob_hash.clone())
        .or_else(|| replay.manifest.initial_blob_hash.clone())
        .ok_or_else(|| format!("replay `{}` has no keyframes", replay.manifest.replay_id))?;
    replay
        .blobs
        .get(&hash)
        .cloned()
        .ok_or_else(|| format!("missing checkpoint blob `{hash}`"))
}

pub fn compute_offline_diff(
    path_a: &Path,
    path_b: &Path,
    step: Option<u64>,
    max_changes: usize,
) -> Result<(StateDiff, Option<u64>), String> {
    let src_a = load_diff_source(path_a)?;
    let src_b = load_diff_source(path_b)?;

    match (&src_a, &src_b) {
        (DiffSource::Replay(ra), DiffSource::Replay(rb)) if step.is_none() => {
            // Find the earliest shared keyframe step where hashes diverge; if none diverge, compare final keyframes.
            let mut first_div_step = None;
            for kf_a in &ra.manifest.keyframes {
                if let Some(kf_b) = rb
                    .manifest
                    .keyframes
                    .iter()
                    .find(|k| k.sim_step == kf_a.sim_step)
                    && kf_a.state_hash != kf_b.state_hash
                {
                    first_div_step = Some(kf_a.sim_step);
                    break;
                }
            }
            let target = first_div_step;
            let cp_a = checkpoint_for_step(ra, target)?;
            let cp_b = checkpoint_for_step(rb, target)?;
            Ok((diff_checkpoints(&cp_a, &cp_b, max_changes), first_div_step))
        }
        _ => {
            let cp_a = match &src_a {
                DiffSource::Checkpoint(cp) => cp.as_ref().clone(),
                DiffSource::Replay(r) => checkpoint_for_step(r, step)?,
            };
            let cp_b = match &src_b {
                DiffSource::Checkpoint(cp) => cp.as_ref().clone(),
                DiffSource::Replay(r) => checkpoint_for_step(r, step)?,
            };
            let diff = diff_checkpoints(&cp_a, &cp_b, max_changes);
            let div_step = (!diff.equal).then_some(cp_a.sim_step);
            Ok((diff, div_step))
        }
    }
}

fn cmd_diff(
    path_a: &Path,
    path_b: &Path,
    step: Option<u64>,
    max_changes: usize,
    json_mode: bool,
) -> i32 {
    match compute_offline_diff(path_a, path_b, step, max_changes) {
        Ok((diff, first_div_step)) => {
            let equal = diff.equal;
            let payload = json!({
                "ok": equal,
                "equal": equal,
                "first_divergence_step": first_div_step,
                "diff": diff,
            });
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&payload).unwrap());
            } else if equal {
                println!(
                    "states match (step={}, hash={})",
                    diff.expected_step, diff.expected_hash
                );
            } else {
                eprintln!(
                    "states differ at step {} (domains: {:?}, {} change(s)):",
                    diff.expected_step,
                    diff.diverged_domains,
                    diff.changes.len()
                );
                for c in &diff.changes {
                    eprintln!(
                        "  [{}] {} ({}): expected={:?} actual={:?}",
                        c.domain, c.path, c.kind, c.expected, c.actual
                    );
                }
            }
            if equal { 0 } else { 1 }
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err })).unwrap()
                );
            } else {
                eprintln!("diff failed: {err}");
            }
            1
        }
    }
}

fn cmd_restore(
    project_arg: Option<&Path>,
    raw_path: &Path,
    step: Option<u64>,
    mode_str: &str,
    out_checkpoint: Option<&Path>,
    json_mode: bool,
) -> i32 {
    let project = match crate::load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let resolved = resolve_input_path(project.as_ref(), raw_path);
    let mode = parse_mode(mode_str);
    let mut engine = match build_replay_engine(project.as_ref(), mode) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let outcome = (|| -> Result<Value, String> {
        let is_checkpoint = resolved.is_file()
            && std::fs::read_to_string(&resolved)
                .ok()
                .and_then(|t| serde_json::from_str::<CheckpointV1>(&t).ok())
                .is_some_and(|cp| cp.format == pure_spec::replay::CHECKPOINT_FORMAT);

        let restore_summary = if is_checkpoint {
            let text = std::fs::read_to_string(&resolved)
                .map_err(|e| format!("cannot read `{}`: {e}", resolved.display()))?;
            let cp_val: Value =
                serde_json::from_str(&text).map_err(|e| format!("invalid checkpoint: {e}"))?;
            let resp = send_and_wait(
                &mut engine,
                1,
                "state.restore",
                json!({ "checkpoint": cp_val, "strict": true }),
                64,
            )?;
            if let Some(err) = resp.get("error") {
                return Err(format!("state.restore failed: {err}"));
            }
            resp["result"].clone()
        } else {
            let loaded_meta =
                load_replay_from_path(&resolved, project.as_ref()).map_err(|e| e.to_string())?;
            let project_root = project
                .as_ref()
                .map(|p| p.root.clone())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let staged = stage_replay_for_load(&project_root, &resolved)?;
            let target = step.unwrap_or(loaded_meta.manifest.final_step);
            let max_ticks = loaded_meta.journal.len().saturating_add(120).max(200);
            let load_resp = send_and_wait(
                &mut engine,
                1,
                "replay.load",
                json!({ "path": staged.rel_path }),
                64,
            )?;
            if let Some(err) = load_resp.get("error") {
                return Err(format!("replay.load failed: {err}"));
            }
            let seek_resp = send_and_wait(
                &mut engine,
                2,
                "replay.seek",
                json!({ "sim_step": target, "verify_hashes": true }),
                max_ticks,
            )?;
            if let Some(err) = seek_resp.get("error") {
                return Err(format!("replay.seek failed: {err}"));
            }
            seek_resp["result"].clone()
        };

        if let Some(out_path) = out_checkpoint {
            let cp_resp = send_and_wait(
                &mut engine,
                3,
                "state.checkpoint",
                json!({ "inline": true }),
                32,
            )?;
            if let Some(err) = cp_resp.get("error") {
                return Err(format!("state.checkpoint failed: {err}"));
            }
            let bytes = serde_json::to_vec_pretty(&cp_resp["result"]["checkpoint"])
                .map_err(|e| format!("encode checkpoint: {e}"))?;
            pureengine::path_guard::atomic_write(out_path, &bytes).map_err(|e| e.to_string())?;
        }

        let hash_resp = send_and_wait(&mut engine, 4, "state.hash", json!({}), 32)?;
        let _ = send_and_wait(&mut engine, 5, "app.quit", json!({ "code": 0 }), 16);
        Ok(json!({
            "ok": true,
            "source": resolved.to_string_lossy(),
            "restore": restore_summary,
            "live": hash_resp["result"],
            "out_checkpoint": out_checkpoint.map(|p| p.to_string_lossy().into_owned()),
        }))
    })();

    match outcome {
        Ok(val) => {
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&val).unwrap());
            } else {
                println!(
                    "restored `{}` at sim_step={} (state_hash={})",
                    resolved.display(),
                    val["live"]["sim_step"],
                    val["live"]["state_hash"].as_str().unwrap_or("")
                );
            }
            0
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err })).unwrap()
                );
            } else {
                eprintln!("restore failed: {err}");
            }
            1
        }
    }
}

fn cmd_pack(dir: &Path, out: &Path, json_mode: bool) -> i32 {
    match pack_replay_dir(dir, out) {
        Ok(bundle) => {
            let summary = json!({
                "ok": true,
                "dir": dir.to_string_lossy(),
                "out": out.to_string_lossy(),
                "replay_id": bundle.manifest.replay_id,
                "keyframes": bundle.manifest.keyframes.len(),
                "journal_frames": bundle.journal.len(),
                "integrity_sha256": bundle.integrity_sha256,
            });
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&summary).unwrap());
            } else {
                println!(
                    "packed `{}` -> `{}` ({} keyframes, {} frames, {})",
                    dir.display(),
                    out.display(),
                    bundle.manifest.keyframes.len(),
                    bundle.journal.len(),
                    bundle.integrity_sha256
                );
            }
            0
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err.to_value() }))
                        .unwrap()
                );
            } else {
                eprintln!("pack failed: {err}");
            }
            1
        }
    }
}

fn cmd_unpack(bundle: &Path, out: &Path, json_mode: bool) -> i32 {
    match unpack_replay_bundle(bundle, out) {
        Ok(manifest) => {
            let summary = json!({
                "ok": true,
                "bundle": bundle.to_string_lossy(),
                "out": out.to_string_lossy(),
                "replay_id": manifest.replay_id,
                "keyframes": manifest.keyframes.len(),
                "total_journal_frames": manifest.total_journal_frames,
            });
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&summary).unwrap());
            } else {
                println!(
                    "unpacked `{}` -> `{}` ({} keyframes, {} frames)",
                    bundle.display(),
                    out.display(),
                    manifest.keyframes.len(),
                    manifest.total_journal_frames
                );
            }
            0
        }
        Err(err) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": false, "error": err.to_value() }))
                        .unwrap()
                );
            } else {
                eprintln!("unpack failed: {err}");
            }
            1
        }
    }
}

/// Offline MCP tools: `replay_inspect` and `replay_diff`.
pub fn handle_mcp_tool(name: &str, arguments: &Value, project_arg: Option<&Path>) -> Value {
    let project = crate::load_project_opt(project_arg).ok().flatten();
    let result: Result<Value, String> = match name {
        "replay_inspect" => {
            let Some(raw) = arguments.get("path").and_then(Value::as_str) else {
                return mcp_err("missing required string argument `path`");
            };
            let resolved = resolve_input_path(project.as_ref(), Path::new(raw));
            load_replay_from_path(&resolved, project.as_ref())
                .map(|loaded| inspect_summary(&loaded))
                .map_err(|e| e.to_string())
        }
        "replay_diff" => {
            let Some(raw_a) = arguments.get("path_a").and_then(Value::as_str) else {
                return mcp_err("missing required string argument `path_a`");
            };
            let Some(raw_b) = arguments.get("path_b").and_then(Value::as_str) else {
                return mcp_err("missing required string argument `path_b`");
            };
            let step = arguments.get("step").and_then(Value::as_u64);
            let max_changes = arguments
                .get("max_changes")
                .and_then(Value::as_u64)
                .unwrap_or(64) as usize;
            let pa = resolve_input_path(project.as_ref(), Path::new(raw_a));
            let pb = resolve_input_path(project.as_ref(), Path::new(raw_b));
            compute_offline_diff(&pa, &pb, step, max_changes).map(|(diff, first_div_step)| {
                json!({
                    "equal": diff.equal,
                    "first_divergence_step": first_div_step,
                    "diff": diff,
                })
            })
        }
        other => Err(format!("unknown replay MCP tool `{other}`")),
    };

    match result {
        Ok(val) => json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }],
            "isError": false
        }),
        Err(err) => mcp_err(&err),
    }
}

fn mcp_err(msg: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true
    })
}

fn count_journal_inputs(journal: &[pure_spec::replay::JournalFrame]) -> usize {
    journal
        .iter()
        .map(|f| f.external_ops.len() + f.window_inputs.len())
        .sum()
}

fn write_temp_candidate_bundle(
    project_root: &Path,
    base: &LoadedReplay,
    journal: &[pure_spec::replay::JournalFrame],
) -> Result<(String, PathBuf), String> {
    let mut manifest = base.manifest.clone();
    let init_hash = manifest.initial_blob_hash.clone();
    manifest
        .keyframes
        .retain(|k| init_hash.as_deref() == Some(k.blob_hash.as_str()));
    manifest.final_blob_hash = None;
    manifest.total_journal_frames = journal.len();
    manifest.final_step = journal
        .last()
        .map(|f| f.sim_step)
        .unwrap_or(manifest.initial_step);
    let clean_journal: Vec<pure_spec::replay::JournalFrame> = journal
        .iter()
        .cloned()
        .map(|mut f| {
            f.state_hash = None;
            f
        })
        .collect();
    let blobs = base
        .blobs
        .iter()
        .filter(|(k, _)| init_hash.as_deref() == Some(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let bundle = pure_spec::replay::ReplayBundleV1::seal(
        manifest,
        blobs,
        clean_journal,
        base.diagnostics.clone(),
    );
    let bytes = serde_json::to_vec(&bundle).map_err(|e| e.to_string())?;
    let name = format!(
        "_shrink_{}_{}.purereplay.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let rel = format!("_tmp/{name}");
    let full = project_root.join(".pure/replays").join(&rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&full, bytes).map_err(|e| e.to_string())?;
    Ok((rel, full))
}

fn eval_shrink_failure(
    project: Option<&LoadedProject>,
    mode: Mode,
    rel_path: &str,
    frame_count: usize,
) -> Result<Option<String>, String> {
    let mut engine = build_replay_engine(project, mode)?;
    let _ = send_and_wait(
        &mut engine,
        1,
        "verify.add",
        json!({ "id": "shrink_no_nan", "rule": { "kind": "no_nan_transform" } }),
        16,
    )?;
    let _ = send_and_wait(
        &mut engine,
        2,
        "verify.add",
        json!({ "id": "shrink_no_script_errors", "rule": { "kind": "no_script_errors" } }),
        16,
    )?;
    let load_resp = send_and_wait(
        &mut engine,
        3,
        "replay.load",
        json!({ "path": rel_path }),
        64,
    )?;
    if let Some(err) = load_resp.get("error") {
        return Err(format!("candidate replay.load failed: {err}"));
    }
    let max_ticks = frame_count.saturating_add(120).max(200);
    let _ = send_and_wait(
        &mut engine,
        4,
        "replay.play",
        json!({ "verify_hashes": false, "pause_on_divergence": false }),
        max_ticks,
    )?;
    let check_resp = send_and_wait(&mut engine, 5, "verify.check", json!({}), 32)?;
    let _ = send_and_wait(&mut engine, 6, "app.quit", json!({ "code": 0 }), 16);
    if check_resp["result"]["ok"] == false
        && let Some(first) = check_resp["result"]["violations"]
            .as_array()
            .and_then(|v| v.first())
    {
        return Ok(Some(
            first["detail"]
                .as_str()
                .unwrap_or("invariant violation")
                .to_string(),
        ));
    }
    Ok(None)
}

fn cmd_shrink(
    project_arg: Option<&Path>,
    raw_path: &Path,
    out_path: &Path,
    mode_str: &str,
    json_mode: bool,
) -> i32 {
    let project = match crate::load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mode = parse_mode(mode_str);
    let resolved = resolve_input_path(project.as_ref(), raw_path);
    let loaded = match load_replay_from_path(&resolved, project.as_ref()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("shrink cannot load replay `{}`: {e}", resolved.display());
            return 1;
        }
    };
    let project_root = project
        .as_ref()
        .map(|p| p.root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let original_inputs = count_journal_inputs(&loaded.journal);
    let original_frames = loaded.journal.len();
    let mut best_journal = loaded.journal.clone();
    let mut iterations = 0usize;

    // Anti-false-green check: the original replay must actually reproduce a failure first.
    let failure_reason = {
        let (rel, full) = match write_temp_candidate_bundle(&project_root, &loaded, &best_journal) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("shrink error: {e}");
                return 1;
            }
        };
        let res = eval_shrink_failure(project.as_ref(), mode, &rel, best_journal.len());
        let _ = std::fs::remove_file(&full);
        iterations += 1;
        match res {
            Ok(Some(reason)) => reason,
            Ok(None) => {
                eprintln!(
                    "original replay does not reproduce any script error or NaN invariant failure; nothing to shrink"
                );
                return 1;
            }
            Err(e) => {
                eprintln!("shrink baseline check failed: {e}");
                return 1;
            }
        }
    };

    let mut test_candidate = |candidate: &[pure_spec::replay::JournalFrame]| -> bool {
        let Ok((rel, full)) = write_temp_candidate_bundle(&project_root, &loaded, candidate) else {
            return false;
        };
        let res = eval_shrink_failure(project.as_ref(), mode, &rel, candidate.len());
        let _ = std::fs::remove_file(&full);
        iterations += 1;
        matches!(res, Ok(Some(_)))
    };

    // Pass 1: Delta Debugging chunk removal over all recorded input events (external_ops + window_inputs).
    // Collect stable coordinates `(frame_idx, is_window, item_idx)` for active inputs.
    loop {
        let active: Vec<(usize, bool, usize)> = best_journal
            .iter()
            .enumerate()
            .flat_map(|(fi, f)| {
                let ext = (0..f.external_ops.len()).map(move |oi| (fi, false, oi));
                let win = (0..f.window_inputs.len()).map(move |wi| (fi, true, wi));
                ext.chain(win)
            })
            .collect();
        if active.is_empty() {
            break;
        }
        let mut granularity = 2usize.min(active.len());
        let mut reduced = false;
        while !reduced {
            let chunk_size = active.len().div_ceil(granularity);
            for start in (0..active.len()).step_by(chunk_size) {
                let end = (start + chunk_size).min(active.len());
                let mut drop_set = std::collections::HashSet::new();
                for &coord in &active[start..end] {
                    drop_set.insert(coord);
                }
                let mut candidate = best_journal.clone();
                for (fi, frame) in candidate.iter_mut().enumerate() {
                    frame.external_ops = frame
                        .external_ops
                        .iter()
                        .enumerate()
                        .filter(|(oi, _)| !drop_set.contains(&(fi, false, *oi)))
                        .map(|(_, op)| op.clone())
                        .collect();
                    frame.window_inputs = frame
                        .window_inputs
                        .iter()
                        .enumerate()
                        .filter(|(wi, _)| !drop_set.contains(&(fi, true, *wi)))
                        .map(|(_, w)| w.clone())
                        .collect();
                }
                if test_candidate(&candidate) {
                    best_journal = candidate;
                    reduced = true;
                    break;
                }
            }
            if !reduced {
                if granularity >= active.len() {
                    break;
                }
                granularity = (granularity * 2).min(active.len());
            }
        }
        if !reduced {
            break;
        }
    }

    // Pass 2: Binary search trimming trailing frames after the earliest failure point.
    if best_journal.len() > 1 {
        let mut lo = 1usize;
        let mut hi = best_journal.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if test_candidate(&best_journal[..mid]) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        best_journal.truncate(lo);
    }

    // Write final minimized bundle.
    let mut manifest = loaded.manifest.clone();
    let init_hash = manifest.initial_blob_hash.clone();
    manifest
        .keyframes
        .retain(|k| init_hash.as_deref() == Some(k.blob_hash.as_str()));
    manifest.final_blob_hash = None;
    manifest.total_journal_frames = best_journal.len();
    manifest.final_step = best_journal
        .last()
        .map(|f| f.sim_step)
        .unwrap_or(manifest.initial_step);
    manifest.notes = Some(format!(
        "shrunk via Delta Debugging from {original_inputs} inputs/{original_frames} frames ({iterations} evaluations)"
    ));
    let clean_journal: Vec<pure_spec::replay::JournalFrame> = best_journal
        .iter()
        .cloned()
        .map(|mut f| {
            f.state_hash = None;
            f
        })
        .collect();
    let blobs = loaded
        .blobs
        .into_iter()
        .filter(|(k, _)| init_hash.as_deref() == Some(k.as_str()))
        .collect();
    let bundle =
        pure_spec::replay::ReplayBundleV1::seal(manifest, blobs, clean_journal, loaded.diagnostics);
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let bytes = match serde_json::to_vec_pretty(&bundle) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("cannot serialize shrunk bundle: {e}");
            return 1;
        }
    };
    if let Err(e) = std::fs::write(out_path, bytes) {
        eprintln!("cannot write `{}`: {e}", out_path.display());
        return 1;
    }

    let report = json!({
        "ok": true,
        "source": resolved.display().to_string(),
        "out": out_path.display().to_string(),
        "original_inputs": original_inputs,
        "shrunk_inputs": count_journal_inputs(&best_journal),
        "original_frames": original_frames,
        "shrunk_frames": best_journal.len(),
        "iterations": iterations,
        "failure_reason": failure_reason,
    });
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!(
            "shrunk replay saved to {}: inputs {} -> {}, frames {} -> {} ({iterations} evals)",
            out_path.display(),
            original_inputs,
            count_journal_inputs(&best_journal),
            original_frames,
            best_journal.len()
        );
    }
    0
}
