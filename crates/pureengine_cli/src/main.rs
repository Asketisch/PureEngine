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
    let files: [(&str, String); 4] = [
        (
            "api.json",
            serde_json::to_string_pretty(&registry.schema_document()).unwrap_or_default(),
        ),
        (
            "pureengine.d.ts",
            gen_dts(&registry, &describe_components()),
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

/// JSON Schema -> TypeScript type conversion for `pure types`.
///
/// Precision rules (deterministic, registry-driven):
/// * titled object schemas become named interfaces (deduplicated by a structural key;
///   the few same-title/different-body collisions get a capability-qualified suffix);
/// * `required` drives optionality, `enum`/`const` become literal unions,
///   `["string","null"]` etc. become unions with `null`, `anyOf`/`oneOf` become unions,
///   `prefixItems` becomes a tuple, `additionalProperties: {}` becomes an index signature;
/// * a schema with no type information (`AnyValue`, `{}`) maps to `unknown` — honest,
///   rather than inventing a shape. Result types use the same rules as params.
struct DtsGen {
    /// structural key -> emitted type name
    named: std::collections::BTreeMap<String, String>,
    /// emitted declarations in first-seen order
    decls: Vec<String>,
    /// `$defs` name -> emitted type name (global pool; first body wins)
    defs: std::collections::BTreeMap<String, String>,
    /// all emitted names, for collision suffixing
    used: std::collections::HashSet<String>,
}

impl DtsGen {
    fn new() -> Self {
        Self {
            named: std::collections::BTreeMap::new(),
            decls: Vec::new(),
            defs: std::collections::BTreeMap::new(),
            used: std::collections::HashSet::new(),
        }
    }

    fn claim(&mut self, base: &str) -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while self.used.contains(&name) {
            name = format!("{base}{n}");
            n += 1;
        }
        self.used.insert(name.clone());
        name
    }

    /// Structural identity of a schema body, ignoring annotations that do not affect types.
    fn key(schema: &Value) -> String {
        fn strip(v: &Value) -> Value {
            match v {
                Value::Object(m) => {
                    let mut out = serde_json::Map::new();
                    for (k, x) in m {
                        if matches!(
                            k.as_str(),
                            "$schema"
                                | "title"
                                | "description"
                                | "default"
                                | "examples"
                                | "deprecated"
                        ) {
                            continue;
                        }
                        out.insert(k.clone(), strip(x));
                    }
                    Value::Object(out)
                }
                Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
                other => other.clone(),
            }
        }
        strip(schema).to_string()
    }

    /// Register the `$defs` of one schema into the global pool (recursively).
    fn absorb_defs(&mut self, schema: &Value) {
        if let Some(defs) = schema.get("$defs").and_then(|d| d.as_object()) {
            for (name, body) in defs {
                if self.defs.contains_key(name) {
                    continue;
                }
                let emitted = self.claim(name);
                self.defs.insert(name.clone(), emitted.clone());
                self.emit_named(&emitted, body);
            }
        }
        match schema {
            Value::Object(m) => {
                for x in m.values() {
                    self.absorb_defs(x);
                }
            }
            Value::Array(a) => {
                for x in a {
                    self.absorb_defs(x);
                }
            }
            _ => {}
        }
    }

    /// Emit a declaration for a named body and record it under its structural key.
    fn emit_named(&mut self, name: &str, body: &Value) {
        let body_type = self.type_of(body);
        // Enum/union aliases use `type`; object bodies use `interface`.
        let is_object = body.get("type").and_then(|t| t.as_str()) == Some("object")
            && body.get("properties").is_some();
        let decl = if is_object {
            format!("interface {name} {}", self.object_body(body))
        } else {
            format!("type {name} = {body_type};")
        };
        self.decls.push(decl);
        self.named.insert(Self::key(body), name.to_string());
    }

    fn object_body(&mut self, schema: &Value) -> String {
        let mut parts: Vec<String> = Vec::new();
        let required: std::collections::HashSet<&str> = schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
            for (prop, ptype) in props {
                let optional = if required.contains(prop.as_str()) {
                    ""
                } else {
                    "?"
                };
                let ty = if prop == "components"
                    && ptype.get("type").and_then(|v| v.as_str()) == Some("object")
                    && ptype.get("additionalProperties") == Some(&Value::Bool(true))
                {
                    "Components".to_string()
                } else {
                    self.type_of(ptype)
                };
                parts.push(format!("{prop}{optional}: {ty};"));
            }
        }
        match schema.get("additionalProperties") {
            Some(Value::Object(extra)) => {
                // Field with index signature: named index key type.
                let _ = extra;
                parts.push("[key: string]: unknown;".to_string());
            }
            Some(Value::Bool(true)) => parts.push("[key: string]: unknown;".to_string()),
            _ => {}
        }
        // component maps need string index over unknown values
        if schema.get("additionalProperties") == Some(&Value::Bool(true))
            && schema.get("properties").is_none()
        {
            // Record<string, unknown> handled at type_of level; nothing extra here.
        }
        format!("{{ {} }}", parts.join(" "))
    }

    fn type_of(&mut self, schema: &Value) -> String {
        // $ref -> pooled def name (absorbed beforehand by the caller for top-level schemas;
        // nested refs resolve through the same pool).
        if let Some(r) = schema.get("$ref").and_then(|v| v.as_str()) {
            if let Some(short) = r.strip_prefix("#/$defs/") {
                if let Some(emitted) = self.defs.get(short) {
                    return emitted.clone();
                }
                // Unknown def (should not happen after absorb): fall back to its bare name.
                return short.to_string();
            }
            return "unknown".into();
        }
        if let Some(c) = schema.get("const") {
            return ts_literal(c);
        }
        if let Some(enums) = schema.get("enum").and_then(|v| v.as_array()) {
            if enums.is_empty() {
                return "never".into();
            }
            return enums.iter().map(ts_literal).collect::<Vec<_>>().join(" | ");
        }
        for comb in ["anyOf", "oneOf"] {
            if let Some(alts) = schema.get(comb).and_then(|v| v.as_array()) {
                if alts.is_empty() {
                    return "unknown".into();
                }
                let parts: Vec<String> = alts.iter().map(|a| self.type_of(a)).collect();
                // Single-member union collapses.
                if parts.len() == 1 {
                    return parts[0].clone();
                }
                return parts.join(" | ");
            }
        }
        if let Some(tuple) = schema.get("prefixItems").and_then(|v| v.as_array()) {
            let parts: Vec<String> = tuple.iter().map(|a| self.type_of(a)).collect();
            return format!("[{}]", parts.join(", "));
        }
        if let Some(all) = schema.get("allOf").and_then(|v| v.as_array()) {
            let parts: Vec<String> = all.iter().map(|a| self.type_of(a)).collect();
            return parts.join(" & ");
        }
        match schema.get("type") {
            Some(Value::String(t)) => self.type_of_named(t, schema),
            Some(Value::Array(ts)) => {
                let parts: Vec<String> = ts
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|t| self.type_of_named(t, schema))
                    .collect();
                if parts.is_empty() {
                    "unknown".into()
                } else if parts.len() == 1 {
                    parts[0].clone()
                } else {
                    parts.join(" | ")
                }
            }
            _ => {
                // No type at all (e.g. AnyValue): honest unknown.
                if schema.get("properties").is_some() {
                    self.object_body(schema)
                } else if schema.get("items").is_some() {
                    format!("{}[]", self.type_of(schema.get("items").unwrap()))
                } else {
                    "unknown".into()
                }
            }
        }
    }

    fn type_of_named(&mut self, t: &str, schema: &Value) -> String {
        match t {
            "string" => "string".into(),
            "integer" | "number" => "number".into(),
            "boolean" => "boolean".into(),
            "null" => "null".into(),
            "array" => match schema.get("items") {
                Some(items) => {
                    let inner = self.type_of(items);
                    if inner.contains(" | ") || inner.contains(" & ") {
                        format!("({inner})[]")
                    } else {
                        format!("{inner}[]")
                    }
                }
                None => "unknown[]".into(),
            },
            "object" => {
                if schema.get("properties").is_some() {
                    self.object_body(schema)
                } else {
                    // No declared properties: a string-keyed map of unknown values
                    // (covers the `additionalProperties` and bare-object cases alike).
                    "Record<string, unknown>".into()
                }
            }
            _ => "unknown".into(),
        }
    }

    /// Named (titled) top-level type for a params/result schema; emits the declaration
    /// on first sight and returns its name. Untitleable shapes fall back to inline.
    fn named_type(&mut self, schema: &Value, fallback_base: &str) -> String {
        let key = Self::key(schema);
        if let Some(name) = self.named.get(&key) {
            return name.clone();
        }
        let title = schema
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = match title {
            Some(t) => t.to_string(),
            None => fallback_base.to_string(),
        };
        // AnyValue / empty schema: no declaration, plain unknown.
        let bodiless = schema.get("type").is_none()
            && schema.get("properties").is_none()
            && schema.get("enum").is_none()
            && schema.get("anyOf").is_none()
            && schema.get("oneOf").is_none()
            && schema.get("const").is_none()
            && schema.get("$ref").is_none();
        if bodiless {
            return "unknown".into();
        }
        let name = if self.used.contains(&base) {
            // same title, different body: capability-qualified suffix
            let qualified = format!("{}{}", fallback_base, suffix_of(&base));
            if self.used.contains(&qualified) {
                self.claim(&qualified)
            } else {
                self.used.insert(qualified.clone());
                qualified
            }
        } else {
            self.claim(&base)
        };
        self.emit_named(&name, schema);
        name
    }
}

fn suffix_of(title: &str) -> String {
    // turn "ListResult" -> "ListResultList" is handled by caller via fallback; here just
    // return the title itself for the qualified composition fallback_base+title remainder.
    title.to_string()
}

fn ts_literal(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        _ => "unknown".into(),
    }
}

fn gen_dts(
    registry: &pureengine::ctx::CapabilityRegistry,
    component_docs: &std::collections::BTreeMap<String, Value>,
) -> String {
    let mut g = DtsGen::new();
    // Reserve group interface names up front so user type titles cannot collide with them.
    for (group, _) in registry.groups() {
        g.claim(&format!("EngineGroup_{group}"));
    }
    g.claim("Engine");
    g.claim("EngineLog");
    let mut methods: Vec<String> = Vec::new();
    for (group, names) in &registry.groups() {
        let mut group_methods: Vec<String> = Vec::new();
        for name in names {
            let short = name.split_once('.').map(|(_, x)| x).unwrap_or(name);
            let spec = registry.get(name).unwrap();
            if let Some(params) = &spec.params {
                g.absorb_defs(params);
            }
            g.absorb_defs(&spec.result);
            let params_ty = match &spec.params {
                None => "Record<string, never>".to_string(),
                Some(params) => {
                    let fallback = pascal(&format!("{}_params", name.replace('.', "_")));
                    g.named_type(params, &fallback)
                }
            };
            let result_fallback = pascal(&format!("{}_result", name.replace('.', "_")));
            let result_ty = g.named_type(&spec.result, &result_fallback);
            // Params are optional only when the schema allows an empty object:
            // i.e. when the named type has no required fields we still keep `params`
            // optional in the signature for ergonomics? No — precision: a params type
            // with required fields must be passed. Optionality is expressed through
            // the type itself; the parameter is optional iff the type permits `{}`.
            let params_optional = spec
                .params
                .as_ref()
                .map(|p| {
                    let required = p.get("required").and_then(|r| r.as_array());
                    required.map(|r| r.is_empty()).unwrap_or(true)
                })
                .unwrap_or(true);
            let opt = if params_optional { "?" } else { "" };
            group_methods.push(format!(
                "  {short}(params{opt}: {params_ty}): {result_ty}; // {}",
                spec.summary.replace('\n', " ")
            ));
        }
        methods.push(format!(
            "interface EngineGroup_{group} {{\n{}\n}}",
            group_methods.join("\n")
        ));
    }
    let mut s =
        String::from("// Generated by `pure types` from the capability registry. Do not edit.\n");
    s.push_str("// Types are derived from the JSON Schemas in api.json (same registry input).\n");
    // `engine.log` is both the log-level logger and the `log.*` capability group at
    // runtime (group methods are merged into the same table), so type it as an
    // intersection rather than duplicating the `log` property.
    s.push_str("interface EngineLog extends EngineGroup_log { trace(...a: unknown[]): void; debug(...a: unknown[]): void; info(...a: unknown[]): void; warn(...a: unknown[]): void; error(...a: unknown[]): void }\n");
    s.push_str("declare const engine: Engine;\ndeclare global { const engine: Engine; }\ninterface Engine {\n  call(name: string, params?: unknown): unknown;\n  on(event: string, handler: (payload: any) => void): void;\n  log: EngineLog;\n");
    for (group, _) in registry.groups() {
        // The `log` group is already declared above as the merged logger member.
        if group == "log" {
            continue;
        }
        s.push_str(&format!("  {group}: EngineGroup_{group};\n"));
    }
    s.push_str("}\n");
    for decl in &g.decls {
        s.push_str(decl);
        s.push('\n');
    }
    s.push_str(&gen_components_block(component_docs));
    for m in &methods {
        s.push_str(m);
        s.push('\n');
    }
    s.push_str("export default engine;\n");
    s
}

fn pascal(s: &str) -> String {
    let mut out = String::new();
    for part in s.split('_') {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() { "Anon".into() } else { out }
}

/// Describe every featured component type through the live registry, for `.d.ts`
/// field-level precision. Reuses `registry.describe` verbatim (same source as the
/// RPC/CLI `describe` command), so declarations cannot drift from runtime truth.
/// Types that fail to describe (e.g. `AudioPlayer<AudioSource>`, not registered
/// for reflection) are simply absent and fall back to `unknown` values.
fn describe_components() -> std::collections::BTreeMap<String, Value> {
    let mut out = std::collections::BTreeMap::new();
    let mut ctx = pureengine::caps::TestCtx::new();
    for (name, _, _) in pureengine::caps::registry::FEATURED {
        if let Ok(doc) = ctx.call("registry.describe", json!({ "name": name })) {
            out.insert(name.to_string(), doc);
        }
    }
    out
}

/// `Components` map type for `world.spawn`/`world.set` params: known featured
/// components get field-level interfaces; the index signature keeps script
/// components (unknown names = plain JSON) legal, mirroring runtime semantics.
fn gen_components_block(docs: &std::collections::BTreeMap<String, Value>) -> String {
    let mut s = String::from(
        "// Component field types (from `registry.describe` on the live type registry).\n// Every field is optional: missing fields keep their defaults (patch semantics).\n// Unknown component names are script components (plain JSON) — the index signature allows them.\n",
    );
    let mut members: Vec<String> = Vec::new();
    let mut decls: Vec<String> = Vec::new();
    for (key, doc) in docs {
        let iface = ts_ident(key);
        let fields = doc
            .get("fields")
            .and_then(|f| f.as_array())
            .cloned()
            .unwrap_or_default();
        let named: Vec<&Value> = fields
            .iter()
            .filter(|f| {
                let n = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
                n.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
                    && !n.chars().next().is_some_and(|c| c.is_ascii_digit())
            })
            .collect();
        if !named.is_empty() {
            // Struct-like component: field-level interface.
            let lines: Vec<String> = named
                .iter()
                .map(|f| {
                    let fname = f.get("name").and_then(|v| v.as_str()).unwrap();
                    let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("?");
                    let accepts = f.get("accepts").and_then(|v| v.as_str()).unwrap_or("");
                    format!("  {fname}?: {};", field_type(ftype, accepts))
                })
                .collect();
            decls.push(format!("interface {iface} {{\n{}\n}}", lines.join("\n")));
            members.push(format!("  \"{key}\"?: {iface};"));
            continue;
        }
        // Scalar / newtype / unit-enum component: its JSON form is a bare value.
        let default = doc.get("default");
        let ty: Option<String> = if key == "Name" {
            Some("string".into())
        } else if let Some(fields) = doc.get("fields").and_then(|f| f.as_array()) {
            if fields.len() == 1 {
                let f = &fields[0];
                let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let accepts = f.get("accepts").and_then(|v| v.as_str()).unwrap_or("");
                if ftype == "HashedStr" {
                    Some("string".into())
                } else {
                    Some(field_type(ftype, accepts))
                }
            } else {
                None
            }
        } else {
            None
        };
        let ty = ty.or_else(|| {
            // Unit-enum components (Visibility): default JSON form is the variant name.
            match default {
                Some(Value::String(v))
                    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphabetic()) =>
                {
                    Some("\"Inherited\" | \"Hidden\" | \"Visible\"".into())
                }
                _ => None,
            }
        });
        if let Some(ty) = ty {
            decls.push(format!("type {iface} = {ty};"));
            members.push(format!("  \"{key}\"?: {iface};"));
        }
        // Otherwise: no precise member; the Components index signature covers it as unknown.
    }
    s.push_str("interface Components {\n  [component: string]: unknown;\n");
    for m in &members {
        s.push_str(m);
        s.push('\n');
    }
    s.push_str("}\n");
    for d in &decls {
        s.push_str(d);
        s.push('\n');
    }
    s
}

/// Map a reflect field's (type name, accepts blurb) to a TS type honouring the
/// engine's forgiving JSON forms (vectors, colours, quats, handles, enums).
fn field_type(rust_type: &str, accepts: &str) -> String {
    let t = rust_type.trim();
    // Option<T>
    if let Some(inner) = t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
        return format!("{} | null", field_type(inner, accepts));
    }
    // Handles / asset references accept a path string (or runtime: key).
    if t.starts_with("Handle<") {
        return "string".into();
    }
    match t {
        "bool" => return "boolean".into(),
        "f32" | "f64" | "usize" | "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64" | "isize" | "String" | "str" => {
            return if t == "String" || t == "str" { "string".into() } else { "number".into() };
        }
        "Vec2" | "Vec3" | "Vec4" => {
            // Array form is primary; object merge form is accepted at runtime too.
            let labels = match t { "Vec2" => "{ x?: number; y?: number }", "Vec3" => "{ x?: number; y?: number; z?: number }", _ => "{ x?: number; y?: number; z?: number; w?: number }" };
            let n = match t { "Vec2" => 2, "Vec3" => 3, _ => 4 };
            return format!("[number, number{}] | {labels}", ", number".repeat(n - 2));
        }
        "Quat" => return "{ x?: number; y?: number; z?: number; w?: number } | [number, number, number, number] | { euler_deg: [number, number, number] } | { axis_angle: [number, number, number, number] }".into(),
        "Color" | "LinearRgba" => return "string | [number, number, number] | [number, number, number, number]".into(),
        "Entity" => return "string | number".into(),
        _ => {}
    }
    if accepts.contains("value or null") {
        return "unknown".into();
    }
    // Enum with named variants.
    if let Some(list) = accepts.split("one of:").nth(1) {
        let variants: Vec<String> = list
            .split(',')
            .map(|v| format!("\"{}\"", v.trim()))
            .filter(|v| *v != "\"\"")
            .collect();
        if !variants.is_empty() {
            return variants.join(" | ");
        }
    }
    // Vec<T> / arrays of primitives
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        return format!("{}[]", field_type(inner, ""));
    }
    "unknown".into()
}

/// Component name -> valid TS identifier (`MeshMaterial3d<StandardMaterial>` -> `MeshMaterial3dStandardMaterial`).
fn ts_ident(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let mut out = String::new();
    let mut up = true;
    for ch in cleaned.chars() {
        if ch == '_' {
            up = true;
            continue;
        }
        if up {
            out.extend(ch.to_uppercase());
            up = false;
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "Component".into()
    } else {
        out
    }
}

fn gen_lua_annotations(registry: &pureengine::ctx::CapabilityRegistry) -> String {
    let mut s = String::from(
        "-- Generated by `pure types` from the capability registry. Do not edit.\n---@class PureEngine\n---@field call fun(name: string, params?: table): table\n---@field on fun(event: string, handler: fun(payload: table))\n",
    );
    for (group, names) in registry.groups() {
        s.push_str(&format!("---@class PureEngine{group}\n"));
        for name in &names {
            let short = name.split_once('.').map(|(_, x)| x).unwrap_or(name);
            let spec = registry.get(name).unwrap();
            s.push_str(&format!(
                "---@field {short} fun(params?: table): table -- {}\n",
                spec.summary.replace('\n', " ")
            ));
        }
    }
    s.push_str("---@type PureEngine\nengine = engine\n");
    s
}

fn gen_llms(registry: &pureengine::ctx::CapabilityRegistry) -> String {
    let mut s = String::from("# PureEngine capability summary (generated by `pure types`)\n\n");
    s.push_str(pureengine::caps::system::GUIDE);
    s.push_str("\n## Capabilities\n");
    for spec in registry.iter() {
        s.push_str(&format!("- `{}` — {}", spec.name, spec.summary));
        if let Some(p) = &spec.permission {
            s.push_str(&format!(" (script permission: {p})"));
        }
        s.push('\n');
    }
    s
}

fn usage_err(msg: &str) -> i32 {
    eprintln!("usage error: {msg}");
    eprintln!("run `pure --help` for commands");
    2
}

// ---------- MCP (stdio JSON-RPC server) ----------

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
