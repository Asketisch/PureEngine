// `EngineError` is 128B by design (see pure_spec lib.rs); test closures return it too.
#![allow(clippy::result_large_err)]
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
    // Every negative line must produce an error (14 cases in bad.ts).
    let count = err.matches("error TS").count();
    assert!(
        count >= 14,
        "expected >=14 type errors in bad.ts, got {count}:\n{err}"
    );
}
