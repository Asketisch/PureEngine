//! `script.*` — the script runtime: load, unload, reload, evaluate, inspect.
//!
//! Everything goes through the [`ScriptHub`](crate::script::ScriptHub); this module only
//! adapts the hub to the capability contract. With no language host installed in the
//! build, mutating calls fail with `UNSUPPORTED` while listings stay empty-but-valid.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    ctx::EngineCtx,
    events,
    project::{Language, permission},
    script::{ScriptError, ScriptInfo},
};

use super::Result;

fn no_host(language: Language) -> EngineError {
    EngineError::unsupported(format!(
        "no script host for language `{}` in this build",
        language.as_str()
    ))
    .with_hint("build `pureengine` with `pureengine_lua` / `pureengine_js` linked in")
}

fn project_root(ctx: &mut EngineCtx) -> Option<PathBuf> {
    ctx.session()
        .project
        .as_ref()
        .map(|project| project.root.clone())
}

/// Read a script entry from disk, confined to the project root.
fn read_entry(ctx: &mut EngineCtx, relative: &str) -> Result<(String, String)> {
    let root = project_root(ctx).ok_or_else(|| {
        EngineError::invalid_state(
            "a project is required to load scripts by path (pass `source` instead)",
        )
    })?;
    let candidate = Path::new(relative);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(EngineError::param_error(
            "path",
            "script paths must be relative to the project directory",
            None,
        ));
    }
    let path = root.join(relative);
    let text =
        std::fs::read_to_string(&path).map_err(|err| EngineError::io(path.display(), &err))?;
    Ok((relative.replace('\\', "/"), text))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResult {
    pub scripts: Vec<ScriptInfo>,
    pub count: usize,
}

fn list(ctx: &mut EngineCtx, (): ()) -> Result<ListResult> {
    let scripts = ctx.hub().map(|hub| hub.list()).unwrap_or_default();
    let count = scripts.len();
    Ok(ListResult { scripts, count })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadParams {
    /// Script path relative to the project root (`.lua`, `.js`, `.ts`).
    #[serde(default)]
    pub path: Option<String>,
    /// Source code to load directly; requires `id` so the language can be told from its extension.
    #[serde(default)]
    pub source: Option<String>,
    /// Script id for `source` loads, e.g. `scratch.lua`.
    #[serde(default)]
    pub id: Option<String>,
}

fn load(ctx: &mut EngineCtx, params: LoadParams) -> Result<ScriptInfo> {
    let (id, source) = match (&params.path, &params.source) {
        (Some(path), _) => read_entry(ctx, path)?,
        (None, Some(source)) => {
            let id = params.id.clone().ok_or_else(|| {
                EngineError::param_error(
                    "id",
                    "`source` loads need an `id` with an extension (e.g. `scratch.lua`)",
                    None,
                )
            })?;
            (id, source.clone())
        }
        (None, None) => {
            return Err(EngineError::param_error(
                "path",
                "pass `path` (from disk) or `source` + `id` (inline)",
                None,
            ));
        }
    };
    let language = Language::from_path(Path::new(&id)).ok_or_else(|| {
        EngineError::param_error(
            "path",
            format!("cannot tell the language of `{id}` from its extension; use .lua, .js or .ts"),
            None,
        )
    })?;
    // Fail with a clear UNSUPPORTED before touching the VM machinery when no host exists.
    if ctx
        .hub()
        .map(|hub| {
            !hub.languages().contains(&if language == Language::Ts {
                Language::Js
            } else {
                language
            })
        })
        .unwrap_or(true)
    {
        return Err(no_host(language));
    }
    ctx.with_vm(|ctx, hub| hub.load(ctx, &id, &source))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnloadParams {
    pub id: String,
}

fn unload(ctx: &mut EngineCtx, params: UnloadParams) -> Result<ScriptInfo> {
    ctx.hub()?.unload(&params.id)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Reloaded {
    /// Scripts identified as changed and reloaded (or attempted).
    pub reloaded: usize,
    /// Scripts kept completely (no host reported a difference).
    pub unchanged: usize,
}

fn reload(ctx: &mut EngineCtx, (): ()) -> Result<Reloaded> {
    let Some(root) = project_root(ctx) else {
        return Err(EngineError::invalid_state(
            "reload needs a project (scripts are re-read from disk)",
        ));
    };
    let before = ctx
        .hub()
        .map(|hub| {
            hub.list()
                .iter()
                .filter(|s| s.status == crate::script::ScriptStatus::Loaded)
                .count()
        })
        .unwrap_or(0);
    let reloaded =
        ctx.with_vm(|ctx, hub| Ok::<usize, EngineError>(hub.reload_changed(ctx, &root)))?;
    Ok(Reloaded {
        reloaded,
        unchanged: before.saturating_sub(reloaded),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalParams {
    /// Code to evaluate.
    pub code: String,
    /// Language; inferred from `name`'s extension when omitted (default Lua).
    #[serde(default)]
    pub language: Option<Language>,
    /// Display name for errors, usually a path-like id.
    #[serde(default)]
    pub name: Option<String>,
}

fn eval(ctx: &mut EngineCtx, params: EvalParams) -> Result<Value> {
    let name = params.name.clone().unwrap_or_else(|| "eval".to_string());
    let language = params
        .language
        .or_else(|| Language::from_path(Path::new(&name)))
        .unwrap_or(Language::Lua);
    if ctx
        .hub()
        .map(|hub| {
            !hub.languages().contains(&if language == Language::Ts {
                Language::Js
            } else {
                language
            })
        })
        .unwrap_or(true)
    {
        return Err(no_host(language));
    }
    ctx.with_vm(|ctx, hub| hub.eval(ctx, language, &params.code, &name))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ErrorsResult {
    pub errors: Vec<ScriptError>,
    pub count: usize,
}

fn errors(ctx: &mut EngineCtx, (): ()) -> Result<ErrorsResult> {
    let errors = ctx.session().script_errors().to_vec();
    let count = errors.len();
    Ok(ErrorsResult { errors, count })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Cleared {
    pub removed: usize,
}

fn clear_errors(ctx: &mut EngineCtx, (): ()) -> Result<Cleared> {
    let removed = ctx.session().clear_script_errors();
    Ok(Cleared { removed })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EventsResult {
    pub events: Vec<Value>,
    pub count: usize,
}

fn events(ctx: &mut EngineCtx, (): ()) -> Result<EventsResult> {
    let arc = ctx
        .world()
        .resource::<bevy::ecs::reflect::AppTypeRegistry>()
        .clone();
    let guard = arc.read();
    let list = events::catalog(&guard);
    let count = list.len();
    Ok(EventsResult {
        events: list,
        count,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), ListResult>(
            "script.list",
            "Loaded scripts with language, status, hooks and load time",
        )
        .danger(Danger::ReadOnly)
        .handler(list);

    registry
        .capability::<LoadParams, ScriptInfo>(
            "script.load",
            "Load a script file (or inline source) into its own VM",
        )
        .permission(permission::SCRIPT)
        .example("a file", json!({ "path": "scripts/main.lua" }))
        .handler(load);

    registry
        .capability::<UnloadParams, ScriptInfo>(
            "script.unload",
            "Unload a script; returns what was removed",
        )
        .permission(permission::SCRIPT)
        .handler(unload);

    registry
        .capability::<(), Reloaded>(
            "script.reload",
            "Re-read scripts from disk and reload the changed ones",
        )
        .permission(permission::SCRIPT)
        .handler(reload);

    registry
        .capability::<EvalParams, Value>(
            "script.eval",
            "Evaluate a snippet in a fresh, short-lived context",
        )
        .permission(permission::SCRIPT)
        .example(
            "lua arithmetic",
            json!({ "code": "return 1 + 2", "language": "lua" }),
        )
        .handler(eval);

    registry
        .capability::<(), ErrorsResult>("script.errors", "Folded script errors from this run")
        .danger(Danger::ReadOnly)
        .handler(errors);

    registry
        .capability::<(), Cleared>("script.clear_errors", "Clear the recorded script errors")
        .handler(clear_errors);

    registry
        .capability::<(), EventsResult>(
            "script.events",
            "Every event a script can subscribe to, with example payloads",
        )
        .danger(Danger::ReadOnly)
        .handler(events);
}
