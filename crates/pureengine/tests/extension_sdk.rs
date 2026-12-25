//! Integration test verifying the `PureExtension` Rust SDK trait (ADR-0012).
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use bevy::{
    app::App,
    ecs::reflect::ReflectComponent,
    prelude::{Component, Reflect},
    reflect::std_traits::ReflectDefault,
};
use pure_spec::{
    Value, json,
    rpc::{Request, RequestId},
};
use pureengine::{
    ctx::CapabilityRegistry,
    engine::{Engine, EngineConfig, Hosts, PureExtension},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Component, Reflect, Debug, Clone, PartialEq, Eq, Default)]
#[reflect(Component, Default, Clone)]
struct DummyExtTag {
    pub label: String,
    pub score: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EchoParams {
    text: String,
}

#[derive(Debug, Serialize, JsonSchema)]
struct EchoResult {
    echoed: String,
    ext: &'static str,
}

struct DummyExtension;

impl PureExtension for DummyExtension {
    fn name(&self) -> &str {
        "dummy_ext"
    }

    fn register_types(&self, app: &mut App) {
        app.register_type::<DummyExtTag>();
        app.world_mut().register_component::<DummyExtTag>();
    }

    fn register_capabilities(&self, registry: &mut CapabilityRegistry) {
        registry
            .capability::<EchoParams, EchoResult>("ext.echo", "Echo text from DummyExtension")
            .example("echo", json!({ "text": "hello" }))
            .handler(|_ctx, params: EchoParams| {
                Ok(EchoResult {
                    echoed: params.text,
                    ext: "dummy_ext",
                })
            });
    }
}

fn send_wait(engine: &mut Engine, id: i64, cap: &str, params: Value) -> Value {
    engine.push_request(Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(id)),
        method: "call".into(),
        params: Some(json!({ "capability": cap, "params": params })),
    });
    for _ in 0..20 {
        engine.tick();
        for line in engine.take_output() {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("id") == Some(&json!(id))
            {
                return v;
            }
        }
    }
    panic!("timed out waiting for {cap}");
}

#[test]
fn pure_extension_registers_component_and_capability_with_checkpoint_roundtrip() {
    let mut cfg = EngineConfig::no_render();
    cfg.rpc = true;
    cfg.fixed_dt = Some(1.0 / 60.0);
    let mut hosts = Hosts::default();
    hosts.extensions.push(Arc::new(DummyExtension));

    let mut engine = Engine::build(cfg, hosts).expect("engine with extension");
    engine.start_manual(true);

    // Custom capability is registered and discoverable via system.describe
    let echo = send_wait(&mut engine, 1, "ext.echo", json!({ "text": "pure" }));
    assert_eq!(echo["result"]["echoed"], "pure");
    assert_eq!(echo["result"]["ext"], "dummy_ext");

    let desc = send_wait(
        &mut engine,
        2,
        "system.describe",
        json!({ "name": "ext.echo" }),
    );
    assert_eq!(desc["result"]["capability"]["name"], "ext.echo");

    // Custom reflected component works through world.spawn + CheckpointV1 restore
    let spawned = send_wait(
        &mut engine,
        3,
        "world.spawn",
        json!({
            "name": "hero",
            "components": {
                "DummyExtTag": { "label": "alpha", "score": 77 }
            }
        }),
    );
    let ent = spawned["result"]["entity"]
        .as_str()
        .expect("entity")
        .to_string();

    let ckpt = send_wait(
        &mut engine,
        4,
        "state.checkpoint",
        json!({ "label": "ext" }),
    );
    let slot_id = ckpt["result"]["slot_id"]
        .as_str()
        .expect("slot_id")
        .to_string();

    send_wait(&mut engine, 5, "world.despawn", json!({ "entity": ent }));
    let restored = send_wait(
        &mut engine,
        6,
        "state.restore",
        json!({ "slot_id": slot_id }),
    );
    assert!(restored.get("result").is_some(), "{restored}");

    let q = send_wait(
        &mut engine,
        7,
        "world.query",
        json!({ "with": ["DummyExtTag"], "components": ["DummyExtTag"] }),
    );
    let matches = q["result"]["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1, "{q}");
    assert_eq!(matches[0]["components"]["DummyExtTag"]["label"], "alpha");
    assert_eq!(matches[0]["components"]["DummyExtTag"]["score"], 77);
}
