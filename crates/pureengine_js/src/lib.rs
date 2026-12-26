//! JavaScript / TypeScript script host (`ScriptHost` implementation).
//!
//! Each script file gets its own QuickJS `Runtime` + `Context` (one VM per file).
//! TypeScript sources are parsed and type-stripped with oxc into plain JS first.
//! A small module resolver restricts `import` to the virtual `pureengine` module
//! and in-memory sources. Scripts see `engine.call`, `engine.<group>.<name>`,
//! `engine.on(event, handler)` and `engine.log.*`; spawn results become entity
//! objects with `get`/`set`/`remove`. Every engine call goes through the bridge
//! under the script's Origin.

#![forbid(unsafe_code)]
// See pure_spec lib.rs: `EngineError` is 128B by design.
#![allow(clippy::result_large_err)]

pub mod ast_analyze;
pub mod spec_driver;
pub use ast_analyze::{JsAstFact, JsAstFacts, analyze_script_ast};

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pure_spec::{EngineError, ErrorCode, Value as JsonValue};
use rquickjs::{
    Array, Context, Ctx, Error as JsError, Object, Runtime, Value as JsValue,
    function::{Function, Opt, Rest},
    loader::{ImportAttributes, Loader, Resolver},
    module::{Declared, Module},
};
use serde_json::{Map as JsonMap, json};

use pureengine::{
    bridge,
    ctx::Origin,
    project::{Language, ScriptsConfig},
    script::{ScriptFailure, ScriptHost, ScriptInfo, ScriptStatus},
};

struct LoadedScript {
    id: String,
    #[allow(dead_code)]
    runtime: Runtime,
    context: Context,
    deadline: Arc<Mutex<Instant>>,
    hooks: Vec<String>,
    watched: Vec<String>,
    source: String,
    load_ms: u64,
    error: Option<String>,
}

pub struct JsHost {
    scripts: BTreeMap<String, LoadedScript>,
    timeout_ms: u64,
    memory_mb: u64,
}

impl JsHost {
    pub fn new(config: &ScriptsConfig) -> Self {
        Self {
            scripts: BTreeMap::new(),
            timeout_ms: config.timeout_ms.max(1),
            memory_mb: config.memory_mb.max(1),
        }
    }

    fn info_of(&self, s: &LoadedScript) -> ScriptInfo {
        ScriptInfo {
            id: s.id.clone(),
            language: if s.id.ends_with(".ts") || s.id.ends_with(".mts") || s.id.ends_with(".cts") {
                Language::Ts
            } else {
                Language::Js
            },
            status: if s.error.is_some() {
                ScriptStatus::Error
            } else {
                ScriptStatus::Loaded
            },
            hooks: s.hooks.clone(),
            load_ms: s.load_ms,
            error: s.error.clone(),
        }
    }

    fn report(&self, ctx: &mut pureengine::ctx::EngineCtx, script: &str, failure: ScriptFailure) {
        let lang = Language::from_path(Path::new(script)).unwrap_or(Language::Js);
        ctx.report_script_failure(script, lang, &failure);
    }

    fn make_runtime(
        &self,
        timeout_ms: u64,
        sources: BTreeMap<String, String>,
    ) -> Result<(Runtime, Context, Arc<Mutex<Instant>>), EngineError> {
        let runtime = Runtime::new()
            .map_err(|e| EngineError::internal(format!("cannot create JS runtime: {e}")))?;
        runtime.set_memory_limit((self.memory_mb as usize) * 1024 * 1024);
        runtime.set_max_stack_size(1024 * 1024);
        let deadline = Arc::new(Mutex::new(
            Instant::now() + Duration::from_millis(timeout_ms),
        ));
        let interrupt_deadline = deadline.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            interrupt_deadline
                .lock()
                .map_or(true, |deadline| Instant::now() > *deadline)
        })));
        let shared_sources = Arc::new(sources);
        runtime.set_loader(
            PureResolver {
                sources: shared_sources.clone(),
            },
            PureLoader {
                sources: shared_sources,
            },
        );
        let context = Context::full(&runtime)
            .map_err(|e| EngineError::internal(format!("cannot create JS context: {e}")))?;
        Ok((runtime, context, deadline))
    }
}

impl ScriptHost for JsHost {
    fn language(&self) -> Language {
        Language::Js
    }

    fn load(
        &mut self,
        ctx: &mut pureengine::ctx::EngineCtx,
        id: &str,
        source: &str,
        modules: &BTreeMap<String, String>,
    ) -> Result<ScriptInfo, EngineError> {
        let started = Instant::now();
        let origin = Origin::script("js", id);
        let js_source = transpile(source, id)?;
        let mut sources = BTreeMap::new();
        for (spec, text) in modules {
            let is_ts = spec.ends_with(".ts") || spec.ends_with(".mts") || spec.ends_with(".cts");
            let body = if is_ts {
                transpile(text, spec)?
            } else {
                text.clone()
            };
            sources.insert(spec.clone(), body);
        }
        sources.insert(id.to_string(), js_source.clone());
        let (runtime, context, deadline) = self.make_runtime(self.timeout_ms, sources)?;
        let mut load_error: Option<String> = None;
        let load_result: Result<(), EngineError> = context.with(|ctx| {
            install_engine(&ctx, origin.clone(), deadline.clone(), self.timeout_ms)?;
            reset_deadline(&deadline, self.timeout_ms);
            match Module::evaluate(ctx.clone(), id, js_source) {
                Ok(promise) => {
                    // Drive pending jobs so top-level code and promise rejections surface synchronously.
                    match promise.finish::<()>() {
                        Ok(()) => Ok::<(), EngineError>(()),
                        Err(JsError::WouldBlock) => Ok::<(), EngineError>(()),
                        Err(e) => Err(js_engine_err(&ctx, &e)),
                    }
                }
                Err(e) => Err(js_engine_err(&ctx, &e)),
            }
        });
        if let Err(e) = load_result {
            load_error = Some(e.message.clone());
            let failure = ScriptFailure {
                event: "load".to_string(),
                message: e.message.clone(),
                line: None,
                column: None,
                source_line: None,
                fatal: true,
            };
            self.report(ctx, id, failure);
        }
        reset_deadline(&deadline, self.timeout_ms);
        let hooks = read_hooks(&context);
        let watched: Vec<String> = modules.keys().cloned().collect();
        let load_ms = started.elapsed().as_millis() as u64;
        let script = LoadedScript {
            id: id.to_string(),
            runtime,
            context,
            deadline,
            hooks,
            watched,
            source: source.to_string(),
            load_ms,
            error: load_error.clone(),
        };
        let info = self.info_of(&script);
        self.scripts.insert(id.to_string(), script);
        if let Some(msg) = load_error {
            return Err(EngineError::new(ErrorCode::ScriptError, msg));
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
        let origin = Origin::script("js", name);
        let language = Language::from_path(Path::new(name)).unwrap_or(Language::Js);
        let js_source = transpile(code, name)?;
        let _ = language;
        let (runtime, context, deadline) = self.make_runtime(self.timeout_ms, BTreeMap::new())?;
        let _ = runtime;
        let result = context.with(|ctx| {
            install_engine(&ctx, origin, deadline.clone(), self.timeout_ms)?;
            reset_deadline(&deadline, self.timeout_ms);
            let value: JsValue = ctx
                .eval(js_source.as_str())
                .map_err(|e| js_engine_err(&ctx, &e))?;
            js_value_to_json(&value)
        });
        match result {
            Ok(v) => Ok(v),
            Err(e) => {
                self.report(
                    ctx,
                    name,
                    ScriptFailure {
                        event: "eval".to_string(),
                        message: e.message.clone(),
                        line: None,
                        column: None,
                        source_line: None,
                        fatal: false,
                    },
                );
                Err(e)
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
        let (context, deadline, has_error) = match self.scripts.get(id) {
            Some(s) => (s.context.clone(), s.deadline.clone(), s.error.is_some()),
            None => return Err(EngineError::not_found("script", id)),
        };
        if has_error {
            return Ok(());
        }
        reset_deadline(&deadline, self.timeout_ms);
        let failures = context.with(|ctx| {
            let payload_value = json_to_js(&ctx, &payload);
            let dispatch: Function = match ctx.globals().get("__pure_dispatch") {
                Ok(f) => f,
                Err(_) => return Vec::new(),
            };
            let call: Result<JsValue<'_>, JsError> = dispatch.call((event, payload_value));
            let mut failures = take_failures(&ctx);
            if let Err(err) = call {
                failures.push(ScriptFailure {
                    message: js_error_message(&ctx, &err),
                    ..Default::default()
                });
            }
            // Drain ready microtasks synchronously inside the callback boundary (scripting.md §8);
            // the runtime interrupt handler enforces the same timeout deadline.
            if let Err(err) = ctx.drain_jobs() {
                failures.push(ScriptFailure {
                    message: format!("microtask error: {err:?}"),
                    ..Default::default()
                });
            }
            failures
        });
        for mut f in failures {
            if f.event.is_empty() {
                f.event = event.to_string();
            }
            self.report(ctx, id, f);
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
            let (context, deadline, has_error) = match self.scripts.get(&id) {
                Some(s) => (s.context.clone(), s.deadline.clone(), s.error.is_some()),
                None => continue,
            };
            if has_error {
                continue;
            }
            reset_deadline(&deadline, self.timeout_ms);
            let collected: Result<Option<JsonValue>, EngineError> = context.with(|js_ctx| {
                let Ok(hook) = js_ctx.globals().get::<_, Function>("__pure_snapshot_hook") else {
                    return Ok(None);
                };
                reset_deadline(&deadline, self.timeout_ms);
                let val: JsValue = hook.call(()).map_err(|e| js_engine_err(&js_ctx, &e))?;
                let _ = js_ctx.drain_jobs();
                let json = js_value_to_json(&val)?;
                Ok(Some(json))
            });
            match collected {
                Ok(Some(val)) => {
                    out.insert(id, val);
                }
                Ok(None) => {}
                Err(err) => {
                    self.report(
                        ctx,
                        &id,
                        ScriptFailure {
                            event: "snapshot".to_string(),
                            message: err.message.clone(),
                            line: None,
                            column: None,
                            source_line: None,
                            fatal: false,
                        },
                    );
                    return Err(err);
                }
            }
        }
        Ok(out)
    }
}

fn read_hooks(context: &Context) -> Vec<String> {
    let mut out = Vec::new();
    context.with(|ctx| {
        let hooks: Object = match ctx.globals().get("__pure_hooks") {
            Ok(v) => v,
            Err(_) => return,
        };
        if let Ok(keys) = hooks.keys().collect::<Result<Vec<String>, _>>() {
            out = keys;
        }
    });
    out
}

fn take_failures(ctx: &Ctx<'_>) -> Vec<ScriptFailure> {
    let mut out = Vec::new();
    let obj: Object = match ctx.globals().get("__pure_failures") {
        Ok(v) => v,
        Err(_) => return out,
    };
    let len: u32 = obj.get("length").unwrap_or(0);
    for i in 0..len {
        if let Ok(msg) = obj.get::<u32, String>(i) {
            out.push(ScriptFailure {
                event: String::new(),
                message: msg,
                line: None,
                column: None,
                source_line: None,
                fatal: false,
            });
        }
    }
    let _ = obj.set("length", 0u32);
    out
}

pub(crate) fn reset_deadline(deadline: &Mutex<Instant>, timeout_ms: u64) {
    if let Ok(mut deadline) = deadline.lock() {
        *deadline = Instant::now() + Duration::from_millis(timeout_ms);
    }
}

fn install_engine<'js>(
    ctx: &Ctx<'js>,
    origin: Origin,
    deadline: Arc<Mutex<Instant>>,
    timeout_ms: u64,
) -> Result<(), EngineError> {
    let globals = ctx.globals();
    let je_ctx = ctx.clone();
    let je = move |e: JsError| js_engine_err(&je_ctx, &e);
    let engine = Object::new(ctx.clone()).map_err(&je)?;
    let origin_call = origin.clone();
    let call_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>,
              name: String,
              params: Opt<JsValue<'js>>|
              -> Result<JsValue<'js>, JsError> {
            let params = params
                .0
                .as_ref()
                .map(js_value_to_json)
                .transpose()
                .map_err(|e| map_err(&c, e))?
                .unwrap_or(json!({}));
            let result =
                bridge::call_as(origin_call.clone(), &name, params).map_err(|e| map_err(&c, e))?;
            Ok(json_to_js(&c, &result))
        },
    )
    .map_err(&je)?;
    engine.set("call", call_fn).map_err(&je)?;
    let on_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>, event: String, handler: Function<'js>| {
            let hooks: Object = match c.globals().get("__pure_hooks") {
                Ok(v) => v,
                Err(_) => {
                    let o = Object::new(c.clone())?;
                    c.globals().set("__pure_hooks", o.clone())?;
                    o
                }
            };
            let key = format!("__pure_handler_{event}");
            let arr: Object = match c.globals().get::<String, Object>(key.clone()) {
                Ok(existing) => existing,
                Err(_) => {
                    let a = Object::new(c.clone())?;
                    c.globals().set(key.clone(), a.clone())?;
                    a
                }
            };
            let count: u32 = arr.get("length").unwrap_or(0);
            arr.set(count, handler)?;
            arr.set("length", count + 1)?;
            hooks.set(event, true)?;
            Ok::<(), JsError>(())
        },
    )
    .map_err(&je)?;
    engine.set("on", on_fn).map_err(&je)?;
    let on_snapshot_fn = Function::new(ctx.clone(), move |c: Ctx<'js>, handler: Function<'js>| {
        c.globals().set("__pure_snapshot_hook", handler)?;
        Ok::<(), JsError>(())
    })
    .map_err(&je)?;
    engine.set("on_snapshot", on_snapshot_fn).map_err(&je)?;
    let flow_obj = Object::new(ctx.clone()).map_err(&je)?;
    let stage_fn = Function::new(
        ctx.clone(),
        |_c: Ctx<'js>, _stage_id: String, cb: rquickjs::Function<'js>| {
            cb.call::<(), JsValue<'js>>(())
        },
    )
    .map_err(&je)?;
    flow_obj.set("stage", stage_fn).map_err(&je)?;
    engine.set("flow", flow_obj).map_err(&je)?;
    let log_obj = Object::new(ctx.clone()).map_err(&je)?;
    engine.set("log", log_obj.clone()).map_err(&je)?;
    for level_name in ["trace", "debug", "info", "warn", "error"] {
        let origin_log = origin.clone();
        let level = match level_name {
            "trace" => pureengine::log_buffer::LogLevel::Trace,
            "debug" => pureengine::log_buffer::LogLevel::Debug,
            "warn" => pureengine::log_buffer::LogLevel::Warn,
            "error" => pureengine::log_buffer::LogLevel::Error,
            _ => pureengine::log_buffer::LogLevel::Info,
        };
        let f = Function::new(
            ctx.clone(),
            move |_c: Ctx<'js>, args: Rest<JsValue<'js>>| {
                let parts: Vec<String> = args.iter().map(js_display).collect();
                let text = parts.join(" ");
                let label = origin_log.label();
                let _ = bridge::with_active(|ctx| {
                    ctx.session().log.log(level, Some(&label), text.clone());
                });
                Ok::<(), JsError>(())
            },
        )
        .map_err(&je)?;
        log_obj.set(level_name, f).map_err(&je)?;
    }
    let catalog = bridge::catalog().unwrap_or_default();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, _) in &catalog {
        if let Some((group, short)) = name.split_once('.') {
            groups
                .entry(group.to_string())
                .or_default()
                .push(short.to_string());
        }
    }
    for (group, shorts) in &groups {
        let table: Object = match engine.get::<&str, Object>(group.as_str()) {
            Ok(existing) => existing,
            Err(_) => {
                let t = Object::new(ctx.clone()).map_err(&je)?;
                engine.set(group.as_str(), t.clone()).map_err(&je)?;
                t
            }
        };
        for short in shorts {
            let full = format!("{group}.{short}");
            let origin_fn = origin.clone();
            let f = Function::new(
                ctx.clone(),
                move |c: Ctx<'js>, params: Opt<JsValue<'js>>| {
                    let params = params
                        .0
                        .as_ref()
                        .map(js_value_to_json)
                        .transpose()
                        .map_err(|e| map_err(&c, e))?
                        .unwrap_or(json!({}));
                    let result = bridge::call_as(origin_fn.clone(), &full, params)
                        .map_err(|e| map_err(&c, e))?;
                    if full == "world.spawn" {
                        wrap_result(&c, &result)
                    } else {
                        Ok(json_to_js(&c, &result))
                    }
                },
            )
            .map_err(&je)?;
            table.set(short.as_str(), f).map_err(&je)?;
        }
    }
    let dispatch = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>, event: String, payload: JsValue<'js>| {
            let key = format!("__pure_handler_{event}");
            let failures: Object = match c.globals().get("__pure_failures") {
                Ok(v) => v,
                Err(_) => {
                    let o = Object::new(c.clone())?;
                    c.globals().set("__pure_failures", o.clone())?;
                    o
                }
            };
            if let Ok(arr) = c.globals().get::<String, Object>(key) {
                let len: u32 = arr.get("length").unwrap_or(0);
                for i in 0..len {
                    let f: Function = match arr.get::<u32, Function>(i) {
                        Ok(f) => f,
                        Err(_) => continue,
                    };
                    reset_deadline(&deadline, timeout_ms);
                    if let Err(e) = f.call::<_, JsValue>((payload.clone(),)) {
                        let cur: u32 = failures.get("length").unwrap_or(0);
                        let _ = failures.set(cur, js_error_message(&c, &e));
                        let _ = failures.set("length", cur + 1);
                    }
                }
            }
            Ok::<(), JsError>(())
        },
    )
    .map_err(&je)?;
    globals.set("__pure_dispatch", dispatch).map_err(&je)?;
    let empty_hooks = Object::new(ctx.clone()).map_err(&je)?;
    globals.set("__pure_hooks", empty_hooks).map_err(&je)?;
    let failures = Object::new(ctx.clone()).map_err(&je)?;
    let _ = failures.set("length", 0u32);
    globals.set("__pure_failures", failures).map_err(&je)?;
    globals.set("engine", engine).map_err(&je)?;
    Ok(())
}

fn wrap_result<'js>(ctx: &Ctx<'js>, result: &JsonValue) -> Result<JsValue<'js>, JsError> {
    if let Some(entity) = result.get("entity").and_then(|v| v.as_str())
        && result.get("components").is_some()
    {
        let obj = Object::new(ctx.clone())?;
        obj.set("entity", entity)?;
        let entity_id = entity.to_string();
        let get_fn = Function::new(ctx.clone(), move |c: Ctx<'js>, name: String| {
            let result = bridge::call(
                "world.get",
                json!({ "entity": entity_id, "components": [name] }),
            )
            .map_err(|e| map_err(&c, e))?;
            let components = result.get("components").cloned().unwrap_or(JsonValue::Null);
            Ok::<JsValue<'js>, JsError>(json_to_js(&c, &components))
        })?;
        obj.set("get", get_fn)?;
        let set_id = entity.to_string();
        let set_fn = Function::new(ctx.clone(), move |c: Ctx<'js>, params: JsValue<'js>| {
            let params = js_value_to_json(&params).map_err(|e| map_err(&c, e))?;
            bridge::call(
                "world.set",
                json!({ "entity": set_id, "components": params }),
            )
            .map_err(|e| map_err(&c, e))?;
            Ok::<JsValue<'js>, JsError>(JsValue::new_undefined(c.clone()))
        })?;
        obj.set("set", set_fn)?;
        let rem_id = entity.to_string();
        let rem_fn = Function::new(ctx.clone(), move |c: Ctx<'js>, name: String| {
            bridge::call(
                "world.remove",
                json!({ "entity": rem_id, "components": [name] }),
            )
            .map_err(|e| map_err(&c, e))?;
            Ok::<JsValue<'js>, JsError>(JsValue::new_undefined(c.clone()))
        })?;
        obj.set("remove", rem_fn)?;
        return Ok(obj.into());
    }
    Ok(json_to_js(ctx, result))
}

fn json_to_js<'js>(ctx: &Ctx<'js>, value: &JsonValue) -> JsValue<'js> {
    match value {
        JsonValue::Null => JsValue::new_null(ctx.clone()),
        JsonValue::Bool(b) => JsValue::new_bool(ctx.clone(), *b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                JsValue::new_number(ctx.clone(), i as f64)
            } else if let Some(u) = n.as_u64() {
                JsValue::new_number(ctx.clone(), u as f64)
            } else {
                JsValue::new_float(ctx.clone(), n.as_f64().unwrap_or(0.0))
            }
        }
        JsonValue::String(s) => match rquickjs::String::from_str(ctx.clone(), s) {
            Ok(v) => v.into(),
            Err(_) => JsValue::new_undefined(ctx.clone()),
        },
        JsonValue::Array(items) => {
            let arr = Array::new(ctx.clone()).expect("array object");
            for (i, item) in items.iter().enumerate() {
                let _ = arr.set(i, json_to_js(ctx, item));
            }
            arr.into()
        }
        JsonValue::Object(map) => {
            let obj = Object::new(ctx.clone()).expect("object");
            for (k, v) in map {
                let _ = obj.set(k.as_str(), json_to_js(ctx, v));
            }
            obj.into()
        }
    }
}

fn js_value_to_json<'js>(value: &JsValue<'js>) -> Result<JsonValue, EngineError> {
    fn convert<'js>(
        value: &JsValue<'js>,
        ancestors: &mut Vec<JsValue<'js>>,
    ) -> Result<JsonValue, EngineError> {
        if value.is_undefined() || value.is_null() {
            return Ok(JsonValue::Null);
        }
        if let Some(b) = value.as_bool() {
            return Ok(JsonValue::Bool(b));
        }
        if let Some(i) = value.as_int() {
            return Ok(json!(i));
        }
        if let Some(f) = value.as_float() {
            return serde_json::Number::from_f64(f)
                .map(JsonValue::Number)
                .ok_or_else(|| {
                    EngineError::new(
                        ErrorCode::ScriptError,
                        "non-finite numbers cannot be converted to JSON",
                    )
                });
        }
        if let Some(s) = value.as_string() {
            return Ok(JsonValue::String(s.to_string().unwrap_or_default()));
        }
        if value.is_big_int() || value.is_function() {
            return Err(EngineError::new(
                ErrorCode::ScriptError,
                "functions and bigint values cannot be converted to JSON",
            ));
        }
        if ancestors.len() >= 128 {
            return Err(EngineError::new(
                ErrorCode::ScriptError,
                "JSON value nesting exceeds 128 levels",
            ));
        }
        if ancestors.contains(value) {
            return Err(EngineError::new(
                ErrorCode::ScriptError,
                "cyclic values cannot be converted to JSON",
            ));
        }
        let obj: Object<'_> = match value.clone().into_object() {
            Some(o) => o,
            None => {
                return Err(EngineError::new(
                    ErrorCode::ScriptError,
                    "unsupported JS value in JSON",
                ));
            }
        };
        ancestors.push(value.clone());
        let converted = (|| {
            if value.is_array() {
                let len: u32 = obj.get("length").map_err(|e| {
                    EngineError::new(ErrorCode::ScriptError, format!("array length: {e}"))
                })?;
                let mut items = Vec::new();
                for i in 0..len {
                    let item: JsValue = obj.get(i).map_err(|e| {
                        EngineError::new(ErrorCode::ScriptError, format!("array access: {e}"))
                    })?;
                    items.push(convert(&item, ancestors)?);
                }
                return Ok(JsonValue::Array(items));
            }
            let mut map = JsonMap::new();
            let keys = obj
                .keys()
                .collect::<Result<Vec<String>, _>>()
                .map_err(|e| {
                    EngineError::new(ErrorCode::ScriptError, format!("object keys: {e}"))
                })?;
            for key in keys {
                let v: JsValue = obj.get(key.as_str()).map_err(|e| {
                    EngineError::new(ErrorCode::ScriptError, format!("field access: {e}"))
                })?;
                map.insert(key, convert(&v, ancestors)?);
            }
            Ok(JsonValue::Object(map))
        })();
        ancestors.pop();
        converted
    }
    convert(value, &mut Vec::new())
}

fn js_display(value: &JsValue<'_>) -> String {
    if value.is_undefined() {
        return "undefined".to_string();
    }
    if value.is_null() {
        return "null".to_string();
    }
    if let Some(s) = value.as_string() {
        return s.to_string().unwrap_or_default();
    }
    if let Some(i) = value.as_int() {
        return i.to_string();
    }
    if let Some(f) = value.as_float() {
        return format!("{f}");
    }
    if let Some(b) = value.as_bool() {
        return b.to_string();
    }
    "[object]".to_string()
}

fn js_error_message(ctx: &Ctx<'_>, e: &JsError) -> String {
    match e {
        JsError::Exception => {
            let v = ctx.catch();
            if v.is_null() || v.is_undefined() {
                return format!(
                    "{} (the exception has no details; memory allocation may have failed)",
                    js_display(&v)
                );
            }
            if let Some(s) = v.as_string() {
                return s.to_string().unwrap_or_else(|_| "unknown JS error".into());
            }
            if let Some(obj) = v.clone().into_object() {
                if let Some(ex) = rquickjs::Exception::from_object(obj.clone())
                    && let Some(m) = ex.message()
                {
                    return m;
                }
                if let Ok(Some(m)) =
                    obj.get::<&str, Option<rquickjs::convert::Coerced<String>>>("message")
                {
                    return m.0;
                }
            }
            js_display(&v)
        }
        other => format!("{other}"),
    }
}

fn map_err(ctx: &Ctx<'_>, e: EngineError) -> JsError {
    match rquickjs::String::from_str(ctx.clone(), &format!("{:?}: {}", e.code, e.message)) {
        Ok(s) => ctx.throw(s.into()),
        Err(ex) => ex,
    }
}

fn js_engine_err(ctx: &Ctx<'_>, e: &JsError) -> EngineError {
    EngineError::new(ErrorCode::ScriptError, js_error_message(ctx, e))
}

/// Transpile TS to JS with oxc (type stripping). JS also goes through the pipeline
/// so the loader always sees plain JS.
pub fn transpile(source: &str, path: &str) -> Result<String, EngineError> {
    use oxc_allocator::Allocator;
    use oxc_codegen::Codegen;
    use oxc_parser::Parser;
    use oxc_transformer::{TransformOptions, Transformer};
    let allocator = Allocator::default();
    let source_type = source_type_for(path);
    let ret = Parser::new(&allocator, source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = &ret.diagnostics[0];
        return Err(EngineError::new(
            ErrorCode::ScriptError,
            format!("oxc parse error in {path}: {first}"),
        ));
    }
    let mut program = ret.program;
    // Transformer requires real scoping data (empty Scoping panics in traversal for some syntax).
    let (scoping, _nodes) = {
        let ret2 = oxc_semantic::SemanticBuilder::new().build(&program);
        ret2.semantic.into_scoping_and_nodes()
    };
    let options = TransformOptions::default();
    Transformer::new(&allocator, Path::new(path), &options)
        .build_with_scoping(scoping, &mut program);
    Ok(Codegen::new().build(&program).code)
}

fn source_type_for(path: &str) -> oxc_span::SourceType {
    use oxc_span::SourceType;
    if path.ends_with(".ts") || path.ends_with(".mts") || path.ends_with(".cts") {
        SourceType::ts()
    } else if path.ends_with(".mjs") || path.ends_with(".js") {
        SourceType::mjs()
    } else {
        SourceType::unambiguous()
    }
}

fn normalize_module_path(joined: &str) -> Option<String> {
    let normalized = joined.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub(crate) fn resolve_relative_module(
    sources: &BTreeMap<String, String>,
    base: &str,
    specifier: &str,
) -> Option<String> {
    if !specifier.starts_with('.') && !specifier.starts_with('/') {
        return None;
    }
    let base_norm = base.replace('\\', "/");
    let base_dir = Path::new(&base_norm)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let joined = if specifier.starts_with('/') || base_dir.is_empty() {
        specifier.trim_start_matches('/').to_string()
    } else {
        format!("{base_dir}/{specifier}")
    };
    if let Some(rel) = normalize_module_path(&joined) {
        for cand in [
            rel.clone(),
            format!("{rel}.ts"),
            format!("{rel}.js"),
            format!("{rel}.mts"),
            format!("{rel}.mjs"),
            format!("{rel}.cts"),
            format!("{rel}.cjs"),
        ] {
            if sources.contains_key(&cand) {
                return Some(cand);
            }
        }
    }
    if sources.contains_key(specifier) {
        return Some(specifier.to_string());
    }
    for ext in [".ts", ".js", ".mts", ".mjs"] {
        let with_ext = format!("{specifier}{ext}");
        if sources.contains_key(&with_ext) {
            return Some(with_ext);
        }
    }
    None
}

struct PureResolver {
    sources: Arc<BTreeMap<String, String>>,
}

impl Resolver for PureResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        specifier: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String, JsError> {
        if specifier == "pureengine" {
            return Ok(specifier.to_string());
        }
        if specifier.starts_with('.') || specifier.starts_with('/') {
            // Canonical resolution against importer's base path (fixes E-01 & E-02).
            if let Some(hit) = resolve_relative_module(&self.sources, base, specifier) {
                return Ok(hit);
            }
            Ok(specifier.to_string())
        } else {
            Err(
                match rquickjs::String::from_str(
                    ctx.clone(),
                    &format!(
                        "module not allowed: {specifier} (only pureengine and relative imports are allowed)"
                    ),
                ) {
                    Ok(s) => ctx.throw(s.into()),
                    Err(ex) => ex,
                },
            )
        }
    }
}

struct PureLoader {
    sources: Arc<BTreeMap<String, String>>,
}

impl Loader for PureLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        specifier: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>, JsError> {
        if specifier == "pureengine" {
            return Module::declare(
                ctx.clone(),
                "pureengine",
                "export const engine = globalThis.engine; export default globalThis.engine;",
            );
        }
        match self.sources.get(specifier) {
            Some(source) => Module::declare(ctx.clone(), specifier.to_string(), source.clone()),
            None => Err(
                match rquickjs::String::from_str(
                    ctx.clone(),
                    &format!(
                        "module not found: {specifier} (only in-memory and pureengine imports are supported)"
                    ),
                ) {
                    Ok(s) => ctx.throw(s.into()),
                    Err(ex) => ex,
                },
            ),
        }
    }
}

/// Build a host from project script config.
pub fn js_host(config: &ScriptsConfig) -> Box<dyn ScriptHost> {
    Box::new(JsHost::new(config))
}

/// Default host (used by tests and the CLI).
pub fn default_host() -> Box<dyn ScriptHost> {
    Box::new(JsHost::new(&ScriptsConfig::default()))
}
