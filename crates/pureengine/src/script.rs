//! Script hosting: the [`ScriptHost`] contract and the [`ScriptHub`] that drives all hosts.
//!
//! Each script file runs in its own isolated VM owned by a language host (see the
//! `pureengine_lua` and `pureengine_js` crates). The hub is engine-side: it loads, reloads
//! and dispatches events, and records errors. Hosts reach the engine only through
//! [`crate::bridge`], so every capability a script can use is one the CLI and the RPC
//! server expose too.

use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    time::Instant,
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, ErrorCode};

use crate::{
    ctx::EngineCtx,
    project::{Language, ScriptsConfig},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStatus {
    Loaded,
    Error,
}

/// What a host knows about one loaded script.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptInfo {
    /// Path relative to the project root (also the script's id).
    pub id: String,
    pub language: Language,
    pub status: ScriptStatus,
    /// Event names the script subscribed to with `engine.on(...)`.
    pub hooks: Vec<String>,
    /// Milliseconds spent loading (compile + top-level execution).
    pub load_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A failure inside a script, with enough context to fix it without re-running.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptError {
    pub script: String,
    pub language: Language,
    /// Event being delivered when it happened (`"load"`, `"update"`, ...).
    pub event: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// The offending source line, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_line: Option<String>,
    /// Engine frame number.
    pub frame: u64,
    /// How many times this same error has been seen (repeats are folded).
    pub count: u64,
}

/// Everything a host reports about one failure.
#[derive(Debug, Clone, Default)]
pub struct ScriptFailure {
    pub event: String,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub source_line: Option<String>,
    /// Marks errors that make the script unusable (compile errors) vs. runtime errors.
    pub fatal: bool,
}

/// Implemented by language hosts (`pureengine_lua`, `pureengine_js`).
///
/// `ctx` is always passed with the VM marked busy: hosts may call `ctx.call(...)` and the
/// `script_api` helpers, but `script.*` capabilities are refused (no nested VM use).
pub trait ScriptHost: 'static {
    fn language(&self) -> Language;

    /// Compile and run `source` as script `id`, replacing any previous version.
    /// Load `source` as `id`. `modules` maps relative specifiers (as written in the
    /// source) to their file contents, collected by the hub; hosts expose them through
    /// their language module system.
    fn load(
        &mut self,
        ctx: &mut EngineCtx,
        id: &str,
        source: &str,
        modules: &BTreeMap<String, String>,
    ) -> Result<ScriptInfo, EngineError>;

    /// Forget a script. Returns `false` if it was not loaded.
    fn unload(&mut self, id: &str) -> bool;

    fn list(&self) -> Vec<ScriptInfo>;

    /// Evaluate a snippet in a fresh, short-lived context and return its result.
    fn eval(&mut self, ctx: &mut EngineCtx, code: &str, name: &str) -> Result<Value, EngineError>;

    /// Deliver an event to every loaded script of this language.
    fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value);

    /// Deliver an event to one script (`Err` if the id is unknown).
    fn emit_to(
        &mut self,
        ctx: &mut EngineCtx,
        id: &str,
        event: &str,
        payload: Value,
    ) -> Result<(), EngineError>;

    /// Does the loaded script `id` already run `source`? Used by hot reload to skip
    /// unchanged files. The default assumes "unchanged" for hosts that do not track it.
    fn source_matches(&self, _id: &str, _source: &str) -> bool {
        true
    }

    /// Dependency specifiers/paths watched alongside script `id`.
    fn watched_files(&self, _id: &str) -> Vec<String> {
        Vec::new()
    }

    /// Collect optional JSON state from scripts that registered `engine.on_snapshot(fn)`.
    fn collect_snapshots(
        &mut self,
        _ctx: &mut EngineCtx,
    ) -> Result<BTreeMap<String, Value>, EngineError> {
        Ok(BTreeMap::new())
    }

    /// Deliver `restore` event payload to loaded scripts after a checkpoint restore.
    /// Returns the list of loaded scripts that did NOT register a `restore` hook (for strict diagnostics).
    fn dispatch_restore(
        &mut self,
        ctx: &mut EngineCtx,
        states: &BTreeMap<String, Value>,
        entity_map: &BTreeMap<String, String>,
        sim_step: u64,
        reason: &str,
    ) -> Vec<String> {
        let mut unmanaged = Vec::new();
        for info in self.list() {
            if info.status != ScriptStatus::Loaded {
                continue;
            }
            if !info.hooks.iter().any(|h| h == "restore") {
                unmanaged.push(info.id.clone());
                continue;
            }
            let state = states.get(&info.id).cloned().unwrap_or(Value::Null);
            let payload = json!({
                "state": state,
                "entity_map": entity_map,
                "sim_step": sim_step,
                "reason": reason,
            });
            let _ = self.emit_to(ctx, &info.id, "restore", payload);
        }
        unmanaged
    }
}

/// Relative module specifiers referenced by a script source (Lua `require`, JS `import`).
fn module_specifiers(source: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for marker in [
        "require(\"",
        "require('",
        "from \"",
        "from '",
        "import \"",
        "import '",
    ] {
        let quote = marker.chars().last().expect("marker ends with a quote");
        let mut rest = source;
        while let Some(start) = rest.find(marker) {
            let after = &rest[start + marker.len()..];
            let Some(end) = after.find(quote) else { break };
            let spec = &after[..end];
            if !spec.is_empty() && !out.iter().any(|s| s == spec) {
                out.push(spec.to_string());
            }
            rest = &after[end..];
        }
    }
    out
}

/// Collapse `.` and `..` segments of a relative path; `None` when it escapes the root.
fn normalize_relative(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let normalized = path.replace('\\', "/");
    for segment in normalized.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Read the project-relative module tree a script references (recursive, cycle-safe),
/// confined to `root`. Keys are the specifiers as written in the source.
pub fn collect_modules(root: &Path, entry_id: &str, source: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut visited = std::collections::HashSet::new();
    visited.insert(entry_id.replace('\\', "/"));
    let mut queue = VecDeque::new();
    queue.push_back((entry_id.replace('\\', "/"), source.to_string()));
    while let Some((current_id, current_src)) = queue.pop_front() {
        let base_dir = Path::new(&current_id)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for spec in module_specifiers(&current_src) {
            // Bare specifiers are Lua's `require("lib")`; "pureengine" simply finds no
            // file and is skipped, keeping resolution confined to the project root.
            let joined = if base_dir.is_empty() {
                spec.clone()
            } else {
                format!("{base_dir}/{spec}")
            };
            let Some(rel) = normalize_relative(&joined) else {
                continue;
            };
            for candidate in [
                rel.clone(),
                format!("{rel}.lua"),
                format!("{rel}.ts"),
                format!("{rel}.js"),
            ] {
                let Ok(path) = crate::project::resolve_script_path(root, Path::new(&candidate))
                else {
                    continue;
                };
                if let Ok(text) = std::fs::read_to_string(&path) {
                    out.entry(candidate.clone()).or_insert_with(|| text.clone());
                    if visited.insert(candidate.clone()) {
                        queue.push_back((candidate, text));
                    }
                    break;
                }
            }
        }
    }
    out
}

/// Mark `entity` as owned by the script currently calling (refcounted by script id).
pub fn mark_owner(ctx: &mut EngineCtx, entity: bevy::ecs::entity::Entity) {
    let origin = ctx.session().origin.clone();
    let script = match &origin {
        crate::ctx::Origin::Script { script, .. } => Some(script.clone()),
        _ => None,
    };
    let exp_owner = ctx
        .session()
        .experiments
        .exp_id_for_origin(&origin)
        .map(|id| crate::experiments::ScopeId::Experiment(id).owner_key());
    if script.is_none() && exp_owner.is_none() {
        return;
    }
    if let Ok(mut target) = ctx.world().get_entity_mut(entity) {
        let mut owned = target
            .get::<crate::engine::ScriptOwned>()
            .cloned()
            .unwrap_or_default();
        if let Some(s) = script
            && !owned.0.contains(&s)
        {
            owned.0.push(s);
        }
        if let Some(e) = exp_owner
            && !owned.0.contains(&e)
        {
            owned.0.push(e);
        }
        target.insert(owned);
    }
}

/// Per-frame events the hub delivers. Anything else is a Bevy message name.
pub const EVENT_INIT: &str = "init";
pub const EVENT_UPDATE: &str = "update";

/// The one script runtime per engine. `!Send`: it owns VMs, so it lives as a non-send
/// resource and is only touched from the main thread.
pub struct ScriptHub {
    hosts: Vec<Box<dyn ScriptHost>>,
    config: ScriptsConfig,
    /// Host-side staging only (D-08): the authoritative folded store is
    /// `Session` (see `script.errors`); nothing reads this deque at runtime.
    errors: VecDeque<ScriptError>,
    last_watch: Instant,
    initialized: bool,
    /// Module contents each script was last loaded with (change detection for reload).
    loaded_modules: BTreeMap<String, BTreeMap<String, String>>,
}

impl std::fmt::Debug for ScriptHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptHub")
            .field("hosts", &self.hosts.len())
            .field("errors", &self.errors.len())
            .finish()
    }
}

struct OwnedSnapshot {
    entities: Vec<bevy::ecs::entity::Entity>,
    assets: Vec<(String, bevy::asset::UntypedAssetId)>,
}

impl ScriptHub {
    pub fn new(config: ScriptsConfig) -> Self {
        Self {
            hosts: Vec::new(),
            config,
            errors: VecDeque::new(),
            last_watch: Instant::now(),
            initialized: false,
            loaded_modules: BTreeMap::new(),
        }
    }

    pub fn add_host(&mut self, host: Box<dyn ScriptHost>) {
        let language = host.language();
        self.hosts.retain(|h| h.language() != language);
        self.hosts.push(host);
    }

    pub fn config(&self) -> &ScriptsConfig {
        &self.config
    }

    pub fn languages(&self) -> Vec<Language> {
        let mut languages: Vec<_> = self.hosts.iter().map(|h| h.language()).collect();
        languages.sort();
        languages
    }

    fn host_mut(&mut self, language: Language) -> Result<&mut Box<dyn ScriptHost>, EngineError> {
        let available = self.languages_or_none();
        // JS and TS share one QuickJS host; route Ts to the Js host.
        let wanted = if language == Language::Ts {
            Language::Js
        } else {
            language
        };
        self.hosts
            .iter_mut()
            .find(|h| h.language() == wanted)
            .ok_or_else(|| {
                EngineError::unsupported(format!(
                    "no script host for language `{}` in this build (available: {available})",
                    language.as_str()
                ))
            })
    }

    fn languages_or_none(&self) -> String {
        let languages = self.languages();
        if languages.is_empty() {
            "none".to_string()
        } else {
            languages
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Load `source` as script `id`, then deliver `init` to it if the app already started.
    pub fn load(
        &mut self,
        ctx: &mut EngineCtx,
        id: &str,
        source: &str,
    ) -> Result<ScriptInfo, EngineError> {
        let Some(language) = Language::from_path(Path::new(id)) else {
            return Err(EngineError::invalid_params(format!(
                "cannot tell the language of `{id}` from its extension; use .lua, .js or .ts"
            )));
        };
        let modules = match ctx.session().project.as_ref() {
            Some(project) => collect_modules(&project.root, id, source),
            None => BTreeMap::new(),
        };
        let result = self.host_mut(language)?.load(ctx, id, source, &modules);
        // Record the snapshot even when the load failed, otherwise a broken script
        // would look "changed" on every watch tick and reload in a loop.
        self.loaded_modules.insert(id.to_string(), modules);
        let info = result?;
        if self.initialized
            && let Err(err) =
                self.host_mut(language)?
                    .emit_to(ctx, id, EVENT_INIT, json!({ "late": true }))
        {
            ctx.log(
                crate::log_buffer::LogLevel::Warn,
                format!("`init` for `{id}` failed: {err}"),
            );
        }
        self.errors
            .retain(|e| !(e.script == id && e.event == "load"));
        Ok(info)
    }

    /// Emit the `unload` hook (errors are diagnostic only, never block).
    fn emit_unload(&mut self, ctx: &mut EngineCtx, id: &str, reason: &str) {
        for host in &mut self.hosts {
            if let Err(err) = host.emit_to(ctx, id, "unload", serde_json::json!({"reason": reason}))
            {
                ctx.log(
                    crate::log_buffer::LogLevel::Warn,
                    format!("`unload` hook for `{id}` failed: {err}"),
                );
            }
        }
    }
    /// Capture entities and runtime assets currently owned by `id`.
    fn snapshot_owned(&mut self, ctx: &mut EngineCtx, id: &str) -> OwnedSnapshot {
        let world = ctx.world();
        let mut q = bevy::ecs::query::QueryState::<(
            bevy::ecs::entity::Entity,
            &crate::engine::ScriptOwned,
        )>::new(world);
        let entities = q
            .iter(world)
            .filter(|(_, owned)| owned.0.iter().any(|o| o == id))
            .map(|(ent, _)| ent)
            .collect();
        let assets = world
            .get_resource::<crate::runtime_assets::RuntimeAssets>()
            .map(|store| {
                store
                    .keys_owned_by(id)
                    .into_iter()
                    .filter_map(|key| store.get(&key).map(|(handle, _)| (key, handle.id())))
                    .collect()
            })
            .unwrap_or_default();
        OwnedSnapshot { entities, assets }
    }

    /// Decrement ScriptOwned for `id` on snapshotted entities and drop unchanged runtime assets.
    fn cleanup_snapshot(&mut self, ctx: &mut EngineCtx, id: &str, snapshot: &OwnedSnapshot) {
        let world = ctx.world();
        let mut victims = Vec::new();
        let mut updates: Vec<(bevy::ecs::entity::Entity, Vec<String>)> = Vec::new();
        for &ent in &snapshot.entities {
            let Some(owned) = world.get::<crate::engine::ScriptOwned>(ent) else {
                continue;
            };
            if !owned.0.iter().any(|o| o == id) {
                continue;
            }
            let remaining: Vec<String> = owned
                .0
                .iter()
                .filter(|o| o.as_str() != id)
                .cloned()
                .collect();
            if remaining.is_empty() {
                victims.push(ent);
            } else {
                updates.push((ent, remaining));
            }
        }
        for (ent, remaining) in updates {
            if let Ok(mut e) = world.get_entity_mut(ent) {
                e.insert(crate::engine::ScriptOwned(remaining));
            }
        }
        for ent in victims {
            world.despawn(ent);
        }
        if let Some(mut assets) = world.get_resource_mut::<crate::runtime_assets::RuntimeAssets>() {
            for (key, old_id) in &snapshot.assets {
                if let Some((handle, _)) = assets.get(key)
                    && handle.id() == *old_id
                {
                    assets.remove(key);
                }
            }
        }
    }

    /// Decrement ScriptOwned for `id`; despawn entities whose owner list empties.
    fn cleanup_owned(&mut self, ctx: &mut EngineCtx, id: &str) {
        let snapshot = self.snapshot_owned(ctx, id);
        self.cleanup_snapshot(ctx, id, &snapshot);
    }
    pub fn unload(&mut self, ctx: &mut EngineCtx, id: &str) -> Result<ScriptInfo, EngineError> {
        for _host in &mut self.hosts {
            if let Some(info) = _host.list().into_iter().find(|s| s.id == id) {
                self.emit_unload(ctx, id, "unload");
                self.cleanup_owned(ctx, id);
                for host in &mut self.hosts {
                    host.unload(id);
                }
                self.errors.retain(|e| e.script != id);
                self.loaded_modules.remove(id);
                return Ok(info);
            }
        }
        Err(EngineError::not_found("script", id))
    }

    pub fn unload_all(&mut self) -> Vec<ScriptInfo> {
        let all = self.list();
        for host in &mut self.hosts {
            for info in &all {
                host.unload(&info.id);
            }
        }
        self.errors.clear();
        self.loaded_modules.clear();
        all
    }

    pub fn list(&self) -> Vec<ScriptInfo> {
        let mut all: Vec<_> = self.hosts.iter().flat_map(|h| h.list()).collect();
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    pub fn eval(
        &mut self,
        ctx: &mut EngineCtx,
        language: Language,
        code: &str,
        name: &str,
    ) -> Result<Value, EngineError> {
        self.host_mut(language)?.eval(ctx, code, name)
    }

    /// Deliver `init` to every loaded script exactly once.
    pub fn emit_init(&mut self, ctx: &mut EngineCtx) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.emit(ctx, EVENT_INIT, json!({}));
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Deliver an event to every loaded script, in every host.
    pub fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value) {
        for host in &mut self.hosts {
            host.emit(ctx, event, payload.clone());
        }
    }

    /// Staged errors (host-side only; authoritative store is `Session`).
    pub fn errors(&self) -> Vec<ScriptError> {
        self.errors.iter().cloned().collect()
    }

    /// Clear staged errors (host-side only).
    pub fn clear_errors(&mut self) -> usize {
        let count = self.errors.len();
        self.errors.clear();
        count
    }

    /// Record (or fold) a script failure into the staging deque.
    /// Runtime reporting goes through `EngineCtx::report_script_failure` into
    /// `Session`; this exists for host-side staging/tests (D-08).
    pub fn record_error(&mut self, error: ScriptError) {
        if let Some(existing) = self.errors.iter_mut().find(|e| {
            e.script == error.script && e.event == error.event && e.message == error.message
        }) {
            existing.count += 1;
            existing.frame = error.frame;
            return;
        }
        if self.errors.len() >= self.config.max_errors.max(1) {
            self.errors.pop_front();
        }
        self.errors.push_back(error);
    }

    /// Reload scripts whose files changed (if watching is enabled).
    pub fn poll_watch(&mut self, ctx: &mut EngineCtx, root: &Path) -> usize {
        if !self.config.watch {
            return 0;
        }
        if self.last_watch.elapsed().as_millis() < 250 {
            return 0;
        }
        self.last_watch = Instant::now();
        self.reload_changed(ctx, root)
    }

    /// Reload every script whose on-disk content changed. Returns how many were reloaded.
    pub fn reload_changed(&mut self, ctx: &mut EngineCtx, root: &Path) -> usize {
        let sources: Vec<(String, String)> = self
            .list()
            .into_iter()
            .filter(|info| matches!(info.status, ScriptStatus::Loaded | ScriptStatus::Error))
            .filter_map(|info| {
                let path = match crate::project::resolve_script_path(root, Path::new(&info.id)) {
                    Ok(path) => path,
                    Err(err) => {
                        if err.code == ErrorCode::InvalidParams {
                            ctx.log(
                                crate::log_buffer::LogLevel::Warn,
                                format!("hot reload of `{}` rejected: {}", info.id, err),
                            );
                        }
                        return None;
                    }
                };
                let source = std::fs::read_to_string(&path).ok()?;
                let unchanged = self.host_source_matches(&info.id, &source);
                let modules = collect_modules(root, &info.id, &source);
                let modules_unchanged = self.loaded_modules.get(&info.id) == Some(&modules);
                (!unchanged || !modules_unchanged).then_some((info.id, source))
            })
            .collect();
        let count = sources.len();
        for (id, source) in sources {
            if self.config.clean_on_reload {
                // Ratified ADR / scripting §10 decision (2026-12-24): execute candidate in the
                // real world after snapshotting pre-reload ownership. On success, clean only
                // previous entities/assets (preserving newly spawned ones). On failure, roll
                // back only objects newly created during the failed load (preserving v1).
                let prev = self.snapshot_owned(ctx, &id);
                match self.load(ctx, &id, &source) {
                    Ok(_) => self.cleanup_snapshot(ctx, &id, &prev),
                    Err(err) => {
                        let after = self.snapshot_owned(ctx, &id);
                        let delta = OwnedSnapshot {
                            entities: after
                                .entities
                                .into_iter()
                                .filter(|e| !prev.entities.contains(e))
                                .collect(),
                            assets: after
                                .assets
                                .into_iter()
                                .filter(|pair| !prev.assets.contains(pair))
                                .collect(),
                        };
                        self.cleanup_snapshot(ctx, &id, &delta);
                        ctx.log(
                            crate::log_buffer::LogLevel::Warn,
                            format!("hot reload of `{id}` failed: {err}"),
                        );
                    }
                }
            } else if let Err(err) = self.load(ctx, &id, &source) {
                ctx.log(
                    crate::log_buffer::LogLevel::Warn,
                    format!("hot reload of `{id}` failed: {err}"),
                );
            }
        }
        count
    }

    /// Ask every host whether its in-memory copy of `id` equals `source`.
    fn host_source_matches(&self, id: &str, source: &str) -> bool {
        self.hosts
            .iter()
            .any(|host| host.source_matches(id, source))
    }

    /// Collect optional JSON snapshots from every loaded script that registered `on_snapshot`.
    pub fn collect_snapshots(
        &mut self,
        ctx: &mut EngineCtx,
    ) -> Result<BTreeMap<String, Value>, EngineError> {
        let mut all = BTreeMap::new();
        for host in &mut self.hosts {
            let map = host.collect_snapshots(ctx)?;
            all.extend(map);
        }
        Ok(all)
    }

    /// Deliver `restore` hooks in deterministic script-id order across all hosts.
    /// Returns loaded script IDs that did NOT register a `restore` hook.
    pub fn dispatch_restore(
        &mut self,
        ctx: &mut EngineCtx,
        states: &BTreeMap<String, Value>,
        entity_map: &BTreeMap<String, String>,
        sim_step: u64,
        reason: &str,
    ) -> Vec<String> {
        let mut unmanaged = Vec::new();
        for host in &mut self.hosts {
            unmanaged.extend(host.dispatch_restore(ctx, states, entity_map, sim_step, reason));
        }
        unmanaged.sort();
        unmanaged.dedup();
        unmanaged
    }
}

impl ScriptHost for Box<dyn ScriptHost> {
    fn language(&self) -> Language {
        (**self).language()
    }
    fn load(
        &mut self,
        ctx: &mut EngineCtx,
        id: &str,
        source: &str,
        modules: &BTreeMap<String, String>,
    ) -> Result<ScriptInfo, EngineError> {
        (**self).load(ctx, id, source, modules)
    }
    fn unload(&mut self, id: &str) -> bool {
        (**self).unload(id)
    }
    fn list(&self) -> Vec<ScriptInfo> {
        (**self).list()
    }
    fn eval(&mut self, ctx: &mut EngineCtx, code: &str, name: &str) -> Result<Value, EngineError> {
        (**self).eval(ctx, code, name)
    }
    fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value) {
        (**self).emit(ctx, event, payload)
    }
    fn emit_to(
        &mut self,
        ctx: &mut EngineCtx,
        id: &str,
        event: &str,
        payload: Value,
    ) -> Result<(), EngineError> {
        (**self).emit_to(ctx, id, event, payload)
    }
    fn source_matches(&self, id: &str, source: &str) -> bool {
        (**self).source_matches(id, source)
    }
    fn watched_files(&self, id: &str) -> Vec<String> {
        (**self).watched_files(id)
    }
    fn collect_snapshots(
        &mut self,
        ctx: &mut EngineCtx,
    ) -> Result<BTreeMap<String, Value>, EngineError> {
        (**self).collect_snapshots(ctx)
    }
    fn dispatch_restore(
        &mut self,
        ctx: &mut EngineCtx,
        states: &BTreeMap<String, Value>,
        entity_map: &BTreeMap<String, String>,
        sim_step: u64,
        reason: &str,
    ) -> Vec<String> {
        (**self).dispatch_restore(ctx, states, entity_map, sim_step, reason)
    }
}

/// Turn a host error into a `SCRIPT_ERROR` with language context.
pub fn script_error(language: Language, event: &str, failure: ScriptFailure) -> EngineError {
    let mut details = json!({
        "language": language.as_str(),
        "event": event,
        "fatal": failure.fatal,
    });
    if let Some(line) = failure.line {
        details["line"] = json!(line);
    }
    if let Some(column) = failure.column {
        details["column"] = json!(column);
    }
    if let Some(source_line) = failure.source_line {
        details["source_line"] = json!(source_line);
    }
    EngineError::new(ErrorCode::ScriptError, failure.message).with_details(details)
}

/// Build the `update` payload shared by every host.
pub fn update_payload(dt: f64, elapsed: f64, frame: u64) -> Value {
    json!({ "dt": dt, "elapsed": elapsed, "frame": frame })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_modules_reads_relative_deps_only() {
        let root = std::env::temp_dir().join(format!("pure-modules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/lib.lua"), "return { answer = 42 }").unwrap();
        std::fs::write(root.join("scripts/util.js"), "export const n = 1;").unwrap();
        std::fs::write(root.join("outside.lua"), "return 1").unwrap();
        let source = r#"
local lib = require("lib")
local util = require("./util.js")
local bad = require("../../outside")
"#;
        let modules = collect_modules(&root, "scripts/main.lua", source);
        assert_eq!(
            modules.get("scripts/lib.lua").map(String::as_str),
            Some("return { answer = 42 }")
        );
        assert_eq!(
            modules.get("scripts/util.js").map(String::as_str),
            Some("export const n = 1;")
        );
        // Escaping the project root is never read.
        assert!(
            !modules.keys().any(|k| k.contains("outside")),
            "{modules:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_modules_recurses_and_breaks_cycles() {
        let root = std::env::temp_dir().join(format!("pure-modules-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scripts/sub")).unwrap();
        std::fs::write(
            root.join("scripts/a.lua"),
            r#"local b = require("./sub/b.lua")"#,
        )
        .unwrap();
        std::fs::write(
            root.join("scripts/sub/b.lua"),
            r#"local a = require("../a.lua")
local c = require("./c")"#,
        )
        .unwrap();
        std::fs::write(root.join("scripts/sub/c.lua"), "return 99").unwrap();
        let entry = r#"local a = require("./a.lua")"#;
        let modules = collect_modules(&root, "scripts/main.lua", entry);
        assert!(modules.contains_key("scripts/a.lua"), "{modules:?}");
        assert!(modules.contains_key("scripts/sub/b.lua"), "{modules:?}");
        assert!(modules.contains_key("scripts/sub/c.lua"), "{modules:?}");
        assert_eq!(
            modules.get("scripts/sub/c.lua").map(String::as_str),
            Some("return 99")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_modules_distinguishes_same_basename_across_subdirectories_e01_e02() {
        let root = std::env::temp_dir().join(format!("pure-modules-sub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scripts/a")).unwrap();
        std::fs::create_dir_all(root.join("scripts/b")).unwrap();
        std::fs::write(
            root.join("scripts/a/mod.ts"),
            r#"import { v } from "./utils"; export const a = v;"#,
        )
        .unwrap();
        std::fs::write(
            root.join("scripts/a/utils.ts"),
            "export const v: number = 1;",
        )
        .unwrap();
        std::fs::write(
            root.join("scripts/b/mod.ts"),
            r#"import { v } from "./utils"; export const b = v;"#,
        )
        .unwrap();
        std::fs::write(
            root.join("scripts/b/utils.ts"),
            "export const v: number = 2;",
        )
        .unwrap();
        let entry = r#"
import { a } from "./a/mod";
import { b } from "./b/mod";
"#;
        let modules = collect_modules(&root, "scripts/main.ts", entry);
        assert_eq!(
            modules.get("scripts/a/utils.ts").map(String::as_str),
            Some("export const v: number = 1;")
        );
        assert_eq!(
            modules.get("scripts/b/utils.ts").map(String::as_str),
            Some("export const v: number = 2;")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_relative_rejects_escapes() {
        assert_eq!(
            normalize_relative("scripts/./lib.lua").as_deref(),
            Some("scripts/lib.lua")
        );
        assert_eq!(
            normalize_relative("scripts/../tests/a.lua").as_deref(),
            Some("tests/a.lua")
        );
        assert_eq!(normalize_relative("../outside.lua"), None);
    }

    #[test]
    fn errors_fold_repeats_and_respect_the_cap() {
        let mut hub = ScriptHub::new(ScriptsConfig {
            max_errors: 2,
            ..ScriptsConfig::default()
        });
        let base = ScriptError {
            script: "a.lua".into(),
            language: Language::Lua,
            event: "update".into(),
            message: "boom".into(),
            line: None,
            column: None,
            source_line: None,
            frame: 1,
            count: 1,
        };
        hub.record_error(base.clone());
        hub.record_error(base.clone());
        hub.record_error(ScriptError {
            message: "other".into(),
            ..base.clone()
        });
        hub.record_error(ScriptError {
            message: "third".into(),
            ..base.clone()
        });
        let errors = hub.errors();
        // cap of 2 evicts the oldest ("base"); repeats of one message fold into one entry
        assert_eq!(errors.len(), 2);
        assert_eq!(
            errors
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>(),
            vec!["other", "third"]
        );
        assert_eq!(errors[0].count, 1);
    }

    #[test]
    fn reload_changed_preserves_owned_on_error_and_swaps_on_success() {
        struct FakeHost {
            scripts: BTreeMap<String, (ScriptInfo, String)>,
            spawned: Vec<bevy::ecs::entity::Entity>,
        }

        impl ScriptHost for FakeHost {
            fn language(&self) -> Language {
                Language::Lua
            }

            fn load(
                &mut self,
                ctx: &mut EngineCtx,
                id: &str,
                source: &str,
                _modules: &BTreeMap<String, String>,
            ) -> Result<ScriptInfo, EngineError> {
                if source.contains("SPAWN") {
                    let ent = ctx
                        .world()
                        .spawn(crate::engine::ScriptOwned(vec![id.to_string()]))
                        .id();
                    self.spawned.push(ent);
                }
                if source.contains("BROKEN") {
                    let info = ScriptInfo {
                        id: id.to_string(),
                        language: Language::Lua,
                        status: ScriptStatus::Error,
                        hooks: vec![],
                        load_ms: 0,
                        error: Some("syntax error".into()),
                    };
                    self.scripts
                        .insert(id.to_string(), (info, source.to_string()));
                    return Err(EngineError::new(ErrorCode::ScriptError, "syntax error"));
                }
                let info = ScriptInfo {
                    id: id.to_string(),
                    language: Language::Lua,
                    status: ScriptStatus::Loaded,
                    hooks: vec![],
                    load_ms: 0,
                    error: None,
                };
                self.scripts
                    .insert(id.to_string(), (info.clone(), source.to_string()));
                Ok(info)
            }

            fn unload(&mut self, id: &str) -> bool {
                self.scripts.remove(id).is_some()
            }

            fn list(&self) -> Vec<ScriptInfo> {
                self.scripts
                    .values()
                    .map(|(info, _)| info.clone())
                    .collect()
            }

            fn eval(
                &mut self,
                _ctx: &mut EngineCtx,
                _code: &str,
                _name: &str,
            ) -> Result<Value, EngineError> {
                Ok(Value::Null)
            }

            fn emit(&mut self, _ctx: &mut EngineCtx, _event: &str, _payload: Value) {}

            fn emit_to(
                &mut self,
                _ctx: &mut EngineCtx,
                _id: &str,
                _event: &str,
                _payload: Value,
            ) -> Result<(), EngineError> {
                Ok(())
            }

            fn source_matches(&self, id: &str, source: &str) -> bool {
                self.scripts
                    .get(id)
                    .is_some_and(|(_, saved)| saved == source)
            }
        }

        let root = std::env::temp_dir().join(format!("pure-reload-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        let entry = root.join("scripts/main.lua");
        std::fs::write(&entry, "v1 SPAWN").unwrap();

        let mut world = bevy::ecs::world::World::new();
        let registry = std::sync::Arc::new(crate::caps::build_registry());
        let mut session = crate::ctx::Session::new(registry);
        let mut hub = ScriptHub::new(ScriptsConfig {
            clean_on_reload: true,
            ..ScriptsConfig::default()
        });
        hub.add_host(Box::new(FakeHost {
            scripts: BTreeMap::new(),
            spawned: Vec::new(),
        }));

        let shared = world
            .spawn(crate::engine::ScriptOwned(vec![
                "scripts/main.lua".to_string(),
                "scripts/other.lua".to_string(),
            ]))
            .id();

        let old_ent = {
            let mut ctx = EngineCtx::new(&mut world, &mut session, &mut hub);
            let _ = ctx.in_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", "v1 SPAWN"));
            let mut q = ctx
                .world()
                .query::<(bevy::ecs::entity::Entity, &crate::engine::ScriptOwned)>();
            q.iter(ctx.world())
                .find(|(e, o)| *e != shared && o.0 == vec!["scripts/main.lua".to_string()])
                .map(|(e, _)| e)
                .expect("v1 entity spawned")
        };

        // Broken edit that spawns before throwing: old_ent stays and candidate is rolled back.
        std::fs::write(&entry, "SPAWN BROKEN").unwrap();
        {
            let mut ctx = EngineCtx::new(&mut world, &mut session, &mut hub);
            let reloaded = ctx.in_vm(|ctx, hub| hub.reload_changed(ctx, &root));
            assert_eq!(reloaded.unwrap(), 1);
        }
        assert!(
            world.get_entity(old_ent).is_ok(),
            "failed reload must preserve previously owned entity"
        );
        let surviving_after_fail = {
            let mut q = world.query::<(bevy::ecs::entity::Entity, &crate::engine::ScriptOwned)>();
            q.iter(&world)
                .filter(|(e, o)| *e != shared && o.0 == vec!["scripts/main.lua".to_string()])
                .count()
        };
        assert_eq!(
            surviving_after_fail, 1,
            "entity spawned by failed candidate reload must be rolled back"
        );
        assert_eq!(
            world.get::<crate::engine::ScriptOwned>(shared).unwrap().0,
            vec![
                "scripts/main.lua".to_string(),
                "scripts/other.lua".to_string()
            ]
        );

        // Fixed edit: old_ent is cleaned up, new_ent survives, shared drops only main.lua.
        std::fs::write(&entry, "v2 SPAWN").unwrap();
        {
            let mut ctx = EngineCtx::new(&mut world, &mut session, &mut hub);
            let reloaded = ctx.in_vm(|ctx, hub| hub.reload_changed(ctx, &root));
            assert_eq!(reloaded.unwrap(), 1);
        }
        assert!(
            world.get_entity(old_ent).is_err(),
            "successful reload with clean_on_reload must remove old owned entity"
        );
        assert_eq!(
            world.get::<crate::engine::ScriptOwned>(shared).unwrap().0,
            vec!["scripts/other.lua".to_string()]
        );
        let new_count = {
            let mut q = world.query::<(bevy::ecs::entity::Entity, &crate::engine::ScriptOwned)>();
            q.iter(&world)
                .filter(|(e, o)| *e != shared && o.0 == vec!["scripts/main.lua".to_string()])
                .count()
        };
        assert_eq!(
            new_count, 1,
            "newly spawned entity from successful reload must remain"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
