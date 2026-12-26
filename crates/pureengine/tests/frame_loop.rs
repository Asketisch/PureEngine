// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
//! Real-engine frame loop tests.
//!
//! `no_render` runs anywhere (no GPU). Headless tests need a GPU and are ignored
//! by default; run them with `--ignored` on a machine with a display/GPU.

use pure_spec::{json, rpc::Request};
use pureengine::{
    engine::{Engine, EngineConfig, Hosts},
    project::LoadedProject,
};

fn project() -> LoadedProject {
    let text = r#"
[project]
name = "frame-loop-test"
entry = "scripts/main.lua"
dimension = "2d"

[window]
width = 128
height = 96

[scripts]
watch = false

[time]
fixed_delta = 0.016666666666666666
"#;
    pureengine::project::Project::parse(text)
        .map(|config| LoadedProject {
            config,
            root: std::env::temp_dir(),
        })
        .expect("manifest parses")
}

fn request(id: i64, method: &str, params: serde_json::Value) -> Request {
    Request {
        jsonrpc: "2.0".to_string(),
        id: Some(pure_spec::rpc::RequestId::Number(id)),
        method: method.to_string(),
        params: Some(params),
    }
}

#[test]
fn no_render_pause_step_screenshot_and_query_round_trip() {
    let mut config = EngineConfig::no_render();
    config.apply_project(&project());
    config.frames = Some(6);
    config.fixed_dt = Some(1.0 / 60.0);
    config.rpc = true;
    let mut engine = Engine::build(config, Hosts::default()).expect("engine builds");

    engine.push_request(request(1, "app.pause", json!({})));
    engine.push_request(request(2, "app.step", json!({ "frames": 2 })));
    engine.push_request(request(
        3,
        "world.spawn",
        json!({ "components": { "Name": "hero" } }),
    ));
    engine.push_request(request(
        4,
        "world.query",
        json!({ "with": ["Name"], "components": ["Name"] }),
    ));
    let shot_name = format!("frame-loop-schematic-{}.png", std::process::id());
    engine.push_request(request(
        5,
        "app.screenshot",
        json!({ "path": shot_name, "mode": "schematic" }),
    ));
    engine.push_request(request(
        6,
        "app.screenshot",
        json!({ "path": "should-fail-gpu.png", "mode": "gpu" }),
    ));

    let code = engine.run();
    assert_eq!(code, 0, "engine exits cleanly at frame limit");

    let output: Vec<String> = engine.take_output();
    assert!(!output.is_empty(), "expected RPC responses");
    assert!(
        output.iter().any(|l| l.contains("\"id\":1")),
        "pause response present: {output:?}"
    );
    assert!(
        output.iter().any(|l| l.contains("\"id\":2")),
        "step response present: {output:?}"
    );
    assert!(
        output
            .iter()
            .any(|l| l.contains("\"id\":5") && l.contains("\"render_mode\":\"schematic\"")),
        "schematic screenshot response present: {output:?}"
    );
    assert!(
        output
            .iter()
            .any(|l| l.contains("\"id\":6") && l.contains("UNSUPPORTED")),
        "gpu screenshot must fail with UNSUPPORTED in no_render: {output:?}"
    );
    assert!(
        output.iter().any(|l| l.contains("hero")),
        "spawn/query evidence present: {output:?}"
    );
    let _ = std::fs::remove_file(
        std::env::temp_dir()
            .join(".pure")
            .join("screenshots")
            .join(shot_name),
    );
}

#[test]
fn no_render_runs_fixed_frames_and_reports() {
    let mut config = EngineConfig::no_render();
    config.frames = Some(3);
    config.fixed_dt = Some(1.0 / 60.0);
    let mut engine = Engine::build(config, Hosts::default()).expect("engine builds");
    engine.push_request(request(1, "system.ping", json!({})));
    assert_eq!(engine.run(), 0);
    let report = engine.take_report().expect("session report captured");
    assert_eq!(report.frame, 3);
    let out = engine.take_output();
    assert!(
        out.iter()
            .any(|l| l.contains("\"id\":1") && l.contains("\"pong\":true")),
        "{out:?}"
    );
}

#[test]
fn step_response_contains_final_elapsed_time() {
    let mut config = EngineConfig::no_render();
    config.frames = Some(8);
    config.rpc = true;
    let mut engine = Engine::build(config, Hosts::default()).unwrap();
    engine.push_request(request(1, "app.pause", json!({})));
    engine.push_request(request(2, "app.step", json!({"frames":3,"dt":0.05})));
    assert_eq!(engine.run(), 0);
    let response = engine
        .take_output()
        .into_iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(&line).unwrap())
        .find(|r| r["id"] == 2)
        .unwrap();
    let elapsed = response["result"]["elapsed_secs"].as_f64().unwrap();
    assert!((elapsed - 0.15).abs() < 1e-6, "{response}");
}

#[test]
fn unsupported_exit_screenshot_is_a_failure() {
    let mut config = EngineConfig::no_render();
    config.frames = Some(3);
    config.screenshot_at_exit = Some(std::env::temp_dir().join("pure-no-render-shot.png"));
    let mut engine = Engine::build(config, Hosts::default()).unwrap();
    assert_ne!(
        engine.run(),
        0,
        "an unsupported screenshot must fail the run"
    );
}

#[test]
fn relative_project_asset_root_is_absolute() {
    let mut config = EngineConfig::no_render();
    let mut project = project();
    project.root = std::path::PathBuf::from("relative-game");
    config.apply_project(&project);
    assert!(
        config.asset_root().is_absolute(),
        "{:?}",
        config.asset_root()
    );
}

#[test]
fn invalid_project_time_returns_error_instead_of_panicking() {
    for (field, value) in [
        ("fixed", 0.0),
        ("fixed", 1e-30),
        ("max", -1.0),
        ("max", 1e300),
        ("scale", f64::MAX),
    ] {
        let mut project = project();
        match field {
            "fixed" => project.config.time.fixed_delta = value,
            "max" => project.config.time.max_delta = value,
            _ => project.config.time.time_scale = value,
        }
        let mut config = EngineConfig::no_render();
        config.apply_project(&project);
        assert!(
            Engine::build(config, Hosts::default()).is_err(),
            "{field}={value}"
        );
    }
    let mut config = EngineConfig::no_render();
    config.fixed_dt = Some(-1.0);
    assert!(Engine::build(config, Hosts::default()).is_err());
}

#[test]
#[ignore = "needs a GPU: run with --ignored on a GPU machine"]
fn headless_renders_2d_and_screenshots() {
    let dir = std::env::temp_dir().join("pureengine-headless-2d");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shot = dir.join("shot2d.png");

    let mut config = EngineConfig::headless();
    config.width = 128;
    config.height = 96;
    config.frames = Some(30);
    config.rpc = true;
    config.screenshot_at_exit = Some(shot.clone());
    let mut engine = Engine::build(config, Hosts::default()).expect("engine builds");
    engine.push_request(request(
        1,
        "world.spawn",
        json!({ "components": { "Camera2d": {}, "Transform": { "translation": [0, 0, 999] } } }),
    ));
    engine.push_request(request(
        2,
        "world.spawn",
        json!({ "components": { "Transform": { "translation": [0, 0, 0] }, "Sprite": { "color": "#ff0000", "custom_size": [64, 64] } } }),
    ));
    assert_eq!(engine.run(), 0);
    assert!(
        shot.exists(),
        "exit screenshot written to {}",
        shot.display()
    );
    let meta = std::fs::metadata(&shot).unwrap();
    assert!(meta.len() > 0, "screenshot non-empty");
    assert_screenshot_dominant_color(&shot, [255, 0, 0], 16, "2d red sprite at center");
}

#[test]
#[ignore = "needs a GPU: run with --ignored on a GPU machine"]
fn headless_renders_3d_and_screenshots() {
    let dir = std::env::temp_dir().join("pureengine-headless-3d");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shot = dir.join("shot3d.png");

    let mut config = EngineConfig::headless();
    config.width = 128;
    config.height = 96;
    config.frames = Some(30);
    config.rpc = true;
    config.screenshot_at_exit = Some(shot.clone());
    let mut engine = Engine::build(config, Hosts::default()).expect("engine builds");
    engine.push_request(request(1, "asset.create_mesh", json!({ "shape": "cube" })));
    engine.push_request(request(
        2,
        "asset.create_material_3d",
        json!({ "base_color": "#4488ff" }),
    ));
    engine.push_request(request(
        3,
        "world.spawn",
        // Camera at (0,2,5) pitched down toward the origin: euler_deg.x rotates the
        // -Z forward vector downward (negative X rotation pitches down in Bevy RH coords;
        // verified by the pixel assertion below — a wrong sign leaves an empty frame).
        json!({ "components": { "Camera3d": {}, "Transform": { "translation": [0, 2, 5], "rotation": { "euler_deg": [-21.8, 0, 0] } } } }),
    ));
    engine.push_request(request(
        4,
        "world.spawn",
        json!({ "components": { "Mesh3d": "runtime:mesh/1", "MeshMaterial3d<StandardMaterial>": "runtime:material/1", "Transform": { "translation": [0, 0, 0] } } }),
    ));
    engine.push_request(request(
        5,
        "render.set_ambient",
        json!({ "color": "#ffffff", "brightness": 300.0 }),
    ));
    engine.push_request(request(
        6,
        "world.spawn",
        json!({ "components": { "DirectionalLight": { "illuminance": 10000.0 }, "Transform": { "translation": [0, 10, 5], "rotation": { "euler_deg": [-60, 0, 0] } } } }),
    ));
    assert_eq!(engine.run(), 0);
    assert!(
        shot.exists(),
        "exit screenshot written to {}",
        shot.display()
    );
    // Cube material is #4488ff; under the test lighting its faces render around
    // (102,155,236) (measured). The cube only covers ~5% of the 128x96 frame, so assert
    // a blue-dominant pixel cluster exists near the centre instead of a centre mean
    // (which background would swamp). The 2D case covers the centre window, so it
    // keeps the stricter mean-colour assertion.
    assert_blue_cube_present(&shot, "3d blue cube near center");
}

/// Decode the PNG and assert the centre region's mean colour is close to `expected`
/// (per-channel mean absolute error bound).
///
/// This is the pixel-level guard for M1's "headless renders the scene" claim: an
/// all-background frame would fail here even though the file exists and is non-empty.
fn assert_screenshot_dominant_color(
    path: &std::path::Path,
    expected: [i32; 3],
    tolerance: i32,
    what: &str,
) {
    let img =
        image::open(path).unwrap_or_else(|e| panic!("decode screenshot {}: {e}", path.display()));
    let (w, h) = (img.width(), img.height());
    assert!(w >= 16 && h >= 16, "screenshot too small: {w}x{h}");
    let rgba = img.to_rgba8();
    // Centre window: middle 25% in each axis.
    let (x0, x1) = (w / 4, w * 3 / 4);
    let (y0, y1) = (h / 4, h * 3 / 4);
    let (mut sr, mut sg, mut sb, mut n) = (0i64, 0i64, 0i64, 0i64);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = rgba.get_pixel(x, y).0;
            sr += p[0] as i64;
            sg += p[1] as i64;
            sb += p[2] as i64;
            n += 1;
        }
    }
    assert!(n > 0);
    let mean = [(sr / n) as i32, (sg / n) as i32, (sb / n) as i32];
    for (m, e) in mean.iter().zip(expected.iter()) {
        assert!(
            (m - e).abs() <= tolerance,
            "{what}: centre mean {mean:?} not within ±{tolerance} of expected {expected:?} (screenshot {})",
            path.display()
        );
    }
}

/// Assert a blue-dominant cluster (the #4488ff cube) exists near the frame centre.
fn assert_blue_cube_present(path: &std::path::Path, what: &str) {
    let img =
        image::open(path).unwrap_or_else(|e| panic!("decode screenshot {}: {e}", path.display()));
    let rgba = img.to_rgba8();
    let (w, h) = (img.width(), img.height());
    let (mut count, mut sr, mut sg, mut sb) = (0i64, 0i64, 0i64, 0i64);
    for y in h / 4..h * 3 / 4 {
        for x in w / 4..w * 3 / 4 {
            let p = rgba.get_pixel(x, y).0;
            // Blue-dominant and clearly not the grey background (43,44,47).
            if p[2] as i32 > p[0] as i32 + 40 && p[2] > 150 {
                count += 1;
                sr += p[0] as i64;
                sg += p[1] as i64;
                sb += p[2] as i64;
            }
        }
    }
    assert!(
        count >= 100,
        "{what}: only {count} blue-dominant centre pixels in {}",
        path.display()
    );
    let mean = [
        (sr / count) as i32,
        (sg / count) as i32,
        (sb / count) as i32,
    ];
    // Measured face colour under this test's lighting is ~(102,155,236); require the
    // blue channel to dominate strongly rather than an exact RGB match.
    assert!(
        mean[2] > mean[0] + 60 && mean[1] > mean[0] + 20,
        "{what}: blue-cluster mean {mean:?} is not blue-dominant"
    );
}

#[test]
fn same_frame_input_event_and_global_transform_propagation() {
    use std::sync::{Arc, Mutex};
    struct EventRecorder(Arc<Mutex<Vec<(String, serde_json::Value)>>>);
    impl pureengine::script::ScriptHost for EventRecorder {
        fn language(&self) -> pureengine::project::Language {
            pureengine::project::Language::Lua
        }
        fn load(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _id: &str,
            _source: &str,
            _modules: &std::collections::BTreeMap<String, String>,
        ) -> Result<pureengine::script::ScriptInfo, pure_spec::EngineError> {
            Err(pure_spec::EngineError::unsupported("unused"))
        }
        fn unload(&mut self, _id: &str) -> bool {
            false
        }
        fn list(&self) -> Vec<pureengine::script::ScriptInfo> {
            vec![pureengine::script::ScriptInfo {
                id: "scripts/rec.lua".into(),
                language: pureengine::project::Language::Lua,
                status: pureengine::script::ScriptStatus::Loaded,
                hooks: vec!["key_down".into()],
                load_ms: 0,
                error: None,
            }]
        }
        fn eval(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _code: &str,
            _name: &str,
        ) -> Result<serde_json::Value, pure_spec::EngineError> {
            Ok(serde_json::Value::Null)
        }
        fn emit(
            &mut self,
            ctx: &mut pureengine::ctx::EngineCtx,
            event: &str,
            payload: serde_json::Value,
        ) {
            if event == "key_down" {
                let mut entry = payload;
                entry["__frame"] = json!(ctx.frame());
                self.0.lock().unwrap().push((event.to_string(), entry));
            }
        }
        fn emit_to(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _id: &str,
            _event: &str,
            _payload: serde_json::Value,
        ) -> Result<(), pure_spec::EngineError> {
            Ok(())
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut config = EngineConfig::no_render();
    config.fixed_dt = Some(1.0 / 60.0);
    config.rpc = true;
    let mut hosts = Hosts::default();
    hosts.scripts.push(Box::new(EventRecorder(seen.clone())));
    let mut engine = Engine::build(config, hosts).unwrap();
    engine.start_manual(false);

    // Frame 2: inject KeyW in Phase 1 and verify key_down fires in the SAME frame (Phase 3),
    // and spawn parent + child whose GlobalTransform propagates in Phase 5.
    engine.push_request(request(
        1,
        "input.key",
        json!({ "key": "KeyW", "down": true }),
    ));
    engine.push_request(request(
        2,
        "world.spawn",
        json!({ "components": { "Name": "parent", "Transform": { "translation": [10.0, 0.0, 0.0] } } }),
    ));
    engine.tick();

    let events = seen.lock().unwrap().clone();
    let out: Vec<serde_json::Value> = engine
        .take_output()
        .into_iter()
        .map(|l| serde_json::from_str(&l).unwrap())
        .collect();
    assert!(
        out.iter().any(|r| r["id"] == 1 && r.get("error").is_none()),
        "input.key must succeed: {out:?}"
    );
    assert!(
        events
            .iter()
            .any(|(name, p)| name == "key_down" && p["key"] == "KeyW" && p["__frame"] == 2),
        "expected same-frame key_down on frame 2, got: {events:?}"
    );
    let parent_id = out.iter().find(|r| r["id"] == 2).unwrap()["result"]["entity"]
        .as_str()
        .unwrap()
        .to_string();

    engine.push_request(request(
        3,
        "world.spawn",
        json!({
            "parent": parent_id,
            "components": { "Name": "child", "Transform": { "translation": [3.0, 0.0, 0.0] } }
        }),
    ));
    engine.tick();

    let child_id = engine
        .take_output()
        .into_iter()
        .map(|l| serde_json::from_str::<serde_json::Value>(&l).unwrap())
        .find(|r| r["id"] == 3)
        .unwrap()["result"]["entity"]
        .as_str()
        .unwrap()
        .to_string();
    let child_ent = pureengine::entity_id::resolve(engine.app.world(), &json!(child_id)).unwrap();
    let gt = engine
        .app
        .world()
        .get::<bevy::prelude::GlobalTransform>(child_ent)
        .expect("GlobalTransform propagated in Phase 5");
    assert!(
        (gt.translation().x - 13.0).abs() < 1e-4,
        "expected propagated x=13.0, got {}",
        gt.translation().x
    );
}

#[test]
fn hundred_step_determinism_matches_canonical_world_snapshot() {
    use std::sync::{Arc, Mutex};
    struct StepHost(Arc<Mutex<f32>>);
    impl pureengine::script::ScriptHost for StepHost {
        fn language(&self) -> pureengine::project::Language {
            pureengine::project::Language::Lua
        }
        fn load(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _id: &str,
            _source: &str,
            _modules: &std::collections::BTreeMap<String, String>,
        ) -> Result<pureengine::script::ScriptInfo, pure_spec::EngineError> {
            Err(pure_spec::EngineError::unsupported("unused"))
        }
        fn unload(&mut self, _id: &str) -> bool {
            false
        }
        fn list(&self) -> Vec<pureengine::script::ScriptInfo> {
            vec![]
        }
        fn eval(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _code: &str,
            _name: &str,
        ) -> Result<serde_json::Value, pure_spec::EngineError> {
            Ok(serde_json::Value::Null)
        }
        fn emit(
            &mut self,
            ctx: &mut pureengine::ctx::EngineCtx,
            event: &str,
            payload: serde_json::Value,
        ) {
            if event == "update" {
                let dt = payload["dt"].as_f64().unwrap() as f32;
                let mut x = self.0.lock().unwrap();
                *x += dt * 10.0;
                let _ = ctx.call(
                    "world.set",
                    json!({
                        "entity": "0v0",
                        "components": { "Transform": { "translation": [*x, 0.0, 0.0] } }
                    }),
                );
            }
        }
        fn emit_to(
            &mut self,
            _ctx: &mut pureengine::ctx::EngineCtx,
            _id: &str,
            _event: &str,
            _payload: serde_json::Value,
        ) -> Result<(), pure_spec::EngineError> {
            Ok(())
        }
    }

    fn run_once() -> serde_json::Value {
        let mut config = EngineConfig::no_render();
        config.fixed_dt = Some(1.0 / 60.0);
        config.rpc = true;
        let mut hosts = Hosts::default();
        hosts
            .scripts
            .push(Box::new(StepHost(Arc::new(Mutex::new(0.0)))));
        let mut engine = Engine::build(config, hosts).unwrap();
        engine.start_manual(true);
        engine.push_request(request(
            1,
            "world.spawn",
            json!({ "components": { "Name": "runner", "Transform": {} } }),
        ));
        engine.push_request(request(
            2,
            "app.step",
            json!({ "frames": 100, "dt": 1.0 / 60.0 }),
        ));
        for _ in 0..103 {
            engine.tick();
        }
        engine.push_request(request(3, "scene.snapshot", json!({})));
        engine.tick();
        let out: Vec<serde_json::Value> = engine
            .take_output()
            .into_iter()
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect();
        out.into_iter()
            .find(|r| r["id"] == 3)
            .expect("snapshot response")["result"]
            .clone()
    }

    assert_eq!(run_once(), run_once());
}

#[test]
fn read_only_bypass_responds_while_step_pending_and_cancel_reports_counters() {
    let mut config = EngineConfig::no_render();
    config.rpc = true;
    let (tx, rx) = std::sync::mpsc::channel();
    let hosts = Hosts {
        rpc_in: Some(pureengine::ctx::RpcIn::new(rx)),
        ..Default::default()
    };
    let mut engine = Engine::build(config, hosts).unwrap();
    engine.start_manual(true);

    tx.send(request(1, "app.step", json!({ "frames": 10, "dt": 0.016 })))
        .unwrap();
    engine.tick();

    // Send read-only bypass requests + operation.status + operation.cancel while step is still pending.
    tx.send(request(2, "ping", json!({}))).unwrap();
    tx.send(request(3, "app.info", json!({}))).unwrap();
    tx.send(request(4, "operation.status", json!({}))).unwrap();
    tx.send(request(5, "operation.cancel", json!({}))).unwrap();
    engine.tick();

    let responses: Vec<serde_json::Value> = engine
        .take_output()
        .into_iter()
        .map(|l| serde_json::from_str(&l).unwrap())
        .collect();
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 2 && r["result"]["pong"] == true),
        "ping bypassed while pending: {responses:?}"
    );
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 3 && r["result"]["world_tainted"] == false),
        "app.info bypassed while pending: {responses:?}"
    );
    assert!(
        responses
            .iter()
            .any(|r| r["id"] == 4 && r["result"]["status"] == "running"),
        "operation.status saw running step: {responses:?}"
    );
    let cancel = responses
        .iter()
        .find(|r| r["id"] == 5)
        .expect("cancel response");
    assert_eq!(cancel["result"]["status"], "cancelled");
    assert_eq!(cancel["result"]["requested_frames"], 10);
    assert!(
        cancel["result"]["completed_frames"].as_u64().unwrap() < 10,
        "partial progress reported: {cancel}"
    );
}
