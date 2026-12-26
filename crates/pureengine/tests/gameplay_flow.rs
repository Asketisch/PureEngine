//! Integration tests for Sprint 3 (ADR-0011): procedural pixel art/SFX/custom+heightmap meshes,
//! AssetRecipe checkpoint restore, spatial queries & A*, deterministic gameplay components,
//! UI flex layout/progress bar/set_text, and edge-triggered input state.

use bevy::audio::AudioSource;
use bevy::prelude::Assets;
use pure_spec::{
    Value, json,
    rpc::{Request, RequestId},
};
use pureengine::{
    engine::{Engine, EngineConfig, Hosts},
    gameplay::{PureBody2d, PureSpriteAnim, PureTimer, PureTween},
};

fn send_wait(engine: &mut Engine, id: i64, cap: &str, params: Value, max_ticks: usize) -> Value {
    engine.push_request(Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(id)),
        method: "call".into(),
        params: Some(json!({ "capability": cap, "params": params })),
    });
    for _ in 0..max_ticks {
        engine.tick();
        for line in engine.take_output() {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("id") == Some(&json!(id))
            {
                return v;
            }
        }
    }
    panic!("timed out waiting for {cap}");
}

#[test]
fn procedural_pixel_art_sfx_meshes_and_checkpoint_restore() {
    let mut engine = Engine::build(
        {
            let mut c = EngineConfig::no_render();
            c.rpc = true;
            c.fixed_dt = Some(1.0 / 60.0);
            c
        },
        Hosts::default(),
    )
    .expect("engine");
    engine.start_manual(true);

    // 1. ASCII pixel art with scale=4
    let r = send_wait(
        &mut engine,
        1,
        "asset.create_pixel_art",
        json!({
            "palette": { "r": "#ff0000", "g": "#00ff00" },
            "rows": ["rg", ".r"],
            "scale": 4,
        }),
        20,
    );
    let pix_ref = r["result"]["ref"].as_str().expect("pix ref").to_string();
    assert_eq!(r["result"]["width"], 8);
    assert_eq!(r["result"]["height"], 8);
    assert!(pix_ref.starts_with("runtime:texture/"));

    // 2. Pattern rounded_panel
    let r = send_wait(
        &mut engine,
        2,
        "asset.create_pixel_art",
        json!({
            "pattern": "rounded_panel",
            "width": 16,
            "height": 16,
            "color": "#334155",
            "color_b": "#94a3b8",
        }),
        20,
    );
    assert!(
        r["result"]["ref"]
            .as_str()
            .unwrap()
            .starts_with("runtime:texture/")
    );

    // 3. Undefined palette char returns INVALID_PARAMS
    let err = send_wait(
        &mut engine,
        3,
        "asset.create_pixel_art",
        json!({ "palette": {}, "rows": ["x"] }),
        20,
    );
    assert_eq!(err["error"]["data"]["code"], "INVALID_PARAMS");

    // 4. Procedural SFX WAV header validation & audio.play accepts runtime:sfx/*
    let r = send_wait(
        &mut engine,
        4,
        "asset.create_sfx",
        json!({ "preset": "coin", "sample_rate": 16000 }),
        20,
    );
    let sfx_ref = r["result"]["ref"].as_str().expect("sfx ref").to_string();
    assert!(sfx_ref.starts_with("runtime:sfx/"));
    {
        let (untyped, _) = engine
            .app
            .world()
            .resource::<pureengine::runtime_assets::RuntimeAssets>()
            .get(&sfx_ref)
            .expect("sfx handle");
        let audio_assets = engine.app.world().resource::<Assets<AudioSource>>();
        let src = audio_assets
            .get(&untyped.typed::<AudioSource>())
            .expect("audio source bytes");
        assert_eq!(&src.bytes[0..4], b"RIFF");
        assert_eq!(&src.bytes[8..12], b"WAVE");
    }

    // In no_render mode, virtual audio plays deterministically via VirtualAudioState (ADR-0013).
    let play_nr = send_wait(&mut engine, 5, "audio.play", json!({ "path": sfx_ref }), 20);
    assert_eq!(play_nr["result"]["playing"], true, "{play_nr}");
    assert_eq!(play_nr["result"]["virtual"], true, "{play_nr}");
    let _ = pix_ref;

    // Unknown SFX preset returns INVALID_PARAMS
    let sfx_err = send_wait(
        &mut engine,
        7,
        "asset.create_sfx",
        json!({ "preset": "banjo_solo" }),
        20,
    );
    assert_eq!(sfx_err["error"]["data"]["code"], "INVALID_PARAMS");

    // 5. Custom and heightmap meshes
    let custom_mesh = send_wait(
        &mut engine,
        8,
        "asset.create_mesh",
        json!({
            "shape": "custom",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "indices": [0, 1, 2],
        }),
        20,
    );
    assert!(
        custom_mesh["result"]["ref"]
            .as_str()
            .unwrap()
            .starts_with("runtime:mesh/")
    );

    let hm_mesh = send_wait(
        &mut engine,
        9,
        "asset.create_mesh",
        json!({
            "shape": "heightmap",
            "heights": [[0.0, 0.5], [0.5, 1.0]],
            "cell_size": 2.0,
            "height_scale": 3.0,
        }),
        20,
    );
    assert!(
        hm_mesh["result"]["ref"]
            .as_str()
            .unwrap()
            .starts_with("runtime:mesh/")
    );

    // 6. Checkpoint -> restore into a fresh engine rebuilds PixelArt + Sfx via AssetRecipe
    let ckpt = send_wait(
        &mut engine,
        10,
        "state.checkpoint",
        json!({ "label": "proc_assets" }),
        20,
    );
    let slot_id = ckpt["result"]["slot_id"]
        .as_str()
        .expect("slot_id")
        .to_string();
    let state_hash = ckpt["result"]["state_hash"].as_str().expect("state_hash");
    assert!(!state_hash.is_empty());

    // Release both runtime assets so restore must genuinely rebuild them via AssetRecipe.
    send_wait(
        &mut engine,
        11,
        "asset.release",
        json!({ "ref": pix_ref }),
        20,
    );
    send_wait(
        &mut engine,
        12,
        "asset.release",
        json!({ "ref": sfx_ref }),
        20,
    );
    assert!(
        engine
            .app
            .world()
            .resource::<pureengine::runtime_assets::RuntimeAssets>()
            .get(&pix_ref)
            .is_none()
    );

    let restored = send_wait(
        &mut engine,
        13,
        "state.restore",
        json!({ "slot_id": slot_id }),
        20,
    );
    assert!(restored.get("result").is_some(), "{restored}");
    let ra = engine
        .app
        .world()
        .resource::<pureengine::runtime_assets::RuntimeAssets>();
    assert!(ra.get(&pix_ref).is_some(), "PixelArt missing after restore");
    assert!(ra.get(&sfx_ref).is_some(), "Sfx missing after restore");
}

#[test]
fn spatial_queries_and_astar_pathfinding() {
    let mut engine = Engine::build(
        {
            let mut c = EngineConfig::no_render();
            c.rpc = true;
            c.fixed_dt = Some(1.0 / 60.0);
            c
        },
        Hosts::default(),
    )
    .expect("engine");
    engine.start_manual(true);
    let mut next_id = 1i64;
    let mut call = |cap: &str, params: Value| -> Value {
        let id = next_id;
        next_id += 1;
        let resp = send_wait(&mut engine, id, cap, params, 20);
        assert!(resp.get("result").is_some(), "{cap} failed: {resp}");
        resp["result"].clone()
    };

    // 2D tilemap with a vertical wall leaving a gap at bottom row y=3
    let map = call(
        "world.spawn",
        json!({
            "name": "map",
            "components": {
                "PureTilemap2d": {
                    "tile_size": 10.0,
                    "origin": [0.0, 40.0],
                    "rows": [
                        ".#...",
                        ".#...",
                        ".#...",
                        ".....",
                    ],
                    "solid_chars": "#"
                }
            }
        }),
    );
    let map_id = map["entity"].as_str().unwrap().to_string();

    // Raycast hits the tilemap wall at x=10
    let hit = call(
        "spatial.raycast_2d",
        json!({ "origin": [2.0, 35.0], "direction": [1.0, 0.0], "max_distance": 100.0 }),
    );
    assert_eq!(hit["hit"], true);
    assert_eq!(hit["entity"], map_id);
    assert_eq!(hit["tile"], json!([1, 0]));

    // A* routes around the wall from (0,0) to (2,0)
    let path = call(
        "spatial.find_path_2d",
        json!({ "tilemap": map_id, "start": [0, 0], "goal": [2, 0] }),
    );
    assert_eq!(path["found"], true);
    let coords = path["path"].as_array().unwrap();
    assert_eq!(coords.first().unwrap(), &json!([0, 0]));
    assert_eq!(coords.last().unwrap(), &json!([2, 0]));
    assert!(coords.len() >= 9, "expected detour around wall: {coords:?}");

    // Blocked goal returns found=false
    let blocked = call(
        "spatial.find_path_2d",
        json!({ "tilemap": map_id, "start": [0, 0], "goal": [1, 1] }),
    );
    assert_eq!(blocked["found"], false);

    // 2D collider overlap & nearest filter
    let box_e = call(
        "world.spawn",
        json!({
            "name": "target",
            "components": {
                "Transform": { "translation": [20.0, 0.0, 0.0] },
                "PureCollider2d": { "size": [10.0, 10.0] },
                "Enemy": { "hp": 3 }
            }
        }),
    );
    let box_id = box_e["entity"].as_str().unwrap().to_string();

    let ov2 = call(
        "spatial.overlap_circle",
        json!({ "center": [12.0, 0.0], "radius": 5.0 }),
    );
    assert_eq!(ov2["count"], 1);
    assert_eq!(ov2["entities"], json!([box_id]));

    let near = call(
        "spatial.nearest",
        json!({ "origin": [0.0, 0.0, 0.0], "with": ["Enemy"], "limit": 1 }),
    );
    assert_eq!(near["count"], 1);
    assert_eq!(near["entities"][0]["entity"], box_id);

    // 3D sphere & box raycast + overlap
    let sphere_e = call(
        "world.spawn",
        json!({
            "name": "orb",
            "components": {
                "Transform": { "translation": [0.0, 0.0, -5.0] },
                "PureCollider3d": { "shape": "sphere", "radius": 1.0 }
            }
        }),
    );
    let sphere_id = sphere_e["entity"].as_str().unwrap().to_string();
    let ray3 = call(
        "spatial.raycast_3d",
        json!({ "origin": [0.0, 0.0, 0.0], "direction": [0.0, 0.0, -1.0], "max_distance": 20.0 }),
    );
    assert_eq!(ray3["hit"], true);
    assert_eq!(ray3["entity"], sphere_id);
    assert!((ray3["distance"].as_f64().unwrap() - 4.0).abs() < 1e-3);

    let ov3 = call(
        "spatial.overlap_sphere",
        json!({ "center": [0.0, 0.0, -3.5], "radius": 1.0 }),
    );
    assert_eq!(ov3["count"], 1);
    assert_eq!(ov3["entities"], json!([sphere_id]));
}

#[test]
fn gameplay_components_ui_layout_and_input_edges() {
    let mut engine = Engine::build(
        {
            let mut c = EngineConfig::no_render();
            c.rpc = true;
            c.fixed_dt = Some(0.1);
            c
        },
        Hosts::default(),
    )
    .expect("engine");
    engine.start_manual(true);

    // Spawn tilemap wall at x in [20, 40], y in [-40, 40]
    send_wait(
        &mut engine,
        1,
        "world.spawn",
        json!({
            "name": "wall",
            "components": {
                "PureTilemap2d": {
                    "tile_size": 20.0,
                    "origin": [20.0, 20.0],
                    "rows": ["#", "#"],
                    "solid_chars": "#"
                }
            }
        }),
        20,
    );

    // Spawn mover with PureBody2d moving right toward the wall
    let mover = send_wait(
        &mut engine,
        2,
        "world.spawn",
        json!({
            "name": "mover",
            "components": {
                "Transform": { "translation": [0.0, 0.0, 0.0] },
                "PureBody2d": { "velocity": [100.0, 0.0], "half_size": [5.0, 5.0] },
                "PureTimer": { "name": "ping", "duration": 0.15, "repeating": false },
                "PureSpriteAnim": { "frames": 4, "fps": 10.0, "looping": true }
            }
        }),
        20,
    );
    let mover_id = mover["result"]["entity"].as_str().unwrap().to_string();

    // Spawn tween entity
    let tw = send_wait(
        &mut engine,
        3,
        "world.spawn",
        json!({
            "name": "tweener",
            "components": {
                "Transform": { "translation": [0.0, 0.0, 0.0] },
                "PureTween": {
                    "property": "translation",
                    "from": [0.0, 0.0, 0.0],
                    "to": [10.0, 0.0, 0.0],
                    "duration": 0.2,
                    "easing": "linear"
                }
            }
        }),
        20,
    );
    let tw_id = tw["result"]["entity"].as_str().unwrap().to_string();

    // UI panel, progress bar, label, button, and set_text on both
    let panel = send_wait(
        &mut engine,
        4,
        "ui.panel",
        json!({ "direction": "row", "position": [10, 10], "gap": 6, "padding": 8, "background": "#0f172a" }),
        20,
    );
    let panel_id = panel["result"]["entity"].as_str().unwrap().to_string();
    let bar = send_wait(
        &mut engine,
        5,
        "ui.progress_bar",
        json!({ "parent": panel_id, "size": [100, 16], "value": 0.5 }),
        20,
    );
    assert!(bar["result"]["fill_entity"].is_string());
    let btn = send_wait(
        &mut engine,
        6,
        "ui.button",
        json!({ "text": "Start", "position": [0, 0], "size": [80, 30], "parent": panel_id }),
        20,
    );
    let btn_id = btn["result"]["entity"].as_str().unwrap().to_string();
    let upd = send_wait(
        &mut engine,
        7,
        "ui.set_text",
        json!({ "entity": btn_id, "text": "Retry" }),
        20,
    );
    assert_eq!(upd["result"]["text"], "Retry");

    // Input edge states: batch input.key + input.state into one tick so PreUpdate clears edges only on the next frame.
    let push_call = |eng: &mut Engine, id: i64, cap: &str, params: Value| {
        eng.push_request(Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(id)),
            method: "call".into(),
            params: Some(json!({ "capability": cap, "params": params })),
        });
    };
    push_call(
        &mut engine,
        8,
        "input.key",
        json!({ "key": "Space", "down": true }),
    );
    push_call(&mut engine, 9, "input.state", json!({}));
    engine.tick();
    let batch1: Vec<Value> = engine
        .take_output()
        .into_iter()
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .collect();
    let st = batch1.iter().find(|v| v["id"] == 9).expect("state resp");
    assert_eq!(st["result"]["keys"], json!(["Space"]));
    assert_eq!(st["result"]["just_pressed_keys"], json!(["Space"]));

    // Next frame: still held, edge flag cleared
    let st_next = send_wait(&mut engine, 10, "input.state", json!({}), 20);
    assert_eq!(st_next["result"]["keys"], json!(["Space"]));
    assert_eq!(st_next["result"]["just_pressed_keys"], json!([]));

    // Release + inspect same frame
    push_call(
        &mut engine,
        11,
        "input.key",
        json!({ "key": "Space", "down": false }),
    );
    push_call(&mut engine, 12, "input.state", json!({}));
    engine.tick();
    let batch2: Vec<Value> = engine
        .take_output()
        .into_iter()
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .collect();
    let st2 = batch2.iter().find(|v| v["id"] == 12).expect("state2 resp");
    assert_eq!(st2["result"]["just_released_keys"], json!(["Space"]));

    // Step 20 frames (20 * 1/60s ≈ 0.333s)
    send_wait(&mut engine, 13, "app.step", json!({ "frames": 20 }), 60);

    // Mover stopped before penetrating wall at x=20 (velocity zeroed)
    let mover_e = pureengine::entity_id::resolve(engine.app.world(), &json!(mover_id)).unwrap();
    let mover_t = engine
        .app
        .world()
        .get::<bevy::prelude::Transform>(mover_e)
        .unwrap();
    let body = engine.app.world().get::<PureBody2d>(mover_e).unwrap();
    assert!(
        mover_t.translation.x + body.half_size[0] <= 20.0 + 1e-4,
        "pos={}",
        mover_t.translation.x
    );
    assert_eq!(body.velocity[0], 0.0);

    // Timer fired & deactivated, sprite anim advanced
    let timer = engine.app.world().get::<PureTimer>(mover_e).unwrap();
    assert!(!timer.active);
    let anim = engine.app.world().get::<PureSpriteAnim>(mover_e).unwrap();
    assert_eq!(anim.current_frame, 3);

    // Tween reached x=10 and deactivated
    let tw_e = pureengine::entity_id::resolve(engine.app.world(), &json!(tw_id)).unwrap();
    let tw_t = engine
        .app
        .world()
        .get::<bevy::prelude::Transform>(tw_e)
        .unwrap();
    let tw_comp = engine.app.world().get::<PureTween>(tw_e).unwrap();
    assert!((tw_t.translation.x - 10.0).abs() < 1e-3);
    assert!(!tw_comp.active);
}
