//! Every engine capability.
//!
//! Each module is one group (`world`, `asset`, ...) and registers its capabilities with
//! [`build_registry`]. This is the single source of truth: the CLI, the JSON-RPC server, the
//! MCP server and the script runtimes all expose exactly this registry and nothing else.

#![deny(unsafe_code)]

pub mod app;
pub mod asset;
pub mod audio;
pub mod collision;
pub(crate) mod components;
pub mod data;
pub mod event;
pub mod experiment;
pub mod input;
pub mod interact;
pub mod log;
pub mod operation;
pub mod registry;
pub mod render;
pub mod replay;
pub mod scene;
pub mod script;
pub mod spatial;
pub mod state;
pub mod system;
pub mod time;
pub mod ui;
pub mod verify;
pub mod world;

use std::sync::Arc;

use bevy::{
    ecs::{entity::Entity, reflect::AppTypeRegistry, world::World},
    reflect::TypeRegistryArc,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use pure_spec::{EngineError, Value, json};

use crate::{ctx::CapabilityRegistry, entity_id, type_index::TypeIndex};

#[cfg(any(test, feature = "test-support"))]
use crate::ctx::EngineCtx;

pub type Result<T> = std::result::Result<T, EngineError>;

/// Build the full capability registry.
pub fn build_registry() -> CapabilityRegistry {
    let mut registry = CapabilityRegistry::new();
    system::register(&mut registry);
    app::register(&mut registry);
    registry::register(&mut registry);
    world::register(&mut registry);
    time::register(&mut registry);
    log::register(&mut registry);
    render::register(&mut registry);
    asset::register(&mut registry);
    scene::register(&mut registry);
    input::register(&mut registry);
    interact::register(&mut registry);
    event::register(&mut registry);
    audio::register(&mut registry);
    collision::register(&mut registry);
    spatial::register(&mut registry);
    ui::register(&mut registry);
    script::register(&mut registry);
    operation::register(&mut registry);
    experiment::register(&mut registry);
    data::register(&mut registry);
    state::register(&mut registry);
    replay::register(&mut registry);
    verify::register(&mut registry);
    registry
}

/// An entity reference in params: `"4v0"` (index `v` generation) or a bare index `4`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(
    description = "Entity id such as \"4v0\" (index v generation), or a bare index like 4. Ids come from `world.spawn` / `world.entities`."
)]
#[serde(untagged)]
pub enum EntityRef {
    Id(String),
    Index(u32),
}

impl EntityRef {
    pub fn to_value(&self) -> Value {
        match self {
            Self::Id(text) => Value::String(text.clone()),
            Self::Index(index) => json!(index),
        }
    }

    /// Resolve against the world; a despawned entity fails with `STALE_ENTITY`.
    pub fn resolve(&self, world: &World) -> Result<Entity> {
        entity_id::resolve(world, &self.to_value())
    }
}

/// The type index plus a registry handle, fetched once per capability call.
pub struct Types {
    pub index: Arc<TypeIndex>,
    pub registry: TypeRegistryArc,
}

impl Types {
    /// Read guard over the live type registry.
    pub fn read(&self) -> std::sync::RwLockReadGuard<'_, bevy::reflect::TypeRegistry> {
        self.registry.read()
    }
}

/// Snapshot of everything registered. No world borrow is held afterwards.
pub fn types(world: &mut World) -> Types {
    Types {
        index: crate::type_index::index(world),
        registry: registry_arc(world),
    }
}

pub fn registry_arc(world: &World) -> TypeRegistryArc {
    world.resource::<AppTypeRegistry>().0.clone()
}

/// Shorten a doc comment to its first sentence for listings.
pub fn first_sentence(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let end = line.find(". ").map(|i| i + 1).unwrap_or(line.len());
    let mut out = line[..end].trim().to_string();
    if out.len() > 180 {
        out.truncate(177);
        out.push_str("...");
    }
    out
}

/// A capability result that is always a JSON object of the handler's choosing.
pub type Json = Value;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OkResult {
    pub ok: bool,
}

pub fn ok() -> OkResult {
    OkResult { ok: true }
}

/// The test context: world, session and hub as a frame would see them, without a renderer.
#[cfg(any(test, feature = "test-support"))]
pub struct TestCtx {
    app: bevy::app::App,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for TestCtx {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TestCtx {
    /// Build a `NoRender`-like world with the engine resources and a live context.
    pub fn new() -> Self {
        let mut app = bevy::app::App::new();
        app.add_plugins((
            bevy::transform::TransformPlugin,
            bevy::input::InputPlugin,
            bevy::time::TimePlugin,
            bevy::window::WindowPlugin {
                primary_window: None,
                primary_cursor_options: None,
                exit_condition: bevy::window::ExitCondition::DontExit,
                close_when_requested: false,
            },
        ));
        crate::engine::register_types(&mut app);
        crate::engine::register_defaults(&mut app);
        app.world_mut()
            .add_observer(crate::caps::ui::on_button_activate)
            .insert(crate::engine::EngineOwned);
        app.init_resource::<crate::runtime_assets::RuntimeAssets>();
        app.init_resource::<crate::data_store::GameDataStore>();
        app.init_resource::<crate::data_store::DeterministicRngRes>();
        app.init_resource::<crate::type_index::TypeIndexRes>();
        app.init_resource::<crate::screenshot::PendingCaptures>();
        app.init_resource::<crate::events::EventQueue>();
        app.init_resource::<crate::events::EventHistory>();
        app.init_resource::<crate::events::ScriptDeliveryQueue>();
        app.init_resource::<crate::headless::SemanticBaselineStore>();
        app.init_resource::<crate::headless::virtual_audio::VirtualAudioState>();
        let log = crate::log_buffer::LogBuffer::new(100);
        let mut session = crate::ctx::Session::new(Arc::new(build_registry()));
        session.log = log.clone();
        app.insert_resource(session);
        app.finish();
        app.cleanup();
        Self { app }
    }

    /// Run `f` with a context. A bridge guard is active, like during a real frame.
    pub fn with<R>(
        &mut self,
        f: impl FnOnce(&mut EngineCtx, &mut crate::script::ScriptHub) -> R,
    ) -> Option<R> {
        let world = self.app.world_mut();
        let mut session = world.remove_resource::<crate::ctx::Session>()?;
        let mut hub = crate::script::ScriptHub::new(Default::default());
        let result = {
            let mut ctx = EngineCtx::new(world, &mut session, &mut hub);
            let _guard = crate::bridge::activate(&mut ctx);
            f(&mut ctx, &mut hub)
        };
        world.insert_resource(session);
        Some(result)
    }

    /// Call a capability on this world and return its result.
    pub fn call(&mut self, name: &str, params: Value) -> Result<Value> {
        self.with(|ctx, _| ctx.call(name, params)).expect("session")
    }
}

#[cfg(test)]
mod contract_tests {
    use super::TestCtx;

    /// Every capability example must validate against its params schema, and names must be unique.
    #[test]
    fn all_capability_examples_match_their_schemas() {
        let mut ctx = TestCtx::new();
        let failures = ctx
            .with(|ctx, _hub| pure_spec::registry::check::validate_examples(&ctx.registry()))
            .expect("session present");
        assert!(
            failures.is_empty(),
            "example/schema failures:\n{}",
            failures.join("\n")
        );
    }

    /// The live registry advertises the expected groups and no duplicates.
    #[test]
    fn registry_lists_all_groups_without_duplicates() {
        let mut ctx = TestCtx::new();
        let groups = ctx
            .with(|ctx, _hub| ctx.registry())
            .expect("session present");
        let names: Vec<&str> = groups.names().collect();
        let mut dedup = names.clone();
        dedup.sort();
        dedup.dedup();
        assert_eq!(
            names.len(),
            dedup.len(),
            "duplicate capability names registered"
        );
        for group in [
            "system",
            "app",
            "registry",
            "world",
            "time",
            "log",
            "render",
            "asset",
            "scene",
            "input",
            "interact",
            "event",
            "audio",
            "collision",
            "spatial",
            "ui",
            "verify",
            "script",
        ] {
            assert!(
                names.iter().any(|n| n.starts_with(&format!("{group}."))),
                "group {group} missing from registry"
            );
        }
    }
}

#[cfg(test)]
mod behavior_tests {
    use super::TestCtx;
    use pure_spec::json;

    fn spawn_red_square(ctx: &mut TestCtx) -> String {
        let row = ctx
            .call(
                "world.spawn",
                json!({ "components": { "Transform": { "translation": [0, 0, 0] }, "Sprite": { "color": "#ff0000", "custom_size": [64, 64] }, "Velocity": { "x": 120, "y": 0 } }, "name": "player" }),
            )
            .expect("spawn should succeed");
        row["entity"].as_str().expect("entity id").to_string()
    }

    #[test]
    fn world_spawn_get_set_remove_round_trip() {
        let mut ctx = TestCtx::new();
        let id = spawn_red_square(&mut ctx);
        // Required components (Visibility etc.) appear in the spawn result.
        let got = ctx
            .call(
                "world.get",
                json!({ "entity": id, "components": ["Transform", "Velocity"] }),
            )
            .unwrap();
        assert_eq!(got["components"]["Velocity"]["x"], json!(120));
        let translation = got["components"]["Transform"]["translation"]
            .as_array()
            .unwrap();
        assert!(
            translation.iter().all(|v| v.as_f64() == Some(0.0)),
            "translation {translation:?}"
        );
        assert!(got.get("missing").is_none(), "nothing missing: {got}");
        // Patch only x; translation (y/z) is preserved, object merge semantics for script components.
        ctx.call(
            "world.set",
            json!({ "entity": id, "components": { "Velocity": { "y": 5 } } }),
        )
        .unwrap();
        let got = ctx
            .call(
                "world.get",
                json!({ "entity": id, "components": ["Velocity"] }),
            )
            .unwrap();
        assert_eq!(got["components"]["Velocity"], json!({ "x": 120, "y": 5 }));
        // Remove the script component.
        let removed = ctx
            .call(
                "world.remove",
                json!({ "entity": id, "components": ["Velocity"] }),
            )
            .unwrap();
        assert_eq!(removed["removed"], json!(["Velocity"]));
        let got = ctx
            .call(
                "world.get",
                json!({ "entity": id, "components": ["Velocity"] }),
            )
            .unwrap();
        assert_eq!(got["missing"], json!(["Velocity"]));
    }

    #[test]
    fn world_spawn_is_atomic_on_bad_component_values() {
        let mut ctx = TestCtx::new();
        let err = ctx
            .call(
                "world.spawn",
                json!({ "components": { "Transform": { "translation": "sideways" } } }),
            )
            .unwrap_err();
        assert_eq!(err.code, pure_spec::ErrorCode::InvalidParams);
    }

    #[test]
    fn world_batch_prechecks_before_any_side_effect() {
        let mut ctx = TestCtx::new();
        let before = ctx.call("world.count", json!({})).unwrap()["count"]
            .as_u64()
            .unwrap();
        // op[1] has a bad component value on a resolvable entity: Phase A must
        // reject the whole batch before op[0] spawns anything.
        let err = ctx
            .call(
                "world.batch",
                json!({ "ops": [
                    { "op": "spawn", "components": { "Transform": {} } },
                    { "op": "spawn", "components": { "Transform": { "translation": "sideways" } } }
                ]}),
            )
            .unwrap_err();
        assert_eq!(err.code, pure_spec::ErrorCode::InvalidParams, "{err:?}");
        assert_eq!(err.details["op_index"], json!(1), "{}", err.details);
        let after = ctx.call("world.count", json!({})).unwrap()["count"]
            .as_u64()
            .unwrap();
        assert_eq!(before, after, "batch failure must not spawn");
    }

    #[test]
    fn world_batch_placeholders_and_observe_rev() {
        let mut ctx = TestCtx::new();
        let out = ctx
            .call(
                "world.batch",
                json!({ "ops": [
                    { "op": "spawn", "components": { "Transform": { "translation": [1, 2, 0] } } },
                    { "op": "set", "entity": "$0", "components": { "Transform": { "translation": [9, 9, 0] } } }
                ]}),
            )
            .unwrap();
        assert_eq!(out["count"], json!(2));
        let entity = out["results"][0]["entity"].as_str().unwrap().to_string();
        let got = ctx
            .call(
                "world.get",
                json!({ "entity": entity, "components": ["Transform"] }),
            )
            .unwrap();
        assert_eq!(got["components"]["Transform"]["translation"][0], json!(9.0));
        let obs = ctx
            .call("world.observe", json!({ "components": ["Transform"] }))
            .unwrap();
        assert!(obs["session_id"].is_string());
        let rev = obs["world_rev"].as_u64().unwrap();
        let ok = ctx
            .call("world.observe", json!({ "expected_world_rev": rev }))
            .unwrap();
        assert_eq!(ok["world_rev"], json!(rev));
        let err = ctx
            .call("world.observe", json!({ "expected_world_rev": rev + 1 }))
            .unwrap_err();
        assert_eq!(err.code, pure_spec::ErrorCode::InvalidState);
    }

    #[test]
    fn world_despawn_stale_and_query() {
        let mut ctx = TestCtx::new();
        let id = spawn_red_square(&mut ctx);
        let found = ctx
            .call(
                "world.query",
                json!({ "with": ["Sprite"], "components": ["Transform"] }),
            )
            .unwrap();
        assert_eq!(found["count"], json!(1));
        ctx.call("world.despawn", json!({ "entity": id })).unwrap();
        let err = ctx.call("world.get", json!({ "entity": id })).unwrap_err();
        assert_eq!(err.code, pure_spec::ErrorCode::StaleEntity);
        let empty = ctx
            .call("world.query", json!({ "with": ["Sprite"] }))
            .unwrap();
        assert_eq!(empty["count"], json!(0));
    }

    #[test]
    fn world_resource_patch_both_ways() {
        let mut ctx = TestCtx::new();
        let _ = ctx.call("world.spawn", json!({ "components": { "Camera2d": {} } }));
        let before = match ctx.call("world.get_resource", json!({ "name": "ClearColor" })) {
            Ok(v) => v,
            Err(_) => return, // no ClearColor resource in no-render test world: nothing to patch
        };
        // ClearColor may not exist in no_render test world; if it does, patch must round-trip.
        if before.get("value").is_some() {
            let set = ctx
                .call(
                    "world.set_resource",
                    json!({ "name": "ClearColor", "value": "#001133" }),
                )
                .unwrap();
            // D-04: echo is the post-write value read back, identical to get_resource.
            assert_eq!(
                set["value"],
                json!([0.0, 0.0666667, 0.2, 1.0]),
                "set_resource readback: {set}"
            );
            let after = ctx
                .call("world.get_resource", json!({ "name": "ClearColor" }))
                .unwrap();
            assert_eq!(after["value"], json!([0.0, 0.0666667, 0.2, 1.0]));
        }
    }

    #[test]
    fn system_discovery_back_to_back() {
        let mut ctx = TestCtx::new();
        let ping = ctx.call("system.ping", json!({})).unwrap();
        assert_eq!(ping["pong"], json!(true));
        let described = ctx
            .call("system.describe", json!({ "name": "world.spawn" }))
            .unwrap();
        assert_eq!(described["capability"]["name"], json!("world.spawn"));
        let caps = ctx
            .call("system.capabilities", json!({ "group": "world" }))
            .unwrap();
        assert!(caps["count"].as_u64().unwrap_or(0) >= 12, "{caps}");
        let bare = ctx
            .call("system.describe", json!({ "name": "spawn" }))
            .unwrap();
        let resolved = bare["capability"]["name"].as_str().unwrap_or("");
        assert!(
            resolved.ends_with(".spawn"),
            "bare name should resolve to a *.spawn capability: {bare}"
        );
    }

    #[test]
    fn registry_describe_and_components_listing() {
        let mut ctx = TestCtx::new();
        let featured = ctx
            .call("registry.components", json!({ "featured": true }))
            .unwrap();
        let names: Vec<&str> = featured["types"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"Transform"), "{names:?}");
        let card = ctx
            .call("registry.describe", json!({ "name": "Transform" }))
            .unwrap();
        assert!(
            card["fields"]
                .as_array()
                .is_some_and(|f| f.iter().any(|x| x["name"] == "translation")),
            "{card}"
        );
    }

    #[test]
    fn time_and_log_round_trips() {
        let mut ctx = TestCtx::new();
        ctx.call("time.set_scale", json!({ "scale": 2.0 })).unwrap();
        let info = ctx.call("time.info", json!({})).unwrap();
        assert!(
            (info["time_scale"].as_f64().unwrap() - 2.0).abs() < 0.01,
            "{info}"
        );
        ctx.call("time.set_scale", json!({ "scale": 1.0 })).unwrap();
        ctx.call("log.write", json!({ "message": "hello from test" }))
            .unwrap();
        let tail = ctx
            .call("log.tail", json!({ "filter": "hello from test" }))
            .unwrap();
        assert_eq!(tail["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn paused_step_and_audio_and_script_gates() {
        let mut ctx = TestCtx::new();
        let paused = ctx.call("app.pause", json!({})).unwrap();
        assert_eq!(paused["paused"], json!(true));
        // app.step queues pending work; direct call returns placeholder immediately.
        let stepped = ctx.call("app.step", json!({ "frames": 2 })).unwrap();
        assert_eq!(stepped["status"], json!("accepted"));
        assert!(stepped["op_id"].as_str().unwrap().starts_with("op-"));
        ctx.call("app.resume", json!({})).unwrap();
        // audio works in no_render via VirtualAudioState (ADR-0013).
        let audio_list = ctx.call("audio.list", json!({})).unwrap();
        assert_eq!(audio_list["count"], json!(0));
        // script.load without hosts: unsupported, not a crash.
        let err = ctx
            .call(
                "script.load",
                json!({ "source": "return 1", "id": "scratch.lua" }),
            )
            .unwrap_err();
        assert_eq!(err.code, pure_spec::ErrorCode::Unsupported);
        let listed = ctx.call("script.list", json!({})).unwrap();
        assert_eq!(listed["count"], json!(0));
    }

    #[test]
    fn input_injection_updates_state() {
        let mut ctx = TestCtx::new();
        ctx.call("input.key", json!({ "key": "Space", "down": true }))
            .unwrap();
        let state = ctx.call("input.state", json!({})).unwrap();
        let keys: Vec<&str> = state["keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|k| k.as_str())
            .collect();
        assert!(keys.contains(&"Space"), "{state:?}");
        ctx.call("input.release_all", json!({})).unwrap();
        let state = ctx.call("input.state", json!({})).unwrap();
        assert!(state["keys"].as_array().unwrap().is_empty(), "{state:?}");
    }

    #[test]
    fn asset_files_and_procedural_assets() {
        let mut ctx = TestCtx::new();
        let listed = ctx.call("asset.files", json!({})).unwrap();
        assert!(listed.get("files").is_some(), "{listed}");
        let mesh = ctx
            .call("asset.create_mesh", json!({ "shape": "cube" }))
            .unwrap();
        let reference = mesh["ref"].as_str().expect("runtime ref");
        assert!(reference.starts_with("runtime:mesh/"), "{reference}");
        // The runtime key must be usable inside world.spawn for Mesh3d.
        let id = ctx
            .call(
                "world.spawn",
                json!({ "components": { "Mesh3d": reference } }),
            )
            .unwrap()["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let got = ctx
            .call(
                "world.get",
                json!({ "entity": id, "components": ["Mesh3d"] }),
            )
            .unwrap();
        assert_eq!(got["components"]["Mesh3d"], json!(reference));
        // Wrong-typed file in a handle field is rejected early (extension check).
        let err = ctx.call(
            "world.spawn",
            json!({ "components": { "Mesh3d": "sprites/player.png" } }),
        );
        assert!(
            err.is_err(),
            "expected extension mismatch error, got {err:?}"
        );
    }

    #[test]
    fn quit_code_range_is_validated() {
        // D-05: out-of-range codes are rejected at the boundary, never truncated.
        let mut ctx = TestCtx::new();
        for bad in [-1, 256, 1000] {
            let err = ctx.call("app.quit", json!({ "code": bad }));
            assert!(err.is_err(), "code {bad} must be rejected, got {err:?}");
        }
        let ok = ctx.call("app.quit", json!({ "code": 3 })).unwrap();
        assert_eq!(ok["code"], json!(3));
    }

    #[test]
    fn mouse_wheel_direct_construction_and_bad_unit() {
        // D-10: no scratch entity; invalid units are param errors.
        let mut ctx = TestCtx::new();
        let before = ctx.call("world.count", json!({})).unwrap()["count"]
            .as_u64()
            .unwrap_or(0);
        ctx.call(
            "input.mouse_wheel",
            json!({ "x": 0, "y": 2, "unit": "Line" }),
        )
        .unwrap();
        let after = ctx.call("world.count", json!({})).unwrap()["count"]
            .as_u64()
            .unwrap_or(0);
        assert_eq!(
            before, after,
            "wheel must not spawn/despawn scratch entities"
        );
        let err = ctx.call("input.mouse_wheel", json!({ "unit": "Page" }));
        assert!(err.is_err(), "bad unit must be rejected: {err:?}");
    }

    #[test]
    fn create_material_3d_rejects_unknown_fields() {
        // D-09: flattened params; unknown StandardMaterial fields fail with suggestions.
        let mut ctx = TestCtx::new();
        let ok = ctx.call(
            "asset.create_material_3d",
            json!({ "base_color": "#ff0000", "perceptual_roughness": 0.9 }),
        );
        assert!(ok.is_ok(), "valid flat fields accepted: {ok:?}");
        let err = ctx.call(
            "asset.create_material_3d",
            json!({ "base_colour": "#ff0000" }),
        );
        assert!(err.is_err(), "unknown field must be rejected: {err:?}");
    }

    #[test]
    fn scene_restore_child_before_parent_row() {
        // D-06: snapshot rows may list a child before its parent.
        let mut ctx = TestCtx::new();
        let parent = ctx
            .call("world.spawn", json!({ "components": { "Name": "dad" } }))
            .unwrap()["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let child = ctx
            .call(
                "world.spawn",
                json!({ "components": { "Name": "kid" }, "parent": parent }),
            )
            .unwrap()["entity"]
            .as_str()
            .unwrap()
            .to_string();
        let snap = ctx.call("scene.snapshot", json!({})).unwrap();
        let mut rows = snap["entities"].as_array().unwrap().clone();
        // Reverse rows so the child precedes its parent.
        rows.reverse();
        let reordered =
            json!({ "format": snap["format"], "version": snap["version"], "entities": rows });
        let restored = ctx
            .call("scene.restore", json!({ "snapshot": reordered }))
            .unwrap();
        assert!(
            restored["restored"].as_u64().unwrap_or(0) >= 2,
            "{restored}"
        );
        let _ = child;
    }

    #[test]
    fn scene_snapshot_restore_round_trip() {
        let mut ctx = TestCtx::new();
        let id = spawn_red_square(&mut ctx);
        let snap = ctx.call("scene.snapshot", json!({})).unwrap();
        assert_eq!(snap["format"], json!("pureengine.snapshot"));
        assert!(
            snap["entities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["entity"] == id),
            "{snap}"
        );
        let restored = ctx
            .call("scene.restore", json!({ "snapshot": snap }))
            .unwrap();
        assert!(
            restored["restored"].as_u64().unwrap_or(0) >= 1,
            "{restored}"
        );
    }

    #[test]
    fn scene_save_rejects_paths_escaping_the_project_root() {
        // docs/project-format.md §4: `scene.save` relative paths are rooted at the
        // project directory; absolute paths and `..` escapes must be rejected.
        let mut ctx = TestCtx::new();
        let escape = std::env::temp_dir().join("pureengine-scene-save-escape.json");
        let _ = std::fs::remove_file(&escape);
        let paths = [
            "../escape.json".to_string(),
            escape.to_string_lossy().into_owned(),
        ];
        for path in &paths {
            let err = ctx.call("scene.save", json!({ "path": path }));
            assert!(
                err.is_err(),
                "scene.save must reject escaping path {path}: {err:?}"
            );
        }
        assert!(
            !escape.exists(),
            "no file may be written outside the project root"
        );
    }
}

#[cfg(test)]
mod collision_tests {
    use super::TestCtx;
    use pure_spec::json;

    #[test]
    fn overlap_detects_current_transforms() {
        let mut ctx = TestCtx::new();
        let a = ctx.call("world.spawn", json!({"components":{"Transform":{"translation":[0,0,0]},"PureCollider2d":{"size":[2,2]}}})).unwrap();
        let b = ctx.call("world.spawn", json!({"components":{"Transform":{"translation":[1,0,0]},"PureCollider2d":{"size":[2,2]}}})).unwrap();
        let hit = ctx
            .call("collision.overlap_2d", json!({"entity":a["entity"]}))
            .unwrap();
        assert_eq!(hit["count"], 1);
        assert_eq!(hit["entities"][0], b["entity"]);
        ctx.call(
            "world.set",
            json!({"entity":b["entity"],"components":{"Transform":{"translation":[9,0,0]}}}),
        )
        .unwrap();
        assert_eq!(
            ctx.call("collision.overlap_2d", json!({"entity":a["entity"]}))
                .unwrap()["count"],
            0
        );
    }

    #[test]
    fn ui_button_click_queues_event() {
        let mut ctx = TestCtx::new();
        let button = ctx
            .call(
                "ui.button",
                json!({"text":"Reset", "position":[10,10], "size":[100,40]}),
            )
            .unwrap();
        ctx.call("ui.click", json!({"entity":button["entity"]}))
            .unwrap();
        let events = ctx
            .with(|ctx, _| {
                ctx.world()
                    .resource::<crate::events::EventQueue>()
                    .0
                    .clone()
            })
            .unwrap();
        assert!(
            events.iter().any(
                |(event, payload)| event == "ui_click" && payload["entity"] == button["entity"]
            ),
            "{events:?}"
        );
    }

    #[test]
    fn overlap_uses_current_parent_transforms_and_filters() {
        let mut ctx = TestCtx::new();
        let a = ctx
            .call(
                "world.spawn",
                json!({"components":{"Transform":{},"PureCollider2d":{"size":[2,2]}}}),
            )
            .unwrap();
        let parent = ctx
            .call(
                "world.spawn",
                json!({"components":{"Transform":{"translation":[10,0,0]}}}),
            )
            .unwrap();
        let child = ctx.call("world.spawn", json!({"parent":parent["entity"],"components":{"Transform":{"translation":[1,0,0]},"PureCollider2d":{"size":[2,2]},"Health":{"value":true}}})).unwrap();
        let query = json!({"entity":a["entity"],"with":["Health"]});
        assert_eq!(
            ctx.call("collision.overlap_2d", query.clone()).unwrap()["count"],
            0
        );
        ctx.call(
            "world.set",
            json!({"entity":parent["entity"],"components":{"Transform":{"translation":[0,0,0]}}}),
        )
        .unwrap();
        let result = ctx.call("collision.overlap_2d", query).unwrap();
        assert_eq!(result["entities"][0], child["entity"]);
        assert_eq!(
            ctx.call(
                "collision.overlap_2d",
                json!({"entity":a["entity"],"without":["Health"]})
            )
            .unwrap()["count"],
            0
        );
        ctx.call(
            "world.set",
            json!({"entity":child["entity"],"components":{"PureCollider2d":{"size":[0,1]}}}),
        )
        .unwrap();
        assert!(
            ctx.call("collision.overlap_2d", json!({"entity":a["entity"]}))
                .is_err()
        );
    }

    #[test]
    fn headless_ui_uses_single_camera_by_default() {
        let mut ctx = TestCtx::new();
        ctx.with(|ctx, _| ctx.session().mode = crate::engine::Mode::Headless)
            .unwrap();
        let camera = ctx
            .call("world.spawn", json!({"components":{"Camera2d":{}}}))
            .unwrap();
        let label = ctx
            .call("ui.label", json!({"text":"score","position":[0,0]}))
            .unwrap();
        ctx.with(|ctx, _| {
            let entity = crate::entity_id::resolve(ctx.world(), &label["entity"]).unwrap();
            let target = ctx
                .world()
                .get::<bevy::ui::UiTargetCamera>(entity)
                .expect("UI target");
            assert_eq!(crate::entity_id::encode(target.entity()), camera["entity"]);
        })
        .unwrap();
    }

    #[test]
    fn step_rejects_zero_duration_with_parameter_error() {
        let mut ctx = TestCtx::new();
        let error = ctx
            .call("app.step", json!({"frames":1,"dt":0.0}))
            .unwrap_err();
        assert_eq!(error.code, pure_spec::ErrorCode::InvalidParams);
    }

    #[test]
    fn tiny_time_durations_use_defaults_without_panicking() {
        let mut ctx = TestCtx::new();
        let fixed = ctx
            .call("time.set_fixed_delta", json!({"secs":1e-30}))
            .unwrap();
        assert!((fixed["fixed_delta"].as_f64().unwrap() - 1.0 / 60.0).abs() < 1e-9);
        let max = ctx
            .call("time.set_max_delta", json!({"secs":1e-30}))
            .unwrap();
        assert_eq!(max["max_delta"], 0.25);
    }

    #[test]
    fn scene_restore_remaps_only_entity_fields_not_strings() {
        use bevy::{
            ecs::{component::Component, entity::Entity, reflect::ReflectComponent},
            reflect::{Reflect, std_traits::ReflectDefault},
        };

        #[derive(Component, Reflect, Default, Clone, Debug, PartialEq, Eq)]
        #[reflect(Component, Default)]
        struct RefAndLabel {
            target: Option<Entity>,
            targets: Vec<Entity>,
            label: String,
        }

        let mut ctx = TestCtx::new();
        ctx.with(|ctx, _| {
            let registry = ctx
                .world()
                .resource::<bevy::ecs::reflect::AppTypeRegistry>()
                .clone();
            {
                let mut reg = registry.write();
                reg.register::<RefAndLabel>();
                reg.register_type_data::<RefAndLabel, ReflectComponent>();
                reg.register_type_data::<RefAndLabel, ReflectDefault>();
            }
            ctx.world().register_component::<RefAndLabel>();
        })
        .unwrap();

        let a = ctx
            .call("world.spawn", json!({ "components": { "Name": "target" } }))
            .unwrap();
        let old_a = a["entity"].as_str().unwrap().to_string();
        let b = ctx
            .call(
                "world.spawn",
                json!({
                    "components": {
                        "Name": old_a,
                        "RefAndLabel": {
                            "target": old_a,
                            "targets": [old_a],
                            "label": old_a
                        }
                    }
                }),
            )
            .unwrap();
        let old_b = b["entity"].as_str().unwrap().to_string();

        let snap = ctx.call("scene.snapshot", json!({})).unwrap();
        let restored = ctx
            .call("scene.restore", json!({ "snapshot": snap }))
            .unwrap();
        let new_a = restored["entities"][&old_a].as_str().unwrap().to_string();
        let new_b = restored["entities"][&old_b].as_str().unwrap().to_string();
        assert_ne!(old_a, new_a);

        ctx.with(|ctx, _| {
            let new_a_ent = crate::entity_id::resolve(ctx.world(), &json!(new_a)).unwrap();
            let new_b_ent = crate::entity_id::resolve(ctx.world(), &json!(new_b)).unwrap();
            let comp = ctx
                .world()
                .get::<RefAndLabel>(new_b_ent)
                .expect("restored RefAndLabel");
            assert_eq!(comp.target, Some(new_a_ent));
            assert_eq!(comp.targets, vec![new_a_ent]);
            assert_eq!(
                comp.label, old_a,
                "plain String field matching an old entity id must not be rewritten"
            );
            let name = ctx
                .world()
                .get::<bevy::ecs::name::Name>(new_b_ent)
                .expect("restored Name");
            assert_eq!(name.as_str(), old_a);
        })
        .unwrap();
    }

    #[test]
    fn bridge_view_denies_hub_access_and_recovers_after_panic() {
        let mut ctx = TestCtx::new();
        ctx.with(|ctx, _| {
            let _guard = crate::bridge::activate(ctx);
            // Even with vm_busy == false, bridge::with_active exposes a hub-less view.
            assert!(!ctx.session().vm_busy);
            let err = crate::bridge::with_active(|cb| cb.hub().map(|_| ()))
                .unwrap()
                .unwrap_err();
            assert_eq!(err.code, pure_spec::ErrorCode::InvalidState);

            // Register a panicking capability and verify origin restoration + world_tainted.
            let mut reg = crate::ctx::CapabilityRegistry::new();
            reg.capability::<(), ()>("test.boom", "panics")
                .handler(|_, ()| panic!("intentional test panic"));
            let prev_reg = std::mem::replace(&mut ctx.session().registry, std::sync::Arc::new(reg));
            let err = ctx
                .call_as(
                    crate::ctx::Origin::script("lua", "scripts/a.lua"),
                    "test.boom",
                    json!({}),
                )
                .unwrap_err();
            assert_eq!(err.code, pure_spec::ErrorCode::Internal);
            assert!(ctx.session().world_tainted);
            assert_eq!(ctx.session().origin, crate::ctx::Origin::Host);
            ctx.session().registry = prev_reg;
        })
        .unwrap();
    }

    #[test]
    fn system_guide_topics_and_capabilities_preset_stay_compact() {
        assert!(
            crate::caps::system::GUIDE.len() < 4096,
            "quickstart GUIDE must stay under 4 KiB, got {} bytes",
            crate::caps::system::GUIDE.len()
        );
        let mut ctx = TestCtx::new();
        for topic in [
            "quickstart",
            "world",
            "perception",
            "2d",
            "3d",
            "data_replay",
            "experiments",
            "testing",
        ] {
            let res = ctx
                .call("system.guide", json!({ "topic": topic }))
                .expect("guide topic");
            assert_eq!(res["topic"], topic);
            assert!(res["markdown"].as_str().is_some_and(|s| s.starts_with('#')));
        }
        let bad_topic = ctx
            .call("system.guide", json!({ "topic": "nonexistent" }))
            .unwrap_err();
        assert_eq!(bad_topic.code, pure_spec::ErrorCode::InvalidParams);
        assert!(bad_topic.hint.unwrap_or_default().contains("perception"));

        let core = ctx
            .call("system.capabilities", json!({ "preset": "core" }))
            .expect("core preset");
        let count = core["count"].as_u64().unwrap();
        assert!(
            count > 0 && count <= 32,
            "expected compact core preset, got {count}"
        );

        let bad_preset = ctx
            .call("system.capabilities", json!({ "preset": "bogus" }))
            .unwrap_err();
        assert_eq!(bad_preset.code, pure_spec::ErrorCode::InvalidParams);
    }

    #[test]
    fn render_viewport_summary_projects_2d_and_detects_ui_issues() {
        let mut ctx = TestCtx::new();
        ctx.with(|ctx, _| {
            ctx.session().width = 800;
            ctx.session().height = 600;
        })
        .unwrap();
        ctx.call("world.spawn", json!({ "components": { "Camera2d": {} } }))
            .unwrap();
        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "PureEntityKey": "player:hero",
                    "Transform": { "translation": [0.0, 0.0, 0.0] },
                    "Sprite": { "custom_size": [64.0, 64.0], "color": "#00ff00" }
                }
            }),
        )
        .unwrap();
        ctx.call(
            "world.spawn",
            json!({
                "components": {
                    "PureEntityKey": "enemy:far",
                    "Transform": { "translation": [1200.0, 0.0, 0.0] },
                    "Sprite": { "custom_size": [32.0, 32.0], "color": "#ff0000" }
                }
            }),
        )
        .unwrap();
        let b1 = ctx
            .call(
                "ui.button",
                json!({ "text": "Play", "position": [100.0, 100.0], "size": [120.0, 40.0] }),
            )
            .unwrap();
        let b2 = ctx
            .call(
                "ui.button",
                json!({ "text": "Overlap", "position": [150.0, 110.0], "size": [120.0, 40.0] }),
            )
            .unwrap();
        let off_label = ctx
            .call(
                "ui.label",
                json!({ "text": "Gone", "position": [900.0, 20.0] }),
            )
            .unwrap();

        let summary = ctx.call("render.viewport_summary", json!({})).unwrap();
        assert_eq!(summary["camera"]["projection"], "orthographic");
        let ents = summary["entities"].as_array().unwrap();
        let hero = ents.iter().find(|e| e["key"] == "player:hero").unwrap();
        assert_eq!(hero["visibility"], "in_view");
        assert!((hero["screen_pos"][0].as_f64().unwrap() - 400.0).abs() < 1.0);
        assert!((hero["screen_pos"][1].as_f64().unwrap() - 300.0).abs() < 1.0);
        let far = ents.iter().find(|e| e["key"] == "enemy:far").unwrap();
        assert_eq!(far["visibility"], "offscreen");
        assert!(
            summary["grid_3x3"]["center"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "player:hero")
        );

        let issues = summary["ui_issues"].as_array().unwrap();
        let b1_id = b1["entity"].as_str().unwrap();
        let b2_id = b2["entity"].as_str().unwrap();
        let b1_text = b1["text_entity"].as_str().unwrap();
        assert!(
            issues.iter().any(|iss| iss["kind"] == "overlap"
                && iss["entities"].as_array().unwrap().contains(&json!(b1_id))
                && iss["entities"].as_array().unwrap().contains(&json!(b2_id))),
            "expected sibling button overlap, got {issues:?}"
        );
        // Parent button and its own child text must NOT produce a false-positive overlap.
        assert!(
            !issues.iter().any(|iss| iss["kind"] == "overlap"
                && iss["entities"].as_array().unwrap().contains(&json!(b1_id))
                && iss["entities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(b1_text))),
            "parent button and child text must not flag overlap: {issues:?}"
        );
        assert!(
            issues.iter().any(|iss| iss["kind"] == "out_of_bounds"
                && iss["entities"]
                    .as_array()
                    .unwrap()
                    .contains(&off_label["entity"])),
            "expected out_of_bounds label issue, got {issues:?}"
        );

        // Project/unproject round-trip on z=0 plane.
        let proj = ctx
            .call("render.project", json!({ "position": [100.0, -50.0, 0.0] }))
            .unwrap();
        assert_eq!(proj["in_view"], true);
        let unproj = ctx
            .call(
                "render.unproject",
                json!({ "screen": proj["screen"], "z_plane": 0.0 }),
            )
            .unwrap();
        let hit = unproj["plane_hit"].as_array().unwrap();
        assert!((hit[0].as_f64().unwrap() - 100.0).abs() < 1.0);
        assert!((hit[1].as_f64().unwrap() - (-50.0)).abs() < 1.0);

        // world.observe supports PureEntityKey lookup + missing_keys reporting.
        let obs = ctx
            .call(
                "world.observe",
                json!({ "keys": ["player:hero", "missing:ghost"], "components": ["Transform"] }),
            )
            .unwrap();
        assert_eq!(obs["entities"].as_array().unwrap().len(), 1);
        assert_eq!(obs["entities"][0]["key"], "player:hero");
        assert_eq!(obs["missing_keys"], json!(["missing:ghost"]));
    }

    #[test]
    fn render_project_3d_perspective_and_world_look_at() {
        let mut ctx = TestCtx::new();
        ctx.with(|ctx, _| {
            ctx.session().width = 800;
            ctx.session().height = 600;
        })
        .unwrap();
        let cam = ctx
            .call(
                "world.spawn",
                json!({
                    "components": {
                        "Camera3d": {},
                        "Transform": { "translation": [0.0, 0.0, 5.0] }
                    }
                }),
            )
            .unwrap();
        let cam_id = cam["entity"].as_str().unwrap();
        ctx.call(
            "world.look_at",
            json!({ "entity": cam_id, "target": [0.0, 0.0, 0.0] }),
        )
        .unwrap();
        let in_front = ctx
            .call("render.project", json!({ "position": [0.0, 0.0, 0.0] }))
            .unwrap();
        assert_eq!(in_front["visibility"], "in_view");
        assert!((in_front["screen"][0].as_f64().unwrap() - 400.0).abs() < 1.0);
        let behind = ctx
            .call("render.project", json!({ "position": [0.0, 0.0, 10.0] }))
            .unwrap();
        assert_eq!(behind["visibility"], "behind_camera");
        assert_eq!(behind["behind_camera"], true);

        let same_pos = ctx
            .call(
                "world.look_at",
                json!({ "entity": cam_id, "target": [0.0, 0.0, 5.0] }),
            )
            .unwrap_err();
        assert_eq!(same_pos.code, pure_spec::ErrorCode::InvalidParams);
        let parallel_up = ctx
            .call(
                "world.look_at",
                json!({ "entity": cam_id, "target": [0.0, 10.0, 5.0], "up": [0.0, 1.0, 0.0] }),
            )
            .unwrap_err();
        assert_eq!(parallel_up.code, pure_spec::ErrorCode::InvalidParams);
    }
}
