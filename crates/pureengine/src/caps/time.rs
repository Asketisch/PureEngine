//! `time.*` — reading and adjusting the clock.

use std::time::Duration;

use bevy::time::{Fixed, Real, Time, Virtual};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use pure_spec::{json, registry::Danger};

use crate::{ctx::EngineCtx, project::permission};

use super::Result;

#[derive(Debug, Serialize, JsonSchema)]
pub struct TimeInfo {
    /// Engine frame number.
    pub frame: u64,
    /// Game-time delta of the last frame, in seconds.
    pub delta_secs: f64,
    /// Game time since start, in seconds.
    pub elapsed_secs: f64,
    /// Wall time since start, in seconds.
    pub real_secs: f64,
    /// Frames per second (wall-clock moving average).
    pub fps: f64,
    pub paused: bool,
    /// True on a frame that advances a paused app by one step.
    pub stepping: bool,
    /// Frames still queued by `app.step`.
    pub steps_remaining: u32,
    /// Multiplier applied to game time.
    pub time_scale: f64,
    /// Upper bound for a frame's delta, in seconds.
    pub max_delta: f64,
    /// Fixed-timestep length, in seconds.
    pub fixed_delta: f64,
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
}

fn info(ctx: &mut EngineCtx, (): ()) -> Result<TimeInfo> {
    let (session_id, sim_step, world_rev, frame, delta, fps, paused, stepping, steps) = {
        let session = ctx.session();
        (
            session.session_id.clone(),
            session.sim_step,
            session.world_rev,
            session.frame,
            session.last_dt,
            session.fps,
            session.paused,
            session.stepping,
            session.actions.steps,
        )
    };
    let world = ctx.world();
    let game = world.get_resource::<Time>();
    let real = world.get_resource::<Time<Real>>();
    let virtual_time = world.get_resource::<Time<Virtual>>();
    let fixed = world.get_resource::<Time<Fixed>>();
    Ok(TimeInfo {
        frame,
        delta_secs: delta,
        elapsed_secs: game.map_or(0.0, |t| t.elapsed_secs_f64()),
        real_secs: real.map_or(0.0, |t| t.elapsed_secs_f64()),
        fps,
        paused,
        stepping,
        steps_remaining: steps,
        time_scale: virtual_time.map_or(1.0, |t| t.relative_speed() as f64),
        max_delta: virtual_time.map_or(0.0, |t| t.max_delta().as_secs_f64()),
        fixed_delta: fixed.map_or(0.0, |t| t.timestep().as_secs_f64()),
        session_id,
        sim_step,
        world_rev,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScaleParams {
    /// Multiplier for game time: `0.5` is half speed, `2.0` double, `0` frozen.
    pub scale: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Scale {
    pub time_scale: f64,
}

fn set_scale(ctx: &mut EngineCtx, params: ScaleParams) -> Result<Scale> {
    let scale = if params.scale.is_finite() {
        params.scale.clamp(0.0, 100.0)
    } else {
        1.0
    };
    if let Some(mut virtual_time) = ctx.world().get_resource_mut::<Time<Virtual>>() {
        virtual_time.set_relative_speed(scale as f32);
    }
    Ok(Scale { time_scale: scale })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaxDeltaParams {
    /// Largest delta a frame may report, in seconds. Spikes are clamped to it.
    pub secs: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct MaxDelta {
    pub max_delta: f64,
}

fn set_max_delta(ctx: &mut EngineCtx, params: MaxDeltaParams) -> Result<MaxDelta> {
    let secs = if params.secs.is_finite()
        && params.secs > 0.0
        && Duration::from_secs_f64(params.secs.min(10.0)) != Duration::ZERO
    {
        params.secs.min(10.0)
    } else {
        0.25
    };
    if let Some(mut virtual_time) = ctx.world().get_resource_mut::<Time<Virtual>>() {
        virtual_time.set_max_delta(Duration::from_secs_f64(secs));
    }
    Ok(MaxDelta { max_delta: secs })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixedDeltaParams {
    /// Length of one fixed step, in seconds (default `1/60`).
    pub secs: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FixedDelta {
    pub fixed_delta: f64,
    /// This is also the delta `app.step` advances by.
    pub note: &'static str,
}

fn set_fixed_delta(ctx: &mut EngineCtx, params: FixedDeltaParams) -> Result<FixedDelta> {
    let secs = if params.secs.is_finite()
        && params.secs > 0.0
        && Duration::from_secs_f64(params.secs.min(1.0)) != Duration::ZERO
    {
        params.secs.min(1.0)
    } else {
        1.0 / 60.0
    };
    if let Some(mut fixed) = ctx.world().get_resource_mut::<Time<Fixed>>() {
        fixed.set_timestep(Duration::from_secs_f64(secs));
    }
    Ok(FixedDelta {
        fixed_delta: secs,
        note: "`app.step` advances by this delta",
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), TimeInfo>(
            "time.info",
            "Frame number, delta, elapsed time, speed, pause and step state",
        )
        .danger(Danger::ReadOnly)
        .handler(info);

    registry
        .capability::<ScaleParams, Scale>("time.set_scale", "Speed game time up or slow it down")
        .description("Does not affect wall-clock time or how often frames run.")
        .example("half speed", json!({ "scale": 0.5 }))
        .permission(permission::ENGINE_CONTROL)
        .handler(set_scale);

    registry
        .capability::<MaxDeltaParams, MaxDelta>(
            "time.set_max_delta",
            "Cap the delta a single frame may report",
        )
        .permission(permission::ENGINE_CONTROL)
        .handler(set_max_delta);

    registry
        .capability::<FixedDeltaParams, FixedDelta>(
            "time.set_fixed_delta",
            "Set the fixed-timestep length",
        )
        .permission(permission::ENGINE_CONTROL)
        .handler(set_fixed_delta);
}
