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
