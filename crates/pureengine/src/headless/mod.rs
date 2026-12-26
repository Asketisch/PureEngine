//! Zero-GPU headless perception, layout, semantic accessibility tree, ASCII canvas, and virtual audio (ADR-0013).

#![deny(unsafe_code)]

pub mod semantic;
pub mod text_canvas;
pub mod ui_layout_cpu;
pub mod virtual_audio;

use bevy::{
    ecs::reflect::ReflectComponent,
    prelude::{Component, Reflect, Resource},
    reflect::std_traits::ReflectDefault,
};
use serde::{Deserialize, Serialize};

/// Accessibility / semantic annotation component for any UI or world entity (ADR-0013).
///
/// Analogous to HTML `role` / `aria-label` / `data-testid` / `disabled`: lets vision-less
/// models and Playwright-style locators query, inspect, and assert intent without pixel vision.
#[derive(Component, Reflect, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[reflect(Component, Default, Clone)]
pub struct PureSemantic {
    /// Semantic role, e.g. `"button"`, `"panel"`, `"dialog"`, `"modal"`, `"hud"`, `"player"`, `"enemy"`, `"item"`, `"trigger"`.
    pub role: String,
    /// Human / agent readable accessible name (equivalent to `aria-label`).
    pub label: String,
    /// Current logical state, e.g. `"idle"`, `"open"`, `"selected"`, `"locked"`, `"attacking"`.
    pub state: String,
    /// Searchable semantic tags, e.g. `["interactive", "boss", "modal"]`.
    pub tags: Vec<String>,
    /// Marks a UI control or world interactable as disabled (rejected by strict actionability checks).
    pub disabled: bool,
    /// Optional rich text description (e.g. `"HP 80/100"`).
    pub description: String,
}

/// Cached last semantic snapshot and recent baseline map for `render.semantic_diff`.
#[derive(Resource, Default, Debug)]
pub struct SemanticBaselineStore {
    pub last_snapshot: Option<semantic::SemanticSnapshot>,
    pub named: std::collections::BTreeMap<String, semantic::SemanticSnapshot>,
    pub last_event_seq: u64,
    pub last_audio_seq: u64,
}

#[cfg(test)]
mod tests {
    use pure_spec::json;

    use crate::caps::TestCtx;

    #[test]
    fn taffy_cpu_layout_fixes_e06_false_positives_and_catches_real_overlap() {
        let mut ctx = TestCtx::new();
        ctx.call("world.spawn", json!({ "components": { "Camera2d": {} } }))
            .expect("spawn camera2d");

        // Column panel with 2 labels, progress bar, and button — previously caused E-06 overlap spam in no_render.
        let panel = ctx
            .call(
                "ui.panel",
                json!({
                    "direction": "column",
                    "position": [12, 12],
                    "gap": 8,
                    "padding": 12,
                    "background": "#0f172aff"
                }),
            )
            .expect("panel")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let lbl1 = ctx
            .call(
                "ui.label",
                json!({ "text": "HP 100/100", "position": [0, 0], "parent": panel }),
            )
            .expect("lbl1")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let bar = ctx
            .call(
                "ui.progress_bar",
                json!({ "size": [180, 18], "value": 0.75, "parent": panel }),
            )
            .expect("bar")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let btn = ctx
            .call(
                "ui.button",
                json!({ "text": "Attack", "position": [0, 0], "size": [120, 36], "parent": panel }),
            )
            .expect("btn")["entity"]
            .as_str()
            .unwrap()
            .to_string();

        // Hidden modal covering the same region must NOT cause overlap lint.
        let hidden_modal = ctx
            .call(
                "ui.panel",
                json!({
                    "direction": "column",
                    "position": [0, 0],
                    "size": [400, 400],
                    "background": "#000000cc"
                }),
            )
            .expect("hidden_modal")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        ctx.call(
            "world.set",
            json!({
                "entity": hidden_modal,
                "components": { "Node": { "display": "None" } }
            }),
        )
        .expect("hide modal");

        let summary = ctx
            .call("render.viewport_summary", json!({}))
            .expect("viewport_summary");
        let issues = summary["ui_issues"].as_array().unwrap();
        assert!(
            issues.is_empty(),
            "expected 0 E-06 UI false positives, got: {issues:?}"
        );

        // Verify Taffy stacked children vertically with distinct y coordinates.
        let ui_rows = summary["ui"].as_array().unwrap();
        let find_rect = |id: &str| {
            ui_rows.iter().find(|r| r["entity"] == id).expect("row")["rect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect::<Vec<f64>>()
        };
        let r_lbl = find_rect(&lbl1);
        let r_bar = find_rect(&bar);
        let r_btn = find_rect(&btn);
        assert!(
            r_lbl[1] < r_bar[1] && r_bar[1] < r_btn[1],
            "expected vertical flex stacking: lbl={r_lbl:?} bar={r_bar:?} btn={r_btn:?}"
        );

        // Now add two genuinely overlapping visible sibling buttons -> MUST report overlap.
        ctx.call(
            "ui.button",
            json!({ "text": "OverlapA", "position": [500, 200], "size": [120, 40] }),
        )
        .expect("overlap a");
        ctx.call(
            "ui.button",
            json!({ "text": "OverlapB", "position": [520, 210], "size": [120, 40] }),
        )
        .expect("overlap b");
        let summary2 = ctx
            .call("render.viewport_summary", json!({}))
            .expect("viewport_summary2");
        let issues2 = summary2["ui_issues"].as_array().unwrap();
        assert!(
            issues2.iter().any(|i| i["kind"] == "overlap"),
            "expected real overlap issue, got: {issues2:?}"
        );
    }

    #[test]
    fn semantic_snapshot_visual_lint_diff_and_text_view_work_without_gpu() {
        let mut ctx = TestCtx::new();
        ctx.call("world.spawn", json!({ "components": { "Camera2d": {} } }))
            .expect("cam");
        let player = ctx
            .call(
                "world.spawn",
                json!({
                    "name": "Hero",
                    "components": {
                        "PureEntityKey": "player:hero",
                        "PureSemantic": { "role": "player", "label": "Hero", "state": "idle", "tags": ["ally"], "disabled": false, "description": "" },
                        "Transform": { "translation": [0.0, 0.0, 0.0] },
                        "Sprite": { "color": "#22c55e", "custom_size": [32.0, 32.0] }
                    }
                }),
            )
            .expect("player")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        // Low-contrast + overflowing button to verify CPU Visual Lint.
        let bad_btn = ctx
            .call(
                "ui.button",
                json!({
                    "text": "Extremely Long Unreadable Label Text",
                    "position": [20, 20],
                    "size": [48, 28],
                    "color": "#2b2b2b",
                    "background": "#222222"
                }),
            )
            .expect("bad_btn")["entity"]
            .as_str()
            .unwrap()
            .to_string();

        let snap = ctx
            .call(
                "render.semantic_snapshot",
                json!({ "format": "both", "save_baseline": "start" }),
            )
            .expect("semantic_snapshot");
        let yaml = snap["yaml"].as_str().expect("yaml");
        assert!(yaml.contains("player:hero"), "yaml missing hero:\n{yaml}");
        let lint = snap["snapshot"]["visual_lint"].as_array().unwrap();
        assert!(
            lint.iter().any(|i| i["kind"] == "low_contrast"),
            "expected low_contrast lint, got: {lint:?}"
        );
        assert!(
            lint.iter().any(|i| i["kind"] == "text_overflow"),
            "expected text_overflow lint, got: {lint:?}"
        );

        // Mutate world & UI, then diff against baseline.
        ctx.call(
            "world.set",
            json!({
                "entity": player,
                "components": { "Transform": { "translation": [120.0, 40.0, 0.0] } }
            }),
        )
        .expect("move player");
        ctx.call("ui.set_text", json!({ "entity": bad_btn, "text": "OK" }))
            .expect("rename btn");
        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "PureEntityKey": "enemy:slime",
                    "Transform": { "translation": [200.0, 0.0, 0.0] },
                    "Sprite": { "color": "#ef4444", "custom_size": [32.0, 32.0] }
                }
            }),
        )
        .expect("spawn enemy");

        let diff = ctx
            .call("render.semantic_diff", json!({ "baseline": "start" }))
            .expect("semantic_diff");
        assert_eq!(diff["changed"], true);
        assert!(
            diff["spawned"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "enemy:slime")
        );
        assert!(
            diff["moved"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "player:hero")
        );
        assert!(!diff["ui_text_changed"].as_array().unwrap().is_empty());

        let tv = ctx
            .call(
                "render.text_view",
                json!({ "mode": "viewport", "width": 48, "height": 16 }),
            )
            .expect("text_view");
        assert!(!tv["canvas"].as_str().unwrap().is_empty());
        assert!(tv["legend"].as_array().unwrap().len() >= 2);
    }

    #[test]
    fn e12_mesh3d_terrain_and_unlit_3d_lint_plus_set_ambient_in_no_render() {
        let mut ctx = TestCtx::new();
        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "Camera3d": {},
                    "Transform": { "translation": [0.0, 6.0, 12.0] }
                }
            }),
        )
        .expect("cam3d");
        let mesh = ctx
            .call(
                "asset.create_mesh",
                json!({ "shape": "plane", "size": 200.0 }),
            )
            .expect("plane mesh")["ref"]
            .as_str()
            .unwrap()
            .to_string();
        ctx.call(
            "world.spawn",
            json!({
                "name": "Terrain",
                "components": {
                    "PureEntityKey": "terrain:ground",
                    "Transform": { "translation": [0.0, 0.0, 0.0] },
                    "Mesh3d": mesh
                }
            }),
        )
        .expect("terrain");

        let summary = ctx
            .call("render.viewport_summary", json!({}))
            .expect("viewport_summary");
        let terrain = summary["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == "terrain:ground")
            .expect("terrain row");
        assert_ne!(
            terrain["visibility"], "behind_camera",
            "camera-straddling terrain must not be behind_camera: {terrain:?}"
        );

        // Unlit 3D scene triggers lint until render.set_ambient works in no_render.
        let snap1 = ctx
            .call("render.semantic_snapshot", json!({ "format": "json" }))
            .expect("snap1");
        assert!(
            snap1["snapshot"]["visual_lint"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "unlit_3d_scene"),
            "expected unlit_3d_scene lint"
        );

        ctx.call(
            "render.set_ambient",
            json!({ "color": "#ffffff", "brightness": 350.0 }),
        )
        .expect("set_ambient must succeed in no_render");
        let snap2 = ctx
            .call("render.semantic_snapshot", json!({ "format": "json" }))
            .expect("snap2");
        assert!(
            !snap2["snapshot"]["visual_lint"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "unlit_3d_scene"),
            "unlit_3d_scene should clear after set_ambient"
        );
    }

    #[test]
    fn e13_capsule_3d_raycast_and_overlap_use_true_capsule_geometry() {
        let mut ctx = TestCtx::new();
        let ent = ctx
            .call(
                "world.spawn",
                json!({
                    "name": "HeroCapsule",
                    "components": {
                        "Transform": { "translation": [0.0, 0.9, 0.0] },
                        "PureCollider3d": {
                            "shape": "capsule",
                            "radius": 0.45,
                            "height": 1.8,
                            "size": [0.9, 1.8, 0.9],
                            "offset": [0.0, 0.0, 0.0]
                        }
                    }
                }),
            )
            .expect("capsule")["entity"]
            .as_str()
            .unwrap()
            .to_string();

        // Ray at y=1.55 (0.65 above center: OUTSIDE a radius-0.45 sphere, INSIDE height-1.8 capsule).
        let hit = ctx
            .call(
                "spatial.raycast_3d",
                json!({
                    "origin": [0.0, 1.55, 5.0],
                    "direction": [0.0, 0.0, -1.0],
                    "max_distance": 10.0
                }),
            )
            .expect("raycast upper torso");
        assert_eq!(hit["hit"], true, "upper capsule torso must hit: {hit}");
        assert_eq!(hit["entity"], ent);

        // Ray above top hemisphere (y=1.95 > 0.9 + 0.9 = 1.8) must miss.
        let miss = ctx
            .call(
                "spatial.raycast_3d",
                json!({
                    "origin": [0.0, 1.95, 5.0],
                    "direction": [0.0, 0.0, -1.0],
                    "max_distance": 10.0
                }),
            )
            .expect("raycast above cap");
        assert_eq!(
            miss["hit"], false,
            "ray above capsule cap must miss: {miss}"
        );

        // Sphere overlap near upper capsule segment must detect entity.
        let ov = ctx
            .call(
                "spatial.overlap_sphere",
                json!({
                    "center": [0.0, 1.55, 0.4],
                    "radius": 0.25
                }),
            )
            .expect("overlap upper capsule");
        assert_eq!(
            ov["count"], 1,
            "expected sphere overlap with upper capsule: {ov}"
        );
    }

    #[test]
    fn set_viewport_resizes_session_and_semantic_snapshot() {
        let mut ctx = TestCtx::new();
        let res = ctx
            .call(
                "render.set_viewport",
                json!({ "width": 390, "height": 844 }),
            )
            .expect("set_viewport");
        assert_eq!(res["width"], 390);
        assert_eq!(res["height"], 844);
        let info = ctx.call("render.info", json!({})).expect("render.info");
        assert_eq!(info["width"], 390);
        assert_eq!(info["height"], 844);
        let snap = ctx
            .call("render.semantic_snapshot", json!({ "format": "yaml" }))
            .expect("snap");
        assert_eq!(snap["viewport"], json!([390, 844]));
    }

    #[test]
    fn phase3_strict_actionability_occlusion_and_cpu_hit_test() {
        let mut ctx = TestCtx::new();
        ctx.call("world.spawn", json!({ "components": { "Camera2d": {} } }))
            .expect("cam");
        let sprite = ctx
            .call(
                "world.spawn",
                json!({
                    "name": "Chest",
                    "components": {
                        "PureEntityKey": "loot:chest",
                        "Transform": { "translation": [0.0, 0.0, 0.0] },
                        "Sprite": { "color": "#eab308", "custom_size": [64.0, 64.0] }
                    }
                }),
            )
            .expect("chest")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let btn = ctx
            .call(
                "ui.button",
                json!({ "text": "Play", "position": [100, 100], "size": [140, 48] }),
            )
            .expect("btn")["entity"]
            .as_str()
            .unwrap()
            .to_string();

        // Hit-test at screen center (640, 360) hits the 2D chest sprite!
        let ht_world = ctx
            .call("interact.hit_test", json!({ "screen": [640.0, 360.0] }))
            .expect("hit_test world");
        assert_eq!(ht_world["hit_kind"], "world_2d");
        assert_eq!(ht_world["hit"]["entity"], sprite);

        // Cover the Play button with a higher-Z opaque modal panel.
        let modal = ctx
            .call(
                "ui.panel",
                json!({
                    "direction": "column",
                    "position": [80, 80],
                    "size": [300, 200],
                    "background": "#000000ee"
                }),
            )
            .expect("modal")["entity"]
            .as_str()
            .unwrap()
            .to_string();
        ctx.call(
            "world.set",
            json!({
                "entity": modal,
                "components": { "PureEntityKey": "modal:blocker" }
            }),
        )
        .expect("tag modal");

        // Strict actionability rejects both interact.click and ui.click when occluded.
        let err1 = ctx
            .call(
                "interact.click",
                json!({ "role": "button", "text": "Play" }),
            )
            .expect_err("occluded interact.click must fail");
        assert_eq!(err1.code, pure_spec::ErrorCode::InvalidState);
        assert_eq!(err1.details["reason"], "occluded");
        assert_eq!(err1.details["occluded_by"], "modal:blocker");

        let err2 = ctx
            .call("ui.click", json!({ "entity": btn }))
            .expect_err("occluded ui.click must fail");
        assert_eq!(err2.code, pure_spec::ErrorCode::InvalidState);
        assert_eq!(err2.details["reason"], "occluded");

        // force: true explicitly bypasses occlusion.
        ctx.call("ui.click", json!({ "entity": btn, "force": true }))
            .expect("forced ui.click succeeds");

        // Hiding the modal makes the Play button actionable again!
        ctx.call(
            "world.set",
            json!({ "entity": modal, "components": { "Node": { "display": "None" } } }),
        )
        .expect("hide modal");
        let loc = ctx
            .call(
                "interact.locate",
                json!({ "role": "button", "text": "Play" }),
            )
            .expect("locate");
        assert_eq!(loc["count"], 1);
        assert_eq!(loc["matches"][0]["actionable"], true);

        let clicked = ctx
            .call(
                "interact.click",
                json!({ "role": "button", "text": "Play" }),
            )
            .expect("unoccluded interact.click succeeds");
        assert_eq!(clicked["triggered_ui_click"], true);
    }

    #[test]
    fn phase3_virtual_audio_and_event_bus_in_no_render() {
        let mut ctx = TestCtx::new();
        let sfx = ctx
            .call("asset.create_sfx", json!({ "preset": "coin" }))
            .expect("sfx")["ref"]
            .as_str()
            .unwrap()
            .to_string();

        let played = ctx
            .call(
                "audio.play",
                json!({ "path": sfx, "name": "pickup_sfx", "volume": 0.8 }),
            )
            .expect("audio.play in no_render");
        assert_eq!(played["playing"], true);
        assert_eq!(played["virtual"], true);
        let eid = played["entity"].as_str().unwrap().to_string();

        let list = ctx.call("audio.list", json!({})).expect("audio.list");
        assert_eq!(list["count"], 1);
        assert_eq!(list["playing"][0]["state"], "playing");

        ctx.call("audio.pause", json!({ "entity": eid }))
            .expect("pause");
        ctx.call("audio.resume", json!({ "entity": eid }))
            .expect("resume");
        ctx.call("audio.set_volume", json!({ "entity": eid, "volume": 0.5 }))
            .expect("set_volume");

        // Advance virtual audio time past clip duration -> emits audio_finished!
        ctx.with(|c, _| {
            crate::headless::virtual_audio::tick_virtual_audio(c, 2.0);
        });
        let list_after = ctx.call("audio.list", json!({})).expect("list after");
        assert_eq!(list_after["count"], 0);

        let hist = ctx.call("audio.history", json!({})).expect("audio.history");
        let actions: Vec<&str> = hist["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["action"].as_str())
            .collect();
        assert!(actions.contains(&"started"), "actions={actions:?}");
        assert!(actions.contains(&"paused"), "actions={actions:?}");
        assert!(actions.contains(&"resumed"), "actions={actions:?}");
        assert!(actions.contains(&"finished"), "actions={actions:?}");

        // Custom event bus: event.emit + event.recent.
        let emitted = ctx
            .call(
                "event.emit",
                json!({ "name": "quest_done", "payload": { "xp": 250 } }),
            )
            .expect("event.emit");
        assert_eq!(emitted["ok"], true);
        let recent = ctx
            .call("event.recent", json!({ "name": "quest_done" }))
            .expect("event.recent");
        assert_eq!(recent["count"], 1);
        assert_eq!(recent["events"][0]["payload"]["xp"], 250);
    }

    #[test]
    fn phase5_schematic_screenshot_writes_valid_png_in_no_render() {
        let mut ctx = TestCtx::new();
        let tmp =
            std::env::temp_dir().join(format!("pure-phase5-schematic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");
        ctx.with(|c, _| {
            c.session().project = Some(crate::project::LoadedProject {
                config: crate::project::Project::parse(
                    "[project]\nname=\"p5\"\nentry=\"scripts/main.ts\"\ndimension=\"2d\"\n",
                )
                .expect("manifest"),
                root: tmp.clone(),
            });
            c.session().width = 320;
            c.session().height = 240;
        });

        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "Camera2d": {},
                    "Camera": {},
                    "Transform": { "translation": [0.0, 0.0, 0.0] }
                }
            }),
        )
        .expect("cam");
        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "Name": "Hero",
                    "Sprite": { "color": "#ff3366", "custom_size": [64.0, 64.0] },
                    "Transform": { "translation": [0.0, 0.0, 0.0] }
                }
            }),
        )
        .expect("hero");
        ctx.call(
            "ui.button",
            json!({
                "text": "Play",
                "position": [10.0, 10.0],
                "size": [100.0, 36.0],
                "background": "#2244aa"
            }),
        )
        .expect("btn");

        // Explicit mode: "gpu" must still fail with UNSUPPORTED in no_render.
        let gpu_err = ctx
            .call(
                "app.screenshot",
                json!({ "path": "gpu.png", "mode": "gpu" }),
            )
            .expect_err("gpu mode unsupported in no_render");
        assert_eq!(gpu_err.code, pure_spec::ErrorCode::Unsupported);

        // Default ("auto") and explicit "schematic" produce a real PNG on disk.
        let shot = ctx
            .call(
                "app.screenshot",
                json!({ "path": "schematic.png", "annotate": ["grid", "ui_bounds"] }),
            )
            .expect("schematic screenshot succeeds");
        assert_eq!(shot["render_mode"], "schematic");
        assert_eq!(shot["width"], 320);
        assert_eq!(shot["height"], 240);
        assert!(shot["bytes"].as_u64().unwrap_or(0) > 100);
        assert!(shot["ascii"].as_str().is_some_and(|s| !s.trim().is_empty()));
        assert!(shot["colors"].as_array().is_some_and(|c| !c.is_empty()));
        let png_path = std::path::PathBuf::from(shot["path"].as_str().unwrap());
        let raw = std::fs::read(&png_path).expect("read png");
        assert_eq!(&raw[0..8], b"\x89PNG\r\n\x1a\n", "valid PNG header");
        let decoded = image::open(&png_path).expect("decode schematic png");
        assert_eq!(decoded.width(), 320);
        assert_eq!(decoded.height(), 240);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase5_no_render_asset_inspect_and_load_png_and_wav() {
        let mut ctx = TestCtx::new();
        let tmp = std::env::temp_dir().join(format!("pure-phase5-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let assets_dir = tmp.join("assets");
        std::fs::create_dir_all(assets_dir.join("sprites")).expect("mkdir sprites");
        std::fs::create_dir_all(assets_dir.join("sfx")).expect("mkdir sfx");

        // Write a 32x16 red PNG.
        let img = image::RgbaImage::from_pixel(32, 16, image::Rgba([255, 0, 0, 255]));
        img.save(assets_dir.join("sprites/hero.png"))
            .expect("save png");

        // Write a valid 16-bit mono 22050 Hz PCM WAV of 0.5s (11025 samples = 22050 bytes).
        let sample_rate: u32 = 22050;
        let channels: u16 = 1;
        let bits: u16 = 16;
        let num_samples: u32 = sample_rate / 2;
        let data_bytes: u32 = num_samples * 2;
        let byte_rate: u32 = sample_rate * (channels as u32) * (bits as u32 / 8);
        let block_align: u16 = channels * (bits / 8);
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&byte_rate.to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);
        std::fs::write(assets_dir.join("sfx/hit.wav"), &wav).expect("save wav");

        ctx.with(|c, _| {
            c.session().asset_root = assets_dir.clone();
        });

        let png_info = ctx
            .call("asset.inspect", json!({ "ref": "sprites/hero.png" }))
            .expect("inspect png");
        assert_eq!(png_info["exists"], true);
        assert_eq!(png_info["width"], 32);
        assert_eq!(png_info["height"], 16);
        assert_eq!(png_info["colors"][0]["hex"], "#ff0000");

        let wav_info = ctx
            .call("asset.inspect", json!({ "ref": "sfx/hit.wav" }))
            .expect("inspect wav");
        assert_eq!(wav_info["exists"], true);
        assert_eq!(wav_info["channels"], 1);
        assert_eq!(wav_info["sample_rate"], 22050);
        assert_eq!(wav_info["bits_per_sample"], 16);
        assert!((wav_info["duration_secs"].as_f64().unwrap() - 0.5).abs() < 1e-3);

        let png_load = ctx
            .call("asset.load", json!({ "path": "sprites/hero.png" }))
            .expect("load png in no_render");
        assert_eq!(png_load["loaded"], true);
        assert_eq!(png_load["width"], 32);
        assert_eq!(png_load["height"], 16);

        let wav_load = ctx
            .call("asset.load", json!({ "path": "sfx/hit.wav" }))
            .expect("load wav in no_render");
        assert_eq!(wav_load["loaded"], true);
        assert_eq!(wav_load["sample_rate"], 22050);

        let st = ctx
            .call(
                "asset.status",
                json!({ "assets": ["sprites/hero.png", "sfx/hit.wav"] }),
            )
            .expect("asset.status");
        assert_eq!(st["ready"], true);
        assert_eq!(st["assets"][0]["state"], "loaded");
        assert_eq!(st["assets"][1]["state"], "loaded");

        let missing = ctx
            .call("asset.load", json!({ "path": "sprites/nope.png" }))
            .expect_err("missing file must return NOT_FOUND");
        assert_eq!(missing.code, pure_spec::ErrorCode::NotFound);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
