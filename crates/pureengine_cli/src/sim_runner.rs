//! Shared launcher and Relaunch loop for `pure sim` and the standalone `pure-simulator` binary.
//!
//! Both front ends belong to the **Project Control Plane**: they open any Lua/JS/TS project
//! directory against the already-compiled engine/renderer without adding any Data Plane
//! capability.

use std::path::{Path, PathBuf};

use pure_spec::json;
use pureengine::{
    engine::{Engine, EngineConfig, Hosts, Mode},
    log_buffer::LogLevel,
    project::{Language, LoadedProject, Project},
};

/// Command-line arguments shared by `pure sim` and `pure-simulator`.
#[derive(clap::Args, Debug, Clone)]
pub struct SimArgs {
    /// Project directory containing `project.toml` (defaults to searching upward from cwd).
    #[arg(value_name = "PROJECT_DIR")]
    pub dir: Option<PathBuf>,
    /// Render off-screen with a GPU instead of opening a native window.
    #[arg(long, conflicts_with = "no_render")]
    pub headless: bool,
    /// Run without a renderer (logic-only fast check).
    #[arg(long, conflicts_with = "headless")]
    pub no_render: bool,
    /// Run N frames then exit (useful for automated checks).
    #[arg(long)]
    pub frames: Option<u64>,
    /// Use a fixed delta (seconds) per frame.
    #[arg(long)]
    pub fixed_dt: Option<f64>,
    /// Hide the simulator HUD overlay initially (toggle with F3).
    #[arg(long)]
    pub no_hud: bool,
    /// Do not force `clean_on_reload = true` in memory (keep `project.toml` setting).
    #[arg(long)]
    pub no_clean: bool,
    /// Disable automatic script hot-reload watching.
    #[arg(long)]
    pub no_watch: bool,
    /// Do not auto-relaunch on `project.toml` edits (show a Shift+F5 notice instead).
    #[arg(long)]
    pub no_auto_relaunch: bool,
    /// Override initial window size, e.g. `1280x720` or `390x844`.
    #[arg(long, value_parser = parse_size)]
    pub size: Option<(u32, u32)>,
    /// Terminal log level.
    #[arg(long, value_parser = ["trace", "debug", "info", "warn", "error"])]
    pub log_level: Option<String>,
    /// Expose a local authenticated Unix domain socket for live `pure call/mcp --attach` (ADR-0012).
    #[arg(long, value_name = "SOCKET_PATH")]
    pub control_socket: Option<PathBuf>,
}

pub fn parse_size(raw: &str) -> Result<(u32, u32), String> {
    let lower = raw.to_ascii_lowercase();
    let Some((w, h)) = lower.split_once('x') else {
        return Err(format!(
            "invalid size `{raw}`: expected WxH such as 1280x720 or 390x844"
        ));
    };
    let width: u32 = w
        .trim()
        .parse()
        .map_err(|_| format!("invalid width `{w}` in `{raw}`"))?;
    let height: u32 = h
        .trim()
        .parse()
        .map_err(|_| format!("invalid height `{h}` in `{raw}`"))?;
    if !(1..=16_384).contains(&width) || !(1..=16_384).contains(&height) {
        return Err(format!(
            "size `{raw}` out of bounds: width and height must be in 1..=16384"
        ));
    }
    Ok((width, height))
}

pub fn parse_log_level(raw: &str) -> LogLevel {
    match raw {
        "trace" => LogLevel::Trace,
        "debug" => LogLevel::Debug,
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

pub fn build_hosts(project: Option<&LoadedProject>) -> Hosts {
    let config = project
        .map(|p| p.config.scripts.clone())
        .unwrap_or_default();
    let mut h = Hosts::default();
    h.scripts.push(pureengine_lua::lua_host(&config));
    h.scripts.push(pureengine_js::js_host(&config));
    h
}

fn resolve_project_dir(explicit: Option<&Path>) -> Result<PathBuf, i32> {
    let start = match explicit {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| {
            eprintln!("cannot determine current directory: {e}");
            1
        })?,
    };
    if !start.exists() {
        eprintln!("project path does not exist: {}", start.display());
        print_usage_hint();
        return Err(2);
    }
    let seed = if start.is_file() {
        start.parent().unwrap_or(&start)
    } else {
        &start
    };
    let mut dir = Some(seed);
    while let Some(d) = dir {
        if d.join("project.toml").is_file() {
            return Ok(d.to_path_buf());
        }
        dir = d.parent();
    }
    eprintln!("no project.toml found from {}", start.display());
    print_usage_hint();
    Err(2)
}

fn print_usage_hint() {
    eprintln!("usage: pure-simulator <project-dir>  (or `pure sim <project-dir>`)");
    eprintln!("build once per platform with `scripts/build-simulator.sh` (or `.ps1`),");
    eprintln!("then edit scripts/assets/project.toml to preview without recompiling Rust.");
}

fn warn_script_syntax(project: &LoadedProject) {
    for entry in project.config.script_entries() {
        let name = entry.to_string_lossy().to_string();
        let Ok(resolved) = pureengine::project::resolve_script_path(&project.root, &entry) else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(resolved) else {
            continue;
        };
        let check = match Language::from_path(&entry) {
            Some(Language::Lua) => pureengine_lua::check_syntax(&source, &name),
            Some(Language::Js | Language::Ts) => pureengine_js::transpile(&source, &name)
                .map(|_| ())
                .map_err(|e| e.message),
            None => continue,
        };
        if let Err(err) = check {
            eprintln!("[sim] syntax warning in `{name}`: {err}");
        }
    }
}

fn build_sim_config(project: &LoadedProject, args: &SimArgs, mode: Mode) -> EngineConfig {
    let mut cfg = match mode {
        Mode::Windowed => EngineConfig::windowed(),
        Mode::Headless => EngineConfig::headless(),
        Mode::NoRender => EngineConfig::no_render(),
    };
    cfg.apply_project(project);
    cfg.simulator = true;
    cfg.sim_hud = !args.no_hud;
    cfg.clean_on_reload_override = (!args.no_clean).then_some(true);
    cfg.watch_override = args.no_watch.then_some(false);
    cfg.auto_relaunch_on_manifest_change = !args.no_auto_relaunch;
    cfg.window_size_override = args.size;
    cfg.frames = args.frames;
    cfg.fixed_dt = args.fixed_dt;
    if let Some(level) = &args.log_level {
        cfg.log_level = parse_log_level(level);
    }
    cfg
}

fn relaunch_self() -> Result<i32, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate current executable: {e}"))?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&exe).args(&args).exec();
        Err(format!("failed to exec {}: {err}", exe.display()))
    }
    #[cfg(not(unix))]
    {
        let status = std::process::Command::new(&exe)
            .args(&args)
            .status()
            .map_err(|e| format!("failed to relaunch {}: {e}", exe.display()))?;
        Ok(status.code().unwrap_or(1))
    }
}

pub fn run(global_project: Option<&Path>, args: SimArgs, json_mode: bool) -> i32 {
    let explicit = global_project.or(args.dir.as_deref());
    let project_dir = match resolve_project_dir(explicit) {
        Ok(dir) => dir,
        Err(code) => return code,
    };
    let mode = if args.no_render {
        Mode::NoRender
    } else if args.headless {
        Mode::Headless
    } else {
        Mode::Windowed
    };

    loop {
        let project = match Project::load(&project_dir) {
            Ok(p) => p,
            Err(problem) => {
                eprintln!("[sim] {}: {}", problem.path, problem.message);
                if let Some(hint) = problem.hint {
                    eprintln!("      hint: {hint}");
                }
                return 1;
            }
        };
        // Warn on syntax errors but still open the simulator so the error banner shows live
        // and recovers automatically once the script is saved.
        warn_script_syntax(&project);

        let mut cfg = build_sim_config(&project, &args, mode);
        let mut hosts = build_hosts(Some(&project));
        let _control_server = if let Some(sock) = &args.control_socket {
            match crate::attach::ControlSocketServer::start(sock) {
                Ok((server, rpc_in, rpc_out)) => {
                    cfg.rpc = true;
                    hosts.rpc_in = Some(rpc_in);
                    hosts.rpc_out = Some(rpc_out);
                    #[cfg(unix)]
                    eprintln!(
                        "[sim] control socket listening at {} (token: {})",
                        sock.display(),
                        server.token_path().display()
                    );
                    Some(server)
                }
                Err(err) => {
                    eprintln!("[sim] control socket failed: {err}");
                    return 1;
                }
            }
        } else {
            None
        };
        let mut engine = match Engine::build(cfg, hosts) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("[sim] engine build failed: {e}");
                return 1;
            }
        };

        let mut code = engine.run();
        if engine.relaunch_requested() {
            eprintln!("[sim] relaunching {}...", project_dir.display());
            if mode == Mode::Windowed {
                // Desktop winit forbids creating a second EventLoop in one process; re-exec the
                // already-compiled simulator binary for a clean, zero-cargo relaunch.
                return match relaunch_self() {
                    Ok(exit) => exit,
                    Err(err) => {
                        eprintln!("[sim] relaunch failed: {err}");
                        1
                    }
                };
            }
            continue;
        }

        let summary = engine.summary();
        if !summary.script_errors.is_empty() && code == 0 {
            code = 1;
        }
        if json_mode {
            println!(
                "{}",
                json!({
                    "ok": code == 0,
                    "exit_code": code,
                    "frames": summary.frame,
                    "mode": mode.as_str(),
                    "project": project_dir.display().to_string(),
                    "script_errors": summary.script_errors,
                })
            );
        } else if !summary.script_errors.is_empty() {
            eprintln!(
                "[sim] {} script error(s) recorded",
                summary.script_errors.len()
            );
        }
        return code;
    }
}
