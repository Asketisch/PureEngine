//! `pure` — command-line front end of PureEngine.
//!
//! Every engine operation goes through the capability registry: this binary only adds
//! argument parsing, project discovery, the stdio reader thread and output formatting.
//! `caps`/`describe`/`schema`/`guide`/`types` read the registry without starting Bevy;
//! `run`/`call`/`eval`/`test` build a real engine (no-render by default).

use std::{
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
};

use clap::{Parser, Subcommand};
use pure_spec::{
    Value, json,
    rpc::{Request, RequestId, Response, parse_request},
};
use pureengine::{
    caps::build_registry,
    ctx::{RpcIn, RpcInput, RpcOut},
    engine::{Engine, EngineConfig, Hosts, Mode},
    project::{Dimension, Language, LoadedProject, manifest_template},
};

mod attach;
mod exp_archive;
mod exp_ast;
mod exp_cmd;
mod exp_flow;
mod fuzz_cmd;
mod replay_cmd;
mod sim_runner;
mod spec_runner;
mod types_gen;

use types_gen::{describe_components, gen_dts, gen_llms, gen_lua_annotations, gen_pure_test_dts};

#[derive(Parser)]
#[command(
    name = "pure",
    version,
    about = "PureEngine CLI — drive the engine through its capability registry"
)]
struct Cli {
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List capabilities (optionally filtered).
    Caps {
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        search: Option<String>,
    },
    /// Describe one capability or bare name.
    Describe { name: String },
    /// Print the whole registry schema document.
    Schema {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Print the short driving manual.
    Guide,
    /// Scaffold a new project.
    Init {
        name: String,
        #[arg(long, value_parser = ["lua", "js", "ts"], default_value = "lua")]
        lang: String,
        #[arg(long, value_parser = ["2d", "3d"], default_value = "2d")]
        dim: String,
    },
    /// Static checks: manifest, scripts, permissions.
    Check,
    /// Run the project (windowed/headless/no-render) with optional stdio RPC.
    Run(RunArgs),
    /// Open a project in the Cocos-style simulator (hot-reload scripts/assets, Relaunch on project.toml edits).
    Sim(sim_runner::SimArgs),
    /// Run a capability once against a fresh no-render engine and print its result.
    Call(CallArgs),
    /// Evaluate a script snippet.
    Eval {
        code: String,
        #[arg(long, value_parser = ["lua", "js", "ts"])]
        language: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Run built-in smoke checks, golden replay tests, or checkpoint-based tests.
    Test(TestArgs),
    /// Generate TypeScript declarations, Lua annotations, api.json and llms.txt.
    Types {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Start the MCP server on stdio.
    Mcp {
        /// Legacy compat: persistent is now the default.
        #[arg(long)]
        session: bool,
        #[arg(long, conflicts_with = "session")]
        oneshot: bool,
        #[arg(long)]
        headless: bool,
        /// Attach to a live `pure sim --control-socket` Unix socket (ADR-0012).
        #[arg(long, value_name = "SOCKET_PATH", conflicts_with = "oneshot")]
        attach: Option<PathBuf>,
        /// Optional attach token (otherwise read from `PURE_ATTACH_TOKEN` or `<socket>.token`).
        #[arg(long)]
        token: Option<String>,
    },
    /// Large-scale A/B experiment governance, flow analysis, and archival (ADR-0008).
    Exp {
        #[command(subcommand)]
        sub: exp_cmd::ExpCommand,
    },
    /// Deterministic replay inspection, execution, field diffing, restore, pack/unpack, and shrink (ADR-0009/0010).
    Replay {
        #[command(subcommand)]
        sub: replay_cmd::ReplaySub,
    },
    /// Deterministic headless fuzz exploration with invariant checks and automatic incident dumps (ADR-0010).
    Fuzz(fuzz_cmd::FuzzArgs),
}

#[derive(clap::Args)]
struct RunArgs {
    #[arg(long)]
    headless: bool,
    #[arg(long)]
    windowed: bool,
    #[arg(long)]
    no_render: bool,
    /// Force wgpu software fallback renderer (Lavapipe / WARP) in headless GPU mode.
    #[arg(long)]
    software: bool,
    #[arg(long)]
    frames: Option<u64>,
    #[arg(long)]
    fixed_dt: Option<f64>,
    #[arg(long)]
    screenshot_at_exit: Option<PathBuf>,
    /// Speak newline-delimited JSON-RPC on stdin/stdout.
    #[arg(long)]
    rpc: bool,
    #[arg(long, value_parser = ["trace", "debug", "info", "warn", "error"])]
    log_level: Option<String>,
}

#[derive(clap::Args)]
struct CallArgs {
    capability: String,
    /// Params as JSON, `@file`, or `@-` for stdin.
    #[arg(long)]
    params: Option<String>,
    #[arg(long)]
    headless: bool,
    #[arg(long)]
    windowed: bool,
    #[arg(long)]
    frames: Option<u64>,
    /// Send this capability call to a live `pure sim --control-socket` session (ADR-0012).
    #[arg(long, value_name = "SOCKET_PATH")]
    attach: Option<PathBuf>,
    /// Optional attach token (otherwise read from `PURE_ATTACH_TOKEN` or `<socket>.token`).
    #[arg(long)]
    token: Option<String>,
}

#[derive(clap::Args)]
struct TestArgs {
    #[arg(long)]
    frames: Option<u64>,
    /// Run specs/tests in GPU headless mode instead of zero-GPU `no_render`.
    #[arg(long)]
    headless: bool,
    /// Force wgpu software fallback renderer (Lavapipe / WARP) when running with `--headless`.
    #[arg(long)]
    software: bool,
    /// Filter Playwright-style `*.spec.{ts,js}` test cases by case/suite name substring.
    #[arg(long)]
    filter: Option<String>,
    /// Output reporter format: `text` (default), `json`, or `junit` (XML).
    #[arg(long, value_parser = ["text", "json", "junit"])]
    reporter: Option<String>,
    /// Arm in-memory flight recorder during test execution and export `.pure/replays/failures/<case>.purereplay.json` on failure.
    #[arg(long)]
    record_on_fail: bool,
    /// Verify a recorded replay directory or `*.purereplay.json` bundle as a regression test.
    #[arg(long)]
    replay: Option<PathBuf>,
    /// Restore a `CheckpointV1` JSON file as the initial world state before stepping each test case.
    #[arg(long)]
    from_checkpoint: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    std::process::exit(run(cli));
}

fn run(cli: Cli) -> i32 {
    let json_mode = cli.json;
    match cli.command {
        Command::Caps { group, search } => cmd_caps(group, search, json_mode),
        Command::Describe { name } => cmd_describe(&name, json_mode),
        Command::Schema { out } => cmd_schema(out, json_mode),
        Command::Guide => cmd_guide(json_mode),
        Command::Init { name, lang, dim } => cmd_init(&name, &lang, &dim, json_mode),
        Command::Check => cmd_check(cli.project.as_deref(), json_mode),
        Command::Run(args) => cmd_run(cli.project.as_deref(), args, json_mode),
        Command::Sim(args) => sim_runner::run(cli.project.as_deref(), args, json_mode),
        Command::Call(args) => cmd_call(cli.project.as_deref(), args, json_mode),
        Command::Eval {
            code,
            language,
            name,
        } => cmd_eval(
            cli.project.as_deref(),
            &code,
            language.as_deref(),
            name.as_deref(),
            json_mode,
        ),
        Command::Test(args) => cmd_test(cli.project.as_deref(), args, json_mode),
        Command::Types { out } => cmd_types(cli.project.as_deref(), out, json_mode),
        Command::Mcp {
            session: _,
            oneshot,
            headless,
            attach,
            token,
        } => mcp::serve(
            cli.project.as_deref(),
            !oneshot,
            headless,
            attach.as_deref(),
            token.as_deref(),
        ),
        Command::Exp { sub } => exp_cmd::run(cli.project.as_deref(), sub, json_mode),
        Command::Replay { sub } => replay_cmd::run(cli.project.as_deref(), sub, json_mode),
        Command::Fuzz(args) => fuzz_cmd::run(cli.project.as_deref(), args, json_mode),
    }
}

// ---------- registry-only commands (no Bevy started) ----------

fn cmd_caps(group: Option<String>, search: Option<String>, json_mode: bool) -> i32 {
    let registry = build_registry();
    let mut specs: Vec<_> = registry.iter().collect();
    if let Some(g) = &group {
        specs.retain(|s| &s.group == g);
    }
    if let Some(q) = &search {
        let q = q.to_ascii_lowercase();
        specs.retain(|s| {
            s.name.to_ascii_lowercase().contains(&q) || s.summary.to_ascii_lowercase().contains(&q)
        });
    }
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "capabilities": specs.iter().map(|s| json!({
                    "name": s.name, "group": s.group, "summary": s.summary,
                    "danger": s.danger, "permission": s.permission, "requires": s.requires,
                })).collect::<Vec<_>>(),
                "count": specs.len(),
            }))
            .unwrap()
        );
        return 0;
    }
    for s in &specs {
        println!("{:<24} {} {}", s.name, s.summary, danger_tag(s.danger));
    }
    eprintln!("{} capabilities", specs.len());
    0
}

fn danger_tag(d: pure_spec::registry::Danger) -> &'static str {
    match d {
        pure_spec::registry::Danger::ReadOnly => "[read]",
        pure_spec::registry::Danger::Mutating => "[write]",
        pure_spec::registry::Danger::Destructive => "[destructive]",
        pure_spec::registry::Danger::External => "[external]",
    }
}

fn cmd_describe(name: &str, json_mode: bool) -> i32 {
    let registry = build_registry();
    let spec = registry.get(name).or_else(|| {
        let found = registry.suggest(name, 1);
        found.first().and_then(|n| registry.get(n))
    });
    match spec {
        Some(spec) => {
            if json_mode {
                println!("{}", serde_json::to_string_pretty(spec).unwrap());
            } else {
                print_describe(spec);
            }
            0
        }
        None => {
            eprintln!("unknown capability `{name}`");
            for s in registry.suggest(name, 3) {
                eprintln!("  did you mean `{s}`?");
            }
            2
        }
    }
}

fn print_describe(spec: &pure_spec::registry::CapabilitySpec) {
    println!("{} — {}", spec.name, spec.summary);
    if !spec.description.is_empty() {
        println!("\n{}", spec.description);
    }
    println!(
        "\ndanger: {:?}  stability: {:?}",
        spec.danger, spec.stability
    );
    if let Some(p) = &spec.permission {
        println!("permission (scripts): {p}");
    }
    if let Some(r) = &spec.requires {
        println!("requires: {r}");
    }
    if let Some(params) = &spec.params {
        println!(
            "\nparams schema:\n{}",
            serde_json::to_string_pretty(params).unwrap_or_default()
        );
    }
    println!(
        "\nresult schema:\n{}",
        serde_json::to_string_pretty(&spec.result).unwrap_or_default()
    );
    for ex in &spec.examples {
        println!("\nexample ({}): {}", ex.title, ex.params);
    }
}

fn cmd_schema(out: Option<PathBuf>, json_mode: bool) -> i32 {
    let registry = build_registry();
    let doc = registry.schema_document();
    let text = serde_json::to_string_pretty(&doc).unwrap();
    match out {
        Some(path) => match std::fs::write(&path, &text) {
            Ok(()) => {
                if json_mode {
                    println!(
                        "{}",
                        json!({"ok": true, "out": path.display().to_string(), "capabilities": registry.len()})
                    );
                } else {
                    eprintln!("wrote {} ({} capabilities)", path.display(), registry.len());
                }
                0
            }
            Err(e) => {
                eprintln!("cannot write {}: {e}", path.display());
                1
            }
        },
        None => {
            println!("{text}");
            0
        }
    }
}

fn cmd_guide(json_mode: bool) -> i32 {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "markdown": pureengine::caps::system::GUIDE }))
                .unwrap()
        );
    } else {
        print!("{}", pureengine::caps::system::GUIDE);
    }
    0
}

// ---------- project commands ----------

fn find_project(explicit: Option<&Path>) -> Result<LoadedProject, String> {
    let start = match explicit {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        if d.join("project.toml").is_file() {
            return pureengine::project::Project::load(d)
                .map_err(|p| format!("{}: {}", p.path, p.message));
        }
        dir = d.parent();
    }
    Err(format!("no project.toml found from {}", start.display()))
}

fn load_project_opt(arg: Option<&Path>) -> Result<Option<LoadedProject>, String> {
    match find_project(arg) {
        Ok(p) => Ok(Some(p)),
        Err(e) if arg.is_some() => Err(e),
        Err(e) => {
            eprintln!("{e} (continuing without a project)");
            Ok(None)
        }
    }
}

fn cmd_init(name: &str, lang: &str, dim: &str, json_mode: bool) -> i32 {
    let ext = lang;
    let dimension = if dim == "3d" {
        Dimension::D3
    } else {
        Dimension::D2
    };
    let root = PathBuf::from(name);
    if root.exists() {
        return usage_err(&format!(
            "`{}` already exists; refusing to overwrite",
            root.display()
        ));
    }
    let entry = format!("scripts/main.{ext}");
    let script = entry_script(lang, dimension);
    let test_script = template_test_script(lang, dimension);
    let agents = format!(
        "# {name} — PureEngine project\n\nUse capabilities through `pure caps`, `pure describe <name>`, `pure call <capability> --params '{{...}}'`, or the script `engine` object. Start with `pure guide`.\n\nRun `pure check` and `pure test` to verify scripts and gameplay. For fast preview without recompiling Rust, open this directory with your prebuilt `pure-simulator .` (or `pure sim`). Use `pure run --windowed` to play or `pure run --headless --frames 60 --screenshot-at-exit shot.png` for an image. The 2D game uses WASD or arrow keys, and the 3D cube uses Space to reverse rotation. Both have a Reset button.\n"
    );
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(root.join("scripts")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("assets")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("tests")).map_err(|e| e.to_string())?;
        let manifest = manifest_template(name, &entry, dimension);
        // 2D template tests inject input (input.key/ui.click): grant the minimum tag.
        let manifest = if dimension == Dimension::D2 {
            manifest.replace("grants = []", "grants = [\"input.inject\"]")
        } else {
            manifest
        };
        std::fs::write(root.join("project.toml"), manifest).map_err(|e| e.to_string())?;
        std::fs::write(root.join(&entry), &script).map_err(|e| e.to_string())?;
        std::fs::write(root.join(format!("tests/game.{ext}")), test_script)
            .map_err(|e| e.to_string())?;
        std::fs::write(root.join("AGENTS.md"), agents).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("init failed: {e}");
        return 1;
    }
    if json_mode {
        println!(
            "{}",
            json!({"ok": true, "project": name, "entry": entry, "lang": lang, "dim": dim})
        );
    } else {
        eprintln!(
            "created project `{name}` ({entry}); run `pure check`, `pure sim {name}` (or `pure-simulator {name}`), or `pure run --no-render --frames 5`"
        );
    }
    0
}

fn entry_script(lang: &str, dim: Dimension) -> String {
    match (lang, dim) {
        ("lua", Dimension::D2) => include_str!("../../../examples/hello_2d_lua/scripts/main.lua"),
        ("lua", Dimension::D3) => include_str!("../../../examples/hello_3d_lua/scripts/main.lua"),
        ("ts", Dimension::D2) => include_str!("../../../examples/hello_2d_ts/scripts/main.ts"),
        ("ts", Dimension::D3) => include_str!("../../../examples/hello_3d_ts/scripts/main.ts"),
        (_, Dimension::D2) => include_str!("../../../examples/hello_2d_js/scripts/main.js"),
        (_, Dimension::D3) => include_str!("../../../examples/hello_3d_js/scripts/main.js"),
    }
    .to_string()
}

fn template_test_script(lang: &str, dim: Dimension) -> &'static str {
    match (lang, dim) {
        ("lua", Dimension::D2) => include_str!("../../../examples/hello_2d_lua/tests/game.lua"),
        ("lua", Dimension::D3) => include_str!("../../../examples/hello_3d_lua/tests/game.lua"),
        ("ts", Dimension::D2) => include_str!("../../../examples/hello_2d_ts/tests/game.ts"),
        ("ts", Dimension::D3) => include_str!("../../../examples/hello_3d_ts/tests/game.ts"),
        (_, Dimension::D2) => include_str!("../../../examples/hello_2d_js/tests/game.js"),
        (_, Dimension::D3) => include_str!("../../../examples/hello_3d_js/tests/game.js"),
    }
}

fn collect_check_report(
    project_arg: Option<&Path>,
) -> Result<(LoadedProject, Vec<pureengine::project::ProjectProblem>), String> {
    let project = find_project(project_arg)?;
    let mut problems = project.config.check(&project.root);
    let mut seen = std::collections::HashSet::new();
    let mut entries = project.config.script_entries();
    match project_test_files(&project.root) {
        Ok(paths) => entries.extend(paths.into_iter().map(PathBuf::from)),
        Err(err) => problems.push(pureengine::project::ProjectProblem::error("tests", err)),
    }
    for entry in entries {
        let name = entry.to_string_lossy().to_string();
        if !seen.insert(entry.clone()) {
            problems.push(pureengine::project::ProjectProblem::error(
                &name,
                "duplicate script entry",
            ));
            continue;
        }
        if entry.is_absolute()
            || entry
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            problems.push(pureengine::project::ProjectProblem::error(
                &name,
                "script path must stay inside the project directory",
            ));
            continue;
        }
        let resolved = match pureengine::project::resolve_script_path(&project.root, &entry) {
            Ok(path) => path,
            Err(err) => {
                problems.push(pureengine::project::ProjectProblem::error(
                    &name,
                    err.message,
                ));
                continue;
            }
        };
        let source = match std::fs::read_to_string(resolved) {
            Ok(source) => source,
            Err(err) => {
                problems.push(pureengine::project::ProjectProblem::error(
                    &name,
                    format!("cannot read script: {err}"),
                ));
                continue;
            }
        };
        let result = match Language::from_path(&entry) {
            Some(Language::Lua) => pureengine_lua::check_syntax(&source, &name),
            Some(Language::Js | Language::Ts) => pureengine_js::transpile(&source, &name)
                .map(|_| ())
                .map_err(|e| e.message),
            None => continue,
        };
        if let Err(message) = result {
            problems.push(pureengine::project::ProjectProblem::error(name, message));
        }
    }
    for diag in exp_cmd::collect_check_diagnostics(&project.root, false) {
        let mut problem = match diag.severity {
            pure_spec::experiment::DiagnosticSeverity::Error => {
                pureengine::project::ProjectProblem::error(
                    format!("experiments:{}", diag.target),
                    format!("[{}] {}", diag.rule, diag.message),
                )
            }
            pure_spec::experiment::DiagnosticSeverity::Warning => {
                pureengine::project::ProjectProblem::warning(
                    format!("experiments:{}", diag.target),
                    format!("[{}] {}", diag.rule, diag.message),
                )
            }
        };
        if let Some(h) = diag.hint {
            problem.hint = Some(h);
        }
        problems.push(problem);
    }
    Ok((project, problems))
}

fn cmd_check(project_arg: Option<&Path>, json_mode: bool) -> i32 {
    let (project, problems) = match collect_check_report(project_arg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let has_error = problems.iter().any(|p| p.severity == "error");
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": !has_error,
                "problems": problems.iter().map(|p| p.to_value()).collect::<Vec<_>>(),
                "count": problems.len(),
            }))
            .unwrap()
        );
    } else if problems.is_empty() {
        eprintln!(
            "check passed: {} ({} scripts)",
            project.root.display(),
            project.config.script_entries().len()
        );
    } else {
        for p in &problems {
            eprintln!("[{}] {}: {}", p.severity, p.path, p.message);
            if let Some(h) = &p.hint {
                eprintln!("        hint: {h}");
            }
        }
    }
    if has_error { 1 } else { 0 }
}

// ---------- engine commands ----------

fn hosts_for(project: Option<&LoadedProject>) -> Hosts {
    let config = project
        .map(|p| p.config.scripts.clone())
        .unwrap_or_default();
    let mut h = Hosts::default();
    h.scripts.push(pureengine_lua::lua_host(&config));
    h.scripts.push(pureengine_js::js_host(&config));
    h
}

fn base_config(project: Option<&LoadedProject>, mode: Mode) -> EngineConfig {
    let mut cfg = match mode {
        Mode::Windowed => EngineConfig::windowed(),
        Mode::Headless => EngineConfig::headless(),
        Mode::NoRender => EngineConfig::no_render(),
    };
    if let Some(p) = project {
        cfg.apply_project(p);
    }
    cfg
}

fn cmd_run(project_arg: Option<&Path>, args: RunArgs, json_mode: bool) -> i32 {
    let project = match load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mode = if args.windowed {
        Mode::Windowed
    } else if args.no_render {
        Mode::NoRender
    } else {
        Mode::Headless
    };
    let mut cfg = base_config(project.as_ref(), mode);
    cfg.software_render = args.software;
    cfg.frames = args.frames.or(if args.rpc || args.windowed {
        None
    } else {
        Some(60)
    });
    cfg.fixed_dt = args.fixed_dt;
    cfg.rpc = args.rpc;
    cfg.screenshot_at_exit = args.screenshot_at_exit.clone();
    if let Some(level) = &args.log_level {
        cfg.log_level = match level.as_str() {
            "trace" => pureengine::log_buffer::LogLevel::Trace,
            "debug" => pureengine::log_buffer::LogLevel::Debug,
            "warn" => pureengine::log_buffer::LogLevel::Warn,
            "error" => pureengine::log_buffer::LogLevel::Error,
            _ => pureengine::log_buffer::LogLevel::Info,
        };
    }
    let mut h = hosts_for(project.as_ref());
    if args.rpc {
        let (tx, rx) = mpsc::channel::<RpcInput>();
        h.rpc_in = Some(RpcIn::new_ordered(rx));
        let rpc_out = std::sync::Arc::new(RpcOut::new(Box::new(std::io::stdout())));
        h.rpc_out = Some(rpc_out.clone());
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match parse_request(&line) {
                    Ok(Some(req)) => {
                        if tx.send(RpcInput::Request(req)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(resp) => {
                        if tx.send(RpcInput::ProtocolError(resp)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    let mut engine = match Engine::build(cfg, h) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("engine build failed: {e}");
            return 1;
        }
    };
    let mut code = engine.run();
    if !args.rpc {
        for line in engine.take_output() {
            if !json_mode {
                eprintln!("{line}");
            }
        }
    }
    let report = engine.summary();
    let errors = &report.script_errors;
    if !errors.is_empty() && code == 0 {
        code = 1;
    }
    if json_mode && !args.rpc {
        println!(
            "{}",
            json!({"ok":code == 0, "exit_code":code, "frames":report.frame, "mode":mode.as_str(), "script_errors": errors, "screenshot": args.screenshot_at_exit, "screenshot_error":report.exit_screenshot_error.as_ref().map(|e| e.to_value())})
        );
    } else if !errors.is_empty() {
        eprintln!(
            "{} script error(s) recorded (see script.errors)",
            errors.len()
        );
    }
    code
}

fn parse_params_arg(raw: &Option<String>) -> Result<Value, String> {
    match raw {
        None => Ok(json!({})),
        Some(s) if s == "@-" => {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| e.to_string())?;
            serde_json::from_str(&buf).map_err(|e| format!("invalid JSON on stdin: {e}"))
        }
        Some(s) if s.starts_with('@') => {
            let path = &s[1..];
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
            serde_json::from_str(&text).map_err(|e| format!("invalid JSON in {path}: {e}"))
        }
        Some(s) => serde_json::from_str(s).map_err(|e| format!("invalid --params JSON: {e}")),
    }
}

struct OneShotResult {
    value: Option<Value>,
    error: Option<Value>,
    output: Vec<String>,
    script_errors: usize,
    update_frames: u64,
}

fn run_one_shot(
    project: Option<&LoadedProject>,
    requests: Vec<Request>,
    mode: Mode,
    frames: Option<u64>,
) -> OneShotResult {
    let mut cfg = base_config(project, mode);
    cfg.rpc = true;
    cfg.frames = frames.or(Some(30));
    let h = hosts_for(project);
    let mut engine = match Engine::build(cfg, h) {
        Ok(e) => e,
        Err(e) => {
            return OneShotResult {
                value: None,
                error: Some(e.to_value()),
                output: vec![],
                script_errors: 0,
                update_frames: 0,
            };
        }
    };
    for r in requests {
        engine.push_request(r);
    }
    let _ = engine.run();
    let output = engine.take_output();
    let mut value = None;
    let mut error = None;
    for line in &output {
        if let Ok(resp) = serde_json::from_str::<Value>(line) {
            if resp.get("id") != Some(&json!(1)) {
                continue;
            }
            if let Some(res) = resp.get("result") {
                value = Some(res.clone());
            }
            if let Some(err) = resp.get("error") {
                error = Some(
                    err.get("data")
                        .and_then(|d| d.get("error").or(Some(d)))
                        .cloned()
                        .unwrap_or_else(|| json!({"message": err["message"]})),
                );
            }
        }
    }
    let report = engine.take_report();
    let script_errors = report
        .as_ref()
        .map(|s| s.script_errors().len())
        .unwrap_or(0);
    let update_frames = report.as_ref().map(|s| s.update_frames).unwrap_or(0);
    OneShotResult {
        value,
        error,
        output,
        script_errors,
        update_frames,
    }
}

fn quit_req() -> Request {
    Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(2)),
        method: "app.quit".into(),
        params: Some(json!({"code": 0})),
    }
}

fn cmd_call(project_arg: Option<&Path>, args: CallArgs, json_mode: bool) -> i32 {
    let params = match parse_params_arg(&args.params) {
        Ok(v) => v,
        Err(e) => return usage_err(&e),
    };
    if let Some(sock) = args.attach.as_deref() {
        let mut client = match attach::AttachClient::connect(sock, args.token.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let resp = match client.call(&args.capability, params) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let value = resp.get("result").cloned();
        let error = resp
            .get("error")
            .map(|e| e.get("data").cloned().unwrap_or_else(|| e.clone()));
        let res = OneShotResult {
            value,
            error,
            output: Vec::new(),
            script_errors: 0,
            update_frames: 0,
        };
        return print_one_shot(&res, json_mode);
    }
    let project = match load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mode = if args.windowed {
        Mode::Windowed
    } else if args.headless {
        Mode::Headless
    } else {
        Mode::NoRender
    };
    let req = Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(1)),
        method: "call".into(),
        params: Some(json!({"capability": args.capability, "params": params})),
    };
    let res = run_one_shot(
        project.as_ref(),
        vec![req, quit_req()],
        mode,
        args.frames.or(Some(30)),
    );
    print_one_shot(&res, json_mode)
}

fn cmd_eval(
    project_arg: Option<&Path>,
    code: &str,
    language: Option<&str>,
    name: Option<&str>,
    json_mode: bool,
) -> i32 {
    let project = match load_project_opt(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let lang_str = language.unwrap_or("lua");
    let lang = match lang_str {
        "js" => Language::Js,
        "ts" => Language::Ts,
        _ => Language::Lua,
    };
    let display_name = name
        .map(str::to_string)
        .unwrap_or_else(|| format!("eval.{}", lang.as_str()));
    let req = Request {
        jsonrpc: "2.0".into(),
        id: Some(RequestId::Number(1)),
        method: "script.eval".into(),
        params: Some(json!({"code": code, "language": lang.as_str(), "name": display_name})),
    };
    let res = run_one_shot(
        project.as_ref(),
        vec![req, quit_req()],
        Mode::NoRender,
        Some(10),
    );
    print_one_shot(&res, json_mode)
}

fn print_one_shot(res: &OneShotResult, json_mode: bool) -> i32 {
    if let Some(err) = &res.error {
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"ok": false, "error": err})).unwrap()
            );
        } else {
            eprintln!(
                "error: {}",
                err.get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("call failed")
            );
            if let Some(hint) = err.get("hint").and_then(|v| v.as_str()) {
                eprintln!("hint: {hint}");
            }
        }
        return 1;
    }
    match &res.value {
        Some(v) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "result": v})).unwrap()
                );
            } else {
                println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
            }
            0
        }
        None => {
            eprintln!("no response from engine");
            1
        }
    }
}

fn project_test_files(root: &Path) -> Result<Vec<String>, String> {
    fn visit(
        root: &Path,
        canonical_root: &Path,
        dir: &Path,
        visited: &mut std::collections::HashSet<PathBuf>,
        files: &mut Vec<String>,
    ) -> Result<(), String> {
        let resolved = std::fs::canonicalize(dir)
            .map_err(|e| format!("cannot resolve {}: {e}", dir.display()))?;
        if !resolved.starts_with(canonical_root) {
            return Err(format!(
                "test directory resolves outside the project: {}",
                dir.display()
            ));
        }
        if !visited.insert(resolved) {
            return Ok(());
        }
        for entry in
            std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        {
            let entry = entry.map_err(|e| e.to_string())?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = entry.path();
            if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
                visit(root, canonical_root, &path, visited, files)?;
            } else if (kind.is_file() || kind.is_symlink())
                && Language::from_path(&path).is_some()
                && !path.to_string_lossy().ends_with(".d.ts")
            {
                files.push(
                    path.strip_prefix(root)
                        .map_err(|e| e.to_string())?
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let dir = root.join("tests");
    if dir.is_dir() {
        let canonical_root = std::fs::canonicalize(root)
            .map_err(|e| format!("cannot resolve {}: {e}", root.display()))?;
        visit(
            root,
            &canonical_root,
            &dir,
            &mut std::collections::HashSet::new(),
            &mut files,
        )?;
    }
    files.sort();
    Ok(files)
}

fn sanitize_case_filename(case: Option<&str>) -> String {
    let raw = case.unwrap_or("smoke");
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "smoke".to_string()
    } else {
        trimmed.to_string()
    }
}

fn cmd_test(project_arg: Option<&Path>, args: TestArgs, json_mode: bool) -> i32 {
    let mut project = match find_project(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    project.config.scripts.watch = false;

    // Mode 1: Golden replay regression verification (`pure test --replay <path>`).
    if let Some(replay_path) = &args.replay {
        match replay_cmd::execute_replay(
            Some(&project),
            replay_path,
            Mode::NoRender,
            None,
            true,
            None,
        ) {
            Ok((ok, report)) => {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": ok,
                            "mode": "replay",
                            "replay": report,
                        }))
                        .unwrap()
                    );
                } else if ok {
                    eprintln!(
                        "replay test passed (`{}` step={}, verified={})",
                        report["replay_id"].as_str().unwrap_or(""),
                        report["result"]["sim_step"],
                        report["result"]["verified_keyframes"],
                    );
                } else {
                    eprintln!(
                        "replay test failed:\n{}",
                        serde_json::to_string_pretty(&report).unwrap()
                    );
                }
                return if ok { 0 } else { 1 };
            }
            Err(err) => {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({ "ok": false, "error": err }))
                            .unwrap()
                    );
                } else {
                    eprintln!("replay test failed: {err}");
                }
                return 1;
            }
        }
    }

    let frames = args.frames.unwrap_or(30);
    if !(1..=10_000).contains(&frames) {
        return usage_err("test frames must be between 1 and 10000");
    }

    // Pre-read `--from-checkpoint` once if requested.
    let initial_checkpoint: Option<Value> = if let Some(cp_path) = &args.from_checkpoint {
        let resolved = if cp_path.exists() {
            cp_path.clone()
        } else {
            project.root.join(cp_path)
        };
        let text = match std::fs::read_to_string(&resolved) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("cannot read checkpoint `{}`: {e}", resolved.display());
                return 1;
            }
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("invalid checkpoint JSON in `{}`: {e}", resolved.display());
                return 1;
            }
        }
    } else {
        None
    };

    let files = match project_test_files(&project.root) {
        Ok(files) => files,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let test_mode = if args.headless {
        Mode::Headless
    } else {
        Mode::NoRender
    };
    let (spec_files, legacy_files): (Vec<String>, Vec<String>) = files
        .into_iter()
        .partition(|f| spec_runner::is_spec_file(f));

    let mut spec_results = Vec::new();
    let mut results = Vec::new();
    let mut all_output = Vec::new();
    let mut errors = 0usize;
    let mut ok = true;

    for spec_path in &spec_files {
        let res = spec_runner::run_spec_file_for_project(
            &project,
            spec_path,
            test_mode,
            args.software,
            args.filter.as_deref(),
            initial_checkpoint.as_ref(),
            args.record_on_fail,
        );
        ok &= res.ok;
        errors += res.failed + usize::from(res.load_error.is_some());
        spec_results.push(res);
    }

    let cases: Vec<Option<String>> = if legacy_files.is_empty() && spec_files.is_empty() {
        vec![None]
    } else {
        legacy_files.into_iter().map(Some).collect()
    };

    for case in cases {
        if !args.record_on_fail && initial_checkpoint.is_none() && !args.software {
            let request = |id, method: &str, params| Request {
                jsonrpc: "2.0".into(),
                id: Some(RequestId::Number(id)),
                method: method.into(),
                params: Some(params),
            };
            let mut reqs = vec![request(1, "app.pause", json!({}))];
            if let Some(path) = &case {
                reqs.push(request(2, "script.load", json!({"path": path})));
            }
            reqs.push(request(3, "app.step", json!({"frames": frames})));
            reqs.push(request(4, "script.errors", json!({})));
            reqs.push(request(5, "app.quit", json!({})));
            let res = run_one_shot(Some(&project), reqs, test_mode, Some(frames + 10));
            let responses: Vec<Value> = res
                .output
                .iter()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            let case_ok = res.error.is_none()
                && res.script_errors == 0
                && res.update_frames == frames
                && responses.iter().all(|r| r.get("error").is_none())
                && responses
                    .iter()
                    .any(|r| r.get("id") == Some(&json!(3)) && r.get("result").is_some());
            let mut case_errors: Vec<Value> = responses
                .iter()
                .filter_map(|r| r.get("error").cloned())
                .collect();
            if let Some(script_errors) = responses
                .iter()
                .find(|r| r.get("id") == Some(&json!(4)))
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("errors"))
                .and_then(Value::as_array)
            {
                case_errors.extend(script_errors.iter().cloned());
            }
            if let Some(err) = &res.error
                && case_errors.is_empty()
            {
                case_errors.push(err.clone());
            }
            if !case_ok && case_errors.is_empty() {
                case_errors
                    .push(json!({"message":"test did not complete the requested update frames"}));
            }
            ok &= case_ok;
            errors += res.script_errors;
            results.push(json!({"path": case, "ok": case_ok, "frames": res.update_frames, "requested_frames":frames, "script_errors": res.script_errors, "errors":case_errors}));
            all_output.extend(res.output);
            continue;
        }

        // Interactive manual-tick execution for `--record-on-fail`, `--from-checkpoint`, or `--software`.
        let mut cfg = base_config(Some(&project), test_mode);
        cfg.rpc = true;
        cfg.software_render = args.software;
        let hosts = hosts_for(Some(&project));
        let mut engine = match Engine::build(cfg, hosts) {
            Ok(e) => e,
            Err(e) => {
                ok = false;
                results.push(json!({
                    "path": case,
                    "ok": false,
                    "frames": 0,
                    "requested_frames": frames,
                    "script_errors": 0,
                    "errors": [e.to_value()],
                }));
                continue;
            }
        };
        engine.start_manual(true);

        let mut req_id = 1i64;
        let mut case_errors: Vec<Value> = Vec::new();
        let mut case_output: Vec<String> = Vec::new();
        let mut step_succeeded = false;

        fn call_step(
            engine: &mut Engine,
            req_id: &mut i64,
            case_output: &mut Vec<String>,
            case_errors: &mut Vec<Value>,
            method: &str,
            params: Value,
            max_ticks: usize,
        ) -> Option<Value> {
            let id = *req_id;
            *req_id += 1;
            match replay_cmd::send_and_wait(engine, id, method, params, max_ticks) {
                Ok(resp) => {
                    if let Ok(line) = serde_json::to_string(&resp) {
                        case_output.push(line);
                    }
                    if let Some(err) = resp.get("error") {
                        case_errors.push(err.clone());
                    }
                    Some(resp)
                }
                Err(msg) => {
                    case_errors.push(json!({ "message": msg }));
                    None
                }
            }
        }

        if let Some(cp_val) = &initial_checkpoint {
            let _ = call_step(
                &mut engine,
                &mut req_id,
                &mut case_output,
                &mut case_errors,
                "state.restore",
                json!({ "checkpoint": cp_val, "strict": false }),
                32,
            );
        }
        if args.record_on_fail {
            let _ = call_step(
                &mut engine,
                &mut req_id,
                &mut case_output,
                &mut case_errors,
                "replay.arm_recorder",
                json!({
                    "enabled": true,
                    "keyframe_interval": (frames / 2).clamp(1, 30),
                    "hash_every_frame": false,
                    "auto_freeze_on_error": false,
                }),
                32,
            );
        }
        if let Some(path) = &case {
            let _ = call_step(
                &mut engine,
                &mut req_id,
                &mut case_output,
                &mut case_errors,
                "script.load",
                json!({ "path": path }),
                32,
            );
        }
        if let Some(resp) = call_step(
            &mut engine,
            &mut req_id,
            &mut case_output,
            &mut case_errors,
            "app.step",
            json!({ "frames": frames }),
            (frames as usize).saturating_add(64),
        ) && resp.get("result").is_some()
        {
            step_succeeded = true;
        }
        let mut case_script_errors = 0usize;
        if let Some(resp) = call_step(
            &mut engine,
            &mut req_id,
            &mut case_output,
            &mut case_errors,
            "script.errors",
            json!({}),
            32,
        ) && let Some(arr) = resp
            .get("result")
            .and_then(|r| r.get("errors"))
            .and_then(Value::as_array)
        {
            case_script_errors = arr.len();
            case_errors.extend(arr.iter().cloned());
        }
        let update_frames = engine
            .app
            .world()
            .get_resource::<pureengine::ctx::Session>()
            .map_or(0, |s| s.update_frames);
        let case_ok = case_errors.is_empty()
            && case_script_errors == 0
            && step_succeeded
            && update_frames == frames;
        if !case_ok && case_errors.is_empty() {
            case_errors
                .push(json!({"message": "test did not complete the requested update frames"}));
        }

        let mut incident_bundle: Option<String> = None;
        let mut repro_command: Option<String> = None;
        if !case_ok && args.record_on_fail {
            let rel = format!(
                "failures/{}.purereplay.json",
                sanitize_case_filename(case.as_deref())
            );
            let reason = format!(
                "pure test failure (case={:?}, script_errors={case_script_errors})",
                case.as_deref().unwrap_or("smoke")
            );
            if let Some(dump_resp) = call_step(
                &mut engine,
                &mut req_id,
                &mut case_output,
                &mut case_errors,
                "replay.dump_incident",
                json!({ "path": rel, "single_file": true, "reason": reason }),
                32,
            ) && let Some(saved_path) = dump_resp
                .get("result")
                .and_then(|r| r.get("path"))
                .and_then(Value::as_str)
            {
                incident_bundle = Some(saved_path.to_string());
                repro_command = Some(format!(
                    "pure --project {} replay run {}",
                    project.root.display(),
                    saved_path
                ));
            }
        }
        let _ = call_step(
            &mut engine,
            &mut req_id,
            &mut case_output,
            &mut case_errors,
            "app.quit",
            json!({ "code": 0 }),
            16,
        );

        ok &= case_ok;
        errors += case_script_errors;
        let mut row = json!({
            "path": case,
            "ok": case_ok,
            "frames": update_frames,
            "requested_frames": frames,
            "script_errors": case_script_errors,
            "errors": case_errors,
        });
        if let Some(bundle_path) = &incident_bundle {
            row["incident_bundle"] = json!(bundle_path);
        }
        if let Some(cmd) = &repro_command {
            row["repro_command"] = json!(cmd);
        }
        results.push(row);
        all_output.extend(case_output);
    }

    let reporter = args
        .reporter
        .as_deref()
        .unwrap_or(if json_mode { "json" } else { "text" });
    if reporter == "junit" {
        print!(
            "{}",
            spec_runner::render_junit_xml(&project.config.project.name, &spec_results, &results)
        );
    } else if reporter == "json" || json_mode {
        let mut payload = json!({
            "ok": ok,
            "script_errors": errors,
            "output": all_output,
            "cases": results,
        });
        if !spec_results.is_empty() {
            payload["specs"] = serde_json::to_value(&spec_results).unwrap_or(Value::Null);
        }
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        for spec in &spec_results {
            if let Some(err) = &spec.load_error {
                eprintln!("FAIL {} (load error): {err}", spec.file);
                continue;
            }
            eprintln!(
                "{} {} ({} passed, {} failed, {} skipped, {}ms)",
                if spec.ok { "PASS" } else { "FAIL" },
                spec.file,
                spec.passed,
                spec.failed,
                spec.skipped,
                spec.duration_ms,
            );
            for c in &spec.cases {
                let tag = match c.status.as_str() {
                    "passed" => "  ok  ",
                    "skipped" => "  skip",
                    _ => "  FAIL",
                };
                eprintln!("{tag} {} ({}ms)", c.full_name, c.duration_ms);
                if let Some(err) = &c.error {
                    eprintln!("       {err}");
                }
                if let Some(tp) = &c.trace_path {
                    eprintln!("       trace: {tp}");
                }
            }
        }
        for line in &all_output {
            eprintln!("{line}");
        }
        for row in &results {
            if let Some(cmd) = row.get("repro_command").and_then(Value::as_str) {
                eprintln!("incident bundle saved; reproduce with:\n  {cmd}");
            }
        }
        if ok {
            eprintln!("test passed");
        } else {
            eprintln!("test failed: {} script error(s)", errors);
        }
    }
    if ok { 0 } else { 1 }
}

fn cmd_types(project_arg: Option<&Path>, out: Option<PathBuf>, json_mode: bool) -> i32 {
    let registry = build_registry();
    let dir = out.unwrap_or_else(|| PathBuf::from("."));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("cannot create {}: {e}", dir.display());
        return 1;
    }
    let (component_docs, nested_docs) = describe_components();
    let mut files: Vec<(&str, String)> = vec![
        (
            "api.json",
            serde_json::to_string_pretty(&registry.schema_document()).unwrap_or_default(),
        ),
        (
            "pureengine.d.ts",
            gen_dts(&registry, &component_docs, &nested_docs),
        ),
        ("pure-test.d.ts", gen_pure_test_dts()),
        ("pureengine.lua", gen_lua_annotations(&registry)),
        ("llms.txt", gen_llms(&registry)),
    ];
    let project_root = project_arg
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    if project_root
        .join("experiments")
        .join("catalog.toml")
        .is_file()
        && let Ok((catalog, _, _, _)) = exp_cmd::load_exp_workspace(&project_root)
    {
        files.push(("experiments.d.ts", types_gen::gen_experiments_dts(&catalog)));
    }
    for (name, content) in &files {
        if let Err(e) = std::fs::write(dir.join(name), content) {
            eprintln!("cannot write {name}: {e}");
            return 1;
        }
    }
    if json_mode {
        println!(
            "{}",
            json!({"ok": true, "out": dir.display().to_string(), "files": files.iter().map(|(n, _)| *n).collect::<Vec<_>>()})
        );
    } else {
        eprintln!("wrote {} files to {}", files.len(), dir.display());
    }
    0
}

fn usage_err(msg: &str) -> i32 {
    eprintln!("usage error: {msg}");
    eprintln!("run `pure --help` for commands");
    2
}

mod mcp {
    use super::*;

    fn build_session_engine(project_arg: Option<&Path>, headless: bool) -> Result<Engine, String> {
        let project = load_project_opt(project_arg)?;
        let mode = if headless {
            Mode::Headless
        } else {
            Mode::NoRender
        };
        let mut cfg = base_config(project.as_ref(), mode);
        cfg.rpc = true;
        let mut engine = Engine::build(cfg, hosts_for(project.as_ref()))
            .map_err(|e| format!("engine build failed: {e}"))?;
        engine.start_manual(true);
        Ok(engine)
    }

    enum SessionTarget {
        Local(Box<Engine>),
        Remote(crate::attach::AttachClient),
    }

    pub fn serve(
        project_arg: Option<&Path>,
        persistent: bool,
        headless: bool,
        attach: Option<&Path>,
        attach_token: Option<&str>,
    ) -> i32 {
        let registry = build_registry();
        let mut engine: Option<SessionTarget> = if let Some(sock) = attach {
            match crate::attach::AttachClient::connect(sock, attach_token) {
                Ok(client) => Some(SessionTarget::Remote(client)),
                Err(e) => {
                    eprintln!("{e}");
                    return 1;
                }
            }
        } else if persistent {
            match build_session_engine(project_arg, headless) {
                Ok(engine) => Some(SessionTarget::Local(Box::new(engine))),
                Err(e) => {
                    eprintln!("{e}");
                    return 1;
                }
            }
        } else {
            None
        };
        let mut tools = Vec::new();
        tools.push(tool_meta(&registry, "capabilities", "system.capabilities"));
        tools.push(tool_meta(&registry, "describe", "system.describe"));
        tools.push(tool_meta(&registry, "call", "system.call"));
        let mut screenshot_tool = tool_meta(&registry, "screenshot", "app.screenshot");
        if let Some(props) = screenshot_tool
            .pointer_mut("/inputSchema/properties")
            .and_then(Value::as_object_mut)
        {
            props.insert(
                "inline_image".to_string(),
                json!({
                    "type": "boolean",
                    "description": "When true, attach a native base64 PNG image content block alongside the JSON summary"
                }),
            );
        }
        tools.push(screenshot_tool);
        for (cap, desc) in [("world.query", "query"), ("script.eval", "eval")] {
            tools.push(tool_meta(&registry, desc, cap));
        }
        // Project Control Plane tools (distinct from World Data Plane capabilities).
        tools.push(json!({
            "name": "check",
            "description": "[Control Plane] Statically validate project.toml, scripts (Lua/JS/TS), and experiments without launching a renderer",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "name": "run",
            "description": "[Control Plane; MCP run ≠ CLI run] Advance N deterministic frames in the current persistent session and optionally capture a screenshot",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "frames": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "Number of frames to advance (default 1)" },
                    "dt": { "type": "number", "exclusiveMinimum": 0, "description": "Optional fixed delta override in seconds" },
                    "screenshot_path": { "type": "string", "description": "Optional output path under .pure/screenshots/" },
                    "annotate": { "type": "array", "items": { "type": "string" }, "description": "Optional screenshot overlays" },
                    "inline_image": { "type": "boolean", "description": "Attach base64 PNG image block when capturing a screenshot" }
                },
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "name": "reset",
            "description": "[Control Plane] Reset the persistent session cleanly (fresh engine instance) or restore from a CheckpointV1 path",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "checkpoint": { "type": "string", "description": "Optional checkpoint path/name to restore instead of cold rebuild" }
                },
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "name": "exp_flow_slice",
            "description": "Return a compact business flow slice projected for a single player (ADR-0008)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "player": { "type": "string" }
                },
                "required": ["from", "player"]
            }
        }));
        tools.push(json!({
            "name": "exp_flow_diff",
            "description": "Diff two business flow slices between player/variant assignments (ADR-0008)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "a": { "type": "string" },
                    "b": { "type": "string" }
                },
                "required": ["from", "a", "b"]
            }
        }));
        tools.push(json!({
            "name": "exp_flow_impact",
            "description": "Compute upstream/downstream impact closure for a component, event, or node (ADR-0008)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" }
                },
                "required": ["target"]
            }
        }));
        tools.push(json!({
            "name": "replay_inspect",
            "description": "Inspect a replay directory or `.purereplay.json` bundle offline (integrity, keyframes, fingerprint drift, diagnostics) (ADR-0009)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }
        }));
        tools.push(json!({
            "name": "replay_diff",
            "description": "Diff two replay bundles or CheckpointV1 JSON files offline at field-path granularity (ADR-0009)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path_a": { "type": "string" },
                    "path_b": { "type": "string" },
                    "step": { "type": "integer" },
                    "max_changes": { "type": "integer" }
                },
                "required": ["path_a", "path_b"]
            }
        }));
        // Vision-less Playwright-grade blind perception/action/assertion shortcuts (ADR-0013).
        tools.push(json!({
            "name": "snapshot",
            "description": "Zero-GPU semantic ARIA tree + CPU Visual Lint (YAML or JSON) and optional ASCII text_view for vision-less models (ADR-0013)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["yaml", "json", "both"], "description": "Default: yaml (lowest token cost)" },
                    "include_text_view": { "type": "boolean", "description": "Also include a symbolic ASCII canvas (`render.text_view`)" },
                    "text_mode": { "type": "string", "enum": ["viewport", "top_down", "side_xy"] },
                    "include_hidden": { "type": "boolean" },
                    "include_lint": { "type": "boolean" },
                    "save_baseline": { "type": "string" }
                }
            }
        }));
        tools.push(json!({
            "name": "act",
            "description": "Perform a semantic action (click/hover/drag/tap/type_text/sequence), advance frames, and return structured Action Delta (`render.semantic_diff`) (ADR-0013)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["click", "hover", "drag", "tap", "type_text", "sequence"] },
                    "params": { "type": "object", "description": "Parameters forwarded to `interact.<action>` or `input.<action>`" },
                    "step_frames": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Frames to step after acting (default 1)" },
                    "step_until": { "type": "array", "items": { "type": "object" }, "description": "Optional `app.step_until` conditions instead of fixed `step_frames`" },
                    "max_frames": { "type": "integer", "minimum": 1, "maximum": 10000 }
                },
                "required": ["action"]
            }
        }));
        tools.push(json!({
            "name": "assert",
            "description": "Auto-waiting zero-GPU assertion (visible/hidden/actionable/text/no_issues/event/sound/data) backed by the capability registry (ADR-0013)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["visible", "hidden", "actionable", "text", "no_issues", "event", "sound", "data"] },
                    "locator": { "type": "object" },
                    "text": { "type": "string" },
                    "event": { "type": "string" },
                    "sound": { "type": "string" },
                    "key": { "type": "string" },
                    "expected": {},
                    "within_frames": { "type": "integer", "minimum": 0, "maximum": 600 },
                    "strict": { "type": "boolean" }
                },
                "required": ["kind"]
            }
        }));
        let mut stdout = std::io::stdout();
        let (line_tx, line_rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                if line_tx.send(line).is_err() {
                    break;
                }
            }
        });
        loop {
            let needs_tick = matches!(
                engine.as_ref(),
                Some(SessionTarget::Local(eng))
                    if eng
                        .app
                        .world()
                        .get_resource::<pureengine::ctx::Session>()
                        .is_some_and(|s| !s.paused || s.busy())
            );
            let line = if needs_tick {
                match line_rx.recv_timeout(std::time::Duration::from_millis(16)) {
                    Ok(Ok(line)) => line,
                    Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(SessionTarget::Local(eng)) = &mut engine {
                            eng.tick();
                            if let Some(code) = finish_exit(eng) {
                                return code;
                            }
                        }
                        continue;
                    }
                }
            } else {
                match line_rx.recv() {
                    Ok(Ok(line)) => line,
                    Ok(Err(_)) | Err(mpsc::RecvError) => break,
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => {
                    let resp = Response::protocol_error(
                        pure_spec::rpc::codes::PARSE_ERROR,
                        "invalid JSON",
                    );
                    let _ = stdout.write_all(resp.to_line().as_bytes());
                    let _ = stdout.flush();
                    continue;
                }
            };
            let method = req
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let is_notification = !req.as_object().is_some_and(|o| o.contains_key("id"));
            let outcome: Result<Value, (i32, String)> = match method.as_str() {
                "initialize" => Ok(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                    "session_mode": match &engine {
                        Some(SessionTarget::Remote(_)) => "attached",
                        Some(SessionTarget::Local(_)) => "persistent",
                        None => "oneshot",
                    },
                    "serverInfo": {"name": "pureengine", "version": env!("CARGO_PKG_VERSION")},
                })),
                "ping" => Ok(json!({})),
                "tools/list" => Ok(json!({"tools": tools.clone()})),
                "tools/call" => {
                    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                    Ok(call_tool(
                        name,
                        arguments,
                        project_arg,
                        headless,
                        &mut engine,
                    ))
                }
                "resources/list" => Ok(json!({"resources": list_resources()})),
                "resources/read" => {
                    let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                    read_resource(uri, &registry, project_arg, engine.as_mut())
                        .map_err(|msg| (-32002, msg))
                }
                "prompts/list" => Ok(json!({"prompts": list_prompts()})),
                "prompts/get" => {
                    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                    get_prompt(name, &arguments).map_err(|msg| (-32602, msg))
                }
                _ if method.starts_with("notifications/") => Ok(Value::Null),
                other => Err((-32601, format!("method not found: `{other}`"))),
            };
            if is_notification {
                if let Some(SessionTarget::Local(eng)) = engine.as_mut()
                    && let Some(code) = finish_exit(eng)
                {
                    return code;
                }
                continue;
            }
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let resp = match outcome {
                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                Err((code, message)) => {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
                }
            };
            let text = format!("{}\n", serde_json::to_string(&resp).unwrap_or_default());
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            if let Some(SessionTarget::Local(eng)) = engine.as_mut()
                && let Some(code) = finish_exit(eng)
            {
                return code;
            }
        }
        0
    }

    fn list_resources() -> Vec<Value> {
        vec![
            json!({"uri": "pure://guide", "name": "PureEngine Guide", "mimeType": "text/markdown", "description": "Concise quickstart manual for driving PureEngine"}),
            json!({"uri": "pure://capabilities/summary", "name": "Capability Summary", "mimeType": "text/markdown", "description": "Layered llms.txt capability summary generated from the live registry"}),
            json!({"uri": "pure://project", "name": "Project Manifest", "mimeType": "application/json", "description": "Loaded project.toml summary"}),
            json!({"uri": "pure://world/summary", "name": "Viewport & World Summary", "mimeType": "application/json", "description": "Live app.stats and render.viewport_summary for the current session"}),
            json!({"uri": "pure://errors/recent", "name": "Recent Errors", "mimeType": "application/json", "description": "Recent engine log errors and script error counts"}),
        ]
    }

    fn read_resource(
        uri: &str,
        registry: &pureengine::ctx::CapabilityRegistry,
        project_arg: Option<&Path>,
        session: Option<&mut SessionTarget>,
    ) -> Result<Value, String> {
        match uri {
            "pure://guide" => Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": pureengine::caps::system::GUIDE,
                }]
            })),
            "pure://capabilities/summary" => Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": types_gen::gen_llms(registry),
                }]
            })),
            "pure://project" => {
                let project = load_project_opt(project_arg)?;
                let body = match project {
                    Some(p) => json!({
                        "root": p.root.display().to_string(),
                        "name": p.config.project.name,
                        "entries": p.config.scripts.entries,
                        "scripts": p.config.script_entries().iter().map(|e| e.display().to_string()).collect::<Vec<_>>(),
                    }),
                    None => json!({"loaded": false}),
                };
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&body).unwrap_or_default(),
                    }]
                }))
            }
            "pure://world/summary" => {
                let Some(target) = session else {
                    return Ok(json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": serde_json::to_string_pretty(&json!({"session_mode": "oneshot", "note": "start persistent MCP session to inspect live world"})).unwrap_or_default(),
                        }]
                    }));
                };
                let stats = exec_on_target(target, "app.stats", json!({}));
                let viewport = exec_on_target(target, "render.viewport_summary", json!({}));
                let body = json!({
                    "stats": stats.value.unwrap_or_else(|| json!({"error": stats.error})),
                    "viewport": viewport.value.unwrap_or_else(|| json!({"error": viewport.error})),
                });
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&body).unwrap_or_default(),
                    }]
                }))
            }
            "pure://errors/recent" => {
                let Some(target) = session else {
                    return Ok(json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": serde_json::to_string_pretty(&json!({"session_mode": "oneshot", "errors": []})).unwrap_or_default(),
                        }]
                    }));
                };
                let log_errs = exec_on_target(target, "log.errors", json!({}));
                let scripts = exec_on_target(target, "script.list", json!({}));
                let body = json!({
                    "log_errors": log_errs.value.unwrap_or_else(|| json!({"error": log_errs.error})),
                    "scripts": scripts.value.unwrap_or_else(|| json!({"error": scripts.error})),
                });
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&body).unwrap_or_default(),
                    }]
                }))
            }
            other => Err(format!("unknown resource URI `{other}`")),
        }
    }

    fn list_prompts() -> Vec<Value> {
        vec![
            json!({
                "name": "create_game_loop",
                "description": "Step-by-step workflow to author and verify a 2D/3D game in PureEngine",
                "arguments": [{"name": "goal", "description": "Game idea or feature to build", "required": true}]
            }),
            json!({
                "name": "diagnose_replay_incident",
                "description": "Triage a failing replay or incident bundle using ADR-0009 tools",
                "arguments": [{"name": "bundle_path", "description": "Path to replay directory or .purereplay.json", "required": true}]
            }),
            json!({
                "name": "add_regression_test",
                "description": "Write a deterministic automated test script with viewport and visual assertions",
                "arguments": [{"name": "feature", "description": "Gameplay invariant or behavior to cover", "required": true}]
            }),
        ]
    }

    fn get_prompt(name: &str, args: &Value) -> Result<Value, String> {
        let arg = |k: &str, fallback: &str| {
            args.get(k)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_string()
        };
        let (description, text) = match name {
            "create_game_loop" => (
                "PureEngine game authoring workflow",
                format!(
                    "Build `{}` in PureEngine:\n\
                    1. Read `pure://guide` and call `capabilities` with `{{\"preset\":\"core\"}}`.\n\
                    2. Spawn scene entities via `world.batch` with stable `PureEntityKey` tags.\n\
                    3. Run `check` after edits, advance frames via `run`, and inspect framing/UI overlaps via `call` -> `render.viewport_summary`.\n\
                    4. Only call `screenshot` with `inline_image: true` when visual verification is needed.",
                    arg("goal", "playable prototype")
                ),
            ),
            "diagnose_replay_incident" => (
                "ADR-0009 replay incident triage workflow",
                format!(
                    "Diagnose `{}`:\n\
                    1. Call `replay_inspect` with `{{\"path\":\"{}\"}}` to inspect integrity, keyframes, and fingerprint drift.\n\
                    2. Compare against a passing bundle/checkpoint via `replay_diff`.\n\
                    3. Restore the preceding keyframe via `reset` `{{\"checkpoint\":\"...\"}}` and step deterministically via `run`.\n\
                    4. Fix root cause and re-run `pure test --replay`.",
                    arg("bundle_path", ".pure/replays/incident"),
                    arg("bundle_path", ".pure/replays/incident"),
                ),
            ),
            "add_regression_test" => (
                "Deterministic PureEngine regression test workflow",
                format!(
                    "Add a regression test covering `{}`:\n\
                    1. Call `app.pause` and `app.step` for fixed-delta determinism.\n\
                    2. Assert logical state via `world.observe` (with `keys` and `expected_world_rev`) and spatial/UI layout via `render.viewport_summary`.\n\
                    3. For rendered checks, assert via `app.screenshot_diff` with tolerance/ignore_rects.\n\
                    4. Verify via `pure test --record-on-fail`.",
                    arg("feature", "gameplay behavior")
                ),
            ),
            other => return Err(format!("unknown prompt `{other}`")),
        };
        Ok(json!({
            "description": description,
            "messages": [{"role": "user", "content": {"type": "text", "text": text}}]
        }))
    }

    fn finish_exit(engine: &mut Engine) -> Option<i32> {
        if engine.exit_code().is_none()
            && engine
                .app
                .world()
                .get_resource::<pureengine::ctx::Session>()
                .is_some_and(|s| s.actions.quit.is_some())
        {
            engine.tick();
        }
        engine.exit_code()
    }

    fn tool_meta(registry: &pureengine::ctx::CapabilityRegistry, tool: &str, cap: &str) -> Value {
        let spec = registry.get(cap);
        let input_schema = spec
            .and_then(|s| s.params.clone())
            .unwrap_or_else(|| json!({"type": "object"}));
        json!({
            "name": tool,
            "description": spec.map(|s| s.summary.clone()).unwrap_or_default(),
            "inputSchema": input_schema,
        })
    }

    fn exec_on_session(engine: &mut Engine, cap: &str, params: Value) -> OneShotResult {
        let req = Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(1)),
            method: "call".into(),
            params: Some(json!({"capability": cap, "params": params})),
        };
        engine.push_request(req);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(35);
        let mut response = None;
        while std::time::Instant::now() < deadline {
            engine.tick();
            for line in engine.take_output() {
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && value.get("id") == Some(&json!(1))
                {
                    response = Some(value);
                }
            }
            if response.is_some() {
                break;
            }
        }
        let value = response.as_ref().and_then(|r| r.get("result")).cloned();
        let error = response
            .as_ref()
            .and_then(|r| r.get("error"))
            .map(|e| e.get("data").cloned().unwrap_or_else(|| e.clone()));
        OneShotResult {
            value,
            error,
            output: Vec::new(),
            script_errors: 0,
            update_frames: 0,
        }
    }

    fn exec_on_target(target: &mut SessionTarget, cap: &str, params: Value) -> OneShotResult {
        match target {
            SessionTarget::Local(engine) => exec_on_session(engine, cap, params),
            SessionTarget::Remote(client) => match client.call(cap, params) {
                Ok(resp) => {
                    let value = resp.get("result").cloned();
                    let error = resp
                        .get("error")
                        .map(|e| e.get("data").cloned().unwrap_or_else(|| e.clone()));
                    OneShotResult {
                        value,
                        error,
                        output: Vec::new(),
                        script_errors: 0,
                        update_frames: 0,
                    }
                }
                Err(e) => OneShotResult {
                    value: None,
                    error: Some(json!({"message": e})),
                    output: Vec::new(),
                    script_errors: 0,
                    update_frames: 0,
                },
            },
        }
    }

    pub(crate) fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        let mut i = 0;
        while i < bytes.len() {
            let b0 = bytes[i];
            let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
            let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if i + 1 < bytes.len() {
                out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                out.push('=');
            }
            if i + 2 < bytes.len() {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
            i += 3;
        }
        out
    }

    pub(crate) fn format_screenshot_result(value: &Value, inline_image: bool) -> Value {
        let mut content = Vec::new();
        if inline_image
            && let Some(path) = value.get("path").and_then(Value::as_str)
            && let Ok(bytes) = std::fs::read(path)
        {
            content.push(json!({
                "type": "image",
                "data": base64_encode(&bytes),
                "mimeType": "image/png",
            }));
        }
        content.push(json!({
            "type": "text",
            "text": serde_json::to_string_pretty(value).unwrap_or_default(),
        }));
        json!({"content": content})
    }

    fn call_tool(
        name: &str,
        mut arguments: Value,
        project_arg: Option<&Path>,
        headless: bool,
        session: &mut Option<SessionTarget>,
    ) -> Value {
        match name {
            "check" => {
                return match collect_check_report(project_arg) {
                    Ok((_project, problems)) => {
                        let has_error = problems.iter().any(|p| p.severity == "error");
                        let payload = json!({
                            "ok": !has_error,
                            "problems": problems.iter().map(|p| p.to_value()).collect::<Vec<_>>(),
                            "count": problems.len(),
                        });
                        json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default()}], "isError": has_error})
                    }
                    Err(e) => {
                        json!({"content": [{"type": "text", "text": e}], "isError": true})
                    }
                };
            }
            "run" => {
                let Some(target) = session.as_mut() else {
                    return json!({"content": [{"type": "text", "text": "`run` requires a persistent or attached MCP session (omit `--oneshot`)"}], "isError": true});
                };
                let frames = arguments
                    .get("frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 10_000);
                let mut step_params = json!({"frames": frames});
                if let Some(dt) = arguments.get("dt")
                    && let Some(obj) = step_params.as_object_mut()
                {
                    obj.insert("dt".to_string(), dt.clone());
                }
                let step_res = exec_on_target(target, "app.step", step_params);
                if let Some(err) = step_res.error {
                    return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                }
                let mut summary = json!({"step": step_res.value});
                let inline_image = arguments
                    .get("inline_image")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(path) = arguments.get("screenshot_path").and_then(Value::as_str) {
                    let mut shot_params = json!({"path": path});
                    if let Some(ann) = arguments.get("annotate")
                        && let Some(obj) = shot_params.as_object_mut()
                    {
                        obj.insert("annotate".to_string(), ann.clone());
                    }
                    let shot_res = exec_on_target(target, "app.screenshot", shot_params);
                    if let Some(err) = shot_res.error {
                        return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                    }
                    if let Some(shot_val) = shot_res.value {
                        if let Some(obj) = summary.as_object_mut() {
                            obj.insert("screenshot".to_string(), shot_val.clone());
                        }
                        let mut res = format_screenshot_result(&shot_val, inline_image);
                        if let Some(arr) = res.get_mut("content").and_then(Value::as_array_mut)
                            && let Some(last) = arr.last_mut()
                        {
                            *last = json!({"type": "text", "text": serde_json::to_string_pretty(&summary).unwrap_or_default()});
                        }
                        return res;
                    }
                }
                return json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&summary).unwrap_or_default()}]});
            }
            "reset" => {
                if session.is_none() {
                    return json!({"content": [{"type": "text", "text": "`reset` requires a persistent or attached MCP session (omit `--oneshot`)"}], "isError": true});
                }
                if let Some(checkpoint) = arguments.get("checkpoint").and_then(Value::as_str) {
                    let target = session.as_mut().unwrap();
                    let res = exec_on_target(target, "state.restore", json!({"path": checkpoint}));
                    return match (&res.error, &res.value) {
                        (Some(e), _) => {
                            json!({"content": [{"type": "text", "text": serde_json::to_string(e).unwrap_or_default()}], "isError": true})
                        }
                        (None, Some(v)) => {
                            json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(v).unwrap_or_default()}]})
                        }
                        _ => {
                            json!({"content": [{"type": "text", "text": "no result"}], "isError": true})
                        }
                    };
                }
                if matches!(session.as_ref(), Some(SessionTarget::Remote(_))) {
                    return json!({"content": [{"type": "text", "text": "cold engine reset is not supported on an attached simulator; pass `checkpoint` to restore or restart the simulator"}], "isError": true});
                }
                return match build_session_engine(project_arg, headless) {
                    Ok(fresh) => {
                        *session = Some(SessionTarget::Local(Box::new(fresh)));
                        let stats =
                            exec_on_target(session.as_mut().unwrap(), "app.stats", json!({}));
                        let payload = json!({
                            "reset": true,
                            "mode": if headless { "headless" } else { "no_render" },
                            "stats": stats.value,
                        });
                        json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default()}]})
                    }
                    Err(e) => {
                        json!({"content": [{"type": "text", "text": e}], "isError": true})
                    }
                };
            }
            "screenshot" => {
                let inline_image = arguments
                    .as_object_mut()
                    .and_then(|o| o.remove("inline_image"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let res = exec_capability(
                    "app.screenshot",
                    arguments,
                    project_arg,
                    Mode::Headless,
                    session.as_mut(),
                );
                return match (&res.error, &res.value) {
                    (Some(e), _) => {
                        json!({"content": [{"type": "text", "text": serde_json::to_string(e).unwrap_or_default()}], "isError": true})
                    }
                    (None, Some(v)) => format_screenshot_result(v, inline_image),
                    _ => {
                        json!({"content": [{"type": "text", "text": "no result"}], "isError": true})
                    }
                };
            }
            "exp_flow_slice" | "exp_flow_diff" | "exp_flow_impact" => {
                return crate::exp_flow::handle_mcp_tool(name, &arguments, project_arg);
            }
            "replay_inspect" | "replay_diff" => {
                return crate::replay_cmd::handle_mcp_tool(name, &arguments, project_arg);
            }
            "snapshot" => {
                let format = arguments
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("yaml");
                let include_text_view = arguments
                    .get("include_text_view")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let text_mode = arguments
                    .get("text_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("viewport");
                let mut snap_params = json!({
                    "format": format,
                    "include_hidden": arguments.get("include_hidden").and_then(Value::as_bool).unwrap_or(false),
                    "include_lint": arguments.get("include_lint").and_then(Value::as_bool).unwrap_or(true),
                });
                if let Some(slot) = arguments.get("save_baseline").and_then(Value::as_str) {
                    snap_params["save_baseline"] = json!(slot);
                }
                let snap_res = exec_capability(
                    "render.semantic_snapshot",
                    snap_params,
                    project_arg,
                    Mode::NoRender,
                    session.as_mut(),
                );
                if let Some(err) = snap_res.error {
                    return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                }
                let mut out = snap_res.value.unwrap_or_else(|| json!({}));
                if include_text_view {
                    let tv_res = exec_capability(
                        "render.text_view",
                        json!({ "mode": text_mode }),
                        project_arg,
                        Mode::NoRender,
                        session.as_mut(),
                    );
                    if let Some(tv) = tv_res.value {
                        out["text_view"] = tv;
                    }
                }
                return json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&out).unwrap_or_default()}]});
            }
            "act" => {
                let Some(target) = session.as_mut() else {
                    return json!({"content": [{"type": "text", "text": "`act` requires a persistent or attached MCP session (omit `--oneshot`)"}], "isError": true});
                };
                let action = arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let cap = match action {
                    "click" => "interact.click",
                    "hover" => "interact.hover",
                    "drag" => "interact.drag",
                    "tap" => "input.tap",
                    "type_text" => "input.type_text",
                    "sequence" => "input.sequence",
                    other => {
                        return json!({"content": [{"type": "text", "text": format!("unknown act action `{other}`")}], "isError": true});
                    }
                };
                let _ = exec_on_target(
                    target,
                    "render.semantic_snapshot",
                    json!({ "format": "json", "include_lint": false }),
                );
                let act_params = arguments
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let act_res = exec_on_target(target, cap, act_params);
                if let Some(err) = act_res.error {
                    return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                }
                let step_val = if let Some(until) = arguments.get("step_until") {
                    let max_frames = arguments
                        .get("max_frames")
                        .and_then(Value::as_u64)
                        .unwrap_or(120);
                    let st = exec_on_target(
                        target,
                        "app.step_until",
                        json!({ "max_frames": max_frames, "until": until }),
                    );
                    if let Some(err) = st.error {
                        return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                    }
                    st.value
                } else {
                    let frames = arguments
                        .get("step_frames")
                        .and_then(Value::as_u64)
                        .unwrap_or(1);
                    if frames > 0 {
                        let st = exec_on_target(target, "app.step", json!({ "frames": frames }));
                        if let Some(err) = st.error {
                            return json!({"content": [{"type": "text", "text": serde_json::to_string(&err).unwrap_or_default()}], "isError": true});
                        }
                        st.value
                    } else {
                        None
                    }
                };
                let delta = exec_on_target(target, "render.semantic_diff", json!({})).value;
                let payload = json!({
                    "action": action,
                    "capability": cap,
                    "result": act_res.value,
                    "step": step_val,
                    "delta": delta,
                });
                return json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default()}]});
            }
            "assert" => {
                let kind = arguments.get("kind").and_then(Value::as_str).unwrap_or("");
                let within_frames = arguments
                    .get("within_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(30)
                    .min(600);
                let mut waited = 0u64;
                let mut passed = false;
                let mut last_detail = Value::Null;

                for step_idx in 0..=within_frames {
                    if step_idx > 0 {
                        if let Some(target) = session.as_mut() {
                            let _ = exec_on_target(target, "app.step", json!({ "frames": 1 }));
                            waited = step_idx;
                        } else {
                            break;
                        }
                    }
                    match kind {
                        "visible" | "hidden" | "actionable" | "text" => {
                            let loc = arguments
                                .get("locator")
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            let res = exec_capability(
                                "interact.locate",
                                loc,
                                project_arg,
                                Mode::NoRender,
                                session.as_mut(),
                            );
                            let matches = res
                                .value
                                .as_ref()
                                .and_then(|v| v.get("matches"))
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            passed = match kind {
                                "visible" => matches
                                    .iter()
                                    .any(|m| m.get("visible") == Some(&Value::Bool(true))),
                                "hidden" => {
                                    matches.is_empty()
                                        || matches
                                            .iter()
                                            .all(|m| m.get("visible") != Some(&Value::Bool(true)))
                                }
                                "actionable" => {
                                    matches.len() == 1
                                        && matches[0].get("actionable") == Some(&Value::Bool(true))
                                }
                                "text" => {
                                    let want =
                                        arguments.get("text").and_then(Value::as_str).unwrap_or("");
                                    matches.iter().any(|m| {
                                        m.get("text").and_then(Value::as_str) == Some(want)
                                            || m.get("label").and_then(Value::as_str) == Some(want)
                                    })
                                }
                                _ => false,
                            };
                            last_detail =
                                res.value.unwrap_or_else(|| json!({ "error": res.error }));
                        }
                        "no_issues" => {
                            let strict = arguments
                                .get("strict")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let res = exec_capability(
                                "render.semantic_snapshot",
                                json!({ "format": "json", "include_lint": true }),
                                project_arg,
                                Mode::NoRender,
                                session.as_mut(),
                            );
                            let issues: Vec<Value> = res
                                .value
                                .as_ref()
                                .and_then(|v| v.get("snapshot"))
                                .and_then(|s| s.get("visual_lint"))
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter(|i| {
                                            strict
                                                || i.get("severity").and_then(Value::as_str)
                                                    == Some("error")
                                        })
                                        .cloned()
                                        .collect()
                                })
                                .unwrap_or_default();
                            passed = issues.is_empty();
                            last_detail = json!({ "issues": issues });
                        }
                        "event" => {
                            let ev_name =
                                arguments.get("event").and_then(Value::as_str).unwrap_or("");
                            let res = exec_capability(
                                "event.recent",
                                json!({ "name": ev_name, "limit": 50 }),
                                project_arg,
                                Mode::NoRender,
                                session.as_mut(),
                            );
                            let evs = res
                                .value
                                .as_ref()
                                .and_then(|v| v.get("events"))
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            passed = !evs.is_empty();
                            last_detail = json!({ "events": evs });
                        }
                        "sound" => {
                            let needle = arguments
                                .get("sound")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let res = exec_capability(
                                "audio.history",
                                json!({ "limit": 50 }),
                                project_arg,
                                Mode::NoRender,
                                session.as_mut(),
                            );
                            let evs = res
                                .value
                                .as_ref()
                                .and_then(|v| v.get("events"))
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            passed = evs.iter().any(|e| {
                                e.get("path")
                                    .and_then(Value::as_str)
                                    .is_some_and(|p| p.to_ascii_lowercase().contains(&needle))
                            });
                            last_detail = json!({ "audio_events": evs });
                        }
                        "data" => {
                            let key = arguments.get("key").and_then(Value::as_str).unwrap_or("");
                            let expected =
                                arguments.get("expected").cloned().unwrap_or(Value::Null);
                            let res = exec_capability(
                                "data.get",
                                json!({ "key": key }),
                                project_arg,
                                Mode::NoRender,
                                session.as_mut(),
                            );
                            let actual = res
                                .value
                                .as_ref()
                                .and_then(|v| v.get("value"))
                                .cloned()
                                .unwrap_or(Value::Null);
                            passed = actual == expected;
                            last_detail =
                                json!({ "key": key, "expected": expected, "actual": actual });
                        }
                        other => {
                            return json!({"content": [{"type": "text", "text": format!("unknown assert kind `{other}`")}], "isError": true});
                        }
                    }
                    if passed {
                        break;
                    }
                }
                let payload = json!({
                    "passed": passed,
                    "kind": kind,
                    "waited_frames": waited,
                    "detail": last_detail,
                });
                return json!({
                    "content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default()}],
                    "isError": !passed,
                });
            }
            _ => {}
        }
        let (cap, params) = match name {
            "capabilities" => ("system.capabilities", arguments),
            "describe" => ("system.describe", arguments),
            "call" => {
                let c = arguments
                    .get("capability")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let p = arguments.get("params").cloned().unwrap_or(json!({}));
                return run_capability(&c, p, project_arg, Mode::NoRender, session.as_mut());
            }
            "query" => ("world.query", arguments),
            "eval" => ("script.eval", arguments),
            other => {
                return json!({"content": [{"type": "text", "text": format!("unknown tool `{other}`")}], "isError": true});
            }
        };
        run_capability(cap, params, project_arg, Mode::NoRender, session.as_mut())
    }

    fn exec_capability(
        cap: &str,
        params: Value,
        project_arg: Option<&Path>,
        mode: Mode,
        session: Option<&mut SessionTarget>,
    ) -> OneShotResult {
        if let Some(target) = session {
            exec_on_target(target, cap, params)
        } else {
            let project = match load_project_opt(project_arg) {
                Ok(p) => p,
                Err(e) => {
                    return OneShotResult {
                        value: None,
                        error: Some(json!({"message": e})),
                        output: Vec::new(),
                        script_errors: 0,
                        update_frames: 0,
                    };
                }
            };
            let req = Request {
                jsonrpc: "2.0".into(),
                id: Some(RequestId::Number(1)),
                method: "call".into(),
                params: Some(json!({"capability": cap, "params": params})),
            };
            run_one_shot(project.as_ref(), vec![req, quit_req()], mode, Some(30))
        }
    }

    fn run_capability(
        cap: &str,
        params: Value,
        project_arg: Option<&Path>,
        mode: Mode,
        session: Option<&mut SessionTarget>,
    ) -> Value {
        let res = exec_capability(cap, params, project_arg, mode, session);
        match (&res.error, &res.value) {
            (Some(e), _) => {
                json!({"content": [{"type": "text", "text": serde_json::to_string(e).unwrap_or_default()}], "isError": true})
            }
            (None, Some(v)) => {
                json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(v).unwrap_or_default()}]})
            }
            _ => json!({"content": [{"type": "text", "text": "no result"}], "isError": true}),
        }
    }
}

#[cfg(test)]
mod mcp_tests {
    use super::*;

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(mcp::base64_encode(b""), "");
        assert_eq!(mcp::base64_encode(b"f"), "Zg==");
        assert_eq!(mcp::base64_encode(b"fo"), "Zm8=");
        assert_eq!(mcp::base64_encode(b"foo"), "Zm9v");
        assert_eq!(mcp::base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn format_screenshot_result_emits_inline_image_block() {
        let path = std::env::temp_dir().join(format!("pure-mcp-img-{}.png", std::process::id()));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let val = json!({"path": path.to_string_lossy(), "width": 1, "height": 1});

        let without = mcp::format_screenshot_result(&val, false);
        assert_eq!(without["content"].as_array().unwrap().len(), 1);
        assert_eq!(without["content"][0]["type"], "text");

        let with_img = mcp::format_screenshot_result(&val, true);
        let content = with_img["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["mimeType"], "image/png");
        assert_eq!(content[0]["data"], mcp::base64_encode(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(content[1]["type"], "text");

        let _ = std::fs::remove_file(&path);
    }
}
