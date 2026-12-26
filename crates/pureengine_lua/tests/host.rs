// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
use pure_spec::json;
use pureengine::{
    caps::TestCtx,
    engine::{Engine, EngineConfig, Hosts},
};
use pureengine_lua::lua_host;

#[test]
fn lua_each_handler_gets_its_own_timeout_budget() {
    let config = pureengine::project::ScriptsConfig {
        timeout_ms: 200,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let errors = ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&config));
        ctx.with_vm(|ctx, hub| {
            hub.load(ctx, "scripts/budgets.lua", "local function work() local until_time=os.clock()+0.12; while os.clock()<until_time do end end; engine.on('update',work); engine.on('update',work)")?;
            hub.emit(ctx, "update", json!({}));
            Ok::<_, pure_spec::EngineError>(ctx.session().script_errors().to_vec())
        })
    }).unwrap().unwrap();
    assert!(
        errors.is_empty(),
        "handlers should each get 200ms: {errors:?}"
    );
}

fn run_with_lua(script: &str, frames: u64) -> (i32, Vec<String>) {
    let mut engine_config = EngineConfig::no_render();
    engine_config.frames = Some(frames);
    engine_config.fixed_dt = Some(1.0 / 60.0);
    engine_config.rpc = true;
    let mut hosts = Hosts::default();
    hosts
        .scripts
        .push(lua_host(&pureengine::project::ScriptsConfig::default()));
    let mut engine = Engine::build(engine_config, hosts).expect("build");
    // Load via capability (source form needs id) on a later frame by direct push as RPC method.
    engine.push_request(pure_spec::rpc::Request {
        jsonrpc: "2.0".into(),
        id: Some(pure_spec::rpc::RequestId::Number(1)),
        method: "script.load".into(),
        params: Some(json!({ "source": script, "id": "scripts/main.lua" })),
    });
    // Delay the errors query until after several update frames by parking it behind
    // app.step: the step request is sequenced first, errors are read after it completes.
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
fn lua_init_spawns_and_updates() {
    let script = r#"
local player = nil
engine.on("init", function()
  engine.world.spawn({ components = { Name = "hero", Transform = { translation = { 0, 0, 0 } }, Velocity = { x = 60, y = 0 } } })
end)
engine.on("update", function(ev)
  engine.log.info("frame " .. tostring(ev.frame))
end)
"#;
    let (code, out) = run_with_lua(script, 6);
    assert_eq!(code, 0, "{out:?}");
    assert!(
        out.iter().any(|l| l.contains("\"id\":1")),
        "load response: {out:?}"
    );
    // no script errors mentioning main.lua beyond informational logs
    let has_error = out.iter().any(|l| {
        l.contains("SCRIPT_ERROR")
            || (l.contains("errors") && l.contains("\"count\":1") && l.contains("main.lua"))
    });
    assert!(!has_error, "unexpected script error output: {out:?}");
}

#[test]
fn lua_runtime_error_is_folded() {
    let script = r#"
engine.on("update", function() error("boom") end)
"#;
    let (code, out) = run_with_lua(script, 4);
    assert_eq!(code, 0, "engine survives script errors: {out:?}");
    assert!(
        out.iter()
            .any(|l| l.contains("\"id\":3") && l.contains("boom")),
        "folded error in script.errors: {out:?}"
    );
}

#[test]
fn lua_sandbox_has_no_io() {
    let mut ctx = TestCtx::new();
    let hub_result = ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&pureengine::project::ScriptsConfig::default()));
        ctx.with_vm(|ctx, hub| {
            hub.eval(
                ctx,
                pureengine::project::Language::Lua,
                "return io == nil and os ~= nil",
                "eval.lua",
            )
        })
    });
    let value = hub_result.expect("session").expect("eval ok");
    assert_eq!(value, json!(true));
    // open() must not exist on os
    let mut ctx2 = TestCtx::new();
    let value2 = ctx2
        .with(|ctx, hub| {
            hub.add_host(lua_host(&pureengine::project::ScriptsConfig::default()));
            ctx.with_vm(|ctx, hub| {
                hub.eval(
                    ctx,
                    pureengine::project::Language::Lua,
                    "return type(os.open)",
                    "eval.lua",
                )
            })
        })
        .expect("session")
        .expect("eval ok");
    assert_eq!(value2, json!("nil"));
}

#[test]
fn lua_timeout_interrupts_loop() {
    let script = r#"
engine.on("update", function()
  local x = 0
  while true do x = x + 1 end
end)
"#;
    let config = pureengine::project::ScriptsConfig {
        timeout_ms: 50,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", script));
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
    assert!(errors >= 1, "timeout error recorded");
}

#[test]
fn lua_memory_cap_fails_oversized_allocation_and_engine_recovers() {
    // G-03: a 1 MiB VM cap must reject a >1 MiB allocation as a folded script
    // error (recorded in Session), not crash the engine; the sandbox must
    // still evaluate normally afterwards in a fresh context.
    let script = r#"
engine.on("update", function()
  local chunks = {}
  for i = 1, 200 do chunks[#chunks + 1] = string.rep("x", 16384) end
end)
"#;
    let config = pureengine::project::ScriptsConfig {
        memory_mb: 1,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", script));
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
fn lua_memory_cap_allows_small_allocation() {
    // Positive control: the same shape of script under a generous cap runs clean.
    let script = r#"
engine.on("update", function()
  local s = string.rep("y", 1024)
  assert(#s == 1024)
end)
"#;
    let config = pureengine::project::ScriptsConfig {
        memory_mb: 64,
        ..Default::default()
    };
    let mut ctx = TestCtx::new();
    let result = ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&config));
        let loaded = ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", script));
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
fn lua_on_snapshot_and_restore_round_trips_closure_state() {
    let script = r#"
local counter = 0
local hero_id = nil

engine.on("init", function()
  local spawned = engine.world.spawn({
    components = {
      Name = "hero",
      PureEntityKey = "player:hero",
      Transform = { translation = { 1, 2, 0 } },
    }
  })
  hero_id = spawned.id
end)

engine.on("bump", function(ev)
  counter = counter + (ev.delta or 1)
  engine.data.set({ namespace = "game", key = "counter", value = counter })
end)

engine.on_snapshot(function()
  return { counter = counter, hero_id = hero_id }
end)

engine.on("restore", function(ev)
  if ev.state then
    counter = ev.state.counter or 0
    if ev.state.hero_id and ev.entity_map and ev.entity_map[ev.state.hero_id] then
      hero_id = ev.entity_map[ev.state.hero_id]
    end
  end
  engine.data.set({ namespace = "game", key = "restored_counter", value = counter })
  engine.data.set({ namespace = "game", key = "restored_hero", value = hero_id })
end)
"#;
    let mut ctx = TestCtx::new();
    ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&pureengine::project::ScriptsConfig::default()));
        let _guard = pureengine::bridge::activate(ctx);
        ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", script))
            .expect("load lua");
        ctx.in_vm(|ctx, hub| {
            hub.emit(ctx, "init", json!({ "late": false }));
            hub.emit(ctx, "bump", json!({ "delta": 7 }));
        })
        .unwrap();

        let cp = ctx
            .call("state.checkpoint", json!({ "label": "mid" }))
            .expect("checkpoint");
        let slot_id = cp["slot_id"].as_str().unwrap().to_string();
        let hash_before = cp["state_hash"].as_str().unwrap().to_string();

        // Mutate state past checkpoint
        ctx.in_vm(|ctx, hub| hub.emit(ctx, "bump", json!({ "delta": 99 })))
            .unwrap();
        let val_after_bump = ctx
            .call("data.get", json!({ "namespace": "game", "key": "counter" }))
            .unwrap();
        assert_eq!(val_after_bump["value"], json!(106));

        // Restore and verify closure + data store + entity rebinding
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
            "lua script declared restore hook: {restored}"
        );
        let restored_counter = ctx
            .call(
                "data.get",
                json!({ "namespace": "game", "key": "restored_counter" }),
            )
            .unwrap();
        assert_eq!(restored_counter["value"], json!(7));
        let restored_hero = ctx
            .call(
                "data.get",
                json!({ "namespace": "game", "key": "restored_hero" }),
            )
            .unwrap();
        let new_hero_id = restored_hero["value"].as_str().unwrap();
        let get_hero = ctx
            .call(
                "world.get",
                json!({ "entity": new_hero_id, "components": ["PureEntityKey"] }),
            )
            .expect("remapped hero id must resolve");
        assert_eq!(
            get_hero["components"]["PureEntityKey"],
            json!("player:hero")
        );

        // Verify original data counter rolled back to 7 as well
        let orig_counter = ctx
            .call("data.get", json!({ "namespace": "game", "key": "counter" }))
            .unwrap();
        assert_eq!(orig_counter["value"], json!(7));
        let _ = hash_before;
    })
    .unwrap();
}

#[test]
fn lua_group_proxies_strip_array_and_object_markers() {
    let script = r#"
engine.on("init", function()
  engine.data.set({ namespace = "game", key = "hand", value = engine.array({ "strike", "defend" }) })
  engine.data.set({ namespace = "game", key = "empty_arr", value = engine.array({}) })
  engine.data.set({ namespace = "game", key = "meta", value = engine.object({ gold = 99, turn = 1 }) })
  engine.data.set({ namespace = "game", key = "nested", value = { list = engine.array({ 1, 2 }), obj = engine.object({}) } })
end)
"#;
    let mut ctx = TestCtx::new();
    ctx.with(|ctx, hub| {
        hub.add_host(lua_host(&pureengine::project::ScriptsConfig::default()));
        let _guard = pureengine::bridge::activate(ctx);
        ctx.with_vm(|ctx, hub| hub.load(ctx, "scripts/main.lua", script))
            .expect("load lua");
        ctx.in_vm(|ctx, hub| {
            hub.emit(ctx, "init", json!({ "late": false }));
        })
        .unwrap();
        let hand = ctx
            .call("data.get", json!({ "namespace": "game", "key": "hand" }))
            .unwrap();
        assert_eq!(hand["value"], json!(["strike", "defend"]), "{hand}");
        let empty = ctx
            .call(
                "data.get",
                json!({ "namespace": "game", "key": "empty_arr" }),
            )
            .unwrap();
        assert_eq!(empty["value"], json!([]), "{empty}");
        let meta = ctx
            .call("data.get", json!({ "namespace": "game", "key": "meta" }))
            .unwrap();
        assert_eq!(meta["value"], json!({ "gold": 99, "turn": 1 }), "{meta}");
        let nested = ctx
            .call("data.get", json!({ "namespace": "game", "key": "nested" }))
            .unwrap();
        assert_eq!(
            nested["value"],
            json!({ "list": [1, 2], "obj": {} }),
            "{nested}"
        );
    })
    .unwrap();
}
