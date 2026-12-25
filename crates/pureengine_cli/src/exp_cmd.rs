//! `pure exp` Project Control Plane subcommand family (ADR-0008).

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use pure_spec::{
    experiment::{
        DiagnosticSeverity, DiversionContext, DiversionEngine, ExperimentCatalog,
        ExperimentDiagnostic, FeatureManifest, FlowCatalog, TombstoneLedger, TombstoneOutcome,
        compute_slot_contract_hash, generate_pairwise_matrix, is_valid_experiment_id,
        validate_catalog_and_features,
    },
    flow_graph::{
        detect_event_cycles, detect_indirect_cross_layer_interference, diff_slices,
        evaluate_complexity_budgets, impact_closure, slice_for_assignment,
    },
    json,
};
use pureengine::engine::{Engine, Mode};

#[derive(Subcommand)]
pub enum ExpCommand {
    /// Scaffold a new isolated experiment under `experiments/active/<id>/`.
    New(NewArgs),
    /// Run all static checks: catalog invariants, tombstones, TTL, AST drift, cycles, budgets.
    Check {
        #[arg(long)]
        strict: bool,
    },
    /// Inspect, slice, diff, audit, record, or visualize business flows.
    Flow {
        #[command(subcommand)]
        sub: FlowCommand,
    },
    /// Run headless Pairwise (2-wise) combination tests across all active layers.
    Verify {
        #[arg(long)]
        pairwise: bool,
        #[arg(long, default_value_t = 30)]
        max_steps: u64,
    },
    /// Promote a winning experiment into the independent Archive Git repo with outcome=promoted.
    Promote {
        id: String,
        #[arg(long)]
        deployed_state: Option<PathBuf>,
        #[arg(long)]
        vault: Option<String>,
        #[arg(long)]
        cas: Option<String>,
        #[arg(long, default_value = "promoted winner")]
        reason: String,
    },
    /// Archive a retired experiment into the independent Archive Git repo + CAS and remove from main repo.
    Archive {
        id: String,
        #[arg(long, value_parser = ["keep-treatment", "discard"])]
        decision: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        deployed_state: Option<PathBuf>,
        #[arg(long)]
        vault: Option<String>,
        #[arg(long)]
        cas: Option<String>,
        #[arg(long)]
        confirm_kill_switch: bool,
    },
    /// Revive an archived experiment under a brand-new ID with contract drift diff report.
    Revive {
        old_id: String,
        #[arg(long = "as")]
        new_id: String,
        #[arg(long)]
        vault: Option<String>,
        #[arg(long)]
        cas: Option<String>,
    },
}

#[derive(Args)]
pub struct NewArgs {
    pub id: String,
    #[arg(long)]
    pub layer: String,
    #[arg(long)]
    pub slot: Option<String>,
    #[arg(long, value_parser = ["param_only", "policy_slot", "feature_scope"], default_value = "feature_scope")]
    pub tier: String,
    #[arg(long, default_value = "default")]
    pub owner: String,
    #[arg(long, default_value_t = 60)]
    pub ttl_days: u64,
    #[arg(long)]
    pub with_rust: bool,
}

#[derive(Subcommand)]
pub enum FlowCommand {
    /// Expand an end-to-end business flow.
    Trace {
        #[arg(long)]
        from: String,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        fold_params: bool,
        #[arg(long, value_parser = ["tree", "mermaid", "json"], default_value = "tree")]
        format: String,
    },
    /// Project the flow onto a single player's deterministic assignment snapshot.
    Slice {
        #[arg(long)]
        from: String,
        #[arg(long)]
        player: String,
        #[arg(long = "override")]
        overrides: Vec<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        fold_params: bool,
        #[arg(long, value_parser = ["tree", "mermaid", "json"], default_value = "tree")]
        format: String,
    },
    /// Diff business flow slices between two players/overrides.
    Diff {
        #[arg(long)]
        from: String,
        #[arg(long)]
        a: String,
        #[arg(long)]
        b: String,
        #[arg(long = "override-a")]
        override_a: Vec<String>,
        #[arg(long = "override-b")]
        override_b: Vec<String>,
    },
    /// Compute transitive upstream/downstream impact closure for a node/component/event.
    Impact {
        #[arg(long)]
        target: String,
    },
    /// Audit indirect cross-layer interference, event cycles, and complexity budgets.
    Audit {
        #[arg(long)]
        budget: bool,
    },
    /// Run headless `no_render` causal trace and check static-vs-runtime drift.
    Record {
        #[arg(long)]
        from: String,
        #[arg(long)]
        player: String,
        #[arg(long = "override")]
        overrides: Vec<String>,
        #[arg(long, default_value_t = 30)]
        steps: u64,
    },
    /// Export a self-contained offline interactive HTML flow browser.
    View {
        #[arg(long, default_value = ".pure/flow.html")]
        out: PathBuf,
    },
}

/// Today's ISO date (`YYYY-MM-DD`) using system clock with zero extra dependencies.
pub fn today_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    civil_date_from_days((secs / 86_400) as i64)
}

fn add_days_iso(days: u64) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    civil_date_from_days((secs / 86_400) as i64 + days as i64)
}

// Howard Hinnant's civil-from-days algorithm.
fn civil_date_from_days(z: i64) -> String {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn load_exp_workspace(
    root: &Path,
) -> Result<
    (
        ExperimentCatalog,
        FlowCatalog,
        Vec<FeatureManifest>,
        TombstoneLedger,
    ),
    String,
> {
    let exp_dir = root.join("experiments");
    let cat_path = exp_dir.join("catalog.toml");
    let cat_raw = std::fs::read_to_string(&cat_path)
        .map_err(|e| format!("cannot read {}: {e}", cat_path.display()))?;
    let catalog: ExperimentCatalog =
        toml::from_str(&cat_raw).map_err(|e| format!("invalid {}: {e}", cat_path.display()))?;

    let flows_path = exp_dir.join("flows.toml");
    let flows = if flows_path.is_file() {
        let raw = std::fs::read_to_string(&flows_path)
            .map_err(|e| format!("cannot read {}: {e}", flows_path.display()))?;
        toml::from_str::<FlowCatalog>(&raw)
            .map_err(|e| format!("invalid {}: {e}", flows_path.display()))?
    } else {
        FlowCatalog {
            schema_version: 1,
            flows: Vec::new(),
            waivers: Vec::new(),
        }
    };

    let tomb_path = exp_dir.join("tombstones.toml");
    let tombstones = if tomb_path.is_file() {
        let raw = std::fs::read_to_string(&tomb_path)
            .map_err(|e| format!("cannot read {}: {e}", tomb_path.display()))?;
        toml::from_str::<TombstoneLedger>(&raw)
            .map_err(|e| format!("invalid {}: {e}", tomb_path.display()))?
    } else {
        TombstoneLedger::default()
    };

    let mut features = Vec::new();
    let active_dir = exp_dir.join("active");
    if active_dir.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(&active_dir)
            .map_err(|e| format!("cannot read {}: {e}", active_dir.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let fpath = entry.path().join("feature.toml");
            if fpath.is_file() {
                let raw = std::fs::read_to_string(&fpath)
                    .map_err(|e| format!("cannot read {}: {e}", fpath.display()))?;
                let feat: FeatureManifest = toml::from_str(&raw)
                    .map_err(|e| format!("invalid {}: {e}", fpath.display()))?;
                features.push(feat);
            }
        }
    }

    Ok((catalog, flows, features, tombstones))
}

/// Run experiment checks for `pure check` integration (returns diagnostics only if `experiments/catalog.toml` exists).
pub fn collect_check_diagnostics(root: &Path, strict: bool) -> Vec<ExperimentDiagnostic> {
    if !root.join("experiments").join("catalog.toml").is_file() {
        return Vec::new();
    }
    let (catalog, flows, features, tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(msg) => {
            return vec![ExperimentDiagnostic::error(
                "exp_load_error",
                "experiments",
                msg,
            )];
        }
    };
    let today = today_iso();
    let mut diags = validate_catalog_and_features(&catalog, &features, &tombstones, &today);
    let (graph, ast_report) =
        crate::exp_flow::build_project_graph(root, &catalog, &flows, &features, strict);
    diags.extend(ast_report.diagnostics);

    for cycle in detect_event_cycles(&graph) {
        diags.push(
            ExperimentDiagnostic::error(
                "event_cycle",
                cycle.join(" -> "),
                format!(
                    "cross-experiment/stage event cycle detected: {}",
                    cycle.join(" -> ")
                ),
            )
            .with_hint("break the cycle by removing one emit/subscribe edge"),
        );
    }
    let interferences =
        detect_indirect_cross_layer_interference(&graph, &catalog, &flows.waivers, &today);
    for inf in &interferences {
        if !inf.waived {
            diags.push(
                ExperimentDiagnostic::error(
                    "indirect_cross_layer_interference",
                    format!("{} -> {}", inf.source_layer, inf.target_layer),
                    format!("indirect coupling detected: {}", inf.path.join(" -> ")),
                )
                .with_hint("isolate the layers or add a time-boxed [[waivers]] entry in experiments/flows.toml"),
            );
        }
    }
    for budget in evaluate_complexity_budgets(&graph, &flows, &interferences, &today) {
        if !budget.violations.is_empty() && !budget.waived {
            diags.push(
                ExperimentDiagnostic::error(
                    "complexity_budget_exceeded",
                    budget.flow_id,
                    format!(
                        "flow complexity budget exceeded: {}",
                        budget.violations.join("; ")
                    ),
                )
                .with_hint(
                    "archive old experiments on this flow or add a time-boxed [[waivers]] entry",
                ),
            );
        }
    }
    diags
}

pub fn run(project_arg: Option<&Path>, cmd: ExpCommand, json_mode: bool) -> i32 {
    let root = match project_arg {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| ".".into()),
    };

    match cmd {
        ExpCommand::New(args) => cmd_new(&root, args, json_mode),
        ExpCommand::Check { strict } => cmd_check(&root, strict, json_mode),
        ExpCommand::Flow { sub } => cmd_flow(&root, sub, json_mode),
        ExpCommand::Verify {
            pairwise,
            max_steps,
        } => cmd_verify(&root, pairwise, max_steps, json_mode),
        ExpCommand::Promote {
            id,
            deployed_state,
            vault,
            cas,
            reason,
        } => cmd_archive(
            &root,
            id,
            "keep-treatment".into(),
            reason,
            TombstoneOutcome::Promoted,
            deployed_state,
            vault,
            cas,
            true,
            json_mode,
        ),
        ExpCommand::Archive {
            id,
            decision,
            reason,
            deployed_state,
            vault,
            cas,
            confirm_kill_switch,
        } => cmd_archive(
            &root,
            id,
            decision,
            reason,
            TombstoneOutcome::Archived,
            deployed_state,
            vault,
            cas,
            confirm_kill_switch,
            json_mode,
        ),
        ExpCommand::Revive {
            old_id,
            new_id,
            vault,
            cas,
        } => cmd_revive(&root, &old_id, &new_id, vault, cas, json_mode),
    }
}

fn cmd_new(root: &Path, args: NewArgs, json_mode: bool) -> i32 {
    let (catalog, _flows, _features, tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if !is_valid_experiment_id(&args.id) {
        eprintln!(
            "invalid experiment id `{}` (expected ^[a-z][a-z0-9_]{{2,63}}$)",
            args.id
        );
        return 1;
    }
    if tombstones
        .entries
        .iter()
        .any(|e| e.kind == pure_spec::experiment::TombstoneKind::Experiment && e.id == args.id)
    {
        eprintln!("experiment id `{}` is locked in tombstones.toml", args.id);
        return 1;
    }
    let Some(layer) = catalog.layers.get(&args.layer) else {
        eprintln!("unknown layer `{}` in catalog.toml", args.layer);
        return 1;
    };
    let slot_hash = args
        .slot
        .as_deref()
        .and_then(|s| compute_slot_contract_hash(&catalog, s))
        .unwrap_or_default();

    let dir = root.join("experiments").join("active").join(&args.id);
    if dir.exists() {
        eprintln!("experiment directory already exists: {}", dir.display());
        return 1;
    }
    let _ = std::fs::create_dir_all(dir.join("scripts"));
    let _ = std::fs::create_dir_all(dir.join("assets"));
    let _ = std::fs::create_dir_all(dir.join("tests"));

    let slot_line = args
        .slot
        .as_deref()
        .map(|s| format!("slot = \"{s}\"\n"))
        .unwrap_or_default();
    let rust_block = if args.with_rust {
        let _ = std::fs::create_dir_all(dir.join("rs").join("src"));
        let _ = std::fs::write(
            dir.join("rs").join("Cargo.toml"),
            format!(
                "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n",
                args.id
            ),
        );
        let _ = std::fs::write(
            dir.join("rs").join("src").join("lib.rs"),
            "// Isolated Rust ECS experiment sub-crate (ADR-0008)\n",
        );
        format!(
            "\n[rust]\ncrate_path = \"rs\"\ncargo_feature = \"{}\"\nsystem_set = \"{}Systems\"\nschedule_phase = \"phase4_simulation\"\n",
            args.id, args.id
        )
    } else {
        String::new()
    };

    let manifest = format!(
        "[feature]\nid = \"{}\"\nowner = \"{}\"\ncreated_at = \"{}\"\nexpires_at = \"{}\"\nstate = \"draft\"\ntier = \"{}\"\nis_kill_switch = false\n\n[experiment]\ndomain = \"{}\"\nlayer = \"{}\"\n{}slot_contract_hash = \"{}\"\nfreeze_scope = \"{:?}\"\n\n[[experiment.variants]]\nid = \"control\"\nweight_bps = 5000\nimpl = \"none\"\n\n[[experiment.variants]]\nid = \"treatment\"\nweight_bps = 5000\nimpl = \"scripts/main.ts\"\n{}\n[blast_radius]\nreads_components = []\nwrites_components = []\nreads_resources = []\nwrites_resources = []\nreads_parameters = []\nemits_events = []\nsubscribes_events = []\ncapabilities_grants = []\npersistent_save_policy = \"ephemeral\"\n\n[assets]\nexclusive_root = \"assets/\"\n",
        args.id,
        args.owner,
        today_iso(),
        add_days_iso(args.ttl_days),
        args.tier,
        layer.domain,
        args.layer,
        slot_line,
        slot_hash,
        layer.freeze_scope,
        rust_block
    )
    .replace("freeze_scope = \"Match\"", "freeze_scope = \"match\"")
    .replace("freeze_scope = \"Boot\"", "freeze_scope = \"boot\"")
    .replace("freeze_scope = \"Session\"", "freeze_scope = \"session\"")
    .replace("freeze_scope = \"SaveSlot\"", "freeze_scope = \"save_slot\"");

    if let Err(e) = std::fs::write(dir.join("feature.toml"), manifest) {
        eprintln!("cannot write feature.toml: {e}");
        return 1;
    }
    let _ = std::fs::write(
        dir.join("scripts").join("main.ts"),
        "import { engine } from \"pureengine\";\n\nengine.on(\"init\", () => {});\n",
    );
    let _ = std::fs::write(
        dir.join("tests").join("smoke.ts"),
        "import { engine } from \"pureengine\";\n\nengine.on(\"init\", () => {});\n",
    );

    if json_mode {
        println!(
            "{}",
            json!({"ok": true, "id": args.id, "dir": dir.display().to_string()})
        );
    } else {
        eprintln!("created experiment `{}` at {}", args.id, dir.display());
    }
    0
}

fn cmd_check(root: &Path, strict: bool, json_mode: bool) -> i32 {
    let diags = collect_check_diagnostics(root, strict);
    let has_error = diags
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": !has_error,
                "diagnostics": diags,
                "count": diags.len(),
            }))
            .unwrap_or_default()
        );
    } else if diags.is_empty() {
        eprintln!("exp check passed: {}", root.display());
    } else {
        for d in &diags {
            eprintln!(
                "[{:?}] {} ({}): {}",
                d.severity, d.rule, d.target, d.message
            );
            if let Some(h) = &d.hint {
                eprintln!("        hint: {h}");
            }
        }
    }
    if has_error { 1 } else { 0 }
}

fn cmd_flow(root: &Path, sub: FlowCommand, json_mode: bool) -> i32 {
    let (catalog, flows, features, _tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (graph, _) = crate::exp_flow::build_project_graph(root, &catalog, &flows, &features, false);
    let today = today_iso();

    match sub {
        FlowCommand::Trace {
            from,
            fold_params,
            format,
        } => {
            let fmt = if json_mode { "json" } else { format.as_str() };
            println!(
                "{}",
                crate::exp_flow::trace_cmd(&graph, &from, fold_params, fmt)
            );
            0
        }
        FlowCommand::Slice {
            from,
            player,
            overrides,
            fold_params,
            format,
        } => {
            let ovr = match crate::exp_flow::parse_overrides(&overrides) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let snap = DiversionEngine::resolve(
                &catalog,
                &features,
                &DiversionContext {
                    diversion_id: player,
                    overrides: ovr,
                    ..Default::default()
                },
            );
            let slice = slice_for_assignment(&graph, &snap, &from, fold_params);
            let fmt = if json_mode { "json" } else { format.as_str() };
            println!("{}", crate::exp_flow::format_slice(&slice, fmt));
            0
        }
        FlowCommand::Diff {
            from,
            a,
            b,
            override_a,
            override_b,
        } => {
            let oa = match crate::exp_flow::parse_overrides(&override_a) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let ob = match crate::exp_flow::parse_overrides(&override_b) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let sa = slice_for_assignment(
                &graph,
                &DiversionEngine::resolve(
                    &catalog,
                    &features,
                    &DiversionContext {
                        diversion_id: a,
                        overrides: oa,
                        ..Default::default()
                    },
                ),
                &from,
                true,
            );
            let sb = slice_for_assignment(
                &graph,
                &DiversionEngine::resolve(
                    &catalog,
                    &features,
                    &DiversionContext {
                        diversion_id: b,
                        overrides: ob,
                        ..Default::default()
                    },
                ),
                &from,
                true,
            );
            let diff = diff_slices(&sa, &sb);
            println!(
                "{}",
                serde_json::to_string_pretty(&diff).unwrap_or_default()
            );
            0
        }
        FlowCommand::Impact { target } => {
            let report = impact_closure(&graph, &target);
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            0
        }
        FlowCommand::Audit { budget: _ } => {
            let (report, has_err) = crate::exp_flow::run_audit(&graph, &catalog, &flows, &today);
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            if has_err { 1 } else { 0 }
        }
        FlowCommand::Record {
            from,
            player,
            overrides,
            steps,
        } => {
            let project = match crate::find_project(Some(root)) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("cannot load project at {}: {e}", root.display());
                    return 1;
                }
            };
            let ovr = match crate::exp_flow::parse_overrides(&overrides) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            match crate::exp_flow::record_and_verify(
                &project, &graph, &catalog, &features, &from, &player, ovr, steps,
            ) {
                Ok((report, has_err)) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                    if has_err { 1 } else { 0 }
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        FlowCommand::View { out } => {
            let target = if out.is_absolute() {
                out
            } else {
                root.join(out)
            };
            match crate::exp_flow::write_offline_html(
                &target, &graph, &catalog, &flows, &features, &today,
            ) {
                Ok(()) => {
                    if json_mode {
                        println!(
                            "{}",
                            json!({"ok": true, "out": target.display().to_string()})
                        );
                    } else {
                        eprintln!("wrote offline flow browser to {}", target.display());
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
    }
}

fn cmd_verify(root: &Path, _pairwise: bool, max_steps: u64, json_mode: bool) -> i32 {
    let (catalog, _flows, features, _tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let project = match crate::find_project(Some(root)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot load project at {}: {e}", root.display());
            return 1;
        }
    };
    let cases = generate_pairwise_matrix(&features);
    let mut results = Vec::new();
    let mut failed = 0usize;

    for (idx, case_map) in cases.iter().enumerate() {
        let mut config = crate::base_config(Some(&project), Mode::NoRender);
        config.frames = Some(max_steps);
        let mut engine = match Engine::build(config, crate::hosts_for(Some(&project))) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("engine build failed for case {idx}: {err}");
                return 1;
            }
        };
        let snap = DiversionEngine::resolve(
            &catalog,
            &features,
            &DiversionContext {
                diversion_id: format!("pairwise_{idx}"),
                overrides: case_map.clone(),
                ..Default::default()
            },
        );
        if let Some(mut session) = engine
            .app
            .world_mut()
            .get_resource_mut::<pureengine::ctx::Session>()
        {
            session.experiments.snapshot = snap.clone();
        }
        pureengine::experiments::sync_active_experiments(engine.app.world_mut(), snap);
        let _ = engine.run();

        let err_count = engine
            .report
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.script_errors().len()))
            .unwrap_or(0);
        if err_count > 0 {
            failed += 1;
        }
        results.push(json!({
            "case": idx,
            "overrides": case_map,
            "script_errors": err_count,
            "ok": err_count == 0,
        }));
    }

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": failed == 0,
                "total_cases": cases.len(),
                "failed": failed,
                "results": results,
            }))
            .unwrap_or_default()
        );
    } else {
        eprintln!("pairwise verify: {} cases, {} failed", cases.len(), failed);
    }
    if failed == 0 { 0 } else { 1 }
}

#[allow(clippy::too_many_arguments)]
fn cmd_archive(
    root: &Path,
    id: String,
    decision: String,
    reason: String,
    outcome: TombstoneOutcome,
    deployed_state: Option<PathBuf>,
    vault: Option<String>,
    cas: Option<String>,
    confirm_kill_switch: bool,
    json_mode: bool,
) -> i32 {
    let (catalog, flows, features, mut tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let vault_repo = vault
        .or_else(|| catalog.vault.as_ref().map(|v| v.archive_repo.clone()))
        .unwrap_or_default();
    let cas_store = cas
        .or_else(|| catalog.vault.as_ref().map(|v| v.cas_store.clone()))
        .unwrap_or_default();
    if vault_repo.is_empty() || cas_store.is_empty() {
        eprintln!("archive requires --vault and --cas (or [vault] in experiments/catalog.toml)");
        return 1;
    }

    let opts = crate::exp_archive::ArchiveOptions {
        exp_id: id,
        decision,
        reason,
        outcome,
        vault_repo,
        cas_store,
        deployed_state,
        confirm_kill_switch,
        today: today_iso(),
    };
    match crate::exp_archive::archive_experiment(
        root,
        &catalog,
        &flows,
        &features,
        &mut tombstones,
        &opts,
    ) {
        Ok(summary) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).unwrap_or_default()
                );
            } else {
                eprintln!(
                    "archived `{}` -> {} (CAS assets: {})",
                    summary.exp_id, summary.vault_tag, summary.cas_assets_uploaded
                );
            }
            0
        }
        Err(e) => {
            eprintln!("archive failed: {e}");
            1
        }
    }
}

fn cmd_revive(
    root: &Path,
    old_id: &str,
    new_id: &str,
    vault: Option<String>,
    cas: Option<String>,
    json_mode: bool,
) -> i32 {
    let (catalog, _flows, _features, tombstones) = match load_exp_workspace(root) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let vault_repo = vault
        .or_else(|| catalog.vault.as_ref().map(|v| v.archive_repo.clone()))
        .unwrap_or_default();
    let cas_store = cas
        .or_else(|| catalog.vault.as_ref().map(|v| v.cas_store.clone()))
        .unwrap_or_default();
    if vault_repo.is_empty() || cas_store.is_empty() {
        eprintln!("revive requires --vault and --cas (or [vault] in experiments/catalog.toml)");
        return 1;
    }

    match crate::exp_archive::revive_experiment(
        root,
        &catalog,
        &tombstones,
        old_id,
        new_id,
        &vault_repo,
        &cas_store,
    ) {
        Ok(summary) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).unwrap_or_default()
                );
            } else {
                eprintln!(
                    "revived `{}` as `{}` (restored assets: {}, drift items: {}, report: {})",
                    summary.old_id,
                    summary.new_id,
                    summary.restored_assets,
                    summary.contract_drift_count,
                    summary.diff_report_path
                );
            }
            0
        }
        Err(e) => {
            eprintln!("revive failed: {e}");
            1
        }
    }
}
