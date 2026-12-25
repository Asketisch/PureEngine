// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn pure(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(args)
        .current_dir(std::env::temp_dir())
        .output()
        .expect("run pure");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn caps_lists_world_group() {
    let (code, stdout, _stderr) = pure(&["caps", "--group", "world"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("world.spawn"), "{stdout}");
}

#[test]
fn describe_resolves_bare_name() {
    let (code, stdout, _stderr) = pure(&["--json", "describe", "spawn"]);
    assert_eq!(code, 0, "{stdout}");
    assert!(stdout.contains("world.spawn"), "{stdout}");
}

#[test]
fn call_ping_and_eval() {
    let (code, stdout, stderr) = pure(&["--json", "call", "system.ping", "--params", "{}"]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    assert!(stdout.contains("\"pong\""), "{stdout}");

    let (code, stdout, stderr) = pure(&["--json", "eval", "return 1 + 2", "--language", "lua"]);
    assert_eq!(code, 0, "stderr={stderr} stdout={stdout}");
    assert!(stdout.contains("\"result\": 3"), "{stdout}");
}

#[test]
fn cli_preserves_null_and_structured_errors() {
    let (code, out, err) = pure(&["--json", "eval", "null", "--language", "js"]);
    assert_eq!(code, 0, "{out} {err}");
    let result: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["result"], serde_json::Value::Null);
    let (code, out, _) = pure(&[
        "--json",
        "call",
        "world.get",
        "--params",
        r#"{"entity":"123456v0"}"#,
    ]);
    assert_ne!(code, 0);
    let result: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["error"]["code"], "STALE_ENTITY");
}

#[test]
fn js_cyclic_values_return_script_error() {
    let (code, out, err) = pure(&[
        "--json",
        "eval",
        "const x = {}; x.self = x; x",
        "--language",
        "js",
    ]);
    assert_eq!(
        code, 1,
        "engine must return a regular error: stdout={out} stderr={err}"
    );
    let result: serde_json::Value = serde_json::from_str(&out).expect("JSON error");
    assert_eq!(result["error"]["code"], "SCRIPT_ERROR");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cyclic")
    );
}

#[test]
fn js_nonfinite_values_return_script_error() {
    let (code, out, err) = pure(&["--json", "eval", "NaN", "--language", "js"]);
    assert_eq!(code, 1, "stdout={out} stderr={err}");
    let result: serde_json::Value = serde_json::from_str(&out).expect("JSON error");
    assert_eq!(result["error"]["code"], "SCRIPT_ERROR");
}

#[test]
fn run_json_has_summary_and_rejects_invalid_explicit_project() {
    let (code, output, stderr) = pure(&["--json", "run", "--no-render", "--frames", "3"]);
    assert_eq!(code, 0, "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(&output).expect("one JSON summary");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["frames"], 3);
    let (code, _, _) = pure(&[
        "--project",
        "project-does-not-exist",
        "run",
        "--no-render",
        "--frames",
        "1",
    ]);
    assert_ne!(code, 0);
}

#[test]
fn check_rejects_invalid_time_values() {
    let dir = std::env::temp_dir().join(format!("pure-time-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "game"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let project = dir.join("game");
    let path = project.join("project.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("fixed_delta = 0.016666666666666666", "fixed_delta = 0.0");
    std::fs::write(&path, text).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "check"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn run_reports_missing_project_script() {
    let dir = std::env::temp_dir().join(format!("pure-missing-script-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "game"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let project = dir.join("game");
    std::fs::remove_file(project.join("scripts/main.lua")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "run", "--no-render", "--frames", "3"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn lua_project_top_level_loop_times_out() {
    use std::time::{Duration, Instant};
    let dir = std::env::temp_dir().join(format!("pure-lua-load-timeout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(
        Command::new(env!("CARGO_BIN_EXE_pure"))
            .args(["init", "game"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    let project = dir.join("game");
    std::fs::write(project.join("scripts/main.lua"), "while true do end").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "run", "--no-render", "--frames", "2"])
        .current_dir(&project)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(10));
    }
    if child.try_wait().unwrap().is_none() {
        child.kill().unwrap();
        let _ = child.wait();
        panic!("Lua top-level loop did not time out");
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        result["script_errors"].to_string().contains("timeout"),
        "{result}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn script_symlink_outside_project_is_rejected() {
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().join(format!("pure-script-boundary-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "game"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let project = dir.join("game");
    let outside = dir.join("outside.lua");
    std::fs::write(&outside, "error('outside script executed')").unwrap();
    symlink(&outside, project.join("scripts/outside.lua")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args([
            "--json",
            "call",
            "script.load",
            "--params",
            r#"{"path":"scripts/outside.lua"}"#,
        ])
        .current_dir(&project)
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["error"]["code"], "INVALID_PARAMS", "{result}");
    symlink(&outside, project.join("tests/outside.lua")).unwrap();
    for cmd in ["check", "test"] {
        let out = Command::new(env!("CARGO_BIN_EXE_pure"))
            .args(["--json", cmd])
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{cmd} silently skipped an escaping test link"
        );
    }
    std::fs::remove_file(project.join("tests/outside.lua")).unwrap();
    std::fs::remove_file(project.join("scripts/main.lua")).unwrap();
    symlink(&outside, project.join("scripts/main.lua")).unwrap();
    for cmd in ["check", "run"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pure"));
        command.args(["--json", cmd]).current_dir(&project);
        if cmd == "run" {
            command.args(["--no-render", "--frames", "3"]);
        }
        let out = command.output().unwrap();
        assert!(
            !out.status.success(),
            "{cmd}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("outside script executed"),
            "outside code ran"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn check_rejects_invalid_script_syntax() {
    let dir = std::env::temp_dir().join(format!("pure-syntax-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (lang, invalid) in [
        ("lua", "function ("),
        ("js", "const x = ;"),
        ("ts", "const x: = 1;"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pure"))
            .args(["init", lang, "--lang", lang])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        let project = dir.join(lang);
        std::fs::write(project.join(format!("scripts/main.{lang}")), invalid).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pure"))
            .args(["--json", "check"])
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "{lang}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn test_runs_requested_updates_and_fails_on_the_last_one() {
    let dir = std::env::temp_dir().join(format!("pure-frames-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "game", "--lang", "lua"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let project = dir.join("game");
    std::fs::remove_dir_all(project.join("tests")).unwrap();
    std::fs::write(project.join("scripts/main.lua"), "local n=0; engine.on('update',function() n=n+1; if n==3 then error('third-update') end end)").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "test", "--frames", "3"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("third-update"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn test_reports_incomplete_steps_when_script_resumes_early() {
    let dir = std::env::temp_dir().join(format!("pure-test-resume-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "game"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let project = dir.join("game");
    std::fs::remove_dir_all(project.join("tests")).unwrap();
    let manifest = project.join("project.toml");
    let source = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("grants = []", "grants = [\"engine.control\"]")
        .replace(
            "grants = [\"input.inject\"]",
            "grants = [\"engine.control\"]",
        );
    std::fs::write(manifest, source).unwrap();
    std::fs::write(
        project.join("scripts/main.lua"),
        "engine.on('update',function() engine.app.resume() end)",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "test", "--frames", "5"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(result["cases"][0]["frames"].as_u64().unwrap() < 5);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn init_check_test_roundtrip() {
    let dir = std::env::temp_dir().join(format!("pure-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["init", "demo", "--lang", "lua", "--dim", "2d"])
        .current_dir(&dir)
        .output()
        .expect("init");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proj = dir.join("demo");
    assert!(proj.join("project.toml").exists());
    assert!(proj.join("scripts/main.lua").exists());

    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "check"])
        .current_dir(&proj)
        .output()
        .expect("check");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--json", "test"])
        .current_dir(&proj)
        .output()
        .expect("test");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"ok\": true"));
}

#[test]
fn rpc_session_answers_in_order() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["run", "--no-render", "--rpc", "--frames", "20"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"system.ping","params":{{}}}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"app.quit","params":{{"code":0}}}}"#
    )
    .unwrap();
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"id\":1"), "{stdout}");
    assert!(stdout.contains("\"id\":2"), "{stdout}");
}

#[test]
fn rpc_eof_finishes_queued_requests_and_exits() {
    use std::time::{Duration, Instant};
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["run", "--no-render", "--rpc"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{{\"id\":1,\"method\":\"app.step\",\"params\":{{\"frames\":3}}}}"
    )
    .unwrap();
    writeln!(stdin, "{{\"id\":2,\"method\":\"system.ping\"}}").unwrap();
    drop(stdin);
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
    if child.try_wait().unwrap().is_none() {
        child.kill().unwrap();
        let _ = child.wait();
        panic!("RPC did not exit on EOF");
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\"id\":1") && stdout.contains("\"id\":2"),
        "{stdout}"
    );
}

#[test]
fn rpc_parse_errors_follow_previous_pending_response() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["run", "--no-render", "--rpc"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{{\"id\":1,\"method\":\"app.step\",\"params\":{{\"frames\":3000}}}}"
    )
    .unwrap();
    writeln!(stdin, "{{invalid").unwrap();
    writeln!(stdin, "{{\"id\":2,\"method\":\"system.ping\"}}").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let rows: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 3, "{stdout}");
    // ADR-0005 Phase-1 bypass: read-only `system.ping` responds immediately without
    // starving behind `app.step`, while parse errors stay queued behind the pending op.
    assert_eq!(rows[0]["id"], 2, "{stdout}");
    assert_eq!(rows[0]["result"]["frame"], 1, "{stdout}");
    assert_eq!(rows[1]["id"], 1, "{stdout}");
    assert_eq!(rows[2]["error"]["code"], -32700, "{stdout}");
}

#[test]
fn mcp_tools_list_and_call() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["mcp"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
    )
    .unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"capabilities","arguments":{{"group":"world"}}}}}}"#).unwrap();
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"tools\""), "{stdout}");
    assert!(stdout.contains("world.spawn"), "{stdout}");
}

#[test]
fn mcp_session_keeps_world_between_tool_calls() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["mcp", "--session"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{{\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"call\",\"arguments\":{{\"capability\":\"world.spawn\",\"params\":{{\"components\":{{\"Name\":\"persistent\"}}}}}}}}}}").unwrap();
    writeln!(stdin, "{{\"id\":2,\"method\":\"tools/call\",\"params\":{{\"name\":\"query\",\"arguments\":{{\"name\":\"persistent\",\"components\":[\"Name\"]}}}}}}").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
    let query: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(query["count"], 1, "{lines:?}");
}

#[test]
fn mcp_session_quit_ends_process_after_response() {
    use std::time::{Duration, Instant};
    for code in [0, 7] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
            .args(["mcp", "--session"])
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{{\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"call\",\"arguments\":{{\"capability\":\"app.quit\",\"params\":{{\"code\":{code}}}}}}}}}").unwrap();
        stdin.flush().unwrap();
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
            let _ = child.wait();
            panic!("MCP session did not quit");
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code));
        let line: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(line["id"], 1);
        assert!(
            line["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("quitting")
        );
    }
}

#[test]
fn types_generation_has_field_precision() {
    let dir = std::env::temp_dir().join(format!("pure-types-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["types", "--out", dir.to_str().unwrap()])
        .current_dir(std::env::temp_dir())
        .output()
        .expect("pure types");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dts = std::fs::read_to_string(dir.join("pureengine.d.ts")).expect("d.ts written");
    // Required fields stay required; enums become literal unions; results are typed.
    assert!(
        dts.contains("interface SpawnParams { components: Components;"),
        "required components:\n{}",
        snippet(&dts, "SpawnParams")
    );
    assert!(
        dts.contains("type LogLevel = \"trace\" | \"debug\" | \"info\" | \"warn\" | \"error\";"),
        "LogLevel union"
    );
    assert!(
        dts.contains("type Language = \"lua\" | \"js\" | \"ts\";"),
        "Language union"
    );
    assert!(
        dts.contains("type EntityRef = string | number;"),
        "EntityRef union:\n{}",
        snippet(&dts, "EntityRef")
    );
    assert!(
        dts.contains("\"Transform\"?: Transform;"),
        "Transform member:\n{}",
        snippet(&dts, "\"Transform\"")
    );
    assert!(dts.contains("interface Transform {"), "Transform interface");
    assert!(
        dts.contains("type Mesh3d = string;"),
        "Mesh3d scalar (asset path)"
    );
    assert!(dts.contains("type Name = string;"), "Name scalar");
    assert!(
        dts.contains("spawn(params: SpawnParams): EntityRow;"),
        "typed spawn signature"
    );
    assert!(
        dts.contains("query(params?: QueryParams): QueryResult;"),
        "typed query signature"
    );
    assert!(
        dts.contains("interface EngineLog extends EngineGroup_log"),
        "merged log logger"
    );
    // The checked-in fixture must match freshly generated output byte-for-byte.
    let fixture = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/pureengine.d.ts"
    ))
    .expect("fixture d.ts");
    assert_eq!(
        dts, fixture,
        "run `pure types --out crates/pureengine_cli/tests/fixtures` to refresh the fixture (output dir name differs; compare content)"
    );
}

fn snippet(haystack: &str, needle: &str) -> String {
    haystack
        .lines()
        .find(|l| l.contains(needle))
        .map(str::to_string)
        .unwrap_or_else(|| "<not found>".to_string())
}

#[test]
fn generated_dts_typechecks_example() {
    // Requires a TypeScript compiler on PATH; skipped (not failed) without one,
    // mirroring the GPU tests' honesty rule — CI installs Node.
    let tsc = std::process::Command::new("tsc").arg("--version").output();
    let Ok(version) = tsc else { return };
    if !version.status.success() {
        return;
    }
    let fix = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let good = Command::new("tsc")
        .args(["-p", fix.join("tsconfig.good.json").to_str().unwrap()])
        .output()
        .expect("tsc good");
    assert!(
        good.status.success(),
        "good.ts must type-check:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&good.stdout),
        String::from_utf8_lossy(&good.stderr)
    );
    let bad = Command::new("tsc")
        .args(["-p", fix.join("tsconfig.bad.json").to_str().unwrap()])
        .output()
        .expect("tsc bad");
    assert!(!bad.status.success(), "bad.ts must be rejected by tsc");
    let err =
        String::from_utf8_lossy(&bad.stdout).into_owned() + &String::from_utf8_lossy(&bad.stderr);
    // Every negative line must produce an error (19 cases in bad.ts).
    let count = err.matches("error TS").count();
    assert!(
        count >= 19,
        "expected >=19 type errors in bad.ts, got {count}:\n{err}"
    );
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    for dimension in ["2d", "3d"] {
        let root = examples.join(format!("hello_{dimension}_ts"));
        let output = Command::new("tsc")
            .args([
                "--strict",
                "--noEmit",
                "--target",
                "ES2022",
                "--module",
                "ESNext",
                "--moduleResolution",
                "bundler",
            ])
            .arg(fix.join("pureengine.d.ts"))
            .arg(root.join("scripts/main.ts"))
            .arg(root.join("tests/game.ts"))
            .output()
            .expect("tsc template");
        assert!(
            output.status.success(),
            "{dimension} template: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn pure_simulator(args: &[&str], cwd: &std::path::Path) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pure-simulator"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run pure-simulator");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn pure_simulator_and_pure_sim_help_work() {
    let (code, stdout, stderr) = pure_simulator(&["--help"], &std::env::temp_dir());
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("pure-simulator"), "{stdout}");
    assert!(stdout.contains("--size"), "{stdout}");
    assert!(stdout.contains("--no-clean"), "{stdout}");

    let (code, stdout, stderr) = pure(&["sim", "--help"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("--size"), "{stdout}");
    assert!(stdout.contains("--no-auto-relaunch"), "{stdout}");
}

#[test]
fn pure_simulator_without_project_returns_usage_code_2() {
    let empty = std::env::temp_dir().join(format!("pure-sim-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).unwrap();

    let (code, _stdout, stderr) = pure_simulator(&["--no-render"], &empty);
    assert_eq!(code, 2, "expected exit code 2, stderr={stderr}");
    assert!(stderr.contains("project.toml"), "{stderr}");
    assert!(stderr.contains("pure-simulator"), "{stderr}");

    let (code, _stdout, stderr) = pure(&["sim", "--no-render", empty.to_str().unwrap()]);
    assert_eq!(code, 2, "expected exit code 2, stderr={stderr}");
    assert!(stderr.contains("project.toml"), "{stderr}");

    let _ = std::fs::remove_dir_all(&empty);
}

#[test]
fn pure_simulator_invalid_size_returns_usage_error() {
    let (code, _stdout, stderr) = pure_simulator(&["--size", "bad"], &std::env::temp_dir());
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(stderr.contains("WxH"), "{stderr}");
}

#[test]
fn pure_simulator_no_render_runs_example_and_exits() {
    let example =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello_2d_ts");
    let (code, stdout, stderr) = pure_simulator(
        &["--no-render", "--frames", "5", example.to_str().unwrap()],
        &std::env::temp_dir(),
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");

    let (code, stdout, stderr) = pure(&[
        "--json",
        "sim",
        "--no-render",
        "--frames",
        "5",
        example.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let summary: serde_json::Value = serde_json::from_str(&stdout).expect("JSON summary");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["frames"], 5);
}

#[test]
fn mcp_control_plane_resources_prompts_and_unknown_method() {
    let example =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello_2d_ts");
    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--project", example.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pure mcp");

    let reqs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}),
        json!({"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"pure://guide"}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"run","arguments":{"frames":3}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"pure://world/summary"}}),
        json!({"jsonrpc":"2.0","id":7,"method":"resources/read","params":{"uri":"pure://project"}}),
        json!({"jsonrpc":"2.0","id":8,"method":"prompts/list","params":{}}),
        json!({"jsonrpc":"2.0","id":9,"method":"prompts/get","params":{"name":"diagnose_replay_incident","arguments":{"bundle_path":".pure/replays/test"}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"check","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"reset","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"no_such/method","params":{}}),
    ];
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for r in &reqs {
            writeln!(stdin, "{}", serde_json::to_string(r).unwrap()).unwrap();
        }
    }
    let out = child.wait_with_output().expect("mcp output");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad JSON line `{l}`: {e}")))
        .collect();
    assert_eq!(lines.len(), reqs.len(), "lines={lines:#?}");

    // initialize advertises tools, resources, prompts.
    assert!(lines[0]["result"]["capabilities"]["resources"].is_object());
    assert!(lines[0]["result"]["capabilities"]["prompts"].is_object());
    assert_eq!(lines[0]["result"]["session_mode"], "persistent");

    // tools/list includes check, run, reset and inline_image on screenshot.
    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    for name in [
        "check",
        "run",
        "reset",
        "screenshot",
        "replay_inspect",
        "replay_diff",
    ] {
        assert!(
            tools.iter().any(|t| t["name"] == name),
            "missing tool {name}"
        );
    }
    let shot = tools.iter().find(|t| t["name"] == "screenshot").unwrap();
    assert!(shot["inputSchema"]["properties"]["inline_image"].is_object());

    // resources/list & resources/read.
    let resources = lines[2]["result"]["resources"].as_array().unwrap();
    assert!(resources.iter().any(|r| r["uri"] == "pure://world/summary"));
    assert!(
        lines[3]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("render.viewport_summary")
    );
    let run_text = lines[4]["result"]["content"][0]["text"].as_str().unwrap();
    let run_json: Value = serde_json::from_str(run_text).unwrap();
    assert_eq!(run_json["step"]["sim_step"], 3);

    let world_text = lines[5]["result"]["contents"][0]["text"].as_str().unwrap();
    let world_json: Value = serde_json::from_str(world_text).unwrap();
    assert!(
        world_json["viewport"]["camera"].is_object(),
        "{world_json:#?}"
    );
    let proj_text = lines[6]["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(proj_text.contains("hello_2d_ts"));

    // prompts/list & prompts/get.
    let prompts = lines[7]["result"]["prompts"].as_array().unwrap();
    assert!(
        prompts
            .iter()
            .any(|p| p["name"] == "diagnose_replay_incident")
    );
    assert!(
        lines[8]["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains(".pure/replays/test")
    );

    // check / reset.
    assert_ne!(
        lines[9]["result"]["isError"], true,
        "check failed: {}",
        lines[9]
    );
    let reset_text = lines[10]["result"]["content"][0]["text"].as_str().unwrap();
    let reset_json: Value = serde_json::from_str(reset_text).unwrap();
    assert_eq!(reset_json["reset"], true);
    assert_eq!(reset_json["stats"]["sim_step"], 0);

    // Unknown method returns JSON-RPC -32601 error instead of silent null.
    assert_eq!(lines[11]["error"]["code"], -32601);
}

#[test]
fn generated_llms_txt_stays_compact_and_layered() {
    let dir = std::env::temp_dir().join(format!("pure-llms-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (code, _out, err) = pure(&["types", "--out", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={err}");
    let llms = std::fs::read_to_string(dir.join("llms.txt")).expect("llms.txt");
    assert!(llms.contains("## Groups"), "{llms}");
    assert!(llms.contains("## Capability Index"), "{llms}");
    assert!(
        llms.len() < 18_000,
        "llms.txt exceeded 18 KB budget: {} bytes",
        llms.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
