//! Phase 3 CLI + MCP end-to-end integration tests for `pure replay`, `pure test --record-on-fail`,
//! `pure test --replay`, `pure test --from-checkpoint`, and offline MCP replay tools (ADR-0009).

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::{Value, json};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn make_temp_project(name: &str, main_lua: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("pure-replay-cli-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(
        root.join("project.toml"),
        format!(
            r#"
[project]
name = "{name}"
entry = "scripts/main.lua"
dimension = "2d"

[scripts]
watch = false

[time]
fixed_delta = 0.016666666666666666
"#
        ),
    )
    .unwrap();
    std::fs::write(root.join("scripts/main.lua"), main_lua).unwrap();
    root
}

fn pure_in(project: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .arg("--project")
        .arg(project)
        .args(args)
        .output()
        .expect("run pure");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_rpc_session(project: &Path, lines: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .arg("--project")
        .arg(project)
        .args([
            "run",
            "--no-render",
            "--rpc",
            "--fixed-dt",
            "0.016666666666666666",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pure rpc");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in lines {
            writeln!(stdin, "{}", serde_json::to_string(line).unwrap()).unwrap();
        }
        stdin.flush().unwrap();
    }
    let out = child.wait_with_output().expect("wait pure rpc");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "rpc session failed (code={:?}): stdout={stdout} stderr={stderr}",
        out.status.code()
    );
    stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid rpc response line"))
        .collect()
}

#[test]
fn cli_replay_inspect_run_diff_restore_pack_unpack_and_test_modes() {
    let main_lua = r#"
local hero_id = nil
local ticks = 0

engine.on("init", function()
  local s = engine.world.spawn({
    components = {
      Name = "hero",
      PureEntityKey = "player:hero",
      Transform = { translation = { 0, 0, 0 } },
    }
  })
  hero_id = s.id
  engine.data.rng_seed({ stream = "drop", seed = 777 })
  engine.data.set({ namespace = "game", key = "score", value = 0 })
end)

engine.on("update", function(ev)
  ticks = ticks + 1
  local roll = engine.data.rng_next({ stream = "drop", kind = "range", min = 1, max = 3 }).value
  local cur = engine.data.get({ namespace = "game", key = "score" }).value
  engine.data.set({ namespace = "game", key = "score", value = cur + roll })
  if hero_id then
    local g = engine.world.get({ entity = hero_id, components = { "Transform" } })
    local pos = g.components.Transform.translation
    engine.world.set({
      entity = hero_id,
      components = { Transform = { translation = { pos[1] + 60.0 * ev.dt, pos[2], 0 } } }
    })
  end
end)

engine.on_snapshot(function()
  return { hero_id = hero_id, ticks = ticks }
end)

engine.on("restore", function(ev)
  if ev.state then
    ticks = ev.state.ticks or 0
    if ev.state.hero_id and ev.entity_map and ev.entity_map[ev.state.hero_id] then
      hero_id = ev.entity_map[ev.state.hero_id]
    end
  end
end)
"#;
    let project = make_temp_project("golden-cli", main_lua);

    // 1. Record a 30-frame golden replay via live stdio JSON-RPC.
    let resps = run_rpc_session(
        &project,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"app.pause","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"replay.start","params":{"replay_id":"golden","keyframe_interval":10,"hash_every_frame":true}}),
            json!({"jsonrpc":"2.0","id":3,"method":"app.step","params":{"frames":30}}),
            json!({"jsonrpc":"2.0","id":4,"method":"state.checkpoint","params":{"path":"cp_end.json"}}),
            json!({"jsonrpc":"2.0","id":5,"method":"replay.stop","params":{}}),
            json!({"jsonrpc":"2.0","id":6,"method":"app.quit","params":{"code":0}}),
        ],
    );
    assert!(
        resps.iter().all(|r| r.get("error").is_none()),
        "all rpc recording steps must succeed: {resps:?}"
    );

    // 2. `pure replay inspect`
    let (code, stdout, stderr) = pure_in(&project, &["--json", "replay", "inspect", "golden"]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let inspected: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(inspected["ok"], json!(true));
    assert_eq!(inspected["final_step"], json!(30));
    assert_eq!(inspected["truncated_tail"], json!(false));
    assert!(
        inspected["fingerprint_drift"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 3. `pure replay run`
    let (code, stdout, stderr) = pure_in(&project, &["--json", "replay", "run", "golden"]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let ran: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ran["ok"], json!(true));
    assert_eq!(ran["result"]["diverged"], json!(false));
    assert_eq!(ran["result"]["sim_step"], json!(30));

    // 4. `pure replay pack` + `pure replay unpack` + `pure replay diff`
    let golden_dir = project.join(".pure/replays/golden");
    let packed_file = project.join(".pure/replays/golden.purereplay.json");
    let unpacked_dir = project.join(".pure/replays/unpacked");
    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "pack",
            golden_dir.to_str().unwrap(),
            "--out",
            packed_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let packed: Value = serde_json::from_str(&stdout).unwrap();
    assert!(
        packed["integrity_sha256"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );

    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "unpack",
            packed_file.to_str().unwrap(),
            "--out",
            unpacked_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");

    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "diff",
            golden_dir.to_str().unwrap(),
            unpacked_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let diff_eq: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(diff_eq["equal"], json!(true));

    // 5. `pure replay restore --step 15 --out-checkpoint cp15.json` + anti-false-green diff vs cp_end.json
    let cp15 = project.join(".pure/replays/cp15.json");
    let cp_end = project.join(".pure/replays/cp_end.json");
    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "restore",
            packed_file.to_str().unwrap(),
            "--step",
            "15",
            "--out-checkpoint",
            cp15.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let restored: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(restored["live"]["sim_step"], json!(15));
    assert!(cp15.is_file());

    let (code, stdout, _stderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "diff",
            cp15.to_str().unwrap(),
            cp_end.to_str().unwrap(),
        ],
    );
    assert_eq!(
        code, 1,
        "different checkpoints must exit non-zero: {stdout}"
    );
    let diff_neq: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(diff_neq["equal"], json!(false));
    assert!(!diff_neq["diff"]["changes"].as_array().unwrap().is_empty());

    // 6. `pure test --replay` and `pure test --from-checkpoint`
    let (code, stdout, stderr) = pure_in(
        &project,
        &["--json", "test", "--replay", packed_file.to_str().unwrap()],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let treplay: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(treplay["ok"], json!(true));

    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "test",
            "--from-checkpoint",
            cp15.to_str().unwrap(),
            "--frames",
            "5",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let tcp: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(tcp["ok"], json!(true));

    // 7. MCP offline tools: `replay_inspect` and `replay_diff`
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .arg("--project")
        .arg(&project)
        .args(["mcp", "--oneshot"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for msg in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"replay_inspect","arguments":{"path":"golden.purereplay.json"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"replay_diff","arguments":{"path_a":cp15,"path_b":cp_end}}}),
        ] {
            writeln!(stdin, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
        }
        stdin.flush().unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let mcp_lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tools_list = mcp_lines.iter().find(|m| m["id"] == 2).unwrap();
    let tool_names: Vec<&str> = tools_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"replay_inspect"), "{tool_names:?}");
    assert!(tool_names.contains(&"replay_diff"), "{tool_names:?}");

    let inspect_call = mcp_lines.iter().find(|m| m["id"] == 3).unwrap();
    assert_eq!(
        inspect_call["result"]["isError"],
        json!(false),
        "{inspect_call}"
    );
    let inspect_text = inspect_call["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        inspect_text.contains("\"final_step\": 30"),
        "{inspect_text}"
    );

    let diff_call = mcp_lines.iter().find(|m| m["id"] == 4).unwrap();
    assert_eq!(diff_call["result"]["isError"], json!(false), "{diff_call}");
    let diff_text = diff_call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(diff_text.contains("\"equal\": false"), "{diff_text}");

    let _ = std::fs::remove_dir_all(&project);
}

#[test]
fn cli_test_record_on_fail_exports_incident_bundle_and_path_guard_blocks_escape() {
    let project = make_temp_project(
        "fail-capture",
        r#"
engine.on("init", function()
  engine.data.set({ namespace = "game", key = "hp", value = 100 })
end)
"#,
    );
    std::fs::create_dir_all(project.join("tests")).unwrap();
    std::fs::write(
        project.join("tests/boom.lua"),
        r#"
local n = 0
engine.on("update", function()
  n = n + 1
  if n == 5 then
    error("deliberate test assertion failure at step 5")
  end
end)
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = pure_in(
        &project,
        &["--json", "test", "--frames", "10", "--record-on-fail"],
    );
    assert_eq!(
        code, 1,
        "failing test must exit 1: stdout={stdout} stderr={stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], json!(false));
    let case0 = &report["cases"][0];
    let bundle_path = case0["incident_bundle"]
        .as_str()
        .expect("incident_bundle path present");
    assert!(
        Path::new(bundle_path).is_file(),
        "incident bundle file must exist: {bundle_path}"
    );
    assert!(
        case0["repro_command"]
            .as_str()
            .unwrap_or("")
            .contains("replay run"),
        "repro_command missing: {case0}"
    );

    // Inspect the dumped incident bundle offline and confirm script error diagnostics were captured.
    let (code, stdout, stderr) = pure_in(&project, &["--json", "replay", "inspect", bundle_path]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    let insp: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(insp["incident"], json!(true));
    assert!(
        !insp["diagnostics"]["script_errors"]
            .as_array()
            .unwrap()
            .is_empty(),
        "incident diagnostics must include script_errors: {insp}"
    );

    // Path guard security checks: block writing into blacklisted project paths.
    let (code, stdout, _) = pure_in(
        &project,
        &[
            "--json",
            "call",
            "data.save",
            "--params",
            r#"{"slot":"../../project.toml"}"#,
        ],
    );
    assert_ne!(code, 0, "data.save must reject traversal: {stdout}");

    let (code, stdout, _) = pure_in(
        &project,
        &[
            "--json",
            "call",
            "state.checkpoint",
            "--params",
            r#"{"path":"../../scripts/main.lua"}"#,
        ],
    );
    assert_ne!(code, 0, "state.checkpoint must reject traversal: {stdout}");

    let _ = std::fs::remove_dir_all(&project);
}

#[test]
fn cli_fuzz_discovers_bug_and_replay_shrink_minimizes_inputs() {
    let project = make_temp_project(
        "fuzz-shrink",
        r#"
local frame = 0
engine.on("init", function()
  engine.world.spawn({ components = { Transform = { translation = { 0, 0, 0 } } } })
end)
engine.on("key_down", function(e)
  if e.key == "Space" then
    error("deliberate fuzz crash on Space")
  end
end)
engine.on("update", function()
  frame = frame + 1
  engine.data.set({ namespace = "game", key = "tick", value = frame })
end)
"#,
    );

    let (code, stdout, stderr) = pure_in(
        &project,
        &[
            "--json",
            "fuzz",
            "--seed",
            "7",
            "--steps",
            "80",
            "--keys",
            "KeyW,KeyA,KeyS,KeyD,Space",
            "--no-ui-clicks",
        ],
    );
    assert_eq!(
        code, 1,
        "fuzz must fail when Space bug triggers: stdout={stdout} stderr={stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], json!(false));
    let incident_path = report["incident_path"].as_str().expect("incident_path");
    assert!(
        Path::new(incident_path).is_file(),
        "missing {incident_path}"
    );

    let shrunk_out = project.join(".pure/replays/shrunk.purereplay.json");
    let (scode, sstdout, sstderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "shrink",
            incident_path,
            "--out",
            shrunk_out.to_str().unwrap(),
        ],
    );
    assert_eq!(scode, 0, "shrink failed: stdout={sstdout} stderr={sstderr}");
    let sreport: Value = serde_json::from_str(&sstdout).unwrap();
    assert_eq!(sreport["ok"], json!(true));
    let orig = sreport["original_inputs"].as_u64().unwrap();
    let shrunk = sreport["shrunk_inputs"].as_u64().unwrap();
    assert!(
        shrunk <= orig && shrunk <= 2,
        "expected shrink to compress inputs to <=2 (orig={orig}, shrunk={shrunk}): {sreport}"
    );
    assert!(shrunk_out.is_file());

    let (rcode, rstdout, _rstderr) = pure_in(
        &project,
        &[
            "--json",
            "replay",
            "run",
            shrunk_out.to_str().unwrap(),
            "--verify",
            "false",
        ],
    );
    assert_eq!(rcode, 1, "shrunk replay must still fail: {rstdout}");
    assert!(
        rstdout.contains("deliberate fuzz crash on Space"),
        "{rstdout}"
    );

    let _ = std::fs::remove_dir_all(&project);
}
