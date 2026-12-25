//! Integration tests for `app.step_until`, `verify.*` invariants, and auto incident dump (ADR-0010).

use pure_spec::{
    Value, json,
    rpc::{Request, RequestId},
};
use pureengine::{
    engine::{Engine, EngineConfig, Hosts},
    project::{Dimension, LoadedProject, Project, manifest_template},
};

fn send_wait(engine: &mut Engine, id: i64, cap: &str, params: Value, max_ticks: usize) -> Value {
    engine.push_request(Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(id)),
        method: "call".into(),
        params: Some(json!({ "capability": cap, "params": params })),
    });
    for _ in 0..max_ticks {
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
fn step_until_stops_on_data_condition_and_invariant_auto_dumps_incident() {
    let root = std::env::temp_dir().join(format!(
        "pure-verify-flow-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/main.lua"), "-- verify flow\n").unwrap();
    let manifest = manifest_template("verify_flow", "scripts/main.lua", Dimension::D2);
    let mut cfg = EngineConfig::no_render();
    cfg.rpc = true;
    cfg.fixed_dt = Some(1.0 / 60.0);
    cfg.project = Some(LoadedProject {
        root: root.clone(),
        config: Project::parse(&manifest).unwrap(),
    });
    let mut engine = Engine::build(cfg, Hosts::default()).expect("engine");
    engine.start_manual(true);

    // Arm flight recorder + invariant auto incident dump.
    let r = send_wait(
        &mut engine,
        1,
        "replay.arm_recorder",
        json!({ "keyframe_interval": 10 }),
        16,
    );
    assert!(r.get("error").is_none(), "{r}");
    let r = send_wait(
        &mut engine,
        2,
        "verify.configure",
        json!({ "auto_dump_incident": true }),
        16,
    );
    assert!(r.get("error").is_none(), "{r}");
    send_wait(
        &mut engine,
        3,
        "verify.add",
        json!({
            "id": "max_entities_3",
            "rule": { "kind": "entity_count_max", "max": 3 }
        }),
        16,
    );
    send_wait(
        &mut engine,
        4,
        "data.set",
        json!({ "namespace": "game", "key": "score", "value": 5 }),
        16,
    );

    // Condition already true after frame 1 -> stops immediately at frames_run = 1.
    let until_res = send_wait(
        &mut engine,
        5,
        "app.step_until",
        json!({
            "max_frames": 30,
            "until": [{ "kind": "data", "key": "score", "op": "gte", "value": 5 }]
        }),
        40,
    );
    assert_eq!(
        until_res["result"]["stopped_reason"], "condition_matched",
        "{until_res}"
    );
    assert_eq!(until_res["result"]["frames_run"], 1, "{until_res}");

    // Unmet condition runs to max_frames.
    let miss_res = send_wait(
        &mut engine,
        6,
        "app.step_until",
        json!({
            "max_frames": 4,
            "until": [{ "kind": "data", "key": "score", "op": "gte", "value": 99 }]
        }),
        20,
    );
    assert_eq!(
        miss_res["result"]["stopped_reason"], "max_frames",
        "{miss_res}"
    );
    assert_eq!(miss_res["result"]["frames_run"], 4, "{miss_res}");

    // Trigger entity_count_max violation and confirm step_until stops and dumps an incident bundle.
    for i in 0..4 {
        send_wait(
            &mut engine,
            10 + i,
            "world.spawn",
            json!({ "components": { "Transform": {} } }),
            16,
        );
    }
    let inv_stop = send_wait(
        &mut engine,
        20,
        "app.step_until",
        json!({
            "max_frames": 10,
            "until": [{ "kind": "invariant_violation" }]
        }),
        20,
    );
    assert_eq!(
        inv_stop["result"]["stopped_reason"], "condition_matched",
        "{inv_stop}"
    );
    assert_eq!(inv_stop["result"]["frames_run"], 1, "{inv_stop}");
    let incident = inv_stop["result"]["matched"]["violation"]["incident_path"]
        .as_str()
        .expect("auto-dumped incident path");
    assert!(
        std::path::Path::new(incident).is_file(),
        "missing incident file {incident}"
    );

    // verify.list exposes the recorded violation(s) and invariant.
    let list = send_wait(&mut engine, 21, "verify.list", json!({}), 16);
    let violations = list["result"]["violations"].as_array().unwrap();
    assert!(!violations.is_empty(), "{list}");
    assert!(
        violations.iter().all(|v| v["id"] == "max_entities_3"),
        "{violations:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
