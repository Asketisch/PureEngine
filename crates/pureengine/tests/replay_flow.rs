#![allow(clippy::result_large_err)]
//! End-to-end deterministic replay, arbitrary-step seek, divergence localization,
//! bounded flight recorder, and crash-truncated journal recovery integration tests (ADR-0009).

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use pure_spec::{
    EngineError, json,
    rpc::{Request, RequestId},
};
use pureengine::{
    ctx::EngineCtx,
    engine::{Engine, EngineConfig, Hosts},
    project::{Language, LoadedProject, Project},
    replay::{load_replay_from_path, pack_replay_dir, unpack_replay_bundle},
    script::{ScriptHost, ScriptInfo, ScriptStatus},
};
use serde_json::Value;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_project(max_checkpoint_slots: usize) -> LoadedProject {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("pure-replay-test-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let manifest = format!(
        r#"
[project]
name = "replay-flow-test"
entry = "scripts/main.lua"
dimension = "2d"

[scripts]
watch = false

[time]
fixed_delta = 0.016666666666666666

[limits]
max_checkpoint_slots = {max_checkpoint_slots}
max_checkpoint_bytes = 67108864
max_replay_journal_events = 5000
"#
    );
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(
        root.join("scripts/main.lua"),
        "-- replay flow test script\n",
    )
    .unwrap();
    std::fs::write(root.join("project.toml"), &manifest).unwrap();
    let config = Project::parse(&manifest).unwrap();
    LoadedProject { config, root }
}

fn req(id: i64, method: &str, params: Value) -> Request {
    Request {
        jsonrpc: "2.0".to_string(),
        id: Some(RequestId::Number(id)),
        method: method.to_string(),
        params: Some(params),
    }
}

/// Drive `engine.tick()` until a response with `id` is emitted, returning its parsed JSON.
fn send_and_wait(engine: &mut Engine, id: i64, method: &str, params: Value) -> Value {
    engine.push_request(req(id, method, params));
    for _ in 0..400 {
        engine.tick();
        let lines = engine.take_output();
        for line in lines {
            if let Ok(val) = serde_json::from_str::<Value>(&line)
                && val.get("id") == Some(&json!(id))
            {
                return val;
            }
        }
    }
    panic!("timed out waiting for RPC response id={id} method={method}");
}

/// Deterministic game script host simulating movement, UI boost clicks, PRNG draws,
/// managed `GameDataStore`, and closure state via `on_snapshot`/`restore`.
/// Optionally injects a subtle perturbation at `bug_step` to test divergence localization.
struct MiniGameHost {
    state: Arc<Mutex<MiniGameState>>,
    bug_step: Option<u64>,
}

#[derive(Default)]
struct MiniGameState {
    hero_id: Option<String>,
    btn_id: Option<String>,
    closure_ticks: u64,
    move_right: bool,
    boost: f64,
}

impl MiniGameHost {
    fn new(bug_step: Option<u64>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MiniGameState::default())),
            bug_step,
        }
    }
}

impl ScriptHost for MiniGameHost {
    fn language(&self) -> Language {
        Language::Lua
    }

    fn load(
        &mut self,
        _ctx: &mut EngineCtx,
        id: &str,
        _source: &str,
        _modules: &BTreeMap<String, String>,
    ) -> Result<ScriptInfo, EngineError> {
        Ok(ScriptInfo {
            id: id.to_string(),
            language: Language::Lua,
            status: ScriptStatus::Loaded,
            hooks: vec![
                "init".into(),
                "update".into(),
                "key_down".into(),
                "key_up".into(),
                "ui_click".into(),
                "restore".into(),
            ],
            load_ms: 0,
            error: None,
        })
    }

    fn unload(&mut self, _id: &str) -> bool {
        false
    }

    fn list(&self) -> Vec<ScriptInfo> {
        vec![ScriptInfo {
            id: "scripts/main.lua".into(),
            language: Language::Lua,
            status: ScriptStatus::Loaded,
            hooks: vec![
                "init".into(),
                "update".into(),
                "key_down".into(),
                "key_up".into(),
                "ui_click".into(),
                "restore".into(),
            ],
            load_ms: 0,
            error: None,
        }]
    }

    fn eval(
        &mut self,
        _ctx: &mut EngineCtx,
        _code: &str,
        _name: &str,
    ) -> Result<Value, EngineError> {
        Ok(Value::Null)
    }

    fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value) {
        match event {
            "init" => {
                let hero = ctx
                    .call(
                        "world.spawn",
                        json!({
                            "components": {
                                "Name": "hero",
                                "PureEntityKey": "player:hero",
                                "Transform": { "translation": [0.0, 0.0, 0.0] },
                            }
                        }),
                    )
                    .unwrap()["entity"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let btn = ctx
                    .call(
                        "ui.button",
                        json!({ "text": "Boost", "position": [10, 10], "size": [80, 30] }),
                    )
                    .unwrap()["entity"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let _ = ctx.call(
                    "world.set",
                    json!({ "entity": btn, "components": { "PureEntityKey": "ui:boost" } }),
                );
                let _ = ctx.call("data.rng_seed", json!({ "stream": "loot", "seed": 4242 }));
                let _ = ctx.call(
                    "data.set",
                    json!({ "namespace": "game", "key": "score", "value": 0 }),
                );
                let mut st = self.state.lock().unwrap();
                st.hero_id = Some(hero);
                st.btn_id = Some(btn);
                st.closure_ticks = 0;
                st.move_right = false;
                st.boost = 1.0;
            }
            "key_down" => {
                if payload.get("key").and_then(Value::as_str) == Some("KeyD") {
                    self.state.lock().unwrap().move_right = true;
                }
            }
            "key_up" => {
                if payload.get("key").and_then(Value::as_str) == Some("KeyD") {
                    self.state.lock().unwrap().move_right = false;
                }
            }
            "ui_click" => {
                let mut st = self.state.lock().unwrap();
                st.boost += 0.5;
            }
            "update" => {
                let dt = payload["dt"].as_f64().unwrap_or(0.0);
                let sim_step = ctx.session().sim_step;
                let (hero_id, move_right, boost, ticks) = {
                    let mut st = self.state.lock().unwrap();
                    st.closure_ticks += 1;
                    (
                        st.hero_id.clone(),
                        st.move_right,
                        st.boost,
                        st.closure_ticks,
                    )
                };
                let Some(hero_id) = hero_id else { return };
                let roll = ctx
                    .call(
                        "data.rng_next",
                        json!({ "stream": "loot", "kind": "range", "min": 1, "max": 5 }),
                    )
                    .unwrap()["value"]
                    .as_i64()
                    .unwrap_or(1);
                let cur_score = ctx
                    .call("data.get", json!({ "namespace": "game", "key": "score" }))
                    .unwrap()["value"]
                    .as_i64()
                    .unwrap_or(0);
                let _ = ctx.call(
                    "data.set",
                    json!({ "namespace": "game", "key": "score", "value": cur_score + roll }),
                );
                let cur = ctx
                    .call(
                        "world.get",
                        json!({ "entity": hero_id, "components": ["Transform"] }),
                    )
                    .unwrap();
                let t = cur["components"]["Transform"]["translation"]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| vec![json!(0.0), json!(0.0), json!(0.0)]);
                let mut x = t[0].as_f64().unwrap_or(0.0);
                let y = t[1].as_f64().unwrap_or(0.0);
                let speed = if move_right { 120.0 * boost } else { 10.0 };
                x += speed * dt;
                if self.bug_step == Some(sim_step) {
                    // Deliberate subtle regression bug for anti-false-green divergence test.
                    x += 0.25;
                }
                let _ = ctx.call(
                    "world.set",
                    json!({
                        "entity": hero_id,
                        "components": { "Transform": { "translation": [x, y, 0.0] } }
                    }),
                );
                let _ = ticks;
            }
            _ => {}
        }
    }

    fn emit_to(
        &mut self,
        _ctx: &mut EngineCtx,
        id: &str,
        event: &str,
        payload: Value,
    ) -> Result<(), EngineError> {
        if id == "scripts/main.lua" && event == "restore" {
            let mut st = self.state.lock().unwrap();
            if let Some(saved) = payload.get("state").and_then(Value::as_object) {
                st.closure_ticks = saved
                    .get("closure_ticks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                st.move_right = saved
                    .get("move_right")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                st.boost = saved.get("boost").and_then(Value::as_f64).unwrap_or(1.0);
                let map = payload.get("entity_map").and_then(Value::as_object);
                if let Some(old_hero) = saved.get("hero_id").and_then(Value::as_str) {
                    st.hero_id = Some(
                        map.and_then(|m| m.get(old_hero))
                            .and_then(Value::as_str)
                            .unwrap_or(old_hero)
                            .to_string(),
                    );
                }
                if let Some(old_btn) = saved.get("btn_id").and_then(Value::as_str) {
                    st.btn_id = Some(
                        map.and_then(|m| m.get(old_btn))
                            .and_then(Value::as_str)
                            .unwrap_or(old_btn)
                            .to_string(),
                    );
                }
            }
        }
        Ok(())
    }

    fn collect_snapshots(
        &mut self,
        _ctx: &mut EngineCtx,
    ) -> Result<BTreeMap<String, Value>, EngineError> {
        let st = self.state.lock().unwrap();
        let mut out = BTreeMap::new();
        out.insert(
            "scripts/main.lua".to_string(),
            json!({
                "hero_id": st.hero_id,
                "btn_id": st.btn_id,
                "closure_ticks": st.closure_ticks,
                "move_right": st.move_right,
                "boost": st.boost,
            }),
        );
        Ok(out)
    }
}

fn build_engine(project: &LoadedProject, bug_step: Option<u64>) -> Engine {
    let mut cfg = EngineConfig::no_render();
    cfg.apply_project(project);
    cfg.fixed_dt = Some(1.0 / 60.0);
    cfg.rpc = true;
    let mut hosts = Hosts::default();
    hosts.scripts.push(Box::new(MiniGameHost::new(bug_step)));
    let mut engine = Engine::build(cfg, hosts).expect("engine builds");
    engine.start_manual(true);
    engine
}

fn find_entity_by_key(engine: &mut Engine, id: i64, key: &str) -> String {
    let resp = send_and_wait(
        engine,
        id,
        "world.query",
        json!({ "with": ["PureEntityKey"], "components": ["PureEntityKey"] }),
    );
    resp["result"]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["components"]["PureEntityKey"] == json!(key))
        .expect("keyed entity exists")["entity"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn deterministic_120_step_record_cross_instance_replay_seek_and_pack_round_trip() {
    let project = temp_project(16);

    // ---- 1. Record 120 simulation steps with inputs, UI clicks, PRNG, and external world.set ----
    let (hash_step_73, hash_step_120) = {
        let mut eng_a = build_engine(&project, None);
        let hero = find_entity_by_key(&mut eng_a, 1, "player:hero");
        let btn = find_entity_by_key(&mut eng_a, 2, "ui:boost");

        let started = send_and_wait(
            &mut eng_a,
            3,
            "replay.start",
            json!({
                "replay_id": "golden120",
                "keyframe_interval": 30,
                "hash_every_frame": true,
            }),
        );
        assert!(started.get("error").is_none(), "{started}");

        // Step 1..10
        assert!(
            send_and_wait(&mut eng_a, 4, "app.step", json!({ "frames": 10 }))
                .get("error")
                .is_none()
        );
        // Hold KeyD during steps 11..40
        assert!(
            send_and_wait(
                &mut eng_a,
                5,
                "input.key",
                json!({ "key": "KeyD", "down": true })
            )
            .get("error")
            .is_none()
        );
        assert!(
            send_and_wait(&mut eng_a, 6, "app.step", json!({ "frames": 30 }))
                .get("error")
                .is_none()
        );
        assert!(
            send_and_wait(
                &mut eng_a,
                7,
                "input.key",
                json!({ "key": "KeyD", "down": false })
            )
            .get("error")
            .is_none()
        );
        // Step 41..55, click UI boost button
        assert!(
            send_and_wait(&mut eng_a, 8, "app.step", json!({ "frames": 15 }))
                .get("error")
                .is_none()
        );
        assert!(
            send_and_wait(&mut eng_a, 9, "ui.click", json!({ "entity": btn }))
                .get("error")
                .is_none()
        );
        // Step 56..70, external world.set nudging Y
        assert!(
            send_and_wait(&mut eng_a, 10, "app.step", json!({ "frames": 15 }))
                .get("error")
                .is_none()
        );
        let cur = send_and_wait(
            &mut eng_a,
            11,
            "world.get",
            json!({ "entity": hero, "components": ["Transform"] }),
        );
        let cur_x = cur["result"]["components"]["Transform"]["translation"][0]
            .as_f64()
            .unwrap();
        assert!(
            send_and_wait(
                &mut eng_a,
                12,
                "world.set",
                json!({
                    "entity": hero,
                    "components": { "Transform": { "translation": [cur_x, 42.5, 0.0] } }
                }),
            )
            .get("error")
            .is_none()
        );
        // Step 71..73 and capture step-73 ground truth hash
        assert!(
            send_and_wait(&mut eng_a, 13, "app.step", json!({ "frames": 3 }))
                .get("error")
                .is_none()
        );
        let h73_resp = send_and_wait(&mut eng_a, 14, "state.hash", json!({}));
        assert_eq!(h73_resp["result"]["sim_step"], json!(73));
        let h73 = h73_resp["result"]["state_hash"]
            .as_str()
            .unwrap()
            .to_string();

        // Step 74..120
        assert!(
            send_and_wait(
                &mut eng_a,
                15,
                "input.key",
                json!({ "key": "KeyD", "down": true })
            )
            .get("error")
            .is_none()
        );
        assert!(
            send_and_wait(&mut eng_a, 16, "app.step", json!({ "frames": 47 }))
                .get("error")
                .is_none()
        );
        let h120_resp = send_and_wait(&mut eng_a, 17, "state.hash", json!({}));
        assert_eq!(h120_resp["result"]["sim_step"], json!(120));
        let h120 = h120_resp["result"]["state_hash"]
            .as_str()
            .unwrap()
            .to_string();

        let stopped = send_and_wait(&mut eng_a, 18, "replay.stop", json!({}));
        assert!(stopped.get("error").is_none(), "{stopped}");
        assert_eq!(stopped["result"]["final_step"], json!(120));
        assert!(stopped["result"]["keyframes"].as_u64().unwrap() >= 5);
        (h73, h120)
    };

    // ---- 2. Brand-new Engine B: load directory bundle, full replay, and arbitrary-step seeks ----
    {
        let mut eng_b = build_engine(&project, None);
        let loaded = send_and_wait(&mut eng_b, 1, "replay.load", json!({ "path": "golden120" }));
        assert!(loaded.get("error").is_none(), "{loaded}");
        assert_eq!(loaded["result"]["final_step"], json!(120));
        assert_eq!(loaded["result"]["truncated_tail"], json!(false));

        let played = send_and_wait(
            &mut eng_b,
            2,
            "replay.play",
            json!({ "verify_hashes": true, "pause_on_divergence": true }),
        );
        assert!(played.get("error").is_none(), "{played}");
        assert_eq!(played["result"]["status"], json!("completed"), "{played}");
        assert_eq!(played["result"]["diverged"], json!(false), "{played}");
        assert_eq!(played["result"]["sim_step"], json!(120));
        assert_eq!(played["result"]["state_hash"], json!(hash_step_120));
        assert!(played["result"]["verified_keyframes"].as_u64().unwrap() >= 120);

        // Arbitrary mid-interval seek backwards to step 73!
        let seek73 = send_and_wait(
            &mut eng_b,
            3,
            "replay.seek",
            json!({ "sim_step": 73, "verify_hashes": true }),
        );
        assert!(seek73.get("error").is_none(), "{seek73}");
        assert_eq!(seek73["result"]["status"], json!("completed"), "{seek73}");
        assert_eq!(seek73["result"]["sim_step"], json!(73));
        assert_eq!(seek73["result"]["state_hash"], json!(hash_step_73));

        // Exact keyframe seek backwards to step 30!
        let seek30 = send_and_wait(
            &mut eng_b,
            4,
            "replay.seek",
            json!({ "sim_step": 30, "verify_hashes": true }),
        );
        assert!(seek30.get("error").is_none(), "{seek30}");
        assert_eq!(seek30["result"]["sim_step"], json!(30));
        assert_eq!(seek30["result"]["diverged"], json!(false));
    }

    // ---- 3. Pack -> single-file .purereplay.json -> Engine C replay -> Unpack -> Tamper check ----
    let dir = project.root.join(".pure/replays/golden120");
    let packed_file = project.root.join(".pure/replays/golden120.purereplay.json");
    let bundle = pack_replay_dir(&dir, &packed_file).expect("pack");
    assert!(bundle.verify_integrity());

    {
        let mut eng_c = build_engine(&project, None);
        let loaded = send_and_wait(
            &mut eng_c,
            1,
            "replay.load",
            json!({ "path": "golden120.purereplay.json" }),
        );
        assert!(loaded.get("error").is_none(), "{loaded}");
        let played = send_and_wait(
            &mut eng_c,
            2,
            "replay.play",
            json!({ "verify_hashes": true }),
        );
        assert_eq!(played["result"]["diverged"], json!(false), "{played}");
        assert_eq!(played["result"]["state_hash"], json!(hash_step_120));
    }

    // Unpack back to directory and verify reloadable
    let unpacked = project.root.join(".pure/replays/unpacked_golden");
    unpack_replay_bundle(&packed_file, &unpacked).expect("unpack");
    let reloaded = load_replay_from_path(&unpacked, Some(&project)).expect("load unpacked");
    assert_eq!(reloaded.manifest.final_step, 120);

    // Anti-false-green: tampering with single-file bundle fails SHA-256 verification
    let tampered_path = project.root.join(".pure/replays/tampered.purereplay.json");
    let text = std::fs::read_to_string(&packed_file)
        .unwrap()
        .replace("\"golden120\"", "\"tampered_id\"");
    std::fs::write(&tampered_path, text).unwrap();
    assert!(load_replay_from_path(&tampered_path, None).is_err());

    let _ = std::fs::remove_dir_all(&project.root);
}

#[test]
fn anti_false_green_divergence_localization_pinpoints_step_and_field() {
    let project = temp_project(16);

    // Record 40 clean frames with keyframe at 20 and per-frame hashing.
    {
        let mut eng = build_engine(&project, None);
        assert!(
            send_and_wait(
                &mut eng,
                1,
                "replay.start",
                json!({ "replay_id": "clean40", "keyframe_interval": 20, "hash_every_frame": true }),
            )
            .get("error")
            .is_none()
        );
        assert!(
            send_and_wait(&mut eng, 2, "app.step", json!({ "frames": 40 }))
                .get("error")
                .is_none()
        );
        assert!(
            send_and_wait(&mut eng, 3, "replay.stop", json!({}))
                .get("error")
                .is_none()
        );
    }

    // Replay with deliberate bug injected at sim_step = 20 (which is also a keyframe so we get full StateDiff!).
    {
        let mut buggy = build_engine(&project, Some(20));
        assert!(
            send_and_wait(&mut buggy, 1, "replay.load", json!({ "path": "clean40" }))
                .get("error")
                .is_none()
        );
        let played = send_and_wait(
            &mut buggy,
            2,
            "replay.play",
            json!({ "verify_hashes": true, "pause_on_divergence": true }),
        );
        assert!(played.get("error").is_none(), "{played}");
        assert_eq!(played["result"]["status"], json!("diverged"), "{played}");
        assert_eq!(played["result"]["diverged"], json!(true));
        let div = &played["result"]["divergence"];
        assert_eq!(
            div["step"],
            json!(20),
            "must pinpoint exact bug step 20: {div}"
        );
        let diff = &div["diff"];
        assert_eq!(diff["equal"], json!(false), "{diff}");
        assert!(
            diff["diverged_domains"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "ecs"),
            "expected ecs divergence: {diff}"
        );
        assert!(
            diff["changes"].as_array().unwrap().iter().any(|c| c["path"]
                .as_str()
                .unwrap_or("")
                .contains("key:player:hero")
                && c["path"].as_str().unwrap_or("").contains("translation[0]")),
            "expected Transform.translation[0] diff on player:hero: {diff}"
        );
    }

    let _ = std::fs::remove_dir_all(&project.root);
}

#[test]
fn flight_recorder_enforces_memory_caps_and_dumps_reproducible_incident() {
    let project = temp_project(3); // Strict 3-slot cap!

    let (final_hash, incident_rel) = {
        let mut eng = build_engine(&project, None);
        let armed = send_and_wait(
            &mut eng,
            1,
            "replay.arm_recorder",
            json!({ "enabled": true, "keyframe_interval": 20, "hash_every_frame": false }),
        );
        assert!(armed.get("error").is_none(), "{armed}");

        assert!(
            send_and_wait(
                &mut eng,
                2,
                "input.key",
                json!({ "key": "KeyD", "down": true })
            )
            .get("error")
            .is_none()
        );
        assert!(
            send_and_wait(&mut eng, 3, "app.step", json!({ "frames": 100 }))
                .get("error")
                .is_none()
        );

        let cps = send_and_wait(&mut eng, 4, "state.checkpoints", json!({}));
        let slots_used = cps["result"]["stats"]["slots_used"].as_u64().unwrap();
        let evicted = cps["result"]["stats"]["evicted_count"].as_u64().unwrap();
        assert!(slots_used <= 3, "ring exceeded 3-slot cap: {cps}");
        assert!(
            evicted >= 2,
            "expected rolling eviction over 100 frames: {cps}"
        );

        let h_final = send_and_wait(&mut eng, 5, "state.hash", json!({}))["result"]["state_hash"]
            .as_str()
            .unwrap()
            .to_string();

        let rel = "incidents/flight_bug.purereplay.json".to_string();
        let dumped = send_and_wait(
            &mut eng,
            6,
            "replay.dump_incident",
            json!({ "path": rel, "single_file": true, "reason": "flight_stress_check" }),
        );
        assert!(dumped.get("error").is_none(), "{dumped}");
        assert_eq!(dumped["result"]["final_step"], json!(100));
        assert!(
            dumped["result"]["initial_step"].as_u64().unwrap() > 0,
            "evicted rolling window should start after step 0: {dumped}"
        );
        (h_final, rel)
    };

    // Replay the dumped rolling-window incident bundle in a fresh engine!
    {
        let loaded_direct = load_replay_from_path(
            &project.root.join(".pure/replays").join(&incident_rel),
            None,
        )
        .expect("load incident bundle");
        assert_eq!(
            loaded_direct
                .diagnostics
                .as_ref()
                .and_then(|d| d.reason.as_deref()),
            Some("flight_stress_check")
        );

        let mut eng2 = build_engine(&project, None);
        assert!(
            send_and_wait(&mut eng2, 1, "replay.load", json!({ "path": incident_rel }))
                .get("error")
                .is_none()
        );
        let played = send_and_wait(
            &mut eng2,
            2,
            "replay.play",
            json!({ "verify_hashes": true }),
        );
        assert_eq!(played["result"]["status"], json!("completed"), "{played}");
        assert_eq!(played["result"]["diverged"], json!(false), "{played}");
        assert_eq!(played["result"]["sim_step"], json!(100));
        assert_eq!(played["result"]["state_hash"], json!(final_hash));
    }

    let _ = std::fs::remove_dir_all(&project.root);
}

#[test]
fn truncated_journal_tail_recovers_and_bypass_cancel_work_during_playback() {
    let project = temp_project(16);

    {
        let mut eng = build_engine(&project, None);
        assert!(
            send_and_wait(
                &mut eng,
                1,
                "replay.start",
                json!({ "replay_id": "trunc", "keyframe_interval": 10 }),
            )
            .get("error")
            .is_none()
        );
        assert!(
            send_and_wait(&mut eng, 2, "app.step", json!({ "frames": 25 }))
                .get("error")
                .is_none()
        );
        assert!(
            send_and_wait(&mut eng, 3, "replay.stop", json!({}))
                .get("error")
                .is_none()
        );
    }

    // Simulate power-loss truncation at the tail of journal.jsonl.
    let journal_path: PathBuf = project.root.join(".pure/replays/trunc/journal.jsonl");
    let mut text = std::fs::read_to_string(&journal_path).unwrap();
    text.push_str("{\"frame\":999,\"sim_st");
    std::fs::write(&journal_path, text).unwrap();

    // Load and verify truncated_tail == true, then test Phase-1 bypass & operation.cancel mid-playback!
    let (tx, rx) = std::sync::mpsc::channel();
    let mut cfg = EngineConfig::no_render();
    cfg.apply_project(&project);
    cfg.fixed_dt = Some(1.0 / 60.0);
    cfg.rpc = true;
    let mut hosts = Hosts {
        rpc_in: Some(pureengine::ctx::RpcIn::new(rx)),
        ..Default::default()
    };
    hosts.scripts.push(Box::new(MiniGameHost::new(None)));
    let mut eng = Engine::build(cfg, hosts).unwrap();
    eng.start_manual(true);

    tx.send(req(1, "replay.load", json!({ "path": "trunc" })))
        .unwrap();
    eng.tick();
    let load_resp: Value = eng
        .take_output()
        .into_iter()
        .map(|l| serde_json::from_str(&l).unwrap())
        .find(|v: &Value| v["id"] == 1)
        .unwrap();
    assert_eq!(
        load_resp["result"]["truncated_tail"],
        json!(true),
        "{load_resp}"
    );

    tx.send(req(2, "replay.play", json!({ "verify_hashes": true })))
        .unwrap();
    eng.tick(); // Accepts Pending::Replay
    eng.tick(); // Executes 1 frame of playback

    // Send Phase-1 control bypass queries + cancel mid-flight!
    tx.send(req(3, "replay.status", json!({}))).unwrap();
    tx.send(req(4, "state.hash", json!({}))).unwrap();
    tx.send(req(5, "operation.cancel", json!({}))).unwrap();
    eng.tick();

    let responses: Vec<Value> = eng
        .take_output()
        .into_iter()
        .map(|l| serde_json::from_str(&l).unwrap())
        .collect();
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 3 && r["result"]["mode"] == "playing"),
        "replay.status must bypass while playing: {responses:?}"
    );
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 4 && r["result"]["state_hash"].is_string()),
        "state.hash must bypass while playing: {responses:?}"
    );
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 5 && r["result"]["status"] == "cancelled"),
        "operation.cancel must cancel active playback: {responses:?}"
    );

    let _ = std::fs::remove_dir_all(&project.root);
}
