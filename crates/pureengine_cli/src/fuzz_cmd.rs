//! `pure fuzz` — deterministic headless exploration with invariant guards and auto incident dumps (ADR-0010).

use std::collections::HashSet;
use std::path::Path;

use clap::Args;
use pure_spec::{
    Value, json,
    replay::DeterministicRngStream,
    rpc::{Request, RequestId},
};
use pureengine::engine::{Engine, Mode};

#[derive(Args)]
pub struct FuzzArgs {
    /// Deterministic PRNG seed controlling exploration actions.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Maximum deterministic frames to explore.
    #[arg(long, default_value_t = 300)]
    pub steps: u64,
    /// Comma-separated KeyCode names eligible for fuzz input injection.
    #[arg(long, default_value = "KeyW,KeyA,KeyS,KeyD,Space,Enter")]
    pub keys: String,
    /// Fail as a deadlock/stall if `state.hash` stays unchanged for this many consecutive frames (`0` disables).
    #[arg(long, default_value_t = 120)]
    pub stall_limit: u64,
    /// Enable UI overlap invariant checking during exploration.
    #[arg(long)]
    pub check_ui: bool,
    /// Disable random clicking of discovered `ui.button` entities.
    #[arg(long)]
    pub no_ui_clicks: bool,
    /// Optional output path (under `.pure/replays/`) for exported incident bundle on failure.
    #[arg(long)]
    pub out_incident: Option<String>,
}

fn call_cap(
    engine: &mut Engine,
    id: i64,
    cap: &str,
    params: Value,
    max_ticks: usize,
) -> Result<Value, String> {
    engine.push_request(Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(id)),
        method: "call".into(),
        params: Some(json!({ "capability": cap, "params": params })),
    });
    for _ in 0..max_ticks.max(8) {
        engine.tick();
        for line in engine.take_output() {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("id") == Some(&json!(id))
            {
                return Ok(v);
            }
        }
    }
    Err(format!("timed out waiting for `{cap}` response"))
}

pub fn run(project_arg: Option<&Path>, args: FuzzArgs, json_mode: bool) -> i32 {
    let project = match crate::load_project_opt(project_arg) {
        Ok(Some(p)) => p,
        Ok(None) => {
            eprintln!("pure fuzz requires a project directory with project.toml");
            return 2;
        }
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let keys: Vec<String> = args
        .keys
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if keys.is_empty() && args.no_ui_clicks {
        eprintln!("usage error: --keys cannot be empty when --no-ui-clicks is set");
        return 2;
    }

    let mut cfg = crate::base_config(Some(&project), Mode::NoRender);
    cfg.rpc = true;
    cfg.fixed_dt = Some(1.0 / 60.0);
    let mut engine = match Engine::build(cfg, crate::hosts_for(Some(&project))) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("engine build failed: {e}");
            return 1;
        }
    };
    engine.start_manual(true);

    let mut seq = 1i64;
    let mut next_id = || {
        let id = seq;
        seq += 1;
        id
    };

    // Start recording immediately so the exported incident captures every fuzz input from step 0.
    let rec_id = format!("fuzz-seed-{}", args.seed);
    let _ = call_cap(
        &mut engine,
        next_id(),
        "replay.start",
        json!({
            "replay_id": rec_id,
            "keyframe_interval": 60,
            "hash_every_frame": false,
            "auto_freeze_on_error": false,
        }),
        32,
    );
    let _ = call_cap(
        &mut engine,
        next_id(),
        "verify.add",
        json!({ "id": "fuzz_no_nan", "rule": { "kind": "no_nan_transform" } }),
        16,
    );
    let _ = call_cap(
        &mut engine,
        next_id(),
        "verify.add",
        json!({ "id": "fuzz_no_script_errors", "rule": { "kind": "no_script_errors" } }),
        16,
    );
    if args.check_ui {
        let _ = call_cap(
            &mut engine,
            next_id(),
            "verify.add",
            json!({ "id": "fuzz_ui_no_overlap", "rule": { "kind": "ui_no_overlap" } }),
            16,
        );
    }

    let mut rng = DeterministicRngStream::from_seed(args.seed);
    let mut pressed_keys: HashSet<String> = HashSet::new();
    let mut unique_hashes: HashSet<String> = HashSet::new();
    let mut last_hash = String::new();
    let mut stall_count = 0u64;
    let mut keys_toggled = 0u64;
    let mut buttons_clicked = 0u64;

    // Initial tick so script `init` runs before exploring.
    if let Err(e) = call_cap(
        &mut engine,
        next_id(),
        "app.step",
        json!({ "frames": 1 }),
        64,
    ) {
        eprintln!("fuzz init step failed: {e}");
        return 1;
    }

    for step in 1..=args.steps {
        let choice = rng.next_range_i64(0, 9).unwrap_or(0);
        if !keys.is_empty() && choice <= 5 {
            let idx = rng.next_range_i64(0, (keys.len() - 1) as i64).unwrap_or(0) as usize;
            let key = keys[idx].clone();
            let press = !pressed_keys.contains(&key);
            if press {
                pressed_keys.insert(key.clone());
            } else {
                pressed_keys.remove(&key);
            }
            let _ = call_cap(
                &mut engine,
                next_id(),
                "input.key",
                json!({ "key": key, "down": press }),
                16,
            );
            keys_toggled += 1;
        } else if !args.no_ui_clicks && choice == 6 {
            if let Ok(vp) = call_cap(
                &mut engine,
                next_id(),
                "render.viewport_summary",
                json!({}),
                16,
            ) && let Some(ui) = vp["result"]["ui"].as_array()
            {
                let buttons: Vec<String> = ui
                    .iter()
                    .filter(|row| row["is_button"] == true)
                    .filter_map(|row| row["entity"].as_str().map(str::to_string))
                    .collect();
                if !buttons.is_empty() {
                    let bidx = rng
                        .next_range_i64(0, (buttons.len() - 1) as i64)
                        .unwrap_or(0) as usize;
                    let _ = call_cap(
                        &mut engine,
                        next_id(),
                        "ui.click",
                        json!({ "entity": buttons[bidx] }),
                        16,
                    );
                    buttons_clicked += 1;
                }
            }
        } else if choice == 7 {
            let x = (rng.next_f64() * 800.0).round();
            let y = (rng.next_f64() * 600.0).round();
            let _ = call_cap(
                &mut engine,
                next_id(),
                "input.mouse_move",
                json!({ "x": x, "y": y }),
                16,
            );
        }

        if let Err(e) = call_cap(
            &mut engine,
            next_id(),
            "app.step",
            json!({ "frames": 1 }),
            64,
        ) {
            eprintln!("fuzz step {step} failed: {e}");
            return 1;
        }

        // Check invariants.
        let check = call_cap(&mut engine, next_id(), "verify.check", json!({}), 16)
            .unwrap_or_else(|_| json!({}));
        let mut failure_reason: Option<String> = None;
        if check["result"]["ok"] == false
            && let Some(first) = check["result"]["violations"]
                .as_array()
                .and_then(|v| v.first())
        {
            failure_reason = Some(format!(
                "invariant `{}` violated: {}",
                first["id"].as_str().unwrap_or("unknown"),
                first["detail"].as_str().unwrap_or("")
            ));
        }

        if failure_reason.is_none() && args.stall_limit > 0 {
            let hash_resp = call_cap(&mut engine, next_id(), "state.hash", json!({}), 16)
                .unwrap_or_else(|_| json!({}));
            if let Some(h) = hash_resp["result"]["state_hash"].as_str() {
                unique_hashes.insert(h.to_string());
                if h == last_hash {
                    stall_count += 1;
                    if stall_count >= args.stall_limit {
                        failure_reason = Some(format!(
                            "state stalled with identical hash `{h}` for {stall_count} consecutive frames"
                        ));
                    }
                } else {
                    last_hash = h.to_string();
                    stall_count = 0;
                }
            }
        }

        if let Some(reason) = failure_reason {
            let dump_path = args.out_incident.clone().unwrap_or_else(|| {
                format!(
                    "incidents/fuzz-seed-{}-step-{step}.purereplay.json",
                    args.seed
                )
            });
            let dump_resp = call_cap(
                &mut engine,
                next_id(),
                "replay.dump_incident",
                json!({
                    "path": dump_path,
                    "single_file": true,
                    "reason": reason,
                }),
                64,
            )
            .unwrap_or_else(|_| json!({}));
            let _ = call_cap(&mut engine, next_id(), "replay.stop", json!({}), 16);
            let report = json!({
                "ok": false,
                "seed": args.seed,
                "step": step,
                "reason": reason,
                "incident_path": dump_resp["result"]["path"],
                "keys_toggled": keys_toggled,
                "buttons_clicked": buttons_clicked,
                "unique_hashes": unique_hashes.len(),
            });
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                eprintln!(
                    "fuzz FAILED (seed={}, step={step}): {reason}\nincident: {}",
                    args.seed,
                    report["incident_path"].as_str().unwrap_or("<none>")
                );
            }
            return 1;
        }
    }

    let _ = call_cap(&mut engine, next_id(), "replay.stop", json!({}), 16);
    let report = json!({
        "ok": true,
        "seed": args.seed,
        "steps": args.steps,
        "keys_toggled": keys_toggled,
        "buttons_clicked": buttons_clicked,
        "unique_hashes": unique_hashes.len(),
    });
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!(
            "fuzz passed: seed={} steps={} unique_hashes={} keys={} ui_clicks={}",
            args.seed,
            args.steps,
            unique_hashes.len(),
            keys_toggled,
            buttons_clicked
        );
    }
    0
}
