// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
use pure_spec::json;
use pureengine::{
    caps::TestCtx,
    engine::{Engine, EngineConfig, Hosts},
    project::LoadedProject,
};
use pureengine_js::js_host;

fn run_with_js(script: &str, id: &str, frames: u64) -> (i32, Vec<String>) {
    let manifest = format!(
        r#"
[project]
name = "js-test"
entry = "{id}"
dimension = "2d"

[window]
width = 128
height = 96

[scripts]
watch = false

[time]
fixed_delta = 0.016666666666666666
"#
    );
    let config = pureengine::project::Project::parse(&manifest).expect("parse");
    let project = LoadedProject {
        config,
        root: std::env::temp_dir(),
    };
    let mut engine_config = EngineConfig::no_render();
    engine_config.apply_project(&project);
    engine_config.frames = Some(frames);
    engine_config.fixed_dt = Some(1.0 / 60.0);
    engine_config.rpc = true;
    let mut hosts = Hosts::default();
    hosts
        .scripts
        .push(js_host(&pureengine::project::ScriptsConfig::default()));
    let mut engine = Engine::build(engine_config, hosts).expect("build");
    engine.push_request(pure_spec::rpc::Request {
        jsonrpc: "2.0".into(),
        id: Some(pure_spec::rpc::RequestId::Number(1)),
        method: "script.load".into(),
        params: Some(json!({ "source": script, "id": id })),
    });
    engine.push_request(pure_spec::rpc::Request {
        jsonrpc: "2.0".into(),
        id: Some(pure_spec::rpc::RequestId::Number(2)),
        method: "app.step".into(),
        params: Some(json!({ "frames": 3 })),
    });
    engine.push_request(pure_spec::rpc::Request {
        jsonrpc: "2.0".into(),
        id: Some(pure_spec::rpc::RequestId::Number(3)),
        method: "script.errors".into(),
        params: Some(json!({})),
    });
    let code = engine.run();
    let out = engine.take_output();
    (code, out)
}

#[test]
fn js_init_spawns_and_updates() {
    let script = r#"
engine.on("init", () => {
  engine.world.spawn({ components: { Name: "hero", Transform: { translation: [0, 0, 0] } } });
});
engine.on("update", (ev) => { engine.log.info("frame " + ev.frame); });
"#;
    let (code, out) = run_with_js(script, "scripts/main.js", 6);
    assert_eq!(code, 0, "{out:?}");
    assert!(
        out.iter().any(|l| l.contains("\"id\":1")),
        "load response: {out:?}"
    );
    let has_error = out.iter().any(|l| l.contains("SCRIPT_ERROR"));
    assert!(!has_error, "unexpected script error: {out:?}");
}

#[test]
fn ts_types_are_stripped_and_load() {
    let script = r#"
type Ev = { frame: number };
const hero: string = "ts-hero";
engine.on("init", (): void => {
  engine.world.spawn({ components: { Name: hero, Transform: { translation: [1, 2, 0] } } });
});
engine.on("update", (ev: Ev) => { engine.log.info("f" + ev.frame); });
"#;
    let (code, out) = run_with_js(script, "scripts/main.ts", 5);
    assert_eq!(code, 0, "{out:?}");
    assert!(
        out.iter().any(|l| l.contains("\"id\":1")),
        "ts load: {out:?}"
    );
    assert!(
        !out.iter().any(|l| l.contains("SCRIPT_ERROR")),
        "ts errors: {out:?}"
    );
}

#[test]
fn js_runtime_error_is_folded() {
    let script = r#"engine.on("update", () => { throw new Error("boom"); });"#;
    let (code, out) = run_with_js(script, "scripts/main.js", 4);
    assert_eq!(code, 0, "engine survives: {out:?}");
    assert!(
        out.iter()
            .any(|l| l.contains("\"id\":3") && l.contains("boom")),
        "folded: {out:?}"
    );
}

#[test]
fn js_eval_and_entity_object() {
    // eval arithmetic via TestCtx hub
    let mut ctx = TestCtx::new();
    let value = ctx
        .with(|ctx, hub| {
            hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
            ctx.with_vm(|ctx, hub| {
                hub.eval(ctx, pureengine::project::Language::Js, "1 + 2", "eval.js")
            })
        })
        .expect("session")
        .expect("eval ok");
    assert_eq!(value, json!(3));

    // entity object: spawn via group proxy returns entity with get/set/remove
    let mut ctx2 = TestCtx::new();
    let ok = ctx2.with(|ctx, hub| {
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        ctx.with_vm(|ctx, hub| {
            hub.eval(ctx, pureengine::project::Language::Js,
                "const e = engine.world.spawn({components:{Name:'e1', Transform:{translation:[0,0,0]}}}); e.set({Name:'e2'}); const g = e.get('Name'); g.Name === 'e2'",
                "eval.js")
        })
    }).expect("session").expect("eval ok");
    assert_eq!(ok, json!(true));
}

#[test]
fn js_sandbox_denies_bare_import() {
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        ctx.with_vm(|ctx, hub| {
            hub.eval(
                ctx,
                pureengine::project::Language::Js,
                "import fs from 'node:fs'; typeof fs",
                "eval.js",
            )
        })
    });
    // eval uses ctx.eval (script mode) - import may be syntax error or denied; either way not ok true
    if let Some(Ok(_)) = result {
        panic!("bare import must not succeed")
    }
}

#[test]
fn js_import_pureengine_module() {
    let script = r#"
import { engine } from "pureengine";
engine.on("init", () => { engine.log.info("mod-ok"); });
"#;
    let (code, out) = run_with_js(script, "scripts/main.js", 3);
    assert_eq!(code, 0, "{out:?}");
    assert!(
        out.iter().any(|l| l.contains("\"id\":1")),
        "module load: {out:?}"
    );
    assert!(
        !out.iter().any(|l| l.contains("SCRIPT_ERROR")),
        "module errors: {out:?}"
    );
}

#[test]
fn js_timeout_interrupts_loop() {
    let script = r#"engine.on("update", () => { let x = 0; while (true) { x += 1; } });"#;
    let config = pureengine::project::ScriptsConfig {
        timeout_ms: 50,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.js", script));
        assert!(loaded.is_ok(), "{loaded:?}");
        ctx.with_vm(|ctx, hub| {
            hub.emit(
                ctx,
                "update",
                json!({ "dt": 0.016, "elapsed": 0.0, "frame": 1 }),
            );
            Ok::<(), pure_spec::EngineError>(())
        })
    });
    assert!(result.is_some());
    let errors = ctx
        .with(|ctx, _| ctx.session().script_errors().len())
        .expect("session");
    assert!(errors >= 1, "timeout error recorded: {errors}");
}

#[test]
fn js_memory_cap_fails_oversized_allocation_and_engine_recovers() {
    // G-03: a 1 MiB QuickJS memory limit must turn an oversized allocation
    // into a folded script error, not a crash; engine must stay usable.
    let script = r#"
engine.on("update", () => {
  const chunks = [];
  for (let i = 0; i < 200; i++) chunks.push("x".repeat(16384));
  if (chunks.length === 0) throw new Error("unreachable");
});
"#;
    let config = pureengine::project::ScriptsConfig {
        memory_mb: 1,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.js", script));
        assert!(loaded.is_ok(), "{loaded:?}");
        ctx.with_vm(|ctx, hub| {
            hub.emit(
                ctx,
                "update",
                json!({ "dt": 0.016, "elapsed": 0.0, "frame": 1 }),
            );
            Ok::<(), pure_spec::EngineError>(())
        })
    });
    assert!(result.is_some());
    let errors = ctx
        .with(|ctx, _| ctx.session().script_errors().to_vec())
        .expect("session");
    assert!(
        errors
            .iter()
            .any(|e| e.message.to_ascii_lowercase().contains("mem")),
        "expected a memory-limit script error, got: {errors:?}"
    );
}

#[test]
fn js_memory_cap_allows_small_allocation() {
    let script = r#"
engine.on("update", () => {
  const s = "y".repeat(1024);
  if (s.length !== 1024) throw new Error("len");
});
"#;
    let config = pureengine::project::ScriptsConfig {
        memory_mb: 64,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.js", script));
        assert!(loaded.is_ok(), "{loaded:?}");
        ctx.with_vm(|ctx, hub| {
            hub.emit(
                ctx,
                "update",
                json!({ "dt": 0.016, "elapsed": 0.0, "frame": 1 }),
            );
            Ok::<(), pure_spec::EngineError>(())
        })
    });
    assert!(result.is_some());
    let errors = ctx
        .with(|ctx, _| ctx.session().script_errors().len())
        .expect("session");
    assert_eq!(
        errors, 0,
        "small allocation under 64 MiB cap must not error"
    );
}

#[test]
fn js_hot_reload_picks_up_changed_file_and_skips_unchanged() {
    // G-03: reload_changed must (a) return 0 when the file is unchanged,
    // (b) return 1 after the file changes, and (c) run the new code.
    // Note: TestCtx::with builds a fresh hub per call, so the whole reload
    // sequence must happen inside one `with` closure (as in a real frame).
    let dir = std::env::temp_dir().join(format!("pure-hot-reload-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("scripts")).expect("mkdir");
    let id = "scripts/main.js";
    let v1 = r#"engine.on("update", () => { engine.log.info("reload-marker-v1"); });"#;
    let v2 = r#"engine.on("update", () => { engine.log.info("reload-marker-v2"); });"#;
    let path = dir.join(id);
    std::fs::write(&path, v1).expect("write v1");

    type R = Result<(usize, usize, usize, Vec<String>), pure_spec::EngineError>;
    let mut ctx = TestCtx::new();
    let out = ctx.with(|ctx, hub| -> Option<R> {
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        Some(ctx.with_vm(|ctx, hub| {
            hub.load(ctx, id, v1)?;
            hub.emit(
                ctx,
                "update",
                json!({ "dt": 0.016, "elapsed": 0.0, "frame": 1 }),
            );
            let unchanged = hub.reload_changed(ctx, &dir);
            std::fs::write(&path, v2).expect("write v2");
            let changed = hub.reload_changed(ctx, &dir);
            hub.emit(
                ctx,
                "update",
                json!({ "dt": 0.016, "elapsed": 0.0, "frame": 2 }),
            );
            let again = hub.reload_changed(ctx, &dir);
            let markers = ctx
                .session()
                .log
                .tail(
                    50,
                    pureengine::log_buffer::LogLevel::Info,
                    Some("reload-marker"),
                )
                .0
                .iter()
                .map(|e| e.message.clone())
                .collect::<Vec<_>>();
            Ok((unchanged, changed, again, markers))
        }))
    });
    let Ok((unchanged1, changed, again, msgs)) =
        out.expect("session").expect("hot reload sequence")
    else {
        panic!("hot reload sequence failed")
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(unchanged1, 0, "unchanged file must not reload");
    assert_eq!(changed, 1, "changed file must reload exactly once");
    assert_eq!(again, 0, "second poll with no change must reload nothing");
    assert!(
        msgs.iter().any(|m| m.contains("reload-marker-v1")),
        "v1 marker missing: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("reload-marker-v2")),
        "v2 marker missing (hot reload did not run new code): {msgs:?}"
    );
    assert_eq!(
        msgs.iter()
            .filter(|m| m.contains("reload-marker-v2"))
            .count(),
        1,
        "v2 must run exactly once, got: {msgs:?}"
    );
}
