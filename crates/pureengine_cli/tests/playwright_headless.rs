//! End-to-end tests for Playwright-style `.spec.ts` execution, checkpoint isolation,
//! Failure Trace Dossier + JUnit XML output, `pure-test.d.ts` generation, and
//! vision-less MCP shortcuts (`snapshot`, `act`, `assert`, schematic `screenshot`) (ADR-0013).

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

fn pure(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(args)
        .output()
        .expect("run pure binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn create_blind_test_project(suffix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pure-playwright-{suffix}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();

    std::fs::write(
        dir.join("project.toml"),
        r#"[project]
name = "playwright-demo"
entry = "scripts/main.ts"
dimension = "2d"

[window]
width = 640
height = 360

[scripts]
watch = false

[permissions]
grants = ["audio.write"]
"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("scripts/main.ts"),
        r##"
let modalEntity: string | null = null;
let heroEntity: string | null = null;
let startBtnEntity: string | null = null;
let coinSfxRef: string | null = null;
let jumps = 0;

engine.on("init", () => {
    engine.world.spawn({
        components: {
            Camera2d: {},
            Camera: {},
            Transform: { translation: [0, 0, 0] },
        },
    });
    const hero = engine.world.spawn({
        components: {
            Name: "Hero",
            PureEntityKey: "player:hero",
            Sprite: { color: "#38bdf8", custom_size: [40, 40] },
            Transform: { translation: [0, 0, 0] },
        },
    });
    heroEntity = hero.entity;

    const sfx = engine.asset.create_sfx({ preset: "coin" });
    coinSfxRef = sfx.ref;

    const btn = engine.ui.button({
        text: "Start",
        position: [24, 24],
        size: [140, 44],
        background: "#1d4ed8",
        color: "#ffffff",
    });
    startBtnEntity = btn.entity;
    engine.world.set({
        entity: btn.entity,
        components: { PureEntityKey: "btn:start" },
    });

    const modal = engine.ui.panel({
        position: [220, 90],
        size: [240, 120],
        background: "#0f172a",
    });
    modalEntity = modal.entity;
    engine.world.set({
        entity: modal.entity,
        components: {
            PureEntityKey: "modal:menu",
            PureSemantic: {
                role: "dialog",
                label: "Mission Briefing",
                disabled: false,
                tags: ["modal"],
            },
            Node: { display: "None" },
        },
    });
});

engine.on("ui_click", (ev: any) => {
    if (ev.entity === startBtnEntity && modalEntity) {
        engine.world.set({
            entity: modalEntity,
            components: { Node: { display: "Flex" } },
        });
        if (coinSfxRef) {
            engine.audio.play({ path: coinSfxRef, name: "start_chime", volume: 0.9 });
        }
        engine.data.set({ key: "started", value: true });
        engine.event.emit({ name: "game_started", payload: { level: 1 } });
    }
});

engine.on("key_down", (ev: any) => {
    if (ev.key === "Space" && heroEntity) {
        jumps += 1;
        engine.world.set({
            entity: heroEntity,
            components: { Transform: { translation: [jumps * 32, 0, 0] } },
        });
        engine.data.set({ key: "jumps", value: jumps });
    }
});

engine.on_snapshot(() => ({
    modalEntity,
    heroEntity,
    startBtnEntity,
    coinSfxRef,
    jumps,
}));

engine.on("restore", (ev: any) => {
    const s = ev.state || {};
    const remap = (id: string | null) =>
        id && ev.entity_map && ev.entity_map[id] ? ev.entity_map[id] : id;
    modalEntity = remap(s.modalEntity ?? null);
    heroEntity = remap(s.heroEntity ?? null);
    startBtnEntity = remap(s.startBtnEntity ?? null);
    coinSfxRef = s.coinSfxRef ?? null;
    jumps = s.jumps ?? 0;
});
"##,
    )
    .unwrap();

    std::fs::write(
        dir.join("tests/game.spec.ts"),
        r#"
import { describe, test, expect, game } from "pure:test";

describe("Blind E2E Gameplay", () => {
    test("starts game via strict locator click and verifies audio, event, and lint", () => {
        const startBtn = game.locator({ role: "button", text: "Start" });
        const modal = game.locator({ key: "modal:menu" });

        expect(startBtn).toBeActionable();
        expect(modal).toBeHidden();

        game.click({ role: "button", text: "Start" });

        expect(modal).toBeVisible({ withinFrames: 5 });
        expect(game).toHaveEvent("game_started", { level: 1 }, { withinFrames: 5 });
        expect(game).toContainSound("sfx");
        expect(game).toHaveData("started", true);
        expect(game).toHaveNoIssues();

        const view = game.textView();
        expect(typeof view.canvas === "string" && view.canvas.length > 0).toBeTruthy();
        const snap = game.snapshot({ format: "yaml" });
        expect(typeof snap.yaml === "string" && snap.yaml.includes("modal:menu")).toBeTruthy();
    });

    test("checkpoint isolation resets modal and handles tap input cleanly", () => {
        expect(game.locator({ key: "modal:menu" })).toBeHidden();
        expect(game.data("started")).toEqual(null);

        game.tap("Space", 2);
        game.step(3);
        expect(game).toHaveData("jumps", 1);
    });

    test("deliberate failure writes trace dossier", () => {
        game.click({ role: "button", text: "Start" });
        game.step(1);
        expect(game.locator({ text: "NonExistentButton" })).toBeVisible({ withinFrames: 2 });
    });
});
"#,
    )
    .unwrap();

    dir
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn playwright_spec_runner_passes_isolated_cases_and_emits_trace_on_failure() {
    let dir = create_blind_test_project("spec");
    let proj = dir.to_str().unwrap();

    // 1. `pure types` emits ambient `pure-test.d.ts` alongside `pureengine.d.ts`.
    let (code, _out, err) = pure(&["--project", proj, "types", "--out", proj]);
    assert_eq!(code, 0, "types stderr={err}");
    let test_dts = std::fs::read_to_string(dir.join("pure-test.d.ts")).expect("pure-test.d.ts");
    assert!(
        test_dts.contains("declare module \"pure:test\""),
        "expected pure:test ambient module: {test_dts}"
    );

    // 2. Run the two passing cases together via `--filter`? Run each + verify isolation!
    // Use filter "starts game" first, then "checkpoint isolation", and also run a separate spec with both to verify in-process checkpoint reset between consecutive cases.
    std::fs::write(
        dir.join("tests/isolated.spec.ts"),
        r#"
import { describe, test, expect, game } from "pure:test";

describe("In-Process Isolation", () => {
    test("mutates state in first case", () => {
        game.click({ role: "button", text: "Start" });
        expect(game.locator({ key: "modal:menu" })).toBeVisible({ withinFrames: 4 });
        expect(game).toHaveData("started", true);
    });

    test("sees clean baseline in second case", () => {
        expect(game.locator({ key: "modal:menu" })).toBeHidden();
        expect(game.data("started")).toEqual(null);
        game.tap("Space", 2);
        game.step(3);
        expect(game).toHaveData("jumps", 1);
    });
});
"#,
    )
    .unwrap();

    let (code, out, err) = pure(&[
        "--project",
        proj,
        "--json",
        "test",
        "--filter",
        "In-Process Isolation",
    ]);
    assert_eq!(
        code, 0,
        "passing isolated specs failed:\nstdout={out}\nstderr={err}"
    );
    let report: Value = serde_json::from_str(&out).expect("valid json report");
    assert_eq!(report["ok"], true, "{report:#?}");
    let iso = report["specs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["file"] == "tests/isolated.spec.ts")
        .expect("isolated spec row");
    assert_eq!(iso["passed"], 2, "{iso:#?}");
    assert_eq!(iso["failed"], 0, "{iso:#?}");

    // 3. Run the primary passing case from game.spec.ts (audio + event + lint + textView + yaml).
    let (code, out, err) = pure(&[
        "--project",
        proj,
        "--json",
        "test",
        "--filter",
        "starts game via strict locator",
    ]);
    assert_eq!(
        code, 0,
        "starts game spec failed:\nstdout={out}\nstderr={err}"
    );
    let report: Value = serde_json::from_str(&out).expect("valid json report");
    assert_eq!(report["ok"], true, "{report:#?}");

    // 4. Run the deliberate failing case with `--reporter junit --record-on-fail`.
    let (code, out, err) = pure(&[
        "--project",
        proj,
        "test",
        "--filter",
        "deliberate failure",
        "--reporter",
        "junit",
        "--record-on-fail",
    ]);
    assert_ne!(code, 0, "deliberate failure must return non-zero exit");
    assert!(
        out.contains("<testsuite") && out.contains("<failure"),
        "expected JUnit XML failure on stdout:\nstdout={out}\nstderr={err}"
    );

    // 5. Inspect the generated `.pure/traces/*.trace.json` Failure Trace Dossier.
    let traces_dir = dir.join(".pure/traces");
    let trace_files: Vec<PathBuf> = std::fs::read_dir(&traces_dir)
        .expect("traces dir created")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".trace.json"))
        .collect();
    assert!(
        !trace_files.is_empty(),
        "expected at least one .trace.json in {}",
        traces_dir.display()
    );
    let trace_raw = std::fs::read_to_string(&trace_files[0]).expect("read trace dossier");
    let trace: Value = serde_json::from_str(&trace_raw).expect("parse trace json");
    assert_eq!(trace["schema"], "pureengine.trace.v1");
    assert!(
        trace["semantic_yaml"]
            .as_str()
            .is_some_and(|y| y.contains("modal:menu")),
        "trace missing semantic_yaml: {trace:#?}"
    );
    assert!(trace["text_view"]["canvas"].is_string(), "{trace:#?}");
    assert!(
        trace["timeline"].as_array().is_some_and(|t| !t.is_empty()),
        "trace missing timeline: {trace:#?}"
    );
    assert!(trace["recent_events"]["events"].is_array(), "{trace:#?}");
    assert!(trace["audio_history"]["events"].is_array(), "{trace:#?}");
    assert!(
        trace["shrink_command"]
            .as_str()
            .is_some_and(|s| s.contains("pure replay shrink")),
        "trace missing shrink_command with --record-on-fail: {trace:#?}"
    );

    cleanup(&dir);
}

#[test]
fn mcp_blind_shortcuts_snapshot_act_and_assert_work_end_to_end() {
    let dir = create_blind_test_project("mcp");
    let proj = dir.to_str().unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pure"))
        .args(["--project", proj, "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pure mcp");

    let reqs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"snapshot","arguments":{"format":"yaml","include_text_view":true}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"act","arguments":{"action":"click","params":{"role":"button","text":"Start"},"step_frames":2}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"assert","arguments":{"kind":"visible","locator":{"key":"modal:menu"},"within_frames":5}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"assert","arguments":{"kind":"event","event":"game_started","within_frames":5}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"assert","arguments":{"kind":"sound","sound":"sfx","within_frames":2}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"assert","arguments":{"kind":"data","key":"started","expected":true,"within_frames":2}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"assert","arguments":{"kind":"visible","locator":{"text":"DoesNotExist"},"within_frames":1}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"screenshot","arguments":{"path":"mcp-schematic.png","mode":"schematic"}}}),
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
        "mcp stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad JSON line `{l}`: {e}")))
        .collect();
    assert_eq!(lines.len(), reqs.len(), "lines={lines:#?}");

    // tools/list advertises snapshot, act, assert.
    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    for tool_name in ["snapshot", "act", "assert"] {
        assert!(
            tools.iter().any(|t| t["name"] == tool_name),
            "missing MCP tool `{tool_name}`"
        );
    }

    // snapshot returns YAML + ASCII text_view.
    let snap_json: Value =
        serde_json::from_str(lines[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        snap_json["yaml"]
            .as_str()
            .is_some_and(|y| y.contains("Start")),
        "{snap_json:#?}"
    );
    assert!(
        snap_json["text_view"]["canvas"].is_string(),
        "{snap_json:#?}"
    );

    // act clicks Start button and returns semantic diff delta.
    assert_ne!(
        lines[3]["result"]["isError"], true,
        "act failed: {}",
        lines[3]
    );
    let act_json: Value =
        serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(act_json["action"], "click", "{act_json:#?}");
    assert!(act_json["delta"].is_object(), "{act_json:#?}");

    // assert visible / event / sound / data all pass.
    for idx in [4usize, 5, 6, 7] {
        assert_ne!(
            lines[idx]["result"]["isError"], true,
            "assert idx={idx} failed: {}",
            lines[idx]
        );
        let a: Value =
            serde_json::from_str(lines[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(a["passed"], true, "assert idx={idx}: {a:#?}");
    }

    // Failing assert sets isError: true and passed: false.
    assert_eq!(lines[8]["result"]["isError"], true, "{}", lines[8]);
    let fail_a: Value =
        serde_json::from_str(lines[8]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(fail_a["passed"], false, "{fail_a:#?}");

    // Schematic screenshot works directly inside no_render MCP session.
    assert_ne!(lines[9]["result"]["isError"], true, "{}", lines[9]);
    let shot_json: Value =
        serde_json::from_str(lines[9]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(shot_json["render_mode"], "schematic", "{shot_json:#?}");
    assert!(Path::new(shot_json["path"].as_str().unwrap()).is_file());

    cleanup(&dir);
}
