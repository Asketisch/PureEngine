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
    ctx::{RpcIn, RpcOut},
    engine::{Engine, EngineConfig, Hosts, Mode},
    project::{Dimension, Language, LoadedProject, manifest_template},
};

mod types_gen;

use types_gen::{describe_components, gen_dts, gen_llms, gen_lua_annotations};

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
    /// Run built-in smoke checks (project entry scripts load on startup).
    Test(TestArgs),
    /// Generate TypeScript declarations, Lua annotations, api.json and llms.txt.
    Types {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Start the MCP server on stdio.
    Mcp,
}

#[derive(clap::Args)]
struct RunArgs {
    #[arg(long)]
    headless: bool,
    #[arg(long)]
    windowed: bool,
    #[arg(long)]
    no_render: bool,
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
}

#[derive(clap::Args)]
struct TestArgs {
    #[arg(long)]
    frames: Option<u64>,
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
        Command::Types { out } => cmd_types(out, json_mode),
        Command::Mcp => mcp::serve(cli.project.as_deref()),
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

fn load_project_opt(arg: Option<&Path>) -> Option<LoadedProject> {
    match find_project(arg) {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("{e} (continuing without a project)");
            None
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
    let agents = format!(
        "# {name} — PureEngine project\n\nDrive the engine only through capabilities: `pure caps`, `pure describe <name>`, `pure call <capability> --params '{{...}}'`, or the `engine` object in scripts. Start with `pure guide`.\n"
    );
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(root.join("scripts")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("assets")).map_err(|e| e.to_string())?;
        std::fs::write(
            root.join("project.toml"),
            manifest_template(name, &entry, dimension),
        )
        .map_err(|e| e.to_string())?;
        std::fs::write(root.join(&entry), &script).map_err(|e| e.to_string())?;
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
            "created project `{name}` ({entry}); run `pure check` then `pure run --no-render --frames 5`"
        );
    }
    0
}

fn entry_script(lang: &str, dim: Dimension) -> String {
    match dim {
        Dimension::D2 => match lang {
            "lua" => "-- PureEngine entry script. `engine` is built from the capability registry.\nengine.on(\"init\", function()\n  engine.world.spawn({ components = { Name = \"hero\", Transform = { translation = { 0, 0, 0 } }, Sprite = { color = \"#4da3ff\" } } })\nend)\n".into(),
            "ts" => "// PureEngine entry script. Types come from the generated pureengine.d.ts (`pure types`).\nengine.on(\"init\", () => {\n  engine.world.spawn({ components: { Name: \"hero\", Transform: { translation: [0, 0, 0] }, Sprite: { color: \"#4da3ff\" } } });\n});\n".into(),
            _ => "// PureEngine entry script. `engine` is built from the capability registry.\nengine.on(\"init\", () => {\n  engine.world.spawn({ components: { Name: \"hero\", Transform: { translation: [0, 0, 0] }, Sprite: { color: \"#4da3ff\" } } });\n});\n".into(),
        },
        Dimension::D3 => match lang {
            "lua" => "-- PureEngine entry script. `engine` is built from the capability registry.\nengine.on(\"init\", function()\n  engine.world.spawn({ components = { Name = \"hero\", Transform = { translation = { 0, 0, 3 } } } })\nend)\n".into(),
            "ts" => "// PureEngine entry script. Types come from the generated pureengine.d.ts (`pure types`).\nengine.on(\"init\", () => {\n  engine.world.spawn({ components: { Name: \"hero\", Transform: { translation: [0, 0, 3] } } });\n});\n".into(),
            _ => "// PureEngine entry script. `engine` is built from the capability registry.\nengine.on(\"init\", () => {\n  engine.world.spawn({ components: { Name: \"hero\", Transform: { translation: [0, 0, 3] } } });\n});\n".into(),
        },
    }
}

fn cmd_check(project_arg: Option<&Path>, json_mode: bool) -> i32 {
    let project = match find_project(project_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let problems = project.config.check(&project.root);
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
    let project = load_project_opt(project_arg);
    let mode = if args.windowed {
        Mode::Windowed
    } else if args.no_render {
        Mode::NoRender
    } else {
        Mode::Headless
    };
    let mut cfg = base_config(project.as_ref(), mode);
    cfg.frames = args.frames.or(if args.rpc { None } else { Some(60) });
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
        let (tx, rx) = mpsc::channel::<Request>();
        h.rpc_in = Some(RpcIn::new(rx));
        h.rpc_out = Some(std::sync::Arc::new(RpcOut::new(
            Box::new(std::io::stdout()),
        )));
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut out = std::io::stdout();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match parse_request(&line) {
                    Ok(Some(req)) => {
                        if tx.send(req).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(resp) => {
                        let _ = out.write_all(resp.to_line().as_bytes());
                        let _ = out.flush();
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
    let code = engine.run();
    if !args.rpc {
        for line in engine.take_output() {
            if json_mode {
                println!("{line}");
            } else {
                eprintln!("{line}");
            }
        }
    }
    if let Some(session) = engine.take_report() {
        let n = session.script_errors().len();
        if n > 0 && code == 0 {
            eprintln!("{n} script error(s) recorded (see script.errors)");
            return 1;
        }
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
        if let Ok(resp) = serde_json::from_str::<Response>(line) {
            if resp.id != Some(RequestId::Number(1)) {
                continue;
            }
            if let Some(res) = resp.result {
                value = Some(res);
            }
            if let Some(err) = resp.error {
                error = Some(
                    err.data
                        .and_then(|d| d.get("error").cloned())
                        .unwrap_or_else(|| json!({"message": err.message})),
                );
            }
        }
    }
    let script_errors = engine
        .take_report()
        .map(|s| s.script_errors().len())
        .unwrap_or(0);
    OneShotResult {
        value,
        error,
        output,
        script_errors,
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
    let project = load_project_opt(project_arg);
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
    let project = load_project_opt(project_arg);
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

fn cmd_test(project_arg: Option<&Path>, args: TestArgs, json_mode: bool) -> i32 {
    let project = match find_project(project_arg) {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let reqs = vec![
        Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(1)),
            method: "system.ping".into(),
            params: Some(json!({})),
        },
        Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(2)),
            method: "script.list".into(),
            params: Some(json!({})),
        },
        Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(3)),
            method: "script.errors".into(),
            params: Some(json!({})),
        },
        quit_req(),
    ];
    let res = run_one_shot(
        project.as_ref(),
        reqs,
        Mode::NoRender,
        args.frames.or(Some(30)),
    );
    let ok = res.error.is_none() && res.script_errors == 0;
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"ok": ok, "script_errors": res.script_errors, "output": res.output})
            )
            .unwrap()
        );
    } else {
        for line in &res.output {
            eprintln!("{line}");
        }
        if ok {
            eprintln!("test passed");
        } else {
            eprintln!("test failed: {} script error(s)", res.script_errors);
        }
    }
    if ok { 0 } else { 1 }
}

fn cmd_types(out: Option<PathBuf>, json_mode: bool) -> i32 {
    let registry = build_registry();
    let dir = out.unwrap_or_else(|| PathBuf::from("."));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("cannot create {}: {e}", dir.display());
        return 1;
    }
    let (component_docs, nested_docs) = describe_components();
    let files: [(&str, String); 4] = [
        (
            "api.json",
            serde_json::to_string_pretty(&registry.schema_document()).unwrap_or_default(),
        ),
        (
            "pureengine.d.ts",
            gen_dts(&registry, &component_docs, &nested_docs),
        ),
        ("pureengine.lua", gen_lua_annotations(&registry)),
        ("llms.txt", gen_llms(&registry)),
    ];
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

    pub fn serve(project_arg: Option<&Path>) -> i32 {
        let registry = build_registry();
        let mut tools = Vec::new();
        tools.push(tool_meta(&registry, "capabilities", "system.capabilities"));
        tools.push(tool_meta(&registry, "describe", "system.describe"));
        tools.push(tool_meta(&registry, "call", "system.call"));
        for (cap, desc) in [
            ("app.screenshot", "screenshot"),
            ("world.query", "query"),
            ("script.eval", "eval"),
        ] {
            tools.push(tool_meta(&registry, desc, cap));
        }
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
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
            let result: Option<Value> = match method.as_str() {
                "initialize" => Some(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pureengine", "version": env!("CARGO_PKG_VERSION")},
                })),
                "ping" => Some(json!({})),
                "tools/list" => Some(json!({"tools": tools.clone()})),
                "tools/call" => {
                    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                    Some(call_tool(name, arguments, project_arg))
                }
                _ => None,
            };
            if is_notification {
                continue;
            }
            let result = result.unwrap_or(Value::Null);
            let resp = json!({"jsonrpc": "2.0", "id": req.get("id").cloned().unwrap_or(Value::Null), "result": result});
            let text = format!("{}\n", serde_json::to_string(&resp).unwrap_or_default());
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
        }
        0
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

    fn call_tool(name: &str, arguments: Value, project_arg: Option<&Path>) -> Value {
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
                return run_capability(&c, p, project_arg, Mode::NoRender);
            }
            "screenshot" => ("app.screenshot", arguments),
            "query" => ("world.query", arguments),
            "eval" => ("script.eval", arguments),
            other => {
                return json!({"content": [{"type": "text", "text": format!("unknown tool `{other}`")}], "isError": true});
            }
        };
        let mode = if cap == "app.screenshot" {
            Mode::Headless
        } else {
            Mode::NoRender
        };
        run_capability(cap, params, project_arg, mode)
    }

    fn run_capability(cap: &str, params: Value, project_arg: Option<&Path>, mode: Mode) -> Value {
        let project = load_project_opt(project_arg);
        let req = Request {
            jsonrpc: "2.0".into(),
            id: Some(RequestId::Number(1)),
            method: "call".into(),
            params: Some(json!({"capability": cap, "params": params})),
        };
        let res = run_one_shot(project.as_ref(), vec![req, quit_req()], mode, Some(30));
        match (&res.error, &res.value) {
            (Some(e), _) => {
                json!({"content": [{"type": "text", "text": e.get("message").and_then(|v| v.as_str()).unwrap_or("call failed").to_string()}], "isError": true})
            }
            (None, Some(v)) => {
                json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(v).unwrap_or_default()}]})
            }
            _ => json!({"content": [{"type": "text", "text": "no result"}], "isError": true}),
        }
    }
}
