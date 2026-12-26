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
                | "render.semantic_snapshot"
                | "render.text_view"
                | "render.semantic_diff"
                | "render.project"
                | "render.unproject"
                | "interact.locate"
                | "interact.hit_test"
                | "event.recent"
                | "audio.list"
                | "audio.history"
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

Bevy-based 2D/3D engine built for vision-less AI models and zero-GPU headless testing. Every operation is a JSON-Schema *capability* shared by CLI (`pure`), JSON-RPC, MCP, and Lua/JS/TS scripts.

## Core Loop
1. `system.capabilities { "preset": "core" }` (or `"perception"`, `group`/`search`) — discover cheaply.
2. `system.describe { "name": "world.spawn" }` — params/result schema, examples, errors.
3. Observe (zero-GPU): `render.semantic_snapshot` (ARIA YAML + visual lint), `render.viewport_summary`, `render.text_view`, `render.semantic_diff`, `world.observe`, `event.recent`, `audio.history`.
4. Act: `interact.locate`, `interact.hit_test`, `interact.click` (strict actionability), `input.tap`/`type_text`/`sequence`, `app.step_until`.
5. Verify: `pure check`; `pure test` (`tests/*.spec.{ts,js}` Playwright specs + legacy); `app.screenshot { "mode": "schematic" }`.

## Essentials
- **Entities**: `"4v0"` (`index v generation`). Attach `PureEntityKey` + `PureSemantic` for stable locators across restores/replays.
- **Components**: Rust types (`Transform`, `Sprite`, `Camera2d`, `Mesh3d`, `PureCollider2d/3d`, `PureSemantic`, `Name`...) or JSON script components. Missing fields keep defaults; lists/sets replace wholesale.
- **Batching**: Prefer `world.batch` (`$0` placeholders).
- **Assets & Audio**: `assets/` paths or `runtime:` keys (`asset.create_*`); `audio.*` runs virtually in `no_render`.
- **Scripts**: Isolated Lua/JS/TS VMs (`engine.on`, `engine.on_snapshot` / `restore`).
- **Async & bypass**: `app.step`/`step_until`, GPU `app.screenshot`, `asset.load`, `scene.spawn`, `replay.play/seek` return `accepted` (`op_id`). Read-only diagnostics (`ping`, `app.info/stats`, `log.*`, `operation.*`, `render.semantic_*`, `render.text_view`, `interact.locate/hit_test`, `event.recent`, `audio.history`) bypass Pending.
- **Errors**: `{ "code", "message", "hint", "details" }` — follow `hint`.

## Topics
`system.guide { "topic": "<name>" }`: `quickstart`, `world`, `perception`, `2d`, `3d`, `data_replay`, `experiments`, `testing`.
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
- **Stable keys & semantics**: Put `"PureEntityKey": "player:hero"` and `"PureSemantic": { "role": "player", "label": "Hero" }` on key entities so `world.observe`, `interact.locate`, and `render.semantic_snapshot` bind reliably.
- **Batching**: `world.batch { "ops": [{ "op": "spawn", ... }, { "op": "set", "entity": "$0", ... }] }` executes sequentially with `ops[i]` error paths (max 1000 ops).
- **Optimistic revision checks**: `world.observe` accepts `expected_world_rev` and `expected_session_id` to catch stale observations.
- **3D orientation**: Use `world.look_at` (`{ "entity", "target", "up"? }`) or `Quat` `{ "euler_deg": [x,y,z] }`. Check component fields with `registry.describe`.
- **Classification**: Resource > Message > Component; `world.get_resource`/`world.set_resource` manage globals (`ClearColor`, etc.).
"##,
        ),
        "perception" => Some(
            r##"# Topic: vision-less & zero-GPU perception (ADR-0013)

- **`render.semantic_snapshot`**: Zero-GPU Game ARIA accessibility tree (`format: "yaml"|"json"|"both"`) with Taffy-solved UI rects, occlusion (`occluded_by`), camera-relative bearings, and CPU Visual Readability Lint (`low_contrast`, `text_overflow`, `ui_overlap`, `unlit_3d_scene`, `z_fighting_2d`).
- **`render.text_view`**: Pure-CPU ASCII spatial canvas (`viewport`, `top_down`, `side_xy`) with entity legend.
- **`render.semantic_diff`**: Structured Action Delta (spawned/despawned/moved, UI changes, events, audio cues, lint changes) since the previous or named baseline.
- **`render.viewport_summary` / `project` / `unproject` / `set_viewport`**: Exact CPU projection, Taffy UI rects, and runtime responsive viewport resizing.
- **`interact.locate` / `interact.hit_test` / `interact.click`**: Semantic locators, reverse-Z CPU picking, and strict actionability checks (`force: true` to bypass).
- **`app.screenshot`**: Supports `mode: "auto"|"gpu"|"schematic"` (pure-Rust CPU schematic PNG in `no_render`) + `annotate` + `app.screenshot_diff`.
"##,
        ),
        "2d" => Some(
            r##"# Topic: 2D scenes, collision & UI

- Spawn a `Camera2d`, `Sprite` (`color`, `custom_size`, optional `image`), and `Transform`.
- Add `PureCollider2d: { size: [w, h], offset: [0, 0] }` and call `collision.overlap_2d` or `spatial.*` for queries.
- Use `ui.panel` / `ui.label` / `ui.button` / `ui.progress_bar` / `ui.set_text`; Taffy solves UI layout on CPU even in `no_render`.
- Interact via `interact.click` or `ui.click` (strict visibility/occlusion checks enabled by default).
"##,
        ),
        "3d" => Some(
            r##"# Topic: 3D scenes & PBR

- Create meshes with `asset.create_mesh` (`cube`, `sphere`, `plane`, `cylinder`, `cone`, `torus`, `capsule`, `custom`, `heightmap`) and materials with `asset.create_material_3d`.
- Remember lighting: add `PointLight` / `DirectionalLight` or call `render.set_ambient { "brightness": 300 }` (works in `no_render`; note `engine.control` permission for scripts).
- Attach `Mesh3d` and `MeshMaterial3d<StandardMaterial>` using returned `runtime:` keys; check framing and lighting via `render.semantic_snapshot` and `render.text_view { "mode": "top_down" }`.
"##,
        ),
        "data_replay" => Some(
            r##"# Topic: data management, checkpoints & replay (ADR-0009)

- **`data.*`**: Structured game key-value store (`data.get/set/patch/delete/list/save/load/reset`) tracked in snapshots and replays.
- **`state.*`**: `state.hash` (deterministic world digest), `state.checkpoint` / `state.checkpoints` / `state.restore` / `state.diff` (lossless atomic restore with `PureEntityKey` preservation and `AssetRecipe` rebuild).
- **`replay.*`**: `replay.record_start/stop`, `replay.dump_incident` (flight recorder black-box), `replay.inspect`, `replay.play`, `replay.seek`, `replay.status`.
- **Scripts**: Register `engine.on_snapshot(() => state)` and `engine.on("restore", (state) => ...)` so VM-local state restores cleanly.
- **Offline CLI/MCP**: `pure replay inspect|diff|verify|export|shrink`, `pure test --record-on-fail --replay <path> --from-checkpoint <path>`, MCP `replay_inspect` / `replay_diff`.
"##,
        ),
        "experiments" => Some(
            r##"# Topic: A/B experiments (ADR-0008)

- Inspect active experiment parameters and variants via `experiment.*` (`system.capabilities { "preset": "experiments" }`).
- Use `pure exp` CLI or MCP `exp_flow_slice`, `exp_flow_diff`, `exp_flow_impact` to trace parameter overrides and blast radius without touching live state.
"##,
        ),
        "testing" => Some(
            r##"# Topic: Playwright-grade zero-GPU testing & debugging (ADR-0013)

- Write `tests/*.spec.{ts,js}` importing `{ describe, test, expect, game } from "pure:test"` (auto-waiting `expect(locator).toBeVisible/toBeActionable/toHaveText`, `expect(game).toHaveNoIssues/toHaveEvent/toContainSound`).
- Run `pure test [--filter PATTERN] [--reporter text|json|junit] [--record-on-fail]`. Each `test()` resets to a clean post-init checkpoint in milliseconds and writes `.pure/traces/<case>.trace.json` (ARIA YAML, ASCII canvas, action deltas, events, audio) on failure.
- Legacy in-world `tests/*.{ts,js,lua}` and `--replay` / `--from-checkpoint` remain fully supported.
- Over MCP, vision-less agents can use `snapshot`, `act`, and `assert` shortcuts directly.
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
