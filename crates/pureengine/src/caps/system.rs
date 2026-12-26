//! `system.*` — the registry explaining itself.
//!
//! These are the calls an agent makes first: list capabilities, read one capability's
//! schema and examples, get the whole contract as one document, or read the short guide
//! on how to drive the engine.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use pure_spec::{Danger, Stability, json, registry::CapabilitySpec};

use crate::ctx::{CapabilityRegistry, EngineCtx};

use super::Result;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapabilitiesParams {
    /// Only this group (e.g. `world`, `asset`).
    #[serde(default)]
    pub group: Option<String>,
    /// Only capabilities whose name or summary contains this text.
    #[serde(default)]
    pub search: Option<String>,
    /// Curated subset for low-token discovery: `core`, `perception`, `data_replay`, `experiments`, or `control`.
    #[serde(default)]
    pub preset: Option<String>,
    /// Include every capability's full description and params schema (large; prefer `system.describe`).
    #[serde(default)]
    pub verbose: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct CapabilitySummary {
    pub name: String,
    pub group: String,
    pub summary: String,
    /// `read_only`, `mutating`, `destructive` or `external`.
    pub danger: Danger,
    /// `stable` or `experimental`.
    pub stability: Stability,
    /// Precondition such as `window` or `audio`, when the call can be unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// Permission a *script* needs to call it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Bare CLI argument maps to this params field, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positional: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CapabilitiesResult {
    /// How many capabilities matched.
    pub count: usize,
    /// Group → capability names.
    pub groups: BTreeMap<String, Vec<String>>,
    pub capabilities: Vec<CapabilitySummary>,
    /// Where to go next.
    pub next_steps: Vec<String>,
    /// Full specs by name (only when `verbose`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, CapabilitySpec>,
}

const PRESET_CORE: &[&str] = &[
    "system.capabilities",
    "system.describe",
    "system.guide",
    "system.ping",
    "registry.components",
    "registry.describe",
    "world.spawn",
    "world.get",
    "world.set",
    "world.query",
    "world.entities",
    "world.despawn",
    "world.batch",
    "world.observe",
    "app.info",
    "app.stats",
    "app.pause",
    "app.resume",
    "app.step",
    "app.screenshot",
    "asset.create_mesh",
    "asset.create_texture",
    "asset.create_material_2d",
    "asset.create_material_3d",
    "render.viewport_summary",
    "collision.overlap_2d",
    "ui.label",
    "ui.button",
    "log.tail",
    "log.errors",
];

fn matches_preset(name: &str, group: &str, preset: &str) -> bool {
    match preset {
        "core" => PRESET_CORE.contains(&name),
        "perception" => matches!(
            name,
            "render.info"
                | "render.viewport_summary"
                | "render.project"
                | "render.unproject"
                | "app.screenshot"
                | "app.screenshot_diff"
                | "world.observe"
                | "world.query"
                | "collision.overlap_2d"
        ),
        "data_replay" => matches!(group, "data" | "state" | "replay"),
        "experiments" => group == "experiment",
        "control" => matches!(group, "operation" | "script" | "app" | "time"),
        _ => false,
    }
}

fn capabilities(ctx: &mut EngineCtx, params: CapabilitiesParams) -> Result<CapabilitiesResult> {
    if let Some(preset) = params.preset.as_deref()
        && !matches!(
            preset,
            "core" | "perception" | "data_replay" | "experiments" | "control"
        )
    {
        return Err(pure_spec::EngineError::param_error(
            "preset",
            format!("unknown preset `{preset}`"),
            Some("core, perception, data_replay, experiments, control".into()),
        ));
    }
    let registry = ctx.registry();
    let needle = params.search.as_deref().map(str::to_ascii_lowercase);
    let list: Vec<CapabilitySummary> = registry
        .iter()
        .filter(|spec| params.group.as_deref().is_none_or(|g| g == spec.group))
        .filter(|spec| {
            params
                .preset
                .as_deref()
                .is_none_or(|p| matches_preset(&spec.name, &spec.group, p))
        })
        .filter(|spec| {
            needle.as_ref().is_none_or(|n| {
                spec.name.to_ascii_lowercase().contains(n)
                    || spec.summary.to_ascii_lowercase().contains(n)
            })
        })
        .map(|spec| CapabilitySummary {
            name: spec.name.clone(),
            group: spec.group.clone(),
            summary: spec.summary.clone(),
            danger: spec.danger,
            stability: spec.stability,
            requires: spec.requires.clone(),
            permission: spec.permission.clone(),
            positional: spec.positional.clone(),
        })
        .collect();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in &list {
        groups
            .entry(item.group.clone())
            .or_default()
            .push(item.name.clone());
    }
    let count = list.len();
    let details = if params.verbose {
        registry
            .iter()
            .filter(|spec| list.iter().any(|item| item.name == spec.name))
            .map(|spec| (spec.name.clone(), spec.clone()))
            .collect()
    } else {
        BTreeMap::new()
    };
    let capabilities = list;
    Ok(CapabilitiesResult {
        count,
        groups,
        capabilities,
        next_steps: next_steps(),
        details,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DescribeParams {
    /// Capability name such as `world.spawn`. Bare names like `spawn` are accepted.
    pub name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DescribeResult {
    pub capability: CapabilitySpec,
    /// Error codes this capability can return and what they mean here.
    pub errors: BTreeMap<String, String>,
    /// Other capabilities in the same group.
    pub related: Vec<String>,
}

fn describe(ctx: &mut EngineCtx, params: DescribeParams) -> Result<DescribeResult> {
    let registry = ctx.registry();
    let resolved = registry.resolve(&params.name).or_else(|err| {
        // A bare `spawn` should find `world.spawn`.
        if params.name.contains('.') {
            return Err(err);
        }
        let bare = registry
            .suggest(&params.name, 1)
            .first()
            .and_then(|full| registry.resolve(full).ok());
        match bare {
            Some(found) => Ok(found),
            None => {
                let mut err = err;
                let hint = err
                    .hint
                    .take()
                    .unwrap_or_else(|| "check the name".to_string());
                Err(err.with_hint(format!(
                    "{hint} (or call `system.capabilities` to list everything)"
                )))
            }
        }
    })?;
    let spec = resolved.spec().clone();
    let mut errors = BTreeMap::new();
    for code in &spec.errors {
        errors.insert(format!("{code:?}"), code.doc().to_string());
    }
    errors.insert(
        "INVALID_PARAMS".to_string(),
        pure_spec::ErrorCode::InvalidParams.doc().to_string(),
    );
    errors.insert(
        "INTERNAL".to_string(),
        pure_spec::ErrorCode::Internal.doc().to_string(),
    );
    let related = registry
        .iter()
        .filter(|s| s.group == spec.group && s.name != spec.name)
        .map(|s| s.name.clone())
        .collect();
    Ok(DescribeResult {
        capability: spec,
        errors,
        related,
    })
}

fn schema(ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    let registry = ctx.registry();
    let document = registry.schema_document();
    Ok(document)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PingResult {
    pub pong: bool,
    pub frame: u64,
    pub engine: &'static str,
    pub bevy: &'static str,
    pub mode: String,
}

fn ping(ctx: &mut EngineCtx, (): ()) -> Result<PingResult> {
    let frame = ctx.frame();
    let mode = ctx.session().mode;
    Ok(PingResult {
        pong: true,
        frame,
        engine: crate::engine::ENGINE_VERSION,
        bevy: crate::engine::BEVY_VERSION,
        mode: mode.as_str().to_string(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallParams {
    /// Capability to call.
    pub capability: String,
    /// Its params.
    #[serde(default)]
    pub params: Value,
}

/// `system.call`: invoke any capability. Lets a front end expose one generic tool.
fn call(ctx: &mut EngineCtx, params: CallParams) -> Result<Value> {
    ctx.call(&params.capability, params.params)
}

/// The short manual for driving the engine (quickstart topic). Everything here is
/// discoverable through the registry; this is the fastest low-token route.
pub const GUIDE: &str = r##"# Driving PureEngine

PureEngine is a Bevy-based game engine (2D + 3D). Every operation is a *capability* with a JSON Schema, shared across CLI (`pure`), JSON-RPC, MCP, and Lua/JS/TS scripts.

## Core Loop
1. `system.capabilities { "preset": "core" }` (or `group`/`search`) — discover capabilities without blowing context.
2. `system.describe { "name": "world.spawn" }` — params/result schema, examples, and expected errors.
3. Call directly over RPC/MCP/CLI, or via `system.call { "capability", "params" }`.
4. Observe cheaply first: `render.viewport_summary` (2D/3D screen rects + UI overlap/bounds checks in all modes including `no_render`), `world.observe`, `log.errors`. Use `app.screenshot` (+ optional `annotate` / `app.screenshot_diff`) when pixels matter.
5. Control & verify: `app.pause` + `app.step { "frames": 10 }` for deterministic frames; `pure check` for static validation; `pure test` for automated game tests.

## Essentials
- **Entity ids**: `"4v0"` (`index v generation`). Despawned ids return `STALE_ENTITY`. Attach `"PureEntityKey": "player:hero"` for stable logical lookup across checkpoint restores and replays.
- **Components**: Rust types (`Transform`, `Sprite`, `Camera2d`, `Mesh3d`, `PureCollider2d`, `PointLight`, `Name`...) or plain-JSON script components (`Velocity: {x:1}`). Missing fields keep defaults (patch semantics); lists/sets replace wholesale.
- **Batching**: Prefer `world.batch` (`$0` placeholders reference earlier spawns) to cut round-trips.
- **Assets**: Disk path under `assets/` or `runtime:` keys from `asset.create_*` (deterministic recipes, restorable from checkpoints).
- **Scripts**: Lua/JS/TS run in isolated per-file VMs with global `engine`, `engine.on(event, fn)`, and `engine.on_snapshot` / `restore`. Hot-reload rolls back on error.
- **Async & bypass**: `app.step`, `app.screenshot`, `asset.load`, `scene.spawn`, `replay.play/seek` return an `accepted` envelope (`op_id`). Read-only diagnostics (`ping`, `app.info`, `app.stats`, `log.tail`, `log.errors`, `operation.*`, `state.hash`, `replay.status`, `render.viewport_summary`) bypass Pending.
- **Errors**: `{ "code", "message", "hint", "details" }`. Always follow `hint`.

## Deeper Topics
Call `system.guide { "topic": "<name>" }`: `quickstart`, `world`, `perception`, `2d`, `3d`, `data_replay`, `experiments`, `testing`.
"##;

const GUIDE_TOPICS: &[&str] = &[
    "quickstart",
    "world",
    "perception",
    "2d",
    "3d",
    "data_replay",
    "experiments",
    "testing",
];

fn guide_topic(topic: &str) -> Option<&'static str> {
    match topic {
        "quickstart" => Some(GUIDE),
        "world" => Some(
            r##"# Topic: world, batching & entity keys

- **Patch vs replace**: `world.spawn` starts from defaults; `world.set` patches only supplied fields on structs/maps; arrays/sets replace wholesale.
- **Stable keys**: Put `"PureEntityKey": "player:hero"` on key entities. Pass `keys: ["player:hero"]` to `world.observe` to bind directly without querying ephemeral ids.
- **Batching**: `world.batch { "ops": [{ "op": "spawn", ... }, { "op": "set", "entity": "$0", ... }] }` executes sequentially with `ops[i]` error paths (max 1000 ops).
- **Optimistic revision checks**: `world.observe` accepts `expected_world_rev` and `expected_session_id` to catch stale observations.
- **3D orientation**: Use `world.look_at` (`{ "entity", "target", "up"? }`) or `Quat` `{ "euler_deg": [x,y,z] }`. Check component fields with `registry.describe`.
- **Classification**: Resource > Message > Component; `world.get_resource`/`world.set_resource` manage globals (`ClearColor`, etc.).
"##,
        ),
        "perception" => Some(
            r##"# Topic: visual & spatial perception

- **`render.viewport_summary`**: Works in `no_render`, `headless`, and `windowed`. Projects entities to screen rects, NDC, and visibility (`in_view`/`partial`/`offscreen`/`behind_camera`), builds a 3×3 occupancy grid, and flags UI `overlaps` / `out_of_bounds`.
- **`render.project` / `render.unproject`**: World-to-screen projection and screen-to-ray (with optional `z_plane` hit) so agents never hand-compute camera matrices.
- **`app.screenshot`**: Accepts optional `annotate: ["entity_ids", "screen_rects", "colliders", "ui_bounds", "grid"]` to burn crisp bounding boxes and ids onto the PNG. Over MCP, pass `inline_image: true` to receive a native image block.
- **`app.screenshot_diff`**: Compares `baseline` vs `current` PNGs with `tolerance`, `max_diff_ratio`, `ignore_rects`, and optional `diff_out` heatmap.
"##,
        ),
        "2d" => Some(
            r##"# Topic: 2D scenes, collision & UI

- Spawn a `Camera2d`, `Sprite` (`color`, `custom_size`, optional `image`), and `Transform`.
- Add `PureCollider2d: { size: [w, h], offset: [0, 0] }` and call `collision.overlap_2d` for AABB overlap queries.
- Use `ui.label` and `ui.button` (emits global `ui_click` events with `{ entity }` that survive checkpoint restores).
- Validate layout overlap/clipping cheaply via `render.viewport_summary` even under `--no-render`.
"##,
        ),
        "3d" => Some(
            r##"# Topic: 3D scenes & PBR

- Create meshes with `asset.create_mesh` (`cube`, `sphere`, `plane`, `cylinder`, `cone`, `torus`, `capsule`, `heightmap`, ...) and materials with `asset.create_material_3d` (pass `StandardMaterial` fields flat, e.g. `{ "base_color": "#ff3344", "perceptual_roughness": 0.6 }`).
- Remember lighting: add `PointLight` / `DirectionalLight` or call `render.set_ambient { "brightness": 300 }` (note: `render.set_clear_color` and `render.set_ambient` require `"engine.control"` in `project.toml` `[permissions].grants`).
- Attach `Mesh3d` and `MeshMaterial3d<StandardMaterial>` using the returned `runtime:` keys; verify camera framing with `render.viewport_summary` and `render.project`.
"##,
        ),
        "data_replay" => Some(
            r##"# Topic: data management, checkpoints & replay (ADR-0009)

- **`data.*`**: Structured game key-value store (`data.get/set/patch/delete/list/save/load/reset`) tracked in snapshots and replays.
- **`state.*`**: `state.hash` (deterministic world digest), `state.checkpoint` / `state.checkpoints` / `state.restore` / `state.diff` (lossless atomic restore with `PureEntityKey` preservation and `AssetRecipe` rebuild).
- **`replay.*`**: `replay.record_start/stop`, `replay.dump_incident` (flight recorder black-box), `replay.inspect`, `replay.play`, `replay.seek`, `replay.status`.
- **Scripts**: Register `engine.on_snapshot(() => state)` and `engine.on("restore", (state) => ...)` so VM-local state restores cleanly.
- **Offline CLI/MCP**: `pure replay inspect|diff|verify|export`, `pure test --record-on-fail --replay <path> --from-checkpoint <path>`, MCP `replay_inspect` / `replay_diff`.
"##,
        ),
        "experiments" => Some(
            r##"# Topic: A/B experiments (ADR-0008)

- Inspect active experiment parameters and variants via `experiment.*` (`system.capabilities { "preset": "experiments" }`).
- Use `pure exp` CLI or MCP `exp_flow_slice`, `exp_flow_diff`, `exp_flow_impact` to trace parameter overrides and blast radius without touching live state.
"##,
        ),
        "testing" => Some(
            r##"# Topic: automated testing & debugging

- Run `pure check` (or MCP `check`) for zero-GPU static validation of `project.toml`, scripts (Lua/JS/TS), and experiments.
- Run `pure test` (supports `--headless`, `--record-on-fail`, `--replay`, `--from-checkpoint`). Inside tests, pause + `app.step { "frames": N }` for deterministic fixed-delta simulation.
- Combine `render.viewport_summary` (geometry/UI assertions) + `world.observe` (`expected_world_rev`) + `app.screenshot_diff` (visual golden regression).
- On failure, inspect the captured incident bundle with `pure replay inspect` / `replay_diff` or MCP `diagnose_replay_incident` prompt.
"##,
        ),
        _ => None,
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideParams {
    /// Optional topic: `quickstart` (default), `world`, `perception`, `2d`, `3d`, `data_replay`, `experiments`, or `testing`.
    #[serde(default)]
    pub topic: Option<String>,
}

fn guide(_ctx: &mut EngineCtx, params: GuideParams) -> Result<Value> {
    let topic = params.topic.as_deref().unwrap_or("quickstart");
    let Some(markdown) = guide_topic(topic) else {
        return Err(pure_spec::EngineError::param_error(
            "topic",
            format!("unknown guide topic `{topic}`"),
            Some(GUIDE_TOPICS.join(", ")),
        ));
    };
    Ok(json!({
        "topic": topic,
        "topics": GUIDE_TOPICS,
        "markdown": markdown,
    }))
}

fn next_steps() -> Vec<String> {
    vec![
        "`system.describe { name }` for params, result schema and examples of one capability".into(),
        "`system.capabilities { preset: \"core\" }` lists the essential 30 capabilities with low token cost".into(),
        "`registry.components { featured: true }` lists the components you can spawn with their fields".into(),
        "`system.guide { topic }` returns focused guides (`world`, `perception`, `data_replay`, `testing`, ...)".into(),
        "any capability can be called directly as the JSON-RPC method with its params".into(),
    ]
}

pub fn register(registry: &mut CapabilityRegistry) {
    registry
        .capability::<CapabilitiesParams, CapabilitiesResult>(
            "system.capabilities",
            "List capabilities, filterable by group, preset or text",
        )
        .description("The index of everything the engine can do. Use `preset: \"core\"` or `group` for low-token discovery.")
        .danger(Danger::ReadOnly)
        .example("only the world group", json!({ "group": "world" }))
        .example("low-token core preset", json!({ "preset": "core" }))
        .example("search by text", json!({ "search": "screenshot" }))
        .handler(capabilities);

    registry
        .capability::<DescribeParams, DescribeResult>("system.describe", "Full contract of one capability: params, result, examples, errors")
        .description("Returns the JSON Schema of the params and the result, documented examples (all validated against the schema by the test suite) and the error codes to expect.")
        .danger(Danger::ReadOnly)
        .positional("name")
        .example("describe world.spawn", json!({ "name": "world.spawn" }))
        .example("bare names work too", json!({ "name": "spawn" }))
        .handler(describe);

    registry
        .capability::<(), Value>(
            "system.schema",
            "The whole capability registry as one JSON document",
        )
        .danger(Danger::ReadOnly)
        .handler(schema);

    registry
        .capability::<(), PingResult>(
            "system.ping",
            "Check that the engine is alive and on which frame",
        )
        .danger(Danger::ReadOnly)
        .handler(ping);

    registry
        .capability::<CallParams, Value>("system.call", "Call any capability by name (the generic entry point)")
        .description("Equivalent to calling the capability directly. Useful for front ends that expose a single tool.")
        .danger(Danger::Mutating)
        .example("spawn through call", json!({ "capability": "system.ping" }))
        .handler(call);

    registry
        .capability::<GuideParams, Value>(
            "system.guide",
            "Short topic-aware manual for driving the engine (markdown)",
        )
        .description("Pass optional `topic` (`quickstart`, `world`, `perception`, `2d`, `3d`, `data_replay`, `experiments`, `testing`) for focused low-token guidance.")
        .danger(Danger::ReadOnly)
        .example("quickstart", json!({}))
        .example("perception topic", json!({ "topic": "perception" }))
        .handler(guide);
}
