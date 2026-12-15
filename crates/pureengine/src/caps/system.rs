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

fn capabilities(ctx: &mut EngineCtx, params: CapabilitiesParams) -> Result<CapabilitiesResult> {
    let registry = ctx.registry();
    let needle = params.search.as_deref().map(str::to_ascii_lowercase);
    let list: Vec<CapabilitySummary> = registry
        .iter()
        .filter(|spec| params.group.as_deref().is_none_or(|g| g == spec.group))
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

/// The short manual for driving the engine. Everything here is discoverable through the
/// registry; this is just the fastest route.
pub const GUIDE: &str = r##"# Driving PureEngine

PureEngine is a Bevy-based game engine. Everything it can do is a *capability*: a named
operation with a JSON schema. You are talking to a running engine over JSON-RPC (one JSON
object per line on stdin/stdout), or through the `pure` CLI.

## Loop
1. `system.capabilities { "group": "world" }` - list what you can do.
2. `system.describe { "name": "world.spawn" }` - params schema, result schema, examples.
3. Call it: `{"method":"world.spawn","params":{...}}` (or `"call"` with `capability`/`params`).
4. Look: `app.screenshot` (writes a PNG and returns a text preview), `world.query`, `log.tail`.
5. Repeat. Scripts hot-reload; `pure check` validates a project without running it.

## Things worth knowing
- Entity ids look like "4v0" (index v generation). A despawned id fails with STALE_ENTITY
  instead of hitting the wrong entity. Get ids from `world.spawn` / `world.entities`.
- Components are named by Rust type: `Transform`, `Sprite`, `Camera2d`, `Mesh3d`,
  `PointLight`, `Name`... `registry.components { "featured": true }` lists the useful ones
  with their fields; `registry.describe { "name": "Sprite" }` shows defaults and accepted forms.
- Unknown component names become *script components*: plain JSON stored on the entity.
  `world.spawn { "components": { "Velocity": { "x": 1 } } }` just works and is queryable.
- JSON is forgiving on purpose: `Vec3` takes `[x, y, z]` or `{ "x": .. }`; a `Quat` takes
  `{"euler_deg": [x, y, z]}`; a `Color` takes `"#ff0000"`, `"red"` or `[r, g, b, a]`.
  Missing fields keep their defaults, so every value is a patch.
- Assets are referenced by path (`"sprites/player.png"`, relative to the project's
  `assets/` folder) or by a `runtime:` key returned by `asset.create_*`.
- Scripts: Lua (`.lua`) and JS/TS (`.js`, `.mjs`, `.ts`) run in isolated VMs per file.
  They get a global `engine` object built from this same registry: `engine.world.spawn(...)`,
  `engine.on("update", function(dt) end)`, `engine.on("key_down", ...)`, `engine.log.info(...)`.
  See `script.events` and `pure init` templates.
- `app.pause` + `app.step { "frames": 10 }` gives deterministic frames (fixed delta) for tests.
- Errors are structured: `{ "code", "message", "hint", "details" }`. The hint usually says what to do.
"##;

fn guide(_ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    Ok(json!({ "markdown": GUIDE }))
}

fn next_steps() -> Vec<String> {
    vec![
        "`system.describe { name }` for params, result schema and examples of one capability".into(),
        "`registry.components { featured: true }` lists the components you can spawn with their fields".into(),
        "`system.guide` returns the short manual for driving the engine".into(),
        "any capability can be called directly as the JSON-RPC method with its params".into(),
    ]
}

pub fn register(registry: &mut CapabilityRegistry) {
    registry
        .capability::<CapabilitiesParams, CapabilitiesResult>(
            "system.capabilities",
            "List capabilities, filterable by group or text",
        )
        .description("The index of everything the engine can do. Start here.")
        .danger(Danger::ReadOnly)
        .example("only the world group", json!({ "group": "world" }))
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
        .capability::<(), Value>("system.guide", "Short manual for driving the engine (markdown)")
        .description("The essentials in one page: the loop, entity ids, components, assets, scripts, stepping.")
        .danger(Danger::ReadOnly)
        .handler(guide);
}
