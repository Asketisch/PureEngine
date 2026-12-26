//! Building and running the engine.
//!
//! [`Engine::build`] assembles a Bevy `App` from an [`EngineConfig`]: Bevy's plugin set for
//! the chosen [`Mode`] (window, off-screen, or no renderer at all), the engine resources
//! ([`Session`], [`ScriptHub`], ...) and the systems that drive everything agent-facing
//! once per frame.
//!
//! ```text
//! ┌─ frame (First schedule) ─────────────────────────────────────────────────┐
//! │ EventTaps     input/asset messages → EventQueue                          │
//! │ engine_stage  Session + ScriptHub taken out of the world, EngineCtx up   │
//! │   run_control   time strategy, pause/step, frame limit, quit             │
//! │   init          `init` to every script (once)                            │
//! │   events        EventQueue → `engine.on(...)` handlers                   │
//! │   reload        hot-reload scripts whose files changed                    │
//! │   rpc           answer JSON-RPC requests in order, finish pending work   │
//! │ TimeSystems    Bevy advances time by the strategy chosen above           │
//! │ script_update  `update` to every script with this frame's delta          │
//! └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Control runs *before* Bevy's time systems and `update` runs *after* them, so a
//! `app.step` request is served by the very next time advance and scripts always see the
//! delta that frame will really have.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bevy::{
    app::ScheduleRunnerPlugin,
    app::{App, AppExit, PluginsState},
    camera::{Exposure, Hdr, RenderTarget},
    image::{Image, ImagePlugin},
    log::LogPlugin,
    prelude::*,
    render::{
        RenderPlugin,
        pipelined_rendering::PipelinedRenderingPlugin,
        renderer::{RenderDevice, RenderInstance},
        settings::{Backends, PowerPreference, RenderCreation, WgpuSettings},
        view::{Msaa, Tonemapping},
    },
    sprite::Anchor,
    time::{Fixed, Time, TimeUpdateStrategy, Virtual},
    ui::prelude::{BackgroundColor, BorderColor, Node, Text},
    window::{ExitCondition, PresentMode, Window, WindowPlugin, WindowResolution},
    winit::WinitPlugin,
};
use serde::{Deserialize, Serialize};

use pure_spec::rpc::Request;

use crate::{
    bridge, caps,
    ctx::{EngineCtx, Origin, RpcIn, RpcOut, Session},
    log_buffer::{LogBuffer, LogBufferRes, LogLevel},
    project::{LoadedProject, MsaaSetting},
    rpc,
    runtime_assets::RuntimeAssets,
    script::{ScriptHost, ScriptHub, update_payload},
    type_index::TypeIndexRes,
};

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BEVY_VERSION: &str = "0.20.1";

/// How the engine presents frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A native window driven by winit.
    Windowed,
    /// Renders off-screen with a real GPU; no window. For agents, CI and screenshots.
    Headless,
    /// No renderer, no asset server, no audio: a plain ECS + scripts. Starts in
    /// milliseconds and runs anywhere, even without a GPU.
    NoRender,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windowed => "windowed",
            Self::Headless => "headless",
            Self::NoRender => "no_render",
        }
    }

    /// Is there a GPU renderer (and therefore screenshots and file assets)?
    pub fn renders(self) -> bool {
        self != Self::NoRender
    }
}

/// Everything the engine needs to know before it is built.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub mode: Mode,
    pub width: u32,
    pub height: u32,
    pub title: String,
    pub resizable: bool,
    pub vsync: bool,
    pub transparent: bool,
    pub msaa: MsaaSetting,
    pub power_preference: String,
    /// Exit once this many frames ran and no request is outstanding.
    pub frames: Option<u64>,
    /// Use a fixed delta for every frame (deterministic runs).
    pub fixed_dt: Option<f64>,
    /// Speak JSON-RPC on stdin/stdout.
    pub rpc: bool,
    pub log_level: LogLevel,
    pub project: Option<LoadedProject>,
    /// Take a screenshot into this file before exiting.
    pub screenshot_at_exit: Option<PathBuf>,
    /// Override the asset root (defaults to `<project>/assets`, else `./assets`).
    pub asset_root: Option<PathBuf>,
    /// Enable Cocos-style simulator mode (overlay HUD, hotkeys, release asset watch, relaunch).
    pub simulator: bool,
    /// Initial visibility of the simulator HUD (`F3` toggles at runtime).
    pub sim_hud: bool,
    /// In-memory override for `scripts.clean_on_reload` (never mutates `project.toml`).
    pub clean_on_reload_override: Option<bool>,
    /// In-memory override for `scripts.watch` (never mutates `project.toml`).
    pub watch_override: Option<bool>,
    /// Automatically relaunch the simulator when `project.toml` changes on disk.
    pub auto_relaunch_on_manifest_change: bool,
    /// Optional initial window size override (`--size WxH`).
    pub window_size_override: Option<(u32, u32)>,
    /// Force wgpu software fallback adapter (e.g. Mesa Lavapipe / Windows WARP) in headless CI (ADR-0013 Tier B).
    pub software_render: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Headless,
            width: 1280,
            height: 720,
            title: "PureEngine".to_string(),
            resizable: true,
            vsync: true,
            transparent: false,
            msaa: MsaaSetting::Off,
            power_preference: "high".to_string(),
            frames: None,
            fixed_dt: None,
            rpc: false,
            log_level: LogLevel::Info,
            project: None,
            screenshot_at_exit: None,
            asset_root: None,
            simulator: false,
            sim_hud: true,
            clean_on_reload_override: None,
            watch_override: None,
            auto_relaunch_on_manifest_change: true,
            window_size_override: None,
            software_render: false,
        }
    }
}

impl EngineConfig {
    pub fn headless() -> Self {
        Self::default()
    }

    pub fn windowed() -> Self {
        Self {
            mode: Mode::Windowed,
            ..Self::default()
        }
    }

    pub fn no_render() -> Self {
        Self {
            mode: Mode::NoRender,
            ..Self::default()
        }
    }

    /// Fill in whatever a project manifest specifies.
    pub fn apply_project(&mut self, project: &LoadedProject) {
        let config = &project.config;
        let name = config.project.name.clone();
        self.title
            .clone_from(&config.window.title.clone().unwrap_or(name));
        self.width = config.window.width;
        self.height = config.window.height;
        self.resizable = config.window.resizable;
        self.vsync = config.window.vsync;
        self.transparent = config.window.transparent;
        self.msaa = config.render.msaa;
        self.power_preference
            .clone_from(&config.render.power_preference);
        self.project = Some(project.clone());
    }

    pub fn asset_root(&self) -> PathBuf {
        let path = if let Some(root) = &self.asset_root {
            root.clone()
        } else {
            match &self.project {
                Some(project) => project.root.join("assets"),
                None => PathBuf::from("assets"),
            }
        };
        std::path::absolute(&path).unwrap_or(path)
    }

    fn time(&self) -> crate::project::TimeConfig {
        self.project
            .as_ref()
            .map(|p| p.config.time.clone())
            .unwrap_or_default()
    }

    fn scripts(&self) -> crate::project::ScriptsConfig {
        self.project
            .as_ref()
            .map(|p| p.config.scripts.clone())
            .unwrap_or_default()
    }

    fn permissions(&self) -> crate::project::Permissions {
        self.project
            .as_ref()
            .map(|p| p.config.permissions.clone())
            .unwrap_or_default()
    }

    fn power(&self) -> PowerPreference {
        match self.power_preference.to_ascii_lowercase().as_str() {
            "low" => PowerPreference::LowPower,
            "none" => PowerPreference::None,
            _ => PowerPreference::HighPerformance,
        }
    }

    fn msaa(&self) -> Msaa {
        match self.msaa {
            MsaaSetting::Off => Msaa::Off,
            MsaaSetting::Sample2 => Msaa::Sample2,
            MsaaSetting::Sample4 => Msaa::Sample4,
            MsaaSetting::Sample8 => Msaa::Sample8,
        }
    }
}

/// Marks entities the engine itself created; `world.clear` leaves them alone.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineOwned;

/// Stable logical identifier for an entity across snapshots, restores, and replays (ADR-0009).
///
/// Unlike `<index>v<generation>`, `PureEntityKey` survives checkpoint restores and cross-process
/// replays so scripts and tests can re-bind entities reliably and diffs align cleanly.
#[derive(Component, Reflect, Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[reflect(Component, Default)]
pub struct PureEntityKey(pub String);

/// Owning script ids for entities created by scripts (refcounted list).
#[derive(Component, Debug, Clone, PartialEq, Eq, Default)]
pub struct ScriptOwned(pub Vec<String>);

/// The off-screen image cameras render into in [`Mode::Headless`].
#[derive(Resource, Clone, Debug)]
pub struct HeadlessTarget(pub Handle<Image>);

/// Render-wide defaults applied to every camera.
#[derive(Resource, Debug, Clone, Copy)]
pub struct RenderDefaults {
    pub msaa: Msaa,
}

/// A built engine, ready to run.
pub struct Engine {
    pub app: App,
    pub registry: Arc<crate::ctx::CapabilityRegistry>,
    pub config: EngineConfig,
    /// Bytes written by the in-memory RPC sink (one-shot CLI mode).
    pub output: Arc<Mutex<Vec<u8>>>,
    /// The `Session` as it was when the run ended (headless / no-render runners only).
    pub report: Arc<Mutex<Option<Session>>>,
    summary: RunSummaryResource,
}

#[derive(Debug, Clone, Default)]
pub struct RunSummary {
    pub frame: u64,
    pub script_errors: Vec<crate::script::ScriptError>,
    pub exit_screenshot_error: Option<pure_spec::EngineError>,
    pub relaunch_requested: bool,
}

#[derive(Resource, Clone, Default)]
struct RunSummaryResource(Arc<Mutex<RunSummary>>);

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("mode", &self.config.mode)
            .finish_non_exhaustive()
    }
}

struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("output poisoned"))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Rust extension hook allowing third-party crates to register reflected types and capabilities
/// into the shared `TypeIndex`, `pure types`, MCP server, and `CheckpointV1` pipeline (ADR-0012).
pub trait PureExtension: Send + Sync {
    /// Human-readable extension name (used in diagnostics).
    fn name(&self) -> &str;
    /// Register reflected Bevy components, resources, messages, or `Assets<T>` on the `App`.
    fn register_types(&self, _app: &mut App) {}
    /// Register additional capabilities into the single shared `CapabilityRegistry`.
    fn register_capabilities(&self, _registry: &mut crate::ctx::CapabilityRegistry) {}
}

/// Plumbing supplied by the front end when building an engine.
#[derive(Default)]
pub struct Hosts {
    /// Script language hosts (Lua, JS/TS). None in a render-less tool run.
    pub scripts: Vec<Box<dyn ScriptHost>>,
    /// External Rust extensions registering custom components and capabilities (ADR-0012).
    pub extensions: Vec<Arc<dyn PureExtension>>,
    /// Request channel reader for live JSON-RPC; `None` for one-shot use.
    pub rpc_in: Option<RpcIn>,
    /// Protocol output; `None` collects responses in memory.
    pub rpc_out: Option<Arc<RpcOut>>,
}

impl Engine {
    /// Assemble the app. Nothing runs until [`Engine::run`].
    pub fn build(config: EngineConfig, hosts: Hosts) -> Result<Engine, pure_spec::EngineError> {
        if let Some((field, message)) = config.time().validate().first() {
            return Err(pure_spec::EngineError::param_error(
                format!("time.{field}"),
                *message,
                None,
            ));
        }
        if let Some(dt) = config.fixed_dt
            && std::time::Duration::try_from_secs_f64(dt).is_err()
        {
            return Err(pure_spec::EngineError::param_error(
                "fixed_dt",
                "must be nonnegative, finite, and representable as a duration",
                None,
            ));
        }
        let mut registry = caps::build_registry();
        for ext in &hosts.extensions {
            ext.register_capabilities(&mut registry);
        }
        let registry = Arc::new(registry);
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut app = App::new();
        let summary = RunSummaryResource::default();
        app.insert_resource(summary.clone());

        // One log buffer, shared by the tracing layer and the session (`E-08`).
        let log = LogBuffer::new(crate::log_buffer::DEFAULT_CAPACITY);
        crate::log_buffer::set_active_buffer(log.clone());
        app.insert_resource(LogBufferRes(log.clone()));
        let install_log_plugin = crate::log_buffer::claim_log_plugin_install();

        let (win_w, win_h) = config
            .window_size_override
            .unwrap_or((config.width, config.height));
        let win_title = if config.simulator {
            crate::simulator::SimulatorState::format_title(&config.title, win_w, win_h)
        } else {
            config.title.clone()
        };

        match config.mode {
            Mode::NoRender => {
                // MinimalPlugins has no LogPlugin; add it once per process (shared dynamic buffer layer).
                app.add_plugins(
                    MinimalPlugins
                        .set(ScheduleRunnerPlugin::default())
                        .disable::<ScheduleRunnerPlugin>(),
                );
                if install_log_plugin {
                    app.add_plugins(LogPlugin {
                        level: config.log_level.to_bevy_level(),
                        custom_layer: crate::log_buffer::layer,
                        ..default()
                    });
                }
                app.add_plugins((
                    bevy::transform::TransformPlugin,
                    bevy::input::InputPlugin,
                    WindowPlugin {
                        primary_window: None,
                        primary_cursor_options: None,
                        exit_condition: ExitCondition::DontExit,
                        close_when_requested: false,
                    },
                ));
                register_types(&mut app);
            }
            Mode::Windowed | Mode::Headless => {
                let mut plugins = DefaultPlugins
                    .set(AssetPlugin {
                        file_path: config.asset_root().to_string_lossy().into_owned(),
                        watch_for_changes_override: config.simulator.then_some(true),
                        ..default()
                    })
                    .set(ImagePlugin::default_nearest());
                plugins = if install_log_plugin {
                    plugins.set(LogPlugin {
                        level: config.log_level.to_bevy_level(),
                        custom_layer: crate::log_buffer::layer,
                        ..default()
                    })
                } else {
                    plugins.disable::<LogPlugin>()
                };
                plugins = match config.mode {
                    Mode::Windowed => plugins.set(WindowPlugin {
                        primary_window: Some(Window {
                            title: win_title,
                            resolution: WindowResolution::new(win_w, win_h),
                            resizable: config.resizable,
                            present_mode: if config.vsync {
                                PresentMode::AutoVsync
                            } else {
                                PresentMode::AutoNoVsync
                            },
                            transparent: config.transparent,
                            ..default()
                        }),
                        primary_cursor_options: None,
                        exit_condition: ExitCondition::OnPrimaryClosed,
                        close_when_requested: true,
                    }),
                    _ => plugins
                        .set(WindowPlugin {
                            primary_window: None,
                            primary_cursor_options: None,
                            exit_condition: ExitCondition::DontExit,
                            close_when_requested: false,
                        })
                        .set(RenderPlugin {
                            synchronous_pipeline_compilation: true,
                            render_creation: RenderCreation::Automatic(Box::new(WgpuSettings {
                                power_preference: config.power(),
                                backends: Some(Backends::all()),
                                force_fallback_adapter: config.software_render,
                                ..default()
                            })),
                            ..default()
                        })
                        // Off-screen: no event loop, and every `app.update()` finishes its GPU work.
                        .disable::<WinitPlugin>()
                        .disable::<PipelinedRenderingPlugin>(),
                };
                app.add_plugins(plugins);
                // Headless/windowed: ensure spawnable ids exist before any probe spawn
                // (Bevy registers lazily — see `register_world_components`).
                register_world_components(&mut app);
                register_types(&mut app);
            }
        }
        for ext in &hosts.extensions {
            ext.register_types(&mut app);
        }

        let mut session = Session::new(registry.clone());
        session.log = log;
        session.headless = config.mode == Mode::Headless;
        session.mode = config.mode;
        session.width = win_w;
        session.height = win_h;
        session.frame_limit = config.frames;
        session.fixed_dt = config.fixed_dt;
        session.exit_screenshot = config.screenshot_at_exit.clone();
        session.asset_root = config.asset_root();
        session.default_origin = if config.rpc { Origin::Rpc } else { Origin::Cli };
        session.project = config.project.clone();
        session.permissions = config.permissions();
        session.limits = config
            .project
            .as_ref()
            .map(|p| p.config.limits.clone())
            .unwrap_or_default();
        session.rpc_in = hosts.rpc_in;
        session.rpc_out = Some(match hosts.rpc_out {
            Some(out) => out,
            None => Arc::new(RpcOut::new(Box::new(SharedWriter(output.clone())))),
        });

        let mut scripts_cfg = config.scripts();
        if let Some(clean) = config.clean_on_reload_override {
            scripts_cfg.clean_on_reload = clean;
        }
        if let Some(watch) = config.watch_override {
            scripts_cfg.watch = watch;
        }
        let mut hub = ScriptHub::new(scripts_cfg);
        for host in hosts.scripts {
            hub.add_host(host);
        }
        session.set_max_script_errors(hub.config().max_errors);
        if let Some(project) = &config.project {
            match crate::experiments::ExperimentRuntime::load_from_project(&project.root) {
                Ok(Some(rt)) => {
                    session.experiments = rt;
                }
                Ok(None) => {}
                Err(err) => {
                    bevy::log::warn!("failed to load experiments catalog: {err}");
                }
            }
        }
        let active_experiments =
            crate::experiments::ActiveExperiments(session.experiments.snapshot.clone());

        app.insert_resource(session);
        app.insert_resource(active_experiments);
        app.init_resource::<RuntimeAssets>();
        app.init_resource::<crate::data_store::GameDataStore>();
        app.init_resource::<crate::data_store::DeterministicRngRes>();
        app.init_resource::<TypeIndexRes>();
        app.init_resource::<crate::screenshot::PendingCaptures>();
        app.init_resource::<crate::events::EventQueue>();
        app.init_resource::<crate::events::EventHistory>();
        app.init_resource::<crate::events::ScriptDeliveryQueue>();
        app.init_resource::<crate::headless::SemanticBaselineStore>();
        app.init_resource::<crate::headless::virtual_audio::VirtualAudioState>();
        app.insert_non_send(hub);
        if config.simulator {
            app.insert_resource(crate::simulator::SimulatorState::new(&config));
            crate::simulator::spawn_overlay(app.world_mut());
        }
        register_defaults(&mut app);

        // Seven-stage controlled frame pipeline (ADR-0005):
        //   Phase 1 (`First`): engine_stage (bypass + RPC + run_control + init + SubscribedEvents)
        //   Phase 2 (`First`): Bevy TimeSystems
        //   Phase 3 (`First`): EventTaps -> phase3_events (same-frame input -> script events)
        //   Phase 4 (`First`/`Update`): script_update + SimulationSet
        //   Phase 5 (`PostUpdate`): TransformSystems::Propagate / UI layout
        //   Phase 6 (`PostUpdate`): phase6_settle (world_rev++, Pending::Step settle, hot reload)
        //   Phase 7 (Render): GPU capture bound to (session_id, world_rev)
        app.configure_sets(
            First,
            crate::events::EventTaps.after(bevy::time::TimeSystems),
        );
        app.configure_sets(Update, SimulationSet);
        app.world_mut()
            .add_observer(crate::caps::ui::on_button_activate)
            .insert(EngineOwned);
        crate::events::register(&mut app);
        app.add_systems(First, engine_stage.before(bevy::time::TimeSystems));
        app.add_systems(
            First,
            phase3_events
                .after(crate::events::EventTaps)
                .before(script_update),
        );
        app.add_systems(First, script_update.after(phase3_events));
        app.add_systems(
            PostUpdate,
            phase6_settle.after(bevy::transform::TransformSystems::Propagate),
        );
        app.add_systems(PreStartup, load_project_scripts);

        if config.mode.renders() {
            let mut image = app.world_mut().resource_mut::<Assets<Image>>();
            let handle = image.add(crate::screenshot::make_target(win_w, win_h));
            if config.mode == Mode::Headless {
                app.insert_resource(HeadlessTarget(handle));
            }
            app.insert_resource(RenderDefaults {
                msaa: config.msaa(),
            });
            app.add_systems(First, apply_camera_defaults.after(engine_stage));
        }

        // Time defaults from the manifest.
        let time = config.time();
        if let Some(mut virtual_time) = app.world_mut().get_resource_mut::<Time<Virtual>>() {
            virtual_time.set_max_delta(Duration::from_secs_f64(time.max_delta));
            virtual_time.set_relative_speed(time.time_scale as f32);
        }
        if let Some(mut fixed) = app.world_mut().get_resource_mut::<Time<Fixed>>() {
            fixed.set_timestep(Duration::from_secs_f64(time.fixed_delta));
        }

        let report = Arc::new(Mutex::new(None));
        if config.mode != Mode::Windowed {
            let report_slot = report.clone();
            app.set_runner(move |mut app| {
                let exit = headless_runner(&mut app);
                *report_slot.lock().expect("report lock") =
                    app.world_mut().remove_resource::<Session>();
                exit
            });
        }

        Ok(Engine {
            app,
            registry,
            config,
            output,
            report,
            summary,
        })
    }

    /// Run until the app exits. Returns the process exit code.
    /// Borrows `self` so callers can still read `take_output` / `take_report` afterwards.
    pub fn run(&mut self) -> i32 {
        let exit = self.app.run();
        match exit {
            AppExit::Success => 0,
            AppExit::Error(code) => code.get() as i32,
        }
    }

    /// Prepare a manually driven engine and run its startup schedules.
    pub fn start_manual(&mut self, paused: bool) {
        if let Some(mut session) = self.app.world_mut().get_resource_mut::<Session>() {
            session.paused = paused;
        }
        while self.app.plugins_state() != PluginsState::Cleaned {
            if self.app.plugins_state() == PluginsState::Ready {
                self.app.finish();
                self.app.cleanup();
            }
            bevy::tasks::tick_global_task_pools_on_main_thread();
        }
        self.tick();
    }

    /// Advance one frame in a manually driven session.
    pub fn tick(&mut self) {
        self.app.update();
        wait_for_gpu(self.app.world());
    }

    /// Return the requested process exit code, if the manually driven app has exited.
    pub fn exit_code(&self) -> Option<i32> {
        self.app.should_exit().map(|exit| match exit {
            AppExit::Success => 0,
            AppExit::Error(code) => i32::from(code.get()),
        })
    }

    /// Queue a request as if it had arrived over RPC; served on the first frame.
    pub fn push_request(&mut self, request: Request) {
        if let Some(mut session) = self.app.world_mut().get_resource_mut::<Session>() {
            session.inbox.push_back(request);
        }
    }

    /// Response lines collected by the in-memory sink (one-shot CLI mode).
    pub fn take_output(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.output.lock().expect("output lock"));
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::to_string)
            .filter(|line| !line.trim().is_empty())
            .collect()
    }

    /// The `Session` captured when the run ended.
    pub fn take_report(&self) -> Option<Session> {
        self.report.lock().expect("report lock").take()
    }

    /// Snapshot available for every runner, including native windows.
    pub fn summary(&self) -> RunSummary {
        self.summary.0.lock().expect("summary lock").clone()
    }

    /// True if simulator mode requested a Relaunch (via `Shift+F5` or `project.toml` change).
    pub fn relaunch_requested(&self) -> bool {
        self.app
            .world()
            .get_resource::<crate::simulator::SimulatorState>()
            .is_some_and(|s| s.relaunch_requested)
            || self.summary().relaunch_requested
    }
}

/// The headless / no-render runner: spin frames until something asks to quit.
fn headless_runner(app: &mut App) -> AppExit {
    while app.plugins_state() != PluginsState::Cleaned {
        if app.plugins_state() == PluginsState::Ready {
            app.finish();
            app.cleanup();
        }
        bevy::tasks::tick_global_task_pools_on_main_thread();
    }
    loop {
        app.update();
        wait_for_gpu(app.world());
        if let Some(exit) = app.should_exit() {
            return exit;
        }
    }
}

/// Without a window there is no event loop to drive the device: poll it here so GPU work
/// (and screenshot read-backs) actually finishes.
fn wait_for_gpu(world: &World) {
    if let Some(device) = world.get_resource::<RenderDevice>() {
        let _ = device.wgpu_device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_millis(100)),
        });
    }
    let _ = world.get_resource::<RenderInstance>();
}

/// In headless mode every camera renders into the off-screen image; every camera gets the
/// configured MSAA.
fn apply_camera_defaults(
    mut cameras: Query<'_, '_, &mut RenderTarget, With<Camera>>,
    mut msaa: Query<'_, '_, &mut Msaa, With<Camera>>,
    target: Option<Res<HeadlessTarget>>,
    defaults: Res<RenderDefaults>,
) {
    bevy::log::info!(
        "apply_camera_defaults: cameras={} target={}",
        cameras.iter().count(),
        target.is_some()
    );
    if let Some(target) = target {
        for mut render_target in &mut cameras {
            if matches!(*render_target, RenderTarget::Window(_)) {
                // Only rewrite when the value actually changes, to avoid churn each frame.
                *render_target = target.0.clone().into();
            }
        }
    }
    for mut msaa in &mut msaa {
        if *msaa != defaults.msaa {
            *msaa = defaults.msaa;
        }
    }
}

/// Take the session and the hub out of the world and run `f` with a live context.
fn with_frame<R>(
    world: &mut World,
    f: impl FnOnce(&mut EngineCtx, &mut ScriptHub) -> R,
) -> Option<R> {
    let mut session = world.remove_resource::<Session>()?;
    let Some(mut hub) = world.remove_non_send::<ScriptHub>() else {
        world.insert_resource(session);
        return None;
    };
    let result = {
        let mut ctx = EngineCtx::new(world, &mut session, &mut hub);
        let _guard = bridge::activate(&mut ctx);
        f(&mut ctx, &mut hub)
    };
    if let Some(summary) = world.get_resource::<RunSummaryResource>()
        && let Ok(mut summary) = summary.0.lock()
    {
        summary.frame = session.frame;
        summary.script_errors = session.script_errors().to_vec();
        summary.exit_screenshot_error = session.exit_screenshot_error.clone();
        summary.relaunch_requested = world
            .get_resource::<crate::simulator::SimulatorState>()
            .is_some_and(|s| s.relaunch_requested);
    }
    world.insert_resource(session);
    world.insert_non_send(hub);
    Some(result)
}

/// Load the project's script entries once, before the first frame.
fn load_project_scripts(world: &mut World) {
    let mut sources = Vec::new();
    {
        let Some(session) = world.get_resource::<Session>() else {
            return;
        };
        let Some(project) = session.project.as_ref() else {
            return;
        };
        for entry in project.config.script_entries() {
            let id = entry.to_string_lossy().replace('\\', "/");
            let source =
                crate::project::resolve_script_path(&project.root, &entry).and_then(|path| {
                    std::fs::read_to_string(&path)
                        .map_err(|e| pure_spec::EngineError::io(path.display(), &e))
                });
            sources.push((id, source));
        }
    }
    if sources.is_empty() {
        return;
    }
    with_frame(world, |ctx, _hub| {
        for (id, source) in sources {
            let source = match source {
                Ok(source) => source,
                Err(err) => {
                    let language = crate::project::Language::from_path(std::path::Path::new(&id))
                        .unwrap_or(crate::project::Language::Lua);
                    ctx.report_script_failure(
                        &id,
                        language,
                        &crate::script::ScriptFailure {
                            event: "load".to_string(),
                            message: format!("cannot read script `{id}`: {err}"),
                            line: None,
                            column: None,
                            source_line: None,
                            fatal: true,
                        },
                    );
                    continue;
                }
            };
            match ctx.with_vm(|ctx, hub| hub.load(ctx, &id, &source)) {
                Ok(info) => {
                    ctx.log(
                        LogLevel::Info,
                        format!("loaded script `{}` ({})", info.id, info.language.as_str()),
                    );
                }
                Err(err) => {
                    ctx.log(
                        LogLevel::Error,
                        format!("script `{id}` failed to load: {err}"),
                    );
                    // Record as a script error too, so `pure test` / `script.errors` see load failures.
                    let language = crate::project::Language::from_path(std::path::Path::new(&id))
                        .unwrap_or(crate::project::Language::Lua);
                    ctx.report_script_failure(
                        &id,
                        language,
                        &crate::script::ScriptFailure {
                            event: "load".to_string(),
                            message: err.message.clone(),
                            line: None,
                            column: None,
                            source_line: None,
                            fatal: true,
                        },
                    );
                }
            }
        }
    });
}

/// Phase-4 system set for Rust gameplay systems participating in controlled stepping.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SimulationSet;

/// Keep [`crate::events::SubscribedEvents`] aligned with loaded script hooks and replay capture.
fn sync_subscribed_events(ctx: &mut EngineCtx, hub: &ScriptHub) {
    let hooks: Vec<String> = hub
        .list()
        .into_iter()
        .flat_map(|info| info.hooks.into_iter())
        .collect();
    let capture_inputs = ctx.session().replay.is_capturing();
    if let Some(mut sub) = ctx
        .world()
        .get_resource_mut::<crate::events::SubscribedEvents>()
    {
        sub.update_from_hooks(hooks);
        sub.set_capture_inputs(capture_inputs);
    }
}

/// Phase 1 of an engine frame: bypass, RPC ingress, time control, replay playback, script `init`.
pub fn engine_stage(world: &mut World) {
    with_frame(world, |ctx, hub| {
        ctx.session().frame += 1;
        crate::replay::begin_frame(ctx);
        crate::simulator::handle_input_and_manifest(ctx);
        let replay_drove_frame = crate::replay::phase1_prepare_frame(ctx);
        if !replay_drove_frame {
            run_control(ctx);
        } else if let Some(code) = ctx.session().actions.quit.take() {
            let exit = if code == 0 {
                AppExit::Success
            } else {
                AppExit::Error(
                    std::num::NonZeroU8::new(code as u8).unwrap_or(std::num::NonZeroU8::MIN),
                )
            };
            ctx.world().write_message(exit);
        }
        hub.emit_init(ctx);
        sync_subscribed_events(ctx, hub);
        crate::caps::input::flush_scheduled_inputs(ctx);
        rpc::pump(ctx);
        sync_subscribed_events(ctx, hub);
    });
}

/// Phase 3: dispatch input/window events tapped after Phase 1 so injected input is
/// visible to script event handlers in the same frame.
fn phase3_events(world: &mut World) {
    with_frame(world, |ctx, _hub| {
        crate::events::dispatch(ctx);
    });
}

/// Phase 4: measure the frame and deliver `update` to every script. Paused frames deliver nothing.
fn script_update(world: &mut World) {
    with_frame(world, |ctx, _hub| {
        let now = Instant::now();
        let (dt, elapsed, dt_real_nanos, elapsed_nanos) = {
            let world = ctx.world();
            let time = world.resource::<Time>();
            let dt_real = world
                .get_resource::<Time<bevy::time::Real>>()
                .map(|r| r.delta().as_nanos().min(u64::MAX as u128) as u64)
                .unwrap_or_else(|| time.delta().as_nanos().min(u64::MAX as u128) as u64);
            let elapsed_ns = world
                .get_resource::<Time<Virtual>>()
                .map(|v| v.elapsed().as_nanos().min(u64::MAX as u128) as u64)
                .unwrap_or_else(|| time.elapsed().as_nanos().min(u64::MAX as u128) as u64);
            (
                time.delta_secs_f64(),
                time.elapsed_secs_f64(),
                dt_real,
                elapsed_ns,
            )
        };
        {
            let session = ctx.session();
            session.last_dt = dt;
            if let Some(previous) = session.last_frame_at.replace(now) {
                let wall = (now - previous).as_secs_f64();
                if wall > 0.0 {
                    let instant = 1.0 / wall;
                    session.fps = if session.fps > 0.0 {
                        session.fps * 0.9 + instant * 0.1
                    } else {
                        instant
                    };
                }
            }
        }
        let paused = ctx.session().paused;
        let stepping = ctx.session().stepping;
        if paused && !stepping {
            let sim_step = ctx.session().sim_step;
            crate::replay::phase4_record_timing(
                ctx,
                dt_real_nanos,
                elapsed_nanos,
                sim_step,
                true,
                false,
                false,
            );
            return;
        }
        ctx.session().sim_step += 1;
        let sim_step = ctx.session().sim_step;
        crate::replay::phase4_record_timing(
            ctx,
            dt_real_nanos,
            elapsed_nanos,
            sim_step,
            paused,
            stepping,
            true,
        );
        ctx.session().pending_world_rev_bump = true;
        ctx.session().update_frames += 1;
        rpc::mark_step_inflight(ctx);
        crate::gameplay::tick_gameplay(ctx, dt as f32);
        crate::headless::virtual_audio::tick_virtual_audio(ctx, dt);
        let payload = update_payload(dt, elapsed, ctx.frame());
        ctx.session().in_phase4_update = true;
        let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, crate::script::EVENT_UPDATE, payload));
        ctx.session().in_phase4_update = false;
    });
}

/// Phase 6 (after `TransformSystems::Propagate`): bump `world_rev`, settle `Pending::Step`
/// and `Pending::Replay` with propagated transforms, record journal/keyframes, and poll hot reload.
fn phase6_settle(world: &mut World) {
    with_frame(world, |ctx, hub| {
        if ctx.session().pending_world_rev_bump {
            ctx.session().pending_world_rev_bump = false;
            ctx.session().world_rev += 1;
        }
        let frame_violations = crate::verify::phase6_check(ctx);
        rpc::settle_step_phase6(ctx, &frame_violations);
        ctx.session().verifier.clear_frame_events();
        crate::replay::phase6_settle(ctx);
        if let Some(root) = ctx
            .session()
            .project
            .as_ref()
            .map(|project| project.root.clone())
        {
            let reloaded = ctx
                .in_vm(|ctx, hub| hub.poll_watch(ctx, &root))
                .unwrap_or(0);
            if reloaded > 0 {
                let frame = ctx.session().frame;
                if let Some(mut sim) = ctx
                    .world()
                    .get_resource_mut::<crate::simulator::SimulatorState>()
                {
                    sim.note_reload(frame, reloaded);
                }
                crate::simulator::clear_stale_errors_after_reload(ctx, frame);
            }
        }
        sync_subscribed_events(ctx, hub);
    });
    crate::simulator::sync_overlay(world);
}

/// Cross-frame control: time strategy, pause/step, frame limit, quit.
fn run_control(ctx: &mut EngineCtx) {
    let (frame, limit, fixed_dt) = {
        let session = ctx.session();
        if let Some(paused) = session.actions.paused.take() {
            session.paused = paused;
        }
        // A step frame is one where the app is paused but still has frames to advance.
        let stepping = session.paused && session.actions.steps > 0;
        if stepping {
            session.actions.steps -= 1;
        }
        session.stepping = stepping;
        (session.frame, session.frame_limit, session.fixed_dt)
    };
    let step_delta = ctx
        .world()
        .get_resource::<Time<Fixed>>()
        .map(|fixed| fixed.timestep())
        .unwrap_or(Duration::from_secs_f64(1.0 / 60.0));
    let stepping = ctx.session().stepping;
    let paused = ctx.session().paused;
    let strategy = if paused && !stepping {
        TimeUpdateStrategy::ManualDuration(Duration::ZERO)
    } else if stepping {
        TimeUpdateStrategy::ManualDuration(step_delta)
    } else if let Some(dt) = fixed_dt {
        TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(dt))
    } else {
        TimeUpdateStrategy::Automatic
    };
    if let Some(mut update) = ctx.world().get_resource_mut::<TimeUpdateStrategy>() {
        *update = strategy;
    }

    if ctx.session().actions.reload {
        ctx.session().actions.reload = false;
        let result = ctx.call_as(Origin::Host, "script.reload", pure_spec::Value::Null);
        let reloaded = result
            .ok()
            .and_then(|v| v.get("reloaded").and_then(serde_json::Value::as_u64))
            .unwrap_or(0) as usize;
        if let Some(mut sim) = ctx
            .world()
            .get_resource_mut::<crate::simulator::SimulatorState>()
        {
            if reloaded > 0 {
                sim.note_reload(frame, reloaded);
            } else {
                sim.set_notice("no script changes", frame);
            }
        }
        if reloaded > 0 {
            crate::simulator::clear_stale_errors_after_reload(ctx, frame);
        }
    }

    if let Some(limit) = limit {
        limit_reached(ctx, frame, limit);
    }
    if let Some(code) = ctx.session().actions.quit.take() {
        let exit = if code == 0 {
            AppExit::Success
        } else {
            AppExit::Error(std::num::NonZeroU8::new(code as u8).unwrap_or(std::num::NonZeroU8::MIN))
        };
        ctx.world().write_message(exit);
    }
}

/// Frame limit: take the exit screenshot first, then quit once nothing is outstanding.
fn limit_reached(ctx: &mut EngineCtx, frame: u64, limit: u64) {
    let exit_shot = ctx.session().exit_screenshot.clone();
    let exit_done = ctx.session().exit_screenshot_done;
    let busy = ctx.session().busy();
    // Request the exit shot a few frames before the limit so the camera retarget and
    // the capture pipeline have frames to produce it before we must settle.
    if let Some(path) = &exit_shot
        && !exit_done
        && !busy
        && frame.saturating_add(5) >= limit
    {
        match rpc::request_screenshot(ctx, path, false) {
            Ok(()) => {
                // Screenshot is now Pending; if nothing ever captures it, the pending
                // timeout in rpc::advance settles exit_screenshot_done.
            }
            Err(err) => {
                ctx.log(LogLevel::Warn, format!("exit screenshot failed: {err}"));
                ctx.session().exit_screenshot_done = true;
                ctx.session().exit_screenshot_error = Some(err);
            }
        }
    }
    // Bound the exit-screenshot wait by frame distance as well as wall-clock Pending
    // timeout: if the renderer never produces the capture (e.g. no matching camera),
    // do not spin forever past the frame limit.
    let overdue = exit_shot.is_some()
        && !ctx.session().exit_screenshot_done
        && frame >= limit.saturating_add(120);
    if overdue {
        ctx.log(
            LogLevel::Warn,
            "exit screenshot not produced within 120 frames past the limit; exiting anyway",
        );
        ctx.session().exit_screenshot_done = true;
        ctx.session().exit_screenshot_error = Some(pure_spec::EngineError::timeout(
            "exit screenshot not produced within frame limit",
        ));
        ctx.session().pending = None;
    }
    let settled = exit_shot.is_none() || ctx.session().exit_screenshot_done;
    let busy = ctx.session().busy();
    if frame >= limit && settled && !busy {
        let exit_code = i32::from(ctx.session().exit_screenshot_error.is_some());
        ctx.session().actions.quit = Some(exit_code);
    }
}

/// Allocate world component ids for the spawnable set.
///
/// Reflect registration alone does not allocate component ids, and Bevy's render
/// plugins register components lazily (on first spawn/query), so `classify`'s
/// `world.components().get_id(...)` check would reject e.g. `MeshMaterial3d` in
/// headless mode before anything spawned it. `register_component` is idempotent
/// (returns the existing id), so calling this in every mode is safe.
fn register_world_components(app: &mut App) {
    let world = app.world_mut();
    macro_rules! comps {
        ($($ty:ty),* $(,)?) => {$( world.register_component::<$ty>(); )*};
    }
    comps!(
        Transform,
        GlobalTransform,
        Visibility,
        Name,
        ChildOf,
        Children,
        Camera,
        Camera2d,
        Camera3d,
        Hdr,
        Exposure,
        Msaa,
        Tonemapping,
        Sprite,
        Anchor,
        Mesh2d,
        Mesh3d,
        Text2d,
        TextSpan,
        TextFont,
        TextColor,
        TextLayout,
        PointLight,
        DirectionalLight,
        SpotLight,
        PlaybackSettings,
        Node,
        BackgroundColor,
        BorderColor,
        Text,
        MeshMaterial3d<StandardMaterial>,
        MeshMaterial2d<ColorMaterial>,
        crate::caps::collision::PureCollider2d,
        crate::gameplay::PureCollider3d,
        crate::gameplay::PureTilemap2d,
        crate::gameplay::PureBody2d,
        crate::gameplay::PureTween,
        crate::gameplay::PureTimer,
        crate::gameplay::PureSpriteAnim,
        crate::headless::PureSemantic,
        PureEntityKey,
    );
}

/// Register the engine's types explicitly. Bevy's own plugins do this in render modes;
/// [`Mode::NoRender`] adds none of them, so they are listed here.
pub fn register_types(app: &mut App) {
    macro_rules! types {
        ($($ty:ty),* $(,)?) => {$( app.register_type::<$ty>(); )*};
    }
    types!(
        Transform,
        GlobalTransform,
        Visibility,
        Name,
        ChildOf,
        Children,
        Camera,
        Camera2d,
        Camera3d,
        Hdr,
        Exposure,
        Msaa,
        Tonemapping,
        ClearColor,
        Sprite,
        Anchor,
        Mesh2d,
        Mesh3d,
        Text2d,
        TextSpan,
        TextFont,
        TextColor,
        TextLayout,
        PointLight,
        DirectionalLight,
        SpotLight,
        GlobalAmbientLight,
        PlaybackSettings,
        Image,
        Mesh,
        StandardMaterial,
        ColorMaterial,
        TextureAtlasLayout,
        Node,
        BackgroundColor,
        BorderColor,
        Text,
        MeshMaterial3d<StandardMaterial>,
        MeshMaterial2d<ColorMaterial>,
        Handle<Image>,
        Handle<Mesh>,
        Handle<StandardMaterial>,
        Handle<ColorMaterial>,
        Handle<bevy::audio::AudioSource>,
        crate::caps::collision::PureCollider2d,
        crate::gameplay::PureCollider3d,
        crate::gameplay::PureTilemap2d,
        crate::gameplay::PureBody2d,
        crate::gameplay::PureTween,
        crate::gameplay::PureTimer,
        crate::gameplay::PureSpriteAnim,
        crate::headless::PureSemantic,
        PureEntityKey,
    );
    register_world_components(app);
    // Assets usable without a renderer: procedural meshes, materials, textures and SFX still work.
    app.init_resource::<Assets<Image>>();
    app.init_resource::<Assets<Mesh>>();
    app.init_resource::<Assets<StandardMaterial>>();
    app.init_resource::<Assets<ColorMaterial>>();
    app.init_resource::<Assets<bevy::audio::AudioSource>>();
    app.register_type_data::<Handle<Image>, bevy::asset::ReflectHandle>();
    app.register_type_data::<Handle<Mesh>, bevy::asset::ReflectHandle>();
    app.register_type_data::<Handle<StandardMaterial>, bevy::asset::ReflectHandle>();
    app.register_type_data::<Handle<ColorMaterial>, bevy::asset::ReflectHandle>();
    app.register_type_data::<Handle<bevy::audio::AudioSource>, bevy::asset::ReflectHandle>();
}

/// `ReflectDefault` for built-ins that implement `Default` but do not declare
/// `#[reflect(Default)]`, so they can be spawned from partial JSON.
pub(crate) fn register_defaults(app: &mut App) {
    use bevy::reflect::std_traits::ReflectDefault;
    macro_rules! with_default {
        ($($ty:ty),* $(,)?) => {$( app.register_type_data::<$ty, ReflectDefault>(); )*};
    }
    with_default!(
        Transform,
        GlobalTransform,
        Visibility,
        Camera,
        Camera2d,
        Camera3d,
        Sprite,
        Anchor,
        Mesh2d,
        Mesh3d,
        PointLight,
        DirectionalLight,
        SpotLight,
        Text2d,
        TextSpan,
        TextFont,
        TextColor,
        TextLayout,
        PlaybackSettings,
        ColorMaterial,
        StandardMaterial,
        Handle<Image>,
        Handle<Mesh>,
        Handle<StandardMaterial>,
        Handle<ColorMaterial>,
        Handle<bevy::audio::AudioSource>,
        crate::headless::PureSemantic,
        PureEntityKey,
    );
}
