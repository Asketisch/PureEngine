// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
use pure_spec::json;
use pureengine::{
    caps::TestCtx,
    engine::{Engine, EngineConfig, Hosts},
};
use pureengine_js::js_host;

fn run_with_js(script: &str, id: &str, frames: u64) -> (i32, Vec<String>) {
    let mut engine_config = EngineConfig::no_render();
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
fn js_capabilities_preserve_arrays_and_optional_arguments() {
    let mut ctx = TestCtx::new();
    let value = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        ctx.with_vm(|ctx, hub| hub.eval(ctx, pureengine::project::Language::Js,
            "Array.isArray(engine.input.state().keys) && engine.input.state().keys.includes('KeyW') === false && engine.world.query({with: []}).matches.map(x => x.entity).length >= 0",
            "eval.js"))
    }).expect("session").expect("eval");
    assert_eq!(value, json!(true));

    let value = ctx
        .with(|ctx, hub| {
            hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
            ctx.with_vm(|ctx, hub| {
                hub.eval(
                    ctx,
                    pureengine::project::Language::Js,
                    "const item={n:1}; ({length:7, values:[], first:item, second:item})",
                    "eval.js",
                )
            })
        })
        .expect("session")
        .expect("eval");
    assert_eq!(
        value,
        json!({"length":7,"values":[],"first":{"n":1},"second":{"n":1}})
    );
}

#[test]
fn step_waits_for_the_last_script_update() {
    let script = r#"let n = 0; engine.on('update', () => { if (++n === 3) throw new Error('third-update'); });"#;
    let (_, out) = run_with_js(script, "scripts/step.js", 8);
    let response = out
        .iter()
        .find(|line| line.contains("\"id\":3"))
        .expect("error response");
    assert!(response.contains("third-update"), "{out:?}");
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
fn js_callback_timeout_starts_for_each_callback() {
    let config = pureengine::project::ScriptsConfig {
        timeout_ms: 200,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let errors = ctx.with(|ctx, hub| {
        hub.add_host(js_host(&config));
        ctx.with_vm(|ctx, hub| {
            hub.load(ctx, "scripts/timeout.js", "engine.on('update', () => { let sum=0; for(let i=0;i<300000;i++) sum+=i; engine.log.info('callback-ok '+sum); });")?;
            std::thread::sleep(std::time::Duration::from_millis(250));
            hub.emit(ctx, "update", json!({"dt":0.01}));
            Ok::<_, pure_spec::EngineError>(ctx.session().script_errors().to_vec())
        })
    }).unwrap().unwrap();
    assert!(
        errors.is_empty(),
        "ordinary callback must get a fresh deadline: {errors:?}"
    );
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

#[cfg(unix)]
#[test]
fn js_hot_reload_rejects_symlink_outside_project() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("pure-reload-boundary-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let project = root.join("project");
    std::fs::create_dir_all(project.join("scripts")).unwrap();
    let id = "scripts/main.js";
    let source = "engine.on('update', () => engine.log.info('safe-source'));";
    let path = project.join(id);
    let outside = root.join("outside.js");
    std::fs::write(&path, source).unwrap();
    std::fs::write(
        &outside,
        "engine.on('update', () => engine.log.info('outside-source'));",
    )
    .unwrap();
    let mut ctx = TestCtx::new();
    let result = ctx
        .with(|ctx, hub| {
            hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
            ctx.with_vm(|ctx, hub| {
                hub.load(ctx, id, source)?;
                std::fs::remove_file(&path).unwrap();
                symlink(&outside, &path).unwrap();
                let count = hub.reload_changed(ctx, &project);
                hub.emit(ctx, "update", json!({}));
                let logs = ctx
                    .session()
                    .log
                    .tail(20, pureengine::log_buffer::LogLevel::Info, None)
                    .0;
                Ok::<_, pure_spec::EngineError>((count, logs))
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(result.0, 0);
    assert!(
        result
            .1
            .iter()
            .any(|entry| entry.message.contains("safe-source"))
    );
    assert!(
        !result
            .1
            .iter()
            .any(|entry| entry.message.contains("outside-source"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn emit_drains_microtasks_synchronously_inside_callback() {
    let mut ctx = TestCtx::new();
    let src = r#"
        engine.on("update", () => {
            Promise.resolve().then(() => {
                engine.call("log.write", { level: "info", message: "microtask-ran" });
            });
        });
    "#;
    let logs = ctx
        .with(|ctx, hub| {
            hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
            let _guard = pureengine::bridge::activate(ctx);
            ctx.in_vm(|ctx, hub| {
                hub.load(ctx, "scripts/micro.js", src).unwrap();
                hub.emit(
                    ctx,
                    "update",
                    json!({ "dt": 0.016, "elapsed": 0.0, "frame": 1 }),
                );
            })
            .unwrap();
            ctx.session()
                .log
                .tail(20, pureengine::log_buffer::LogLevel::Trace, None)
                .0
        })
        .unwrap();
    assert!(
        logs.iter()
            .any(|entry| entry.message.contains("microtask-ran")),
        "expected microtask log synchronously after emit: {logs:?}"
    );
}

#[test]
fn js_on_snapshot_and_restore_round_trips_closure_state() {
    let mut ctx = TestCtx::new();
    let src = r#"
        let score = 0;
        let heroId = null;
        engine.on("init", () => {
            const spawned = engine.world.spawn({
                components: {
                    Name: "hero",
                    PureEntityKey: "player:js",
                    Transform: { translation: [3, 4, 0] },
                }
            });
            heroId = spawned.entity;
        });
        engine.on("bump", (ev) => {
            score += ev.delta || 1;
            engine.data.set({ namespace: "game", key: "score", value: score });
        });
        engine.on_snapshot(() => ({ score, heroId }));
        engine.on("restore", (ev) => {
            if (ev.state) {
                score = ev.state.score || 0;
                if (ev.state.heroId && ev.entity_map && ev.entity_map[ev.state.heroId]) {
                    heroId = ev.entity_map[ev.state.heroId];
                }
            }
            engine.data.set({ namespace: "game", key: "restored_score", value: score });
            engine.data.set({ namespace: "game", key: "restored_hero", value: heroId });
        });
    "#;
    ctx.with(|ctx, hub| {
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        let _guard = pureengine::bridge::activate(ctx);
        ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.js", src))
            .expect("load js");
        ctx.in_vm(|ctx, hub| {
            hub.emit(ctx, "init", json!({ "late": false }));
            hub.emit(ctx, "bump", json!({ "delta": 12 }));
        })
        .unwrap();

        let cp = ctx
            .call("state.checkpoint", json!({ "label": "js-mid" }))
            .expect("checkpoint");
        let slot_id = cp["slot_id"].as_str().unwrap().to_string();

        ctx.in_vm(|ctx, hub| hub.emit(ctx, "bump", json!({ "delta": 50 })))
            .unwrap();
        assert_eq!(
            ctx.call("data.get", json!({ "namespace": "game", "key": "score" }))
                .unwrap()["value"],
            json!(62)
        );

        let restored = ctx
            .call(
                "state.restore",
                json!({ "slot_id": slot_id, "strict": true }),
            )
            .expect("restore");
        assert!(
            restored
                .get("unmanaged_scripts")
                .and_then(|v| v.as_array())
                .is_none_or(|a| a.is_empty()),
            "js script declared restore hook: {restored}"
        );
        assert_eq!(
            ctx.call(
                "data.get",
                json!({ "namespace": "game", "key": "restored_score" })
            )
            .unwrap()["value"],
            json!(12)
        );
        let new_hero_id = ctx
            .call(
                "data.get",
                json!({ "namespace": "game", "key": "restored_hero" }),
            )
            .unwrap()["value"]
            .as_str()
            .unwrap()
            .to_string();
        let get_hero = ctx
            .call(
                "world.get",
                json!({ "entity": new_hero_id, "components": ["PureEntityKey"] }),
            )
            .expect("remapped js hero id must resolve");
        assert_eq!(get_hero["components"]["PureEntityKey"], json!("player:js"));
    })
    .unwrap();
}

#[test]
fn ts_extensionless_and_nested_same_basename_imports_e01_e02() {
    let tmp = std::env::temp_dir().join(format!("pure-js-e01-e02-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("scripts/sub_a")).unwrap();
    std::fs::create_dir_all(tmp.join("scripts/sub_b")).unwrap();
    std::fs::create_dir_all(tmp.join("scripts/shared")).unwrap();

    std::fs::write(
        tmp.join("scripts/shared/const.ts"),
        "export const BASE: number = 100;\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("scripts/sub_a/helper.ts"),
        "import { BASE } from '../shared/const';\nexport const aVal: number = BASE + 10;\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("scripts/sub_b/helper.ts"),
        "import { BASE } from '../shared/const';\nexport const bVal: number = BASE + 20;\n",
    )
    .unwrap();
    let main_src = r#"
        import { aVal } from "./sub_a/helper";
        import { bVal } from "./sub_b/helper";
        engine.on("init", () => {
            engine.data.set({ namespace: "e01", key: "a", value: aVal });
            engine.data.set({ namespace: "e01", key: "b", value: bVal });
        });
    "#;
    std::fs::write(tmp.join("scripts/main.ts"), main_src).unwrap();

    let mut ctx = TestCtx::new();
    ctx.with(|ctx, hub| {
        ctx.session().project = Some(pureengine::project::LoadedProject {
            config: pureengine::project::Project::parse(
                "[project]\nname=\"e01\"\nentry=\"scripts/main.ts\"\ndimension=\"2d\"\n",
            )
            .unwrap(),
            root: tmp.clone(),
        });
        hub.add_host(js_host(&pureengine::project::ScriptsConfig::default()));
        let _guard = pureengine::bridge::activate(ctx);
        ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.ts", main_src))
            .expect("load nested extensionless TS modules");
        ctx.in_vm(|ctx, hub| {
            hub.emit(ctx, "init", json!({ "late": false }));
        })
        .unwrap();
        assert_eq!(
            ctx.call("data.get", json!({ "namespace": "e01", "key": "a" }))
                .unwrap()["value"],
            json!(110)
        );
        assert_eq!(
            ctx.call("data.get", json!({ "namespace": "e01", "key": "b" }))
                .unwrap()["value"],
            json!(120)
        );
    })
    .unwrap();

    let _ = std::fs::remove_dir_all(&tmp);
}
