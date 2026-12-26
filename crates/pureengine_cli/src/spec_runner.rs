//! Playwright-style `.spec.{ts,js}` runner, checkpoint-isolated execution, Failure Trace Dossier,
//! and JUnit XML reporter for `pure test` (ADR-0013).
#![allow(clippy::result_large_err)]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use pure_spec::{EngineError, ErrorCode, Value, json};
use pureengine::{
    engine::{Engine, Mode},
    project::LoadedProject,
};
use pureengine_js::spec_driver::{
    SpecCaseResult, SpecHostBridge, SpecRunConfig, SpecRunResult, run_spec_file,
};

use crate::{base_config, hosts_for, replay_cmd, sanitize_case_filename};

/// Returns `true` when `path` is a Playwright-style out-of-process spec file (`*.spec.{ts,js,mts,mjs}`).
pub fn is_spec_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.js")
        || lower.ends_with(".spec.mts")
        || lower.ends_with(".spec.mjs")
}

/// Collect sibling JS/TS helper modules from `tests/` and `scripts/` so specs can `import` helpers.
fn collect_spec_modules(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut BTreeMap<String, String>) {
        if depth > 6 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if !s.starts_with('.') && s != "node_modules" && s != "target" {
                    walk(root, &p, depth + 1, out);
                }
            } else if p.is_file()
                && let Some(ext) = p.extension().and_then(|e| e.to_str())
                && matches!(ext, "ts" | "js" | "mts" | "mjs" | "cts" | "cjs")
                && let Ok(rel) = p.strip_prefix(root)
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                let key = rel.to_string_lossy().replace('\\', "/");
                out.insert(key, text);
            }
        }
    }
    for sub in ["tests", "scripts"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            walk(root, &dir, 0, &mut out);
        }
    }
    out
}

struct EngineSpecBridge {
    engine: Engine,
    project_root: PathBuf,
    file_rel: String,
    req_id: i64,
    baseline_slot_id: Option<String>,
    record_on_fail: bool,
    case_counter: usize,
}

impl EngineSpecBridge {
    fn raw_call(
        &mut self,
        method: &str,
        params: Value,
        max_ticks: usize,
    ) -> Result<Value, EngineError> {
        let id = self.req_id;
        self.req_id += 1;
        let resp = replay_cmd::send_and_wait(&mut self.engine, id, method, params, max_ticks)
            .map_err(|msg| EngineError::new(ErrorCode::Timeout, msg))?;
        if let Some(err) = resp.get("error") {
            let code_str = err
                .get("data")
                .and_then(|d| d.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("INTERNAL");
            let msg = err
                .get("data")
                .and_then(|d| d.get("message"))
                .and_then(Value::as_str)
                .or_else(|| err.get("message").and_then(Value::as_str))
                .unwrap_or("capability error");
            let code =
                serde_json::from_value::<ErrorCode>(json!(code_str)).unwrap_or(ErrorCode::Internal);
            return Err(EngineError::new(code, msg));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    fn arm_recorder(&mut self) {
        if self.record_on_fail {
            let _ = self.raw_call(
                "replay.arm_recorder",
                json!({
                    "enabled": true,
                    "keyframe_interval": 30,
                    "hash_every_frame": false,
                    "auto_freeze_on_error": false,
                }),
                32,
            );
        }
    }
}

impl SpecHostBridge for EngineSpecBridge {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, EngineError> {
        let max_ticks = match method {
            "app.step" => params
                .get("frames")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .saturating_add(64) as usize,
            "app.step_until" => params
                .get("max_frames")
                .and_then(Value::as_u64)
                .unwrap_or(120)
                .saturating_add(64) as usize,
            _ => 64,
        };
        self.raw_call(method, params, max_ticks)
    }

    fn reset_to_checkpoint(&mut self) -> Result<(), EngineError> {
        if let Some(slot_id) = self.baseline_slot_id.clone() {
            let _ = self.raw_call(
                "state.restore",
                json!({ "slot_id": slot_id, "strict": false }),
                32,
            )?;
        }
        self.arm_recorder();
        let _ = self.raw_call(
            "render.semantic_snapshot",
            json!({ "format": "json", "include_lint": false }),
            32,
        );
        Ok(())
    }

    fn on_case_failure(&mut self, case: &SpecCaseResult) -> Option<String> {
        self.case_counter += 1;
        let traces_dir = self.project_root.join(".pure").join("traces");
        let _ = std::fs::create_dir_all(&traces_dir);

        let snap = self
            .raw_call(
                "render.semantic_snapshot",
                json!({ "format": "both", "include_lint": true }),
                32,
            )
            .ok();
        let text_view = self
            .raw_call(
                "render.text_view",
                json!({ "mode": "viewport", "width": 64, "height": 20 }),
                32,
            )
            .ok();
        let recent_events = self
            .raw_call("event.recent", json!({ "limit": 30 }), 32)
            .ok();
        let audio_history = self
            .raw_call("audio.history", json!({ "limit": 30 }), 32)
            .ok();
        let script_errors = self.raw_call("script.errors", json!({}), 32).ok();

        let slug = format!(
            "{}__{}",
            sanitize_case_filename(Some(&self.file_rel)),
            sanitize_case_filename(Some(&case.full_name))
        );

        let mut replay_path: Option<String> = None;
        let mut shrink_command: Option<String> = None;
        if self.record_on_fail {
            let replay_out = format!("failures/{slug}.purereplay.json");
            if let Ok(dump) = self.raw_call(
                "replay.dump_incident",
                json!({
                    "path": replay_out,
                    "single_file": true,
                    "reason": case.error.clone().unwrap_or_else(|| "spec assertion failed".into()),
                }),
                64,
            ) && let Some(p) = dump.get("path").and_then(Value::as_str)
            {
                replay_path = Some(p.to_string());
                shrink_command = Some(format!(
                    "pure replay shrink {p} --out .pure/replays/shrunk-{slug}.purereplay.json"
                ));
            }
        }

        let dossier = json!({
            "schema": "pureengine.trace.v1",
            "file": self.file_rel,
            "suite": case.suite,
            "case": case.name,
            "full_name": case.full_name,
            "duration_ms": case.duration_ms,
            "error": case.error,
            "timeline": case.timeline,
            "semantic_yaml": snap.as_ref().and_then(|s| s.get("yaml")).cloned(),
            "visual_lint": snap
                .as_ref()
                .and_then(|s| s.get("snapshot"))
                .and_then(|s| s.get("visual_lint"))
                .cloned(),
            "text_view": text_view,
            "recent_events": recent_events,
            "audio_history": audio_history,
            "script_errors": script_errors,
            "replay_path": replay_path,
            "shrink_command": shrink_command,
        });

        let trace_file = traces_dir.join(format!("{slug}.trace.json"));
        if let Ok(pretty) = serde_json::to_string_pretty(&dossier)
            && std::fs::write(&trace_file, pretty).is_ok()
        {
            return Some(trace_file.to_string_lossy().into_owned());
        }
        None
    }
}

/// Run one Playwright-style `.spec.{ts,js}` file against `project`.
pub fn run_spec_file_for_project(
    project: &LoadedProject,
    rel_path: &str,
    mode: Mode,
    software_render: bool,
    filter: Option<&str>,
    initial_checkpoint: Option<&Value>,
    record_on_fail: bool,
) -> SpecRunResult {
    let abs_path = project.root.join(rel_path);
    let source = match std::fs::read_to_string(&abs_path) {
        Ok(s) => s,
        Err(e) => {
            return SpecRunResult {
                file: rel_path.to_string(),
                ok: false,
                passed: 0,
                failed: 0,
                skipped: 0,
                duration_ms: 0,
                cases: Vec::new(),
                load_error: Some(format!("cannot read `{}`: {e}", abs_path.display())),
            };
        }
    };

    let mut cfg = base_config(Some(project), mode);
    cfg.rpc = true;
    cfg.software_render = software_render;
    let hosts = hosts_for(Some(project));
    let mut engine = match Engine::build(cfg, hosts) {
        Ok(e) => e,
        Err(e) => {
            return SpecRunResult {
                file: rel_path.to_string(),
                ok: false,
                passed: 0,
                failed: 0,
                skipped: 0,
                duration_ms: 0,
                cases: Vec::new(),
                load_error: Some(format!("engine build failed: {e}")),
            };
        }
    };
    engine.start_manual(true);

    let mut bridge = EngineSpecBridge {
        engine,
        project_root: project.root.clone(),
        file_rel: rel_path.to_string(),
        req_id: 1,
        baseline_slot_id: None,
        record_on_fail,
        case_counter: 0,
    };

    if let Some(cp_val) = initial_checkpoint
        && let Err(e) = bridge.raw_call(
            "state.restore",
            json!({ "checkpoint": cp_val, "strict": false }),
            32,
        )
    {
        return SpecRunResult {
            file: rel_path.to_string(),
            ok: false,
            passed: 0,
            failed: 0,
            skipped: 0,
            duration_ms: 0,
            cases: Vec::new(),
            load_error: Some(format!("initial checkpoint restore failed: {e}")),
        };
    }

    // Capture a single clean pinned post-init checkpoint for millisecond-fast case isolation.
    if let Ok(cp_res) = bridge.raw_call(
        "state.checkpoint",
        json!({ "label": "spec_baseline", "pinned": true }),
        32,
    ) && let Some(slot_id) = cp_res.get("slot_id").and_then(Value::as_str)
    {
        bridge.baseline_slot_id = Some(slot_id.to_string());
    }

    let extra_modules = collect_spec_modules(&project.root);
    let config = SpecRunConfig {
        filter: filter.map(str::to_string),
        ..SpecRunConfig::default()
    };
    let (result, mut bridge) = run_spec_file(rel_path, &source, &extra_modules, &config, bridge);
    let _ = bridge.raw_call("app.quit", json!({ "code": 0 }), 8);
    result
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Render combined spec and legacy test outcomes into standard JUnit XML for CI systems.
pub fn render_junit_xml(
    suite_name: &str,
    spec_results: &[SpecRunResult],
    legacy_results: &[Value],
) -> String {
    let mut total = 0usize;
    let mut failures = 0usize;
    let mut skipped = 0usize;
    let mut body = String::new();

    for file in spec_results {
        if let Some(err) = &file.load_error {
            total += 1;
            failures += 1;
            body.push_str(&format!(
                "  <testcase classname=\"{}\" name=\"load\" time=\"{:.3}\">\n    <failure message=\"{}\">{}</failure>\n  </testcase>\n",
                xml_escape(&file.file),
                file.duration_ms as f64 / 1000.0,
                xml_escape(err),
                xml_escape(err),
            ));
            continue;
        }
        for c in &file.cases {
            total += 1;
            let cls = if c.suite.is_empty() {
                file.file.clone()
            } else {
                format!("{}::{}", file.file, c.suite)
            };
            match c.status.as_str() {
                "skipped" => {
                    skipped += 1;
                    body.push_str(&format!(
                        "  <testcase classname=\"{}\" name=\"{}\" time=\"0.000\"><skipped/></testcase>\n",
                        xml_escape(&cls),
                        xml_escape(&c.name),
                    ));
                }
                "failed" => {
                    failures += 1;
                    let msg = c.error.as_deref().unwrap_or("assertion failed");
                    let detail = if let Some(tp) = &c.trace_path {
                        format!("{msg}\ntrace: {tp}")
                    } else {
                        msg.to_string()
                    };
                    body.push_str(&format!(
                        "  <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\">\n    <failure message=\"{}\">{}</failure>\n  </testcase>\n",
                        xml_escape(&cls),
                        xml_escape(&c.name),
                        c.duration_ms as f64 / 1000.0,
                        xml_escape(msg),
                        xml_escape(&detail),
                    ));
                }
                _ => {
                    body.push_str(&format!(
                        "  <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\"/>\n",
                        xml_escape(&cls),
                        xml_escape(&c.name),
                        c.duration_ms as f64 / 1000.0,
                    ));
                }
            }
        }
    }

    for leg in legacy_results {
        total += 1;
        let path = leg.get("path").and_then(Value::as_str).unwrap_or("smoke");
        let ok = leg.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ok {
            body.push_str(&format!(
                "  <testcase classname=\"legacy\" name=\"{}\" time=\"0.000\"/>\n",
                xml_escape(path),
            ));
        } else {
            failures += 1;
            let err = leg
                .get("errors")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "test failed".into());
            body.push_str(&format!(
                "  <testcase classname=\"legacy\" name=\"{}\" time=\"0.000\">\n    <failure message=\"legacy test failed\">{}</failure>\n  </testcase>\n",
                xml_escape(path),
                xml_escape(&err),
            ));
        }
    }

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"{}\" tests=\"{total}\" failures=\"{failures}\" skipped=\"{skipped}\">\n{body}</testsuite>\n",
        xml_escape(suite_name),
    )
}
