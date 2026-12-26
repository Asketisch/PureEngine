//! Lua 5.4 script host (`ScriptHost` implementation).
//!
//! Each script file gets its own isolated mlua `Lua` state with the safe standard
//! library subset (no `io`/`debug`/`ffi`; `os` reduced to time functions). Scripts see a
//! global `engine` object built from the capability registry: `engine.call(name, params)`
//! plus `engine.<group>.<name>(params)` proxies. `world.spawn` results are wrapped into
//! entity userdata with `:get()` / `:set()` / `:remove()` / `tostring` sugar.
//!
//! All engine access goes through `pureengine::bridge` with the *current script* as
//! origin, so permission checks and statistics apply exactly as for RPC calls.
//! Callbacks are time-boxed with a line hook and VM memory is capped.

#![forbid(unsafe_code)]
// See pure_spec/pureengine lib.rs: `EngineError` is 128B by design; boxed errors
// would ripple through every handler signature.
#![allow(clippy::result_large_err)]

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mlua::{
    Error as LuaError, Function, HookTriggers, Lua, LuaSerdeExt, MetaMethod, Result as LuaResult,
    StdLib, Table, UserData, UserDataFields, UserDataMethods, Value as LuaValue, VmState,
};
use pure_spec::{EngineError, ErrorCode, Value as JsonValue};
use serde_json::json;

use pureengine::{
    bridge,
    ctx::Origin,
    project::{Language, ScriptsConfig},
    script::{ScriptFailure, ScriptHost, ScriptInfo, ScriptStatus},
};

/// Compile a Lua chunk without executing its top-level code.
pub fn check_syntax(source: &str, name: &str) -> Result<(), String> {
    Lua::new()
        .load(source)
        .set_name(name)
        .into_function()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One loaded Lua script: its VM plus the Lua-side handler table.
struct LoadedScript {
    id: String,
    lua: Lua,
    /// Event name -> handler functions (Lua `engine.on` registrations).
    handlers: BTreeMap<String, Vec<Function>>,
    /// Source text (for hot-reload comparison).
    source: String,
    watched: Vec<String>,
    load_ms: u64,
    error: Option<String>,
}

/// Shared host state: scripts keyed by id, plus the runtime limits from the project.
pub struct LuaHost {
    scripts: BTreeMap<String, LoadedScript>,
    timeout_ms: u64,
    memory_mb: u64,
}

impl LuaHost {
    pub fn new(config: &ScriptsConfig) -> Self {
        Self {
            scripts: BTreeMap::new(),
            timeout_ms: config.timeout_ms.max(1),
            memory_mb: config.memory_mb.max(1),
        }
    }

    fn info_of(&self, script: &LoadedScript) -> ScriptInfo {
        ScriptInfo {
            id: script.id.clone(),
            language: Language::Lua,
            status: if script.error.is_some() {
                ScriptStatus::Error
            } else {
                ScriptStatus::Loaded
            },
            hooks: script.handlers.keys().cloned().collect(),
            load_ms: script.load_ms,
            error: script.error.clone(),
        }
    }

    fn report(&self, ctx: &mut pureengine::ctx::EngineCtx, script: &str, failure: ScriptFailure) {
        ctx.report_script_failure(script, Language::Lua, &failure);
    }

    /// Run a Lua callable under this host's limits, converting errors to ScriptFailure.
    fn run_guarded<R>(
        &self,
        lua: &Lua,
        deadline: Instant,
        f: impl FnOnce() -> LuaResult<R>,
    ) -> Result<R, ScriptFailure> {
        run_guarded_host(lua, deadline, self.timeout_ms, f)
    }
}

/// Free-function form so `emit_to` needs no `&self` borrow across VM execution.
fn run_guarded_host<R>(
    lua: &Lua,
    deadline: Instant,
    _timeout_ms: u64,
    f: impl FnOnce() -> LuaResult<R>,
) -> Result<R, ScriptFailure> {
    let _ = lua.set_hook(
        HookTriggers::new().every_nth_instruction(1000),
        move |_lua, _debug| {
            if Instant::now() > deadline {
                Err(LuaError::runtime("pureengine: script callback timeout"))
            } else {
                Ok(VmState::Continue)
            }
        },
    );
    let result = f();
    lua.remove_hook();
    match result {
        Ok(value) => Ok(value),
        Err(err) => Err(ScriptFailure {
            event: String::new(),
            message: format!("{err}"),
            line: None,
            column: None,
            source_line: None,
            fatal: false,
        }),
    }
}

impl ScriptHost for LuaHost {
    fn language(&self) -> Language {
        Language::Lua
    }

    fn load(
        &mut self,
        ctx: &mut pureengine::ctx::EngineCtx,
        id: &str,
        source: &str,
        modules: &BTreeMap<String, String>,
    ) -> Result<ScriptInfo, EngineError> {
        let started = Instant::now();
        let origin = Origin::script("lua", id);
        let lua = make_vm(self.timeout_ms, self.memory_mb, origin.clone())?;
        // Install the engine object for this VM.
        install_engine(&lua, id, origin.clone(), self.timeout_ms, modules)?;
        let chunk = lua.load(source).set_name(id);
        let mut failure: Option<ScriptFailure> = None;
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms);
        match self.run_guarded(&lua, deadline, || chunk.exec()) {
            Ok(()) => {}
            Err(mut err) => {
                err.event = "load".to_string();
                err.fatal = true;
                refine_failure(source, &mut err);
                failure = Some(err);
            }
        }
        let load_ms = started.elapsed().as_millis() as u64;
        let script = LoadedScript {
            id: id.to_string(),
            lua,
            handlers: BTreeMap::new(),
            source: source.to_string(),
            watched: modules.keys().cloned().collect(),
            load_ms,
            error: failure.as_ref().map(|f| f.message.clone()),
        };
        let fatal = failure.as_ref().map(|_| ()).is_some();
        let info = self.info_of(&script);
        let failure_owned = failure.take();
        self.scripts.insert(id.to_string(), script);
        if let Some(f) = failure_owned {
            self.report(ctx, id, f);
            if fatal {
                return Err(EngineError::new(
                    ErrorCode::ScriptError,
                    info.error
                        .clone()
                        .unwrap_or_else(|| "script failed to load".into()),
                ));
            }
        }
        // Re-read handlers from Lua state after successful load.
        if let Some(loaded) = self.scripts.get_mut(id) {
            loaded.handlers = read_handlers(&loaded.lua);
            return Ok(ScriptInfo {
                id: loaded.id.clone(),
                language: Language::Lua,
                status: if loaded.error.is_some() {
                    ScriptStatus::Error
                } else {
                    ScriptStatus::Loaded
                },
                hooks: loaded.handlers.keys().cloned().collect(),
                load_ms: loaded.load_ms,
                error: loaded.error.clone(),
            });
        }
        Ok(info)
    }

    fn unload(&mut self, id: &str) -> bool {
        self.scripts.remove(id).is_some()
    }

    fn list(&self) -> Vec<ScriptInfo> {
        self.scripts.values().map(|s| self.info_of(s)).collect()
    }

    fn eval(
        &mut self,
        ctx: &mut pureengine::ctx::EngineCtx,
        code: &str,
        name: &str,
    ) -> Result<JsonValue, EngineError> {
        let origin = Origin::script("lua", name);
        let lua = make_vm(self.timeout_ms, self.memory_mb, origin.clone())?;
        install_engine(
            &lua,
            name,
            origin.clone(),
            self.timeout_ms,
            &BTreeMap::new(),
        )?;
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms);
        let result = self.run_guarded(&lua, deadline, || {
            lua.load(code).set_name(name).eval::<LuaValue>()
        });
        match result {
            Ok(value) => lua
                .from_value(value)
                .map_err(|e| EngineError::internal(format!("eval result is not JSON: {e}"))),
            Err(f) => {
                self.report(ctx, name, f);
                Err(EngineError::new(ErrorCode::ScriptError, "eval failed"))
            }
        }
    }

    fn emit(&mut self, ctx: &mut pureengine::ctx::EngineCtx, event: &str, payload: JsonValue) {
        let ids: Vec<String> = self.scripts.keys().cloned().collect();
        for id in ids {
            let _ = self.emit_to(ctx, &id, event, payload.clone());
        }
    }

    fn emit_to(
        &mut self,
        ctx: &mut pureengine::ctx::EngineCtx,
        id: &str,
        event: &str,
        payload: JsonValue,
    ) -> Result<(), EngineError> {
        // Snapshot everything needed so no borrow of `script` is held across VM calls
        // (handlers may call back into the engine through the bridge).
        let (lua, handlers, in_error, source) = match self.scripts.get(id) {
            Some(script) => (
                script.lua.clone(),
                script.handlers.get(event).cloned().unwrap_or_default(),
                script.error.is_some(),
                script.source.clone(),
            ),
            None => return Err(EngineError::not_found("script", id)),
        };
        if in_error || handlers.is_empty() {
            return Ok(());
        }
        let value = lua
            .to_value(&payload)
            .map_err(|e| EngineError::internal(format!("payload encode failed: {e}")))?;
        for handler in handlers {
            let timeout_ms = self.timeout_ms;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let outcome = run_guarded_host(&lua, deadline, timeout_ms, || {
                handler.call::<LuaValue>(value.clone())
            });
            if let Err(mut f) = outcome {
                f.event = event.to_string();
                refine_failure(&source, &mut f);
                self.report(ctx, id, f);
            }
        }
        Ok(())
    }

    fn source_matches(&self, id: &str, source: &str) -> bool {
        self.scripts.get(id).is_some_and(|s| s.source == source)
    }

    fn watched_files(&self, id: &str) -> Vec<String> {
        self.scripts
            .get(id)
            .map(|s| s.watched.clone())
            .unwrap_or_default()
    }

    fn collect_snapshots(
        &mut self,
        ctx: &mut pureengine::ctx::EngineCtx,
    ) -> Result<BTreeMap<String, JsonValue>, EngineError> {
        let mut out = BTreeMap::new();
        let ids: Vec<String> = self.scripts.keys().cloned().collect();
        for id in ids {
            let Some(script) = self.scripts.get(&id) else {
                continue;
            };
            if script.error.is_some() {
                continue;
            }
            let lua = script.lua.clone();
            let source = script.source.clone();
            let Ok(LuaValue::Function(hook)) =
                lua.globals().get::<LuaValue>("__pure_snapshot_hook")
            else {
                continue;
            };
            let deadline = Instant::now() + Duration::from_millis(self.timeout_ms);
            let outcome = run_guarded_host(&lua, deadline, self.timeout_ms, || {
                let raw: LuaValue = hook.call(())?;
                let json: JsonValue = lua.from_value(raw).map_err(|e| {
                    mlua::Error::runtime(format!(
                        "on_snapshot must return JSON-serializable value: {e}"
                    ))
                })?;
                Ok(strip_markers(json))
            });
            match outcome {
                Ok(val) => {
                    out.insert(id, val);
                }
                Err(mut f) => {
                    f.event = "snapshot".to_string();
                    refine_failure(&source, &mut f);
                    self.report(ctx, &id, f.clone());
                    return Err(pureengine::script::script_error(
                        Language::Lua,
                        "snapshot",
                        f,
                    ));
                }
            }
        }
        Ok(out)
    }
}

/// Refine a failure's line/source info from the raw Lua error message.
fn refine_failure(
    source: &str,
    failure: &mut ScriptFailure,
) -> (Option<u32>, Option<u32>, Option<String>, String) {
    let (line, column, source_line, message) =
        lua_error_context(source, &LuaError::runtime(failure.message.clone()));
    if failure.line.is_none() {
        failure.line = line;
    }
    if failure.column.is_none() {
        failure.column = column;
    }
    if failure.source_line.is_none() {
        failure.source_line = source_line.clone();
    }
    (
        failure.line,
        failure.column,
        failure.source_line.clone(),
        message,
    )
}

fn read_handlers(lua: &Lua) -> BTreeMap<String, Vec<Function>> {
    let mut out: BTreeMap<String, Vec<Function>> = BTreeMap::new();
    let Ok(globals) = lua.globals().get::<Table>("__pure_handlers") else {
        return out;
    };
    for pair in globals.pairs::<String, Table>() {
        let Ok((event, list)) = pair else { continue };
        let mut fns = Vec::new();
        for f in list.sequence_values::<Function>().flatten() {
            fns.push(f);
        }
        if !fns.is_empty() {
            out.insert(event, fns);
        }
    }
    out
}

fn make_vm(_timeout_ms: u64, memory_mb: u64, _origin: Origin) -> Result<Lua, EngineError> {
    let libs = StdLib::COROUTINE | StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
    let lua = Lua::new_with(libs, mlua::LuaOptions::default())
        .map_err(|e| EngineError::internal(format!("cannot create Lua state: {e}")))?;
    let _ = lua.set_memory_limit((memory_mb as usize) * 1024 * 1024);
    let globals = lua.globals();
    // Narrow `os` to time helpers only.
    let os = lua.create_table().map_err(lua_err)?;
    let clock = lua
        .create_function(|_, ()| {
            Ok(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0))
        })
        .map_err(lua_err)?;
    os.set("clock", clock).map_err(lua_err)?;
    let time_fn = lua
        .create_function(|_, ()| {
            Ok(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as f64)
                .unwrap_or(0.0))
        })
        .map_err(lua_err)?;
    os.set("time", time_fn).map_err(lua_err)?;
    globals.set("os", os).map_err(lua_err)?;
    // print goes to the structured log; stderr stays clean for RPC stdout.
    let print_fn = lua
        .create_function(|lua, args: mlua::Variadic<LuaValue>| {
            let parts: Vec<String> = args.iter().map(|v| lua_value_string(lua, v)).collect();
            let text = parts.join("\t");
            let _ = bridge::with_active(|ctx| {
                let origin = ctx.session().origin.label();
                ctx.session().log.info_from(&origin, text.clone());
            });
            Ok(())
        })
        .map_err(lua_err)?;
    globals.set("print", print_fn).map_err(lua_err)?;
    // require(): only "pureengine" plus project-relative modules are resolved by Lua itself.
    let pure = lua.create_table().map_err(lua_err)?;
    globals.set("pureengine", pure).map_err(lua_err)?;
    Ok(lua)
}

fn lua_value_string(lua: &Lua, value: &LuaValue) -> String {
    match value {
        LuaValue::String(s) => s
            .to_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|_| "<binary>".into()),
        LuaValue::Integer(i) => i.to_string(),
        LuaValue::Number(n) => format!("{n}"),
        LuaValue::Boolean(b) => b.to_string(),
        LuaValue::Nil => "nil".to_string(),
        LuaValue::Table(_) => "table".to_string(),
        LuaValue::Function(_) => "function".to_string(),
        LuaValue::UserData(_) | LuaValue::LightUserData(_) => "userdata".to_string(),
        LuaValue::Thread(_) => "thread".to_string(),
        _ => {
            let _ = lua;
            "value".to_string()
        }
    }
}

fn strip_markers(v: JsonValue) -> JsonValue {
    match v {
        JsonValue::Object(mut m) => {
            if let Some(inner) = m.remove("__pure_array") {
                return match strip_markers(inner) {
                    JsonValue::Object(map) if map.is_empty() => JsonValue::Array(Vec::new()),
                    other => other,
                };
            }
            if let Some(inner) = m.remove("__pure_object") {
                return match strip_markers(inner) {
                    JsonValue::Array(arr) if arr.is_empty() => {
                        JsonValue::Object(serde_json::Map::new())
                    }
                    other => other,
                };
            }
            JsonValue::Object(
                m.into_iter()
                    .map(|(k, val)| (k, strip_markers(val)))
                    .collect(),
            )
        }
        JsonValue::Array(a) => JsonValue::Array(a.into_iter().map(strip_markers).collect()),
        other => other,
    }
}

fn install_engine(
    lua: &Lua,
    entry_id: &str,
    origin: Origin,
    _timeout_ms: u64,
    modules: &BTreeMap<String, String>,
) -> Result<(), EngineError> {
    let globals = lua.globals();
    let pure: Table = globals.get("pureengine").map_err(lua_err)?;
    // engine.call(name, params)
    let origin_call = origin.clone();
    let call_fn = lua
        .create_function(move |lua, (name, params): (String, LuaValue)| {
            let params: JsonValue = strip_markers(
                lua.from_value(params)
                    .map_err(|e| mlua::Error::runtime(format!("params are not JSON: {e}")))?,
            );
            let result = bridge::call_as(origin_call.clone(), &name, params)
                .map_err(|e| mlua::Error::runtime(format!("{:?}: {}", e.code, e.message)))?;
            lua.to_value(&result)
        })
        .map_err(lua_err)?;
    pure.set("call", call_fn).map_err(lua_err)?;
    pure.set(
        "array",
        lua.create_function(|lua, t: LuaValue| {
            let m = lua.create_table()?;
            m.set("__pure_array", t.clone())?;
            Ok(m)
        })
        .map_err(lua_err)?,
    )
    .map_err(lua_err)?;
    pure.set(
        "object",
        lua.create_function(|lua, t: LuaValue| {
            let m = lua.create_table()?;
            m.set("__pure_object", t.clone())?;
            Ok(m)
        })
        .map_err(lua_err)?,
    )
    .map_err(lua_err)?;
    // engine.on(event, handler) — recorded in a private registry table read back after load.
    let handlers = lua.create_table().map_err(lua_err)?;
    globals.set("__pure_handlers", handlers).map_err(lua_err)?;
    let on_fn = lua
        .create_function(|lua, (event, handler): (String, Function)| {
            let table: Table = lua.globals().get("__pure_handlers")?;
            let list: Table = match table.get(event.clone())? {
                LuaValue::Table(t) => t,
                _ => {
                    let t = lua.create_table()?;
                    table.set(event.clone(), t.clone())?;
                    t
                }
            };
            let n = list.len()?;
            list.set(n + 1, handler)?;
            Ok(())
        })
        .map_err(lua_err)?;
    pure.set("on", on_fn).map_err(lua_err)?;
    let on_snapshot_fn = lua
        .create_function(|lua, handler: Function| {
            lua.globals().set("__pure_snapshot_hook", handler)?;
            Ok(())
        })
        .map_err(lua_err)?;
    pure.set("on_snapshot", on_snapshot_fn).map_err(lua_err)?;
    let flow_table = lua.create_table().map_err(lua_err)?;
    let stage_fn = lua
        .create_function(|_, (_stage_id, cb): (String, mlua::Function)| cb.call::<LuaValue>(()))
        .map_err(lua_err)?;
    flow_table.set("stage", stage_fn).map_err(lua_err)?;
    pure.set("flow", flow_table).map_err(lua_err)?;
    // engine.log.{trace,debug,info,warn,error} — a sub-table (group proxies below would
    // otherwise overwrite it with log.* capabilities, which is also fine: both are merged).
    let log_table = lua.create_table().map_err(lua_err)?;
    pure.set("log", log_table.clone()).map_err(lua_err)?;
    for (level_name, level) in [
        ("trace", pureengine::log_buffer::LogLevel::Trace),
        ("debug", pureengine::log_buffer::LogLevel::Debug),
        ("info", pureengine::log_buffer::LogLevel::Info),
        ("warn", pureengine::log_buffer::LogLevel::Warn),
        ("error", pureengine::log_buffer::LogLevel::Error),
    ] {
        let origin_log = origin.clone();
        let f = lua
            .create_function(move |lua, args: mlua::Variadic<LuaValue>| {
                let parts: Vec<String> = args.iter().map(|v| lua_value_string(lua, v)).collect();
                let text = parts.join(" ");
                let _ = bridge::with_active(|ctx| {
                    let _ = &origin_log;
                    ctx.session()
                        .log
                        .log(level, Some(&origin_log.label()), text);
                });
                Ok(())
            })
            .map_err(lua_err)?;
        log_table.set(level_name, f).map_err(lua_err)?;
    }
    // Group proxies: engine.<group>.<name>(params) derived from the live catalog.
    let catalog = bridge::catalog().unwrap_or_default();
    install_group_proxies(lua, &pure, &catalog, origin)?;
    // Entity userdata type.
    register_entity(lua)?;
    // require(): "pureengine", else a module captured at load time (project-relative only).
    let pure_clone = pure.clone();
    let module_map: BTreeMap<String, String> = modules.clone();
    let entry_id_owned = entry_id.replace('\\', "/");
    let require_fn = lua
        .create_function(move |lua, name: String| -> mlua::Result<LuaValue> {
            if name == "pureengine" {
                return Ok(LuaValue::Table(pure_clone.clone()));
            }
            let caller = lua
                .inspect_stack(1, |debug| {
                    debug
                        .source()
                        .source
                        .map(|s| s.trim_start_matches('@').replace('\\', "/"))
                })
                .flatten()
                .filter(|s| !s.is_empty() && !s.starts_with('='))
                .unwrap_or_else(|| entry_id_owned.clone());
            let mut candidates: Vec<String> = Vec::new();
            for base_file in [caller.as_str(), entry_id_owned.as_str()] {
                let base_dir = Path::new(base_file)
                    .parent()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let joined = if base_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{base_dir}/{name}")
                };
                if let Some(rel) = pureengine::script::normalize_relative(&joined) {
                    candidates.push(rel.clone());
                    candidates.push(format!("{rel}.lua"));
                }
            }
            if let Some(rel) = pureengine::script::normalize_relative(&name) {
                candidates.push(rel.clone());
                candidates.push(format!("{rel}.lua"));
            }
            let suffix = format!("/{name}.lua");
            for spec in module_map.keys() {
                if spec.ends_with(&suffix) {
                    candidates.push(spec.clone());
                }
            }
            for candidate in candidates {
                if let Some(source) = module_map.get(&candidate) {
                    return lua.load(source.as_str()).set_name(candidate).eval::<LuaValue>();
                }
            }
            Err(mlua::Error::runtime(format!(
                "module not found: {name} (only pureengine and project-relative modules inside the project are loadable)"
            )))
        })
        .map_err(lua_err)?;
    globals.set("require", require_fn).map_err(lua_err)?;
    globals.set("engine", pure).map_err(lua_err)?;
    Ok(())
}

fn install_group_proxies(
    lua: &Lua,
    pure: &Table,
    catalog: &[(String, String)],
    origin: Origin,
) -> Result<(), EngineError> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, _) in catalog {
        if let Some((group, short)) = name.split_once('.') {
            groups
                .entry(group.to_string())
                .or_default()
                .push(short.to_string());
        }
    }
    for (group, shorts) in groups {
        let table = lua.create_table().map_err(lua_err)?;
        for short in shorts {
            let full = format!("{group}.{short}");
            let origin_fn = origin.clone();
            let full_name = full.clone();
            let f = lua
                .create_function(move |lua, params: LuaValue| {
                    let params: JsonValue = if matches!(params, LuaValue::Nil) {
                        JsonValue::Null
                    } else {
                        strip_markers(lua.from_value(params).map_err(|e| {
                            mlua::Error::runtime(format!("params are not JSON: {e}"))
                        })?)
                    };
                    let result =
                        bridge::call_as(origin_fn.clone(), &full_name, params).map_err(|e| {
                            mlua::Error::runtime(format!("{:?}: {}", e.code, e.message))
                        })?;
                    if full_name == "world.spawn" {
                        wrap_result(lua, &result)
                    } else {
                        lua.to_value(&result)
                    }
                })
                .map_err(lua_err)?;
            table.set(short, f).map_err(lua_err)?;
        }
        // Merge into any existing table (e.g. engine.log levels installed above).
        let existing: LuaValue = pure.get(group.as_str()).map_err(lua_err)?;
        if let LuaValue::Table(existing_table) = existing {
            for pair in table.pairs::<String, LuaValue>() {
                let Ok((k, v)) = pair else { continue };
                existing_table.set(k, v).map_err(lua_err)?;
            }
        } else {
            pure.set(group, table).map_err(lua_err)?;
        }
    }
    Ok(())
}

/// Wrap a capability result for Lua: world.spawn results become Entity userdata.
fn wrap_result(lua: &Lua, result: &JsonValue) -> LuaResult<LuaValue> {
    if let Some(entity) = result.get("entity").and_then(|v| v.as_str()) {
        // Heuristic: spawn-shaped results carry entity + components.
        if result.get("components").is_some() {
            let ud = lua.create_userdata(EntityHandle {
                id: entity.to_string(),
            })?;
            return Ok(LuaValue::UserData(ud));
        }
    }
    lua.to_value(result)
}

/// Entity userdata: `id`, `:get(comp)`, `:set({...})`, `:remove(comp)`, `tostring()`.
#[derive(Clone)]
pub struct EntityHandle {
    pub id: String,
}

impl UserData for EntityHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("id", |_, this| Ok(this.id.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("get", |lua, this, name: String| {
            let result = bridge::call(
                "world.get",
                json!({ "entity": this.id, "components": [name] }),
            )
            .map_err(|e| mlua::Error::runtime(format!("{:?}: {}", e.code, e.message)))?;
            let components = result.get("components").cloned().unwrap_or(JsonValue::Null);
            lua.to_value(&components)
        });
        methods.add_method("set", |lua, this, params: LuaValue| {
            let params: JsonValue = strip_markers(
                lua.from_value(params)
                    .map_err(|e| mlua::Error::runtime(format!("params are not JSON: {e}")))?,
            );
            let wrapped = json!({ "entity": this.id, "components": params });
            bridge::call("world.set", wrapped)
                .map_err(|e| mlua::Error::runtime(format!("{:?}: {}", e.code, e.message)))?;
            Ok(())
        });
        methods.add_method("remove", |_lua, this, name: String| {
            bridge::call(
                "world.remove",
                json!({ "entity": this.id, "components": [name] }),
            )
            .map_err(|e| mlua::Error::runtime(format!("{:?}: {}", e.code, e.message)))?;
            Ok(())
        });
        methods.add_method("despawn", |_lua, this, ()| {
            bridge::call("world.despawn", json!({ "entity": this.id }))
                .map_err(|e| mlua::Error::runtime(format!("{:?}: {}", e.code, e.message)))?;
            Ok(())
        });
        methods.add_meta_method(MetaMethod::ToString, |_, this, _: mlua::Value| {
            Ok::<String, LuaError>(this.id.clone())
        });
    }
}

fn register_entity(lua: &Lua) -> Result<(), EngineError> {
    // Force metatable creation by creating and dropping a probe userdata.
    let _ = lua
        .create_userdata(EntityHandle { id: String::new() })
        .map_err(lua_err)?;
    Ok(())
}

fn lua_err(e: LuaError) -> EngineError {
    EngineError::internal(format!("lua host: {e}"))
}

/// Parse `file:line: message` (and optional column) out of an mlua error.
fn lua_error_context(
    source: &str,
    err: &LuaError,
) -> (Option<u32>, Option<u32>, Option<String>, String) {
    let text = err.to_string();
    let (message, line) = parse_lua_message(&text);
    let line_no = line.and_then(|n| if n >= 1 { Some(n as u32) } else { None });
    let source_line = line_no
        .and_then(|n| source.lines().nth((n as usize).saturating_sub(1)))
        .map(|s| s.to_string());
    (line_no, None, source_line, message)
}

fn parse_lua_message(text: &str) -> (String, Option<usize>) {
    // Common mlua shapes: "scripts/main.lua:12: attempt to ..."
    let trimmed = text.trim();
    if let Some(rest) = trimmed.rsplit_once(':') {
        // Walk back over ":<num>" segments.
        let mut s = trimmed;
        let mut line: Option<usize> = None;
        for _ in 0..2 {
            let Some((head, tail)) = s.rsplit_once(':') else {
                break;
            };
            match tail.trim().parse::<usize>() {
                Ok(n) => {
                    if line.is_none() {
                        line = Some(n);
                    }
                    s = head;
                }
                Err(_) => break,
            }
        }
        let cleaned = s.trim();
        // Strip a leading "file.lua" chunk name if present as "file.lua: message" leftovers.
        let message = cleaned.to_string();
        let _ = rest;
        return (message, line);
    }
    (trimmed.to_string(), None)
}

/// Build a host from project script config.
pub fn lua_host(config: &ScriptsConfig) -> Box<dyn ScriptHost> {
    Box::new(LuaHost::new(config))
}

/// Default host (used by tests and the CLI).
pub fn default_host() -> Box<dyn ScriptHost> {
    Box::new(LuaHost::new(&ScriptsConfig::default()))
}

// Keep Arc/Mutex referenced for future shared-state use without warnings.
#[allow(dead_code)]
fn _keep(_: Arc<Mutex<()>>) {}
