//! `app.*` — controlling and observing the running application.

use bevy::{
    ecs::query::With,
    render::renderer::RenderAdapterInfo,
    window::{PrimaryWindow, Window},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    ctx::EngineCtx,
    engine::{BEVY_VERSION, ENGINE_VERSION},
    project::permission,
    rpc::Pending,
    runtime_assets::RuntimeAssets,
    screenshot,
};

use super::Result;

#[derive(Debug, Serialize, JsonSchema)]
pub struct ProjectInfo {
    pub name: String,
    /// Directory containing `project.toml`.
    pub root: String,
    pub entry: String,
    /// `"2d"` or `"3d"` as declared in the manifest.
    pub dimension: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WindowInfo {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub resizable: bool,
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RendererInfo {
    /// GPU name, e.g. `Apple M2`.
    pub adapter: String,
    /// `Metal`, `Vulkan`, `Gl`, ...
    pub backend: String,
    /// `DiscreteGpu`, `IntegratedGpu`, `Cpu`, ...
    pub device_type: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AppInfo {
    pub engine: &'static str,
    pub bevy: &'static str,
    /// `windowed`, `headless` or `no_render`.
    pub mode: &'static str,
    /// Frames run so far.
    pub frame: u64,
    pub uptime_secs: f64,
    pub paused: bool,
    /// Frames still to advance while paused (`app.step`).
    pub stepping: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectInfo>,
    /// Script languages available in this build.
    pub languages: Vec<String>,
    /// Number of loaded scripts.
    pub scripts: usize,
    pub capabilities: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowInfo>,
    /// `null` until the renderer is up.
    pub renderer: Option<RendererInfo>,
    /// `true` if any capability handler panicked during this session.
    pub world_tainted: bool,
}

fn project_info(ctx: &mut EngineCtx) -> Option<ProjectInfo> {
    let project = ctx.session().project.as_ref()?;
    Some(ProjectInfo {
        name: project.config.project.name.clone(),
        root: project.root.to_string_lossy().into_owned(),
        entry: project.config.project.entry.clone(),
        dimension: project.config.project.dimension.as_str().to_string(),
        version: project.config.project.version.clone(),
    })
}

fn window_info(ctx: &mut EngineCtx) -> Option<WindowInfo> {
    let mut windows = ctx.world().query_filtered::<&Window, With<PrimaryWindow>>();
    let window = windows.single(ctx.world()).ok()?;
    Some(WindowInfo {
        title: window.title.clone(),
        width: window.width() as u32,
        height: window.height() as u32,
        resizable: window.resizable,
        visible: window.visible,
    })
}

fn renderer_info(ctx: &mut EngineCtx) -> Option<RendererInfo> {
    let info = ctx.world().get_resource::<RenderAdapterInfo>()?;
    Some(RendererInfo {
        adapter: info.name.clone(),
        backend: format!("{:?}", info.backend),
        device_type: format!("{:?}", info.device_type),
    })
}

fn info(ctx: &mut EngineCtx, (): ()) -> Result<AppInfo> {
    let (frame, uptime, paused, stepping, mode, world_tainted) = {
        let session = ctx.session();
        (
            session.frame,
            session.elapsed_secs(),
            session.paused,
            session.actions.steps,
            session.mode,
            session.world_tainted,
        )
    };
    let project = project_info(ctx);
    let capabilities = ctx.registry().len();
    let (languages, scripts): (Vec<String>, usize) = ctx
        .hub()
        .map(|hub| {
            (
                hub.languages()
                    .iter()
                    .map(|l| l.as_str().to_string())
                    .collect(),
                hub.list().len(),
            )
        })
        .unwrap_or_default();
    let window = window_info(ctx);
    let renderer = renderer_info(ctx);
    Ok(AppInfo {
        engine: ENGINE_VERSION,
        bevy: BEVY_VERSION,
        mode: mode.as_str(),
        frame,
        uptime_secs: uptime,
        paused,
        stepping,
        project,
        languages,
        scripts,
        capabilities,
        window,
        renderer,
        world_tainted,
    })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Stats {
    pub frame: u64,
    /// Frames per second (wall-clock exponential moving average).
    pub fps: f64,
    /// Game-time delta of the last frame, in seconds.
    pub delta_secs: f64,
    pub paused: bool,
    /// Live entities.
    pub entities: u32,
    pub capability_calls: u64,
    pub capability_errors: u64,
    pub scripts: usize,
    /// Distinct script errors recorded this run.
    pub script_errors: usize,
    pub runtime_assets: usize,
    pub log_entries: usize,
    pub pending_wait_ms_total: u64,
    pub pending_by_capability: std::collections::BTreeMap<String, u64>,
    pub world_rev: u64,
    pub sim_step: u64,
    pub session_id: String,
}

fn stats(ctx: &mut EngineCtx, (): ()) -> Result<Stats> {
    let (
        frame,
        fps,
        delta,
        paused,
        calls,
        errors,
        script_errors,
        log_entries,
        pending_wait_ms_total,
        pending_by_capability,
        world_rev,
        sim_step,
        session_id,
    ) = {
        let session = ctx.session();
        (
            session.frame,
            session.fps,
            session.last_dt,
            session.paused,
            session.stats.calls,
            session.stats.errors,
            session.script_errors().len(),
            session.log.len(),
            session.stats.pending_wait_ms_total,
            session.stats.pending_by_capability.clone(),
            session.world_rev,
            session.sim_step,
            session.session_id.clone(),
        )
    };
    let entities = ctx.world().entities().count_spawned();
    let runtime_assets = ctx
        .world()
        .get_resource::<RuntimeAssets>()
        .map_or(0, |assets| assets.len());
    let scripts = ctx.hub().map(|hub| hub.list().len()).unwrap_or(0);
    Ok(Stats {
        frame,
        fps,
        delta_secs: delta,
        paused,
        entities,
        capability_calls: calls,
        capability_errors: errors,
        scripts,
        script_errors,
        runtime_assets,
        log_entries,
        pending_wait_ms_total,
        pending_by_capability,
        world_rev,
        sim_step,
        session_id,
    })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Paused {
    pub paused: bool,
    /// Frames still queued by `app.step`.
    pub stepping: u32,
}

fn pause(ctx: &mut EngineCtx, (): ()) -> Result<Paused> {
    let session = ctx.session();
    session.paused = true;
    Ok(Paused {
        paused: true,
        stepping: session.actions.steps,
    })
}

fn resume(ctx: &mut EngineCtx, (): ()) -> Result<Paused> {
    let session = ctx.session();
    session.paused = false;
    // A pending `app.step` finishes by itself once the remaining steps are gone.
    session.actions.steps = 0;
    session.stepping = false;
    Ok(Paused {
        paused: false,
        stepping: 0,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepParams {
    /// How many frames to advance with a fixed delta. The app holds (paused) afterwards.
    #[serde(default = "one")]
    pub frames: u32,
    /// Delta of each step in seconds (default: the project's `fixed_delta`). Also becomes
    /// the fixed timestep.
    #[serde(default)]
    pub dt: Option<f64>,
}

fn one() -> u32 {
    1
}

/// The response arrives after the last step (the request stays pending meanwhile).
fn step(ctx: &mut EngineCtx, params: StepParams) -> Result<Value> {
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    let frames = params.frames.clamp(1, 10_000);
    if let Some(dt) = params.dt {
        let dt = dt.min(10.0);
        let duration = std::time::Duration::try_from_secs_f64(dt)
            .ok()
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| {
                EngineError::param_error("dt", "must be a positive, finite duration", None)
            })?;
        if let Some(mut fixed) = ctx
            .world()
            .get_resource_mut::<bevy::time::Time<bevy::time::Fixed>>()
        {
            fixed.set_timestep(duration);
        }
    }
    let id = ctx.session().current_request.clone();
    let op_id = ctx.session().next_op_id();
    {
        let session = ctx.session();
        session.paused = true;
        session.actions.steps += frames;
        let now = std::time::Instant::now();
        session.set_pending(Pending::Step {
            id,
            op_id: op_id.clone(),
            requested_frames: frames,
            completed_frames: 0,
            inflight_step: 0,
            until: None,
            match_mode: crate::verify::MatchMode::Any,
            until_baseline_errors: 0,
            started: now,
            last_progress: now,
        });
    }
    Ok(json!({ "op_id": op_id, "capability": "app.step", "status": "accepted", "frames": frames }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepUntilParams {
    /// Maximum frames to advance (must be in `1..=10000`).
    pub max_frames: u32,
    /// Optional fixed delta override in seconds.
    #[serde(default)]
    pub dt: Option<f64>,
    /// Conditions evaluated at the end of every Phase 6 settlement.
    pub until: Vec<crate::verify::StepUntilCondition>,
    /// `any` (default) stops on the first matching condition; `all` requires all conditions.
    #[serde(default)]
    pub match_mode: crate::verify::MatchMode,
}

fn step_until(ctx: &mut EngineCtx, params: StepUntilParams) -> Result<Value> {
    if params.until.is_empty() {
        return Err(EngineError::param_error(
            "until",
            "must supply at least one stopping condition",
            Some(
                "e.g. [{\"kind\":\"event\",\"name\":\"ui_click\"}] or [{\"kind\":\"error\"}]"
                    .into(),
            ),
        ));
    }
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    let frames = params.max_frames.clamp(1, 10_000);
    if let Some(dt) = params.dt {
        let dt = dt.min(10.0);
        let duration = std::time::Duration::try_from_secs_f64(dt)
            .ok()
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| {
                EngineError::param_error("dt", "must be a positive, finite duration", None)
            })?;
        if let Some(mut fixed) = ctx
            .world()
            .get_resource_mut::<bevy::time::Time<bevy::time::Fixed>>()
        {
            fixed.set_timestep(duration);
        }
    }
    let id = ctx.session().current_request.clone();
    let op_id = ctx.session().next_op_id();
    let baseline_errors = ctx.session().script_errors().len();
    {
        let session = ctx.session();
        session.paused = true;
        session.actions.steps += frames;
        let now = std::time::Instant::now();
        session.set_pending(Pending::Step {
            id,
            op_id: op_id.clone(),
            requested_frames: frames,
            completed_frames: 0,
            inflight_step: 0,
            until: Some(params.until),
            match_mode: params.match_mode,
            until_baseline_errors: baseline_errors,
            started: now,
            last_progress: now,
        });
    }
    Ok(
        json!({ "op_id": op_id, "capability": "app.step_until", "status": "accepted", "max_frames": frames }),
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuitParams {
    /// Process exit code (0..=255; out-of-range values are rejected, never truncated).
    #[serde(default)]
    pub code: i32,
}

fn quit(ctx: &mut EngineCtx, params: QuitParams) -> Result<Value> {
    // D-05: validate at the capability boundary instead of truncating to u8 at exit.
    if !(0..=255).contains(&params.code) {
        return Err(pure_spec::EngineError::param_error(
            "code",
            format!("exit code {} is out of range (0..=255)", params.code),
            Some("pass a code in 0..=255 (e.g. code 0)".into()),
        ));
    }
    ctx.session().actions.quit = Some(params.code);
    Ok(json!({ "quitting": true, "code": params.code }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetWindowParams {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub visible: Option<bool>,
}

fn no_window() -> EngineError {
    EngineError::unsupported("no primary window (headless or no-render run)")
}

fn get_window(ctx: &mut EngineCtx, (): ()) -> Result<WindowInfo> {
    window_info(ctx).ok_or_else(no_window)
}

fn set_window(ctx: &mut EngineCtx, params: SetWindowParams) -> Result<WindowInfo> {
    {
        let mut windows = ctx
            .world()
            .query_filtered::<&mut Window, With<PrimaryWindow>>();
        let mut window = windows.single_mut(ctx.world()).map_err(|_| no_window())?;
        if let Some(title) = params.title {
            window.title = title;
        }
        let (width, height) = (window.width(), window.height());
        match (params.width, params.height) {
            (Some(width), Some(height)) => window
                .resolution
                .set(width.max(1) as f32, height.max(1) as f32),
            (Some(width), None) => window.resolution.set(width.max(1) as f32, height),
            (None, Some(height)) => window.resolution.set(width, height.max(1) as f32),
            (None, None) => {}
        }
        if let Some(visible) = params.visible {
            window.visible = visible;
        }
    }
    get_window(ctx, ())
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), AppInfo>(
            "app.info",
            "Engine, Bevy and project versions, frame, mode, window and renderer",
        )
        .danger(Danger::ReadOnly)
        .handler(info);

    registry
        .capability::<(), Stats>(
            "app.stats",
            "Frame rate, entity count, capability call counters and script health",
        )
        .danger(Danger::ReadOnly)
        .handler(stats);

    registry
        .capability::<(), Paused>("app.pause", "Freeze game time; rendering and RPC continue")
        .description("While paused, `update` is not delivered to scripts and nothing moves. Use `app.step` to advance frames one by one.")
        .permission(permission::ENGINE_CONTROL)
        .handler(pause);

    registry
        .capability::<(), Paused>(
            "app.resume",
            "Resume game time after `app.pause` / `app.step`",
        )
        .permission(permission::ENGINE_CONTROL)
        .handler(resume);

    registry
        .capability::<StepParams, Value>("app.step", "Advance N frames with a fixed delta while paused (deterministic)")
        .description("Pauses first if needed. The response arrives after the last frame settles in Phase 6 with the result of `time.info`.")
        .permission(permission::ENGINE_CONTROL)
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .example("ten deterministic frames", json!({ "frames": 10 }))
        .handler(step);

    registry
        .capability::<StepUntilParams, Value>(
            "app.step_until",
            "Advance up to `max_frames` until an event, data, entity, error, or invariant condition matches",
        )
        .description("Single-Pending deterministic conditional stepping (ADR-0010). Returns `stopped_reason`, `frames_run`, `matched`, and `time.info`.")
        .permission(permission::ENGINE_CONTROL)
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .example(
            "wait for ui_click or error",
            json!({ "max_frames": 120, "until": [{ "kind": "event", "name": "ui_click" }, { "kind": "error" }] }),
        )
        .handler(step_until);

    registry
        .capability::<QuitParams, Value>("app.quit", "Exit the process at the end of this frame")
        .danger(Danger::Destructive)
        .permission(permission::ENGINE_CONTROL)
        .handler(quit);

    registry
        .capability::<SetWindowParams, WindowInfo>(
            "app.set_window",
            "Change the window title, size or visibility",
        )
        .requires("window")
        .permission(permission::ENGINE_CONTROL)
        .handler(set_window);

    registry
        .capability::<(), WindowInfo>("app.window", "Current window title, size and flags")
        .danger(Danger::ReadOnly)
        .requires("window")
        .handler(get_window);

    registry
        .capability::<screenshot::ScreenshotParams, Value>("app.screenshot", "Capture the frame to a PNG (GPU or CPU schematic in `no_render`) with text preview")
        .description("Supports `mode`: `\"auto\"` (default: GPU when rendering, pure-Rust CPU schematic PNG in `no_render`), `\"gpu\"` (require GPU), or `\"schematic\"` (instant CPU wireframe/UI PNG). Pass optional `annotate` (`entity_ids`, `screen_rects`, `colliders`, `ui_bounds`, `grid`).")
        .permission(permission::FS_WRITE)
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .example("with preview", json!({ "path": "shots/frame.png" }))
        .example("cpu schematic in no_render", json!({ "path": "shots/schematic.png", "mode": "schematic" }))
        .example("annotated", json!({ "path": "shots/debug.png", "annotate": ["entity_ids", "screen_rects", "grid"] }))
        .handler(|ctx, params| {
            let mode = params.mode.as_deref().unwrap_or("auto");
            match mode {
                "schematic" => screenshot::render_schematic(
                    ctx,
                    params.path,
                    params.ascii,
                    &params.annotate,
                    false,
                ),
                "gpu" => {
                    if !ctx.session().mode.renders() {
                        return Err(EngineError::unsupported(
                            "`app.screenshot` with `mode: \"gpu\"` needs a renderer: run with `--headless` or a window (or pass `mode: \"schematic\"` / `\"auto\"`)",
                        ));
                    }
                    screenshot::request_with_annotations(
                        ctx,
                        params.path,
                        params.ascii,
                        &params.annotate,
                        false,
                    )
                }
                "auto" => {
                    if ctx.session().mode.renders() {
                        screenshot::request_with_annotations(
                            ctx,
                            params.path,
                            params.ascii,
                            &params.annotate,
                            false,
                        )
                    } else {
                        screenshot::render_schematic(
                            ctx,
                            params.path,
                            params.ascii,
                            &params.annotate,
                            false,
                        )
                    }
                }
                other => Err(EngineError::param_error(
                    "mode",
                    format!("unknown screenshot mode `{other}`"),
                    Some("auto, gpu, schematic".into()),
                )),
            }
        });

    registry
        .capability::<screenshot::ScreenshotDiffParams, screenshot::ScreenshotDiffResult>(
            "app.screenshot_diff",
            "Compare two PNG screenshots with tolerance, ignore rects, and optional heatmap output",
        )
        .description("Works in all modes including `no_render`. Writing `diff_out` requires `fs.write` for scripts.")
        .danger(Danger::ReadOnly)
        .permission(permission::FS_READ)
        .example("compare two frames", json!({ "baseline": "base.png", "current": "curr.png", "tolerance": 8 }))
        .handler(screenshot::diff);
}
