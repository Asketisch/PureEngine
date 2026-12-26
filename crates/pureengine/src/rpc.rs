//! The JSON-RPC pump: drains requests once per frame and answers them in order.
//!
//! Most capabilities answer immediately. A few need the renderer or the asset loader to
//! do work over several frames (a screenshot, a pause-and-step, an asset load); those are
//! tracked as [`Pending`] and answered by a later frame. While something is pending the
//! client simply waits — request order is always preserved.
//!
//! Methods:
//! * `"capabilities"`, `"describe"`, `"schema"`, `"ping"` — the meta calls (backed by the
//!   `system.*` capabilities);
//! * `"call"` with `{ "capability": "...", "params": {...} }` — the generic form;
//! * any capability name used directly as the method, with its params.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use bevy::{
    asset::{AssetServer, Handle, RecursiveDependencyLoadState, UntypedHandle},
    ecs::{entity::Entity, hierarchy::ChildOf},
    world_serialization::{WorldAsset, WorldAssetRoot},
};
use serde_json::Value;

use pure_spec::{
    EngineError, json,
    rpc::{Request, RequestId, Response},
};

use crate::{
    caps::components,
    ctx::{EngineCtx, Origin, RpcInput},
    screenshot::{self, Capture, PendingCaptures},
};

/// Work that outlives the frame in which it was requested.
#[derive(Debug, Clone)]
pub enum Pending {
    Screenshot {
        id: Option<RequestId>,
        op_id: String,
        path: PathBuf,
        ascii: bool,
        overlay: Option<screenshot::AnnotationOverlay>,
        started: Instant,
        /// Requested by the host for `--screenshot-at-exit` (nothing to send back).
        for_exit: bool,
    },
    /// `app.step` / `app.step_until`: done once frames settle or condition matches in Phase 6.
    Step {
        id: Option<RequestId>,
        op_id: String,
        requested_frames: u32,
        completed_frames: u32,
        inflight_step: u8,
        until: Option<Vec<crate::verify::StepUntilCondition>>,
        match_mode: crate::verify::MatchMode,
        until_baseline_errors: usize,
        started: Instant,
        last_progress: Instant,
    },
    /// `asset.load`: waiting for the asset and everything it depends on.
    Load {
        id: Option<RequestId>,
        op_id: String,
        path: String,
        asset_type: String,
        handle: UntypedHandle,
        started: Instant,
    },
    /// `scene.spawn`: waiting for a glTF / `.scn.ron` scene, then spawning it.
    Scene {
        id: Option<RequestId>,
        op_id: String,
        path: String,
        handle: Handle<WorldAsset>,
        transform: Option<Value>,
        parent: Option<Entity>,
        started: Instant,
    },
    /// `replay.play` / `replay.seek`: deterministic multi-frame playback or seek (ADR-0009).
    Replay {
        id: Option<RequestId>,
        op_id: String,
        kind: crate::replay::PlaybackKind,
        target_step: Option<u64>,
        started: Instant,
        last_progress: Instant,
    },
}

impl Pending {
    /// The operation id carried by the accepted envelope (`op-<session_id>-<seq>`).
    pub fn op_id(&self) -> &str {
        match self {
            Self::Screenshot { op_id, .. }
            | Self::Step { op_id, .. }
            | Self::Load { op_id, .. }
            | Self::Scene { op_id, .. }
            | Self::Replay { op_id, .. } => op_id,
        }
    }

    pub fn id(&self) -> Option<&RequestId> {
        match self {
            Self::Screenshot { id, .. }
            | Self::Step { id, .. }
            | Self::Load { id, .. }
            | Self::Scene { id, .. }
            | Self::Replay { id, .. } => id.as_ref(),
        }
    }

    /// Current three-counter snapshot if this is a step operation.
    pub fn step_progress(&self) -> Option<(u32, u32, u8)> {
        match self {
            Self::Step {
                requested_frames,
                completed_frames,
                inflight_step,
                ..
            } => Some((*requested_frames, *completed_frames, *inflight_step)),
            _ => None,
        }
    }

    /// Tell `app.step` / `app.screenshot` / `asset.load` that something is still running.
    pub fn busy_message(&self) -> String {
        let what = match self {
            Self::Screenshot { .. } => "a screenshot",
            Self::Step { .. } => "a step",
            Self::Load { .. } => "an asset load",
            Self::Scene { .. } => "a scene load",
            Self::Replay { kind, .. } => match kind {
                crate::replay::PlaybackKind::Play => "a replay playback",
                crate::replay::PlaybackKind::Seek => "a replay seek",
            },
        };
        format!("another operation is still pending ({what}); wait for its response first")
    }
}

/// Upper bound for any pending operation before it fails with `TIMEOUT`.
pub const PENDING_TIMEOUT: Duration = Duration::from_secs(30);

enum Progress {
    Done(Value),
    Failed(EngineError),
    Waiting,
}

enum Outcome {
    Done(Result<Value, EngineError>),
    Pending,
}

/// Run once per frame from `engine_stage`.
pub fn pump(ctx: &mut EngineCtx) {
    let (incoming, closed) = ctx
        .session()
        .rpc_in
        .as_ref()
        .map(|input| input.drain_ordered())
        .unwrap_or_default();
    ctx.session().wire_inbox.extend(incoming);

    // Phase-1 control bypass: read-only diagnostics and operation.* never starve behind Pending.
    let mut bypassed: Vec<pure_spec::rpc::Request> = Vec::new();
    {
        let mut keep = Vec::new();
        for req in ctx.session().wire_inbox.drain(..) {
            let is_bypass = matches!(&req, RpcInput::Request(r) if is_bypass_request(r));
            if is_bypass {
                bypassed.push(match req {
                    RpcInput::Request(r) => r,
                    _ => unreachable!(),
                });
            } else {
                keep.push(req);
            }
        }
        ctx.session().wire_inbox.extend(keep);
        for req in bypassed {
            let id = req.id.clone();
            let outcome = serve(ctx, &req);
            if let Outcome::Done(result) = outcome
                && !req.is_notification()
            {
                reply(ctx, id, result);
            }
            // A bypass that went pending (shouldn't: diagnostics are instant) is queued back.
            if ctx.session().pending.is_some() && !is_bypass_request(&req) {
                ctx.session().wire_inbox.push_front(RpcInput::Request(req));
                break;
            }
        }
    }
    if let Some(pending) = ctx.session().pending.clone() {
        let op_id = pending.op_id().to_string();
        let capability = pending_capability(&pending);
        match advance(ctx, &pending) {
            Progress::Done(mut value) => {
                record_pending_wait(ctx, &pending);
                ctx.session().pending = None;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("op_id".to_string(), json!(op_id));
                }
                emit_domain_event(ctx, capability, &op_id, Ok(&value));
                notify_terminal(ctx, &op_id, capability, Some(&value), None);
                reply(ctx, pending.id().cloned(), Ok(value));
            }
            Progress::Failed(err) => {
                record_pending_wait(ctx, &pending);
                ctx.session().pending = None;
                emit_domain_event(ctx, capability, &op_id, Err(&err));
                notify_terminal(ctx, &op_id, capability, None, Some(&err));
                reply(ctx, pending.id().cloned(), Err(err));
            }
            Progress::Waiting => return,
        }
    }

    // A screenshot pending with no request id (host exit shot) must not block the
    // frame-limit exit forever: if it times out in advance() above, pending is cleared
    // there. The loop below only runs when nothing is pending.
    while ctx.session().pending.is_none() {
        let item = ctx
            .session()
            .inbox
            .pop_front()
            .map(RpcInput::Request)
            .or_else(|| ctx.session().wire_inbox.pop_front());
        let Some(item) = item else {
            break;
        };
        let request = match item {
            RpcInput::Request(request) => request,
            RpcInput::ProtocolError(response) => {
                if let Some(out) = ctx.session().rpc_out.clone()
                    && let Err(err) = out.send_line(&response.to_line())
                {
                    bevy::log::error!("rpc: cannot write protocol error: {err}");
                }
                continue;
            }
        };
        let notification = request.is_notification();
        match serve(ctx, &request) {
            Outcome::Done(result) if notification => {
                if let Err(err) = result {
                    ctx.log(
                        crate::log_buffer::LogLevel::Warn,
                        format!("{} (notification `{}`)", err, request.method),
                    );
                }
            }
            Outcome::Done(result) => reply(ctx, request.id.clone(), result),
            Outcome::Pending => break,
        }
    }
    if closed
        && ctx.session().pending.is_none()
        && ctx.session().inbox.is_empty()
        && ctx.session().wire_inbox.is_empty()
        && ctx.session().actions.quit.is_none()
    {
        ctx.session().actions.quit = Some(0);
    }
}

/// Queue a request as if it had arrived on the wire (one-shot CLI mode).
pub fn enqueue(ctx: &mut EngineCtx, request: Request) {
    ctx.session().inbox.push_back(request);
}

/// Ask for a screenshot on behalf of the host: nothing to send back, the file just lands.
pub fn request_screenshot(
    ctx: &mut EngineCtx,
    path: &Path,
    ascii: bool,
) -> Result<(), EngineError> {
    ctx.session().current_request = None;
    screenshot::request(ctx, Some(path.to_string_lossy().into_owned()), ascii, true)?;
    ctx.session().current_request = None;
    Ok(())
}

fn serve(ctx: &mut EngineCtx, request: &Request) -> Outcome {
    let params = request.params_or_null();
    let (name, params): (&str, Value) = match request.method.as_str() {
        "capabilities" => ("system.capabilities", params),
        "describe" => ("system.describe", params),
        "schema" => ("system.schema", params),
        "ping" => ("system.ping", params),
        "call" => {
            let Some(capability) = params.get("capability").and_then(Value::as_str) else {
                return Outcome::Done(Err(EngineError::param_error(
                    "capability",
                    "`call` takes { \"capability\": \"<name>\", \"params\": { ... } }",
                    None,
                )));
            };
            (
                capability,
                params.get("params").cloned().unwrap_or(Value::Null),
            )
        }
        other => (other, params),
    };
    ctx.session().current_request = request.id.clone();
    let had_pending = ctx.session().pending.is_some();
    let origin = ctx.session().default_origin.clone();
    let result = ctx.call_as(origin, name, params);
    let went_pending = !had_pending && ctx.session().pending.is_some();
    ctx.session().current_request = None;
    if went_pending {
        return Outcome::Pending;
    }
    Outcome::Done(result)
}

/// Terminal notification: only script/direct frontends get `operation_completed`
/// (emitted as an engine event); RPC/CLI receive the terminal response itself and
/// must not see extra lines on the wire (protocol order stays 1:1).
fn notify_terminal(
    ctx: &mut EngineCtx,
    op_id: &str,
    capability: &str,
    result: Option<&Value>,
    err: Option<&EngineError>,
) {
    if !ctx.session().pending_notify {
        return;
    }
    ctx.session().pending_notify = false;
    let mut payload = json!({
        "op_id": op_id,
        "capability": capability,
        "status": if result.is_some() { "succeeded" } else { "failed" },
    });
    if let Some(v) = result {
        payload["result"] = v.clone();
    }
    if let Some(e) = err {
        payload["error"] = e.to_value();
    }
    let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, "operation_completed", payload));
}

fn emit_domain_event(
    ctx: &mut EngineCtx,
    capability: &str,
    op_id: &str,
    outcome: Result<&Value, &EngineError>,
) {
    match (capability, outcome) {
        ("asset.load", Ok(val)) => {
            let mut payload = val.clone();
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("op_id".to_string(), json!(op_id));
            }
            let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, "asset_loaded", payload));
        }
        ("asset.load", Err(err)) => {
            let payload = json!({
                "op_id": op_id,
                "capability": capability,
                "error": err.to_value(),
            });
            let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, "asset_load_failed", payload));
        }
        ("scene.spawn", Ok(val)) => {
            let mut payload = val.clone();
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("op_id".to_string(), json!(op_id));
            }
            let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, "scene_spawned", payload));
        }
        _ => {}
    }
}

pub fn is_bypass_method(method: &str) -> bool {
    matches!(
        method,
        "ping"
            | "system.ping"
            | "app.info"
            | "app.stats"
            | "log.tail"
            | "log.errors"
            | "operation.status"
            | "operation.cancel"
            | "state.hash"
            | "state.checkpoints"
            | "replay.status"
            | "render.viewport_summary"
            | "render.project"
            | "render.unproject"
            | "render.semantic_snapshot"
            | "render.text_view"
            | "render.semantic_diff"
            | "interact.locate"
            | "interact.hit_test"
            | "event.recent"
            | "audio.history"
            | "verify.list"
            | "verify.check"
    )
}

fn is_bypass_request(request: &Request) -> bool {
    if is_bypass_method(&request.method) {
        return true;
    }
    request.method == "call"
        && request
            .params
            .as_ref()
            .and_then(|p| p.get("capability"))
            .and_then(Value::as_str)
            .is_some_and(is_bypass_method)
}

/// Phase-4 hook: mark an active `Pending::Step` as having entered a simulation frame.
pub(crate) fn mark_step_inflight(ctx: &mut EngineCtx) {
    if let Some(Pending::Step { inflight_step, .. }) = &mut ctx.session().pending {
        *inflight_step = 1;
    }
}

/// Phase-6 hook: settle an inflight simulation step after `TransformSystems::Propagate`.
/// Returns `true` if a step frame completed.
pub(crate) fn settle_step_phase6(
    ctx: &mut EngineCtx,
    frame_violations: &[crate::verify::InvariantViolationReport],
) -> bool {
    struct FinishedStep {
        pending: Pending,
        op_id: String,
        reason: Option<&'static str>,
        matched: Option<Value>,
        frames_run: u32,
    }
    struct UntilCheck {
        conds: Vec<crate::verify::StepUntilCondition>,
        mode: crate::verify::MatchMode,
        baseline_errs: usize,
        done_frames: u32,
        req_frames: u32,
        op_id: String,
    }
    let mut finished: Option<FinishedStep> = None;
    let mut progressed = false;
    let mut check_until: Option<UntilCheck> = None;
    if let Some(Pending::Step {
        requested_frames,
        completed_frames,
        inflight_step,
        last_progress,
        until,
        match_mode,
        until_baseline_errors,
        op_id,
        ..
    }) = &mut ctx.session().pending
        && *inflight_step == 1
    {
        *inflight_step = 0;
        *completed_frames = completed_frames.saturating_add(1);
        *last_progress = Instant::now();
        progressed = true;
        if let Some(conds) = until.clone() {
            check_until = Some(UntilCheck {
                conds,
                mode: *match_mode,
                baseline_errs: *until_baseline_errors,
                done_frames: *completed_frames,
                req_frames: *requested_frames,
                op_id: op_id.clone(),
            });
        } else if *completed_frames >= *requested_frames {
            let done_op = op_id.clone();
            let done_frames = *completed_frames;
            if let Some(pending) = ctx.session().pending.clone() {
                finished = Some(FinishedStep {
                    pending,
                    op_id: done_op,
                    reason: None,
                    matched: None,
                    frames_run: done_frames,
                });
            }
        }
    }
    if let Some(u) = check_until {
        let hit = crate::verify::evaluate_step_until(
            ctx,
            &u.conds,
            u.mode,
            u.baseline_errs,
            frame_violations,
        );
        if let Some(matched) = hit {
            ctx.session().actions.steps = 0;
            ctx.session().stepping = false;
            if let Some(pending) = ctx.session().pending.clone() {
                finished = Some(FinishedStep {
                    pending,
                    op_id: u.op_id,
                    reason: Some("condition_matched"),
                    matched: Some(matched),
                    frames_run: u.done_frames,
                });
            }
        } else if u.done_frames >= u.req_frames
            && let Some(pending) = ctx.session().pending.clone()
        {
            finished = Some(FinishedStep {
                pending,
                op_id: u.op_id,
                reason: Some("max_frames"),
                matched: None,
                frames_run: u.done_frames,
            });
        }
    }
    if let Some(f) = finished {
        let capability = pending_capability(&f.pending);
        record_pending_wait(ctx, &f.pending);
        ctx.session().pending = None;
        let mut value = ctx
            .call_as(Origin::Host, "time.info", Value::Null)
            .unwrap_or_else(|err| json!({ "error": err.to_value() }));
        if let Some(obj) = value.as_object_mut() {
            obj.insert("op_id".to_string(), json!(f.op_id));
            if let Some(r) = f.reason {
                obj.insert("stopped_reason".to_string(), json!(r));
                obj.insert("frames_run".to_string(), json!(f.frames_run));
                obj.insert("matched".to_string(), f.matched.unwrap_or(Value::Null));
            }
        }
        notify_terminal(ctx, &f.op_id, capability, Some(&value), None);
        reply(ctx, f.pending.id().cloned(), Ok(value));
    }
    progressed
}

/// Phase-6 hook: settle an active `Pending::Replay` after replay/seek completes or diverges.
pub(crate) fn settle_replay_phase6(ctx: &mut EngineCtx, outcome: Result<Value, EngineError>) {
    let Some(pending) = ctx.session().pending.clone() else {
        return;
    };
    if !matches!(pending, Pending::Replay { .. }) {
        return;
    }
    let op_id = pending.op_id().to_string();
    let capability = pending_capability(&pending);
    record_pending_wait(ctx, &pending);
    ctx.session().pending = None;
    match outcome {
        Ok(mut value) => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("op_id".to_string(), json!(op_id));
            }
            notify_terminal(ctx, &op_id, capability, Some(&value), None);
            reply(ctx, pending.id().cloned(), Ok(value));
        }
        Err(err) => {
            notify_terminal(ctx, &op_id, capability, None, Some(&err));
            reply(ctx, pending.id().cloned(), Err(err));
        }
    }
}

pub fn pending_capability(p: &Pending) -> &'static str {
    match p {
        Pending::Screenshot { .. } => "app.screenshot",
        Pending::Step { until: Some(_), .. } => "app.step_until",
        Pending::Step { until: None, .. } => "app.step",
        Pending::Load { .. } => "asset.load",
        Pending::Scene { .. } => "scene.spawn",
        Pending::Replay { kind, .. } => match kind {
            crate::replay::PlaybackKind::Play => "replay.play",
            crate::replay::PlaybackKind::Seek => "replay.seek",
        },
    }
}
fn pending_started(p: &Pending) -> Instant {
    match p {
        Pending::Screenshot { started, .. }
        | Pending::Load { started, .. }
        | Pending::Scene { started, .. }
        | Pending::Step { started, .. }
        | Pending::Replay { started, .. } => *started,
    }
}
fn record_pending_wait(ctx: &mut EngineCtx, pending: &Pending) {
    let ms = pending_started(pending).elapsed().as_millis() as u64;
    let cap = pending_capability(pending);
    let s = ctx.session();
    s.stats.pending_wait_ms_total += ms;
    *s.stats
        .pending_by_capability
        .entry(cap.to_string())
        .or_default() += ms;
}
fn advance(ctx: &mut EngineCtx, pending: &Pending) -> Progress {
    match pending {
        Pending::Screenshot {
            path,
            ascii,
            overlay,
            started,
            for_exit,
            ..
        } => {
            let current_sid = ctx.session().session_id.clone();
            let capture =
                ctx.world()
                    .get_resource_mut::<PendingCaptures>()
                    .and_then(|mut queue| {
                        // Drop late captures belonging to a different session before matching.
                        queue.0.retain(|c| c.session_id == current_sid);
                        let index = queue
                            .0
                            .iter()
                            .position(|capture: &Capture| capture.path == *path)?;
                        queue.0.remove(index)
                    });
            let Some(capture) = capture else {
                if started.elapsed() > PENDING_TIMEOUT {
                    let err = EngineError::timeout(format!(
                        "screenshot `{}` was not produced",
                        path.display()
                    ));
                    if *for_exit {
                        ctx.session().exit_screenshot_done = true;
                        ctx.session().exit_screenshot_error = Some(err.clone());
                    }
                    return Progress::Failed(err);
                }
                return Progress::Waiting;
            };
            if *for_exit {
                ctx.session().exit_screenshot_done = true;
            }
            let cap_sid = capture.session_id.clone();
            let cap_rev = capture.world_rev;
            match screenshot::complete_rev(
                capture.image,
                path,
                *ascii,
                overlay.as_ref(),
                cap_sid,
                cap_rev,
            ) {
                Ok(value) => {
                    let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, "screenshot", value.clone()));
                    Progress::Done(value)
                }
                Err(err) => {
                    if *for_exit {
                        ctx.session().exit_screenshot_done = true;
                        ctx.session().exit_screenshot_error = Some(err.clone());
                    }
                    Progress::Failed(err)
                }
            }
        }
        Pending::Step {
            requested_frames,
            completed_frames,
            inflight_step,
            last_progress,
            ..
        } => {
            // Normal completion happens in Phase 6 (`settle_step_phase6`). Here we handle
            // external resume/cancellation clearing the remaining steps or stall timeouts.
            if *completed_frames >= *requested_frames
                || !ctx.session().paused
                || (ctx.session().actions.steps == 0 && !ctx.session().stepping)
            {
                let mut result = ctx
                    .call_as(Origin::Host, "time.info", Value::Null)
                    .unwrap_or_else(|err| json!({ "error": err.to_value() }));
                if *completed_frames < *requested_frames
                    && let Some(obj) = result.as_object_mut()
                {
                    obj.insert("requested_frames".to_string(), json!(requested_frames));
                    obj.insert("completed_frames".to_string(), json!(completed_frames));
                    obj.insert("inflight_step".to_string(), json!(inflight_step));
                }
                return Progress::Done(result);
            }
            if last_progress.elapsed() > PENDING_TIMEOUT {
                return Progress::Failed(
                    EngineError::timeout("app.step made no progress within 30s").with_details(
                        json!({
                            "requested_frames": requested_frames,
                            "completed_frames": completed_frames,
                            "inflight_step": inflight_step,
                        }),
                    ),
                );
            }
            Progress::Waiting
        }
        Pending::Load {
            path,
            asset_type,
            handle,
            started,
            ..
        } => {
            // Loaded only once every dependency (textures, meshes...) is loaded too.
            let state = ctx
                .world()
                .get_resource::<AssetServer>()
                .and_then(|server| server.get_recursive_dependency_load_state(handle.id()));
            match state {
                Some(RecursiveDependencyLoadState::Loaded) => Progress::Done(json!({
                    "path": path,
                    "loaded": true,
                    "asset_type": asset_type,
                })),
                Some(RecursiveDependencyLoadState::Failed(_)) => {
                    Progress::Failed(load_failed(path))
                }
                _ if started.elapsed() > PENDING_TIMEOUT => Progress::Failed(EngineError::timeout(
                    format!("asset `{path}` did not finish loading"),
                )),
                _ => Progress::Waiting,
            }
        }
        Pending::Scene {
            path,
            handle,
            transform,
            parent,
            started,
            ..
        } => {
            let state = ctx
                .world()
                .get_resource::<AssetServer>()
                .and_then(|server| server.get_recursive_dependency_load_state(handle.id()));
            match state {
                Some(RecursiveDependencyLoadState::Loaded) => {
                    let entity = ctx.world().spawn(WorldAssetRoot(handle.clone())).id();
                    let placed = transform
                        .as_ref()
                        .map(|transform| {
                            let types = crate::caps::types(ctx.world());
                            components::set_one(ctx.world(), &types, entity, "Transform", transform)
                        })
                        .transpose();
                    match placed {
                        Err(err) => Progress::Failed(err),
                        Ok(_) => {
                            if let Some(parent) = parent {
                                ctx.world()
                                    .get_entity_mut(entity)
                                    .expect("just spawned")
                                    .insert(ChildOf(*parent));
                            }
                            Progress::Done(
                                json!({ "entity": crate::entity_id::encode(entity), "path": path }),
                            )
                        }
                    }
                }
                Some(RecursiveDependencyLoadState::Failed(_)) => {
                    Progress::Failed(load_failed(path))
                }
                _ if started.elapsed() > PENDING_TIMEOUT => Progress::Failed(EngineError::timeout(
                    format!("scene `{path}` did not finish loading"),
                )),
                _ => Progress::Waiting,
            }
        }
        Pending::Replay {
            kind,
            target_step,
            last_progress,
            ..
        } => {
            // Normal completion happens in Phase 6 (`replay::phase6_settle`). Here we guard
            // against stalled playback or unexpected playback state clearing.
            if !ctx.session().replay.is_playing() {
                return Progress::Done(json!({
                    "kind": kind,
                    "status": "completed",
                    "sim_step": ctx.session().sim_step,
                    "target_step": target_step,
                }));
            }
            if last_progress.elapsed() > PENDING_TIMEOUT {
                crate::replay::cancel_playback(ctx);
                return Progress::Failed(EngineError::timeout(
                    "replay playback made no progress within 30s",
                ));
            }
            Progress::Waiting
        }
    }
}

fn load_failed(path: &str) -> EngineError {
    EngineError::new(
        pure_spec::ErrorCode::NotFound,
        format!("asset `{path}` failed to load"),
    )
    .with_hint("check the path with `asset.files` and read the loader's message in `log.errors`")
    .with_details(json!({ "kind": "asset", "value": path }))
}

/// Send a response. Notifications and host-internal work (`id: None`) get none: they only
/// land in the log when something went wrong.
fn reply(ctx: &mut EngineCtx, id: Option<RequestId>, result: Result<Value, EngineError>) {
    if id.is_none() {
        if let Err(err) = &result {
            ctx.log(
                crate::log_buffer::LogLevel::Warn,
                format!("pending operation failed: {err}"),
            );
        }
        return;
    }
    let line = match &result {
        Ok(value) => Response::success(id, value.clone()),
        Err(err) => {
            let code = err.code.json_rpc();
            let label = format!("{:?}", err.code).to_ascii_lowercase();
            Response::error(
                id,
                code,
                format!("{label}: {}", err.message),
                Some(err.to_value()),
            )
        }
    }
    .to_line();
    if let Some(out) = ctx.session().rpc_out.clone()
        && let Err(io) = out.send_line(&line)
    {
        bevy::log::error!("rpc: cannot write response: {io}");
    }
}
