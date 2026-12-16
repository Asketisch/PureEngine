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
        path: PathBuf,
        ascii: bool,
        started: Instant,
        /// Requested by the host for `--screenshot-at-exit` (nothing to send back).
        for_exit: bool,
    },
    /// `app.step`: done once the requested frames have run.
    Step { id: Option<RequestId> },
    /// `asset.load`: waiting for the asset and everything it depends on.
    Load {
        id: Option<RequestId>,
        path: String,
        asset_type: String,
        handle: UntypedHandle,
        started: Instant,
    },
    /// `scene.spawn`: waiting for a glTF / `.scn.ron` scene, then spawning it.
    Scene {
        id: Option<RequestId>,
        path: String,
        handle: Handle<WorldAsset>,
        transform: Option<Value>,
        parent: Option<Entity>,
        started: Instant,
    },
}

impl Pending {
    pub fn id(&self) -> Option<&RequestId> {
        match self {
            Self::Screenshot { id, .. }
            | Self::Step { id }
            | Self::Load { id, .. }
            | Self::Scene { id, .. } => id.as_ref(),
        }
    }

    /// Tell `app.step` / `app.screenshot` / `asset.load` that something is still running.
    pub fn busy_message(&self) -> String {
        let what = match self {
            Self::Screenshot { .. } => "a screenshot",
            Self::Step { .. } => "a step",
            Self::Load { .. } => "an asset load",
            Self::Scene { .. } => "a scene load",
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

    if let Some(pending) = ctx.session().pending.clone() {
        match advance(ctx, &pending) {
            Progress::Done(value) => {
                ctx.session().pending = None;
                reply(ctx, pending.id().cloned(), Ok(value));
            }
            Progress::Failed(err) => {
                ctx.session().pending = None;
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
    let origin = ctx.session().default_origin.clone();
    let result = ctx.call_as(origin, name, params);
    let went_pending = ctx.session().pending.is_some();
    ctx.session().current_request = None;
    if went_pending {
        return Outcome::Pending;
    }
    Outcome::Done(result)
}

fn advance(ctx: &mut EngineCtx, pending: &Pending) -> Progress {
    match pending {
        Pending::Screenshot {
            path,
            ascii,
            started,
            for_exit,
            ..
        } => {
            let capture =
                ctx.world()
                    .get_resource_mut::<PendingCaptures>()
                    .and_then(|mut queue| {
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
            match screenshot::complete(capture.image, path, *ascii) {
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
        Pending::Step { .. } => {
            // Stepping ends when the requested frames have run — or when something resumed
            // the app, which clears the remaining steps.
            if ctx.session().paused && (ctx.session().actions.steps > 0 || ctx.session().stepping) {
                return Progress::Waiting;
            }
            let result = ctx.call_as(Origin::Host, "time.info", Value::Null);
            Progress::Done(result.unwrap_or_else(|err| json!({ "error": err.to_value() })))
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
