//! `EngineCtx`: the one context every capability handler receives.
//!
//! It is a small `Copy` struct of raw pointers to the three mutable things an engine frame
//! owns — the Bevy [`World`], the engine [`Session`] and the [`ScriptHub`] — plus safe
//! accessors. Handlers always get a *fresh copy*, so there is never more than one live
//! `&mut EngineCtx` per stack frame and the borrow checker enforces that a borrow of the
//! world (or the session) is dropped before any nested engine call.
//!
//! ```text
//! engine_stage(world)                 // exclusive system, main thread
//!   take Session + ScriptHub out of the world
//!   ctx = EngineCtx::new(world, session, hub)
//!   bridge::activate(&mut ctx)        // script callbacks reach `ctx` through the bridge
//!   rpc requests → ctx.call(..)
//!   hub.emit_init / hub.emit(..)      // scripts call back via bridge::call
//!   put Session + ScriptHub back
//! ```

// `unsafe` is confined to this module's raw-pointer accessors; each block states its invariant.
#![allow(unsafe_code)]

use std::{
    io::Write,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

use bevy::{asset::AssetServer, ecs::world::World};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, Registry};

use crate::{
    log_buffer::{LogBuffer, LogLevel},
    project::{LoadedProject, Permissions},
    script::{ScriptError, ScriptFailure, ScriptHub},
};

/// The registry type used everywhere in the engine.
pub type CapabilityRegistry = Registry<EngineCtx>;

/// Who is calling. Scripts run under a restricted origin: capabilities tagged with a
/// permission must be granted in `project.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Origin {
    /// Engine internals (startup, frame dispatch).
    Host,
    /// A JSON-RPC / MCP client. Trusted: the operator drives the app.
    Rpc,
    /// A one-shot `pure call` / `pure eval`.
    Cli,
    /// A script callback.
    Script { language: String, script: String },
}

impl Origin {
    pub fn is_script(&self) -> bool {
        matches!(self, Self::Script { .. })
    }

    pub fn script(language: &str, script: &str) -> Self {
        Self::Script {
            language: language.to_string(),
            script: script.to_string(),
        }
    }

    /// Short label for logs and stats.
    pub fn label(&self) -> String {
        match self {
            Self::Host => "host".into(),
            Self::Rpc => "rpc".into(),
            Self::Cli => "cli".into(),
            Self::Script { language, .. } => format!("script:{language}"),
        }
    }
}

/// Cross-frame requests from capabilities: handled by the frame loop between frames.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Actions {
    /// Exit with this code at the end of the frame.
    pub quit: Option<i32>,
    /// Pause (`Some(true)`) or resume (`Some(false)`) game time.
    pub paused: Option<bool>,
    /// Advance this many frames while paused (deterministic stepping).
    pub steps: u32,
    /// Reload all scripts.
    pub reload: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallStats {
    pub calls: u64,
    pub errors: u64,
    /// Calls per origin label.
    pub by_origin: std::collections::BTreeMap<String, u64>,
    /// Calls per capability.
    pub by_capability: std::collections::BTreeMap<String, u64>,
    pub pending_wait_ms_total: u64,
    pub pending_by_capability: std::collections::BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<LastError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastError {
    pub capability: String,
    pub code: String,
    pub message: String,
    pub frame: u64,
}

/// Write end of the JSON-RPC stdio channel. Logs never go through here.
pub struct RpcOut(Mutex<Box<dyn Write + Send>>);

impl std::fmt::Debug for RpcOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RpcOut")
    }
}

impl RpcOut {
    pub fn new(writer: Box<dyn Write + Send>) -> Self {
        Self(Mutex::new(writer))
    }

    /// Write one protocol line and flush.
    pub fn send_line(&self, line: &str) -> Result<(), std::io::Error> {
        let mut writer = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("rpc writer poisoned"))?;
        writer.write_all(line.as_bytes())?;
        writer.flush()
    }
}

/// One ordered item read from a JSON-RPC stream.
#[derive(Debug)]
pub enum RpcInput {
    Request(pure_spec::rpc::Request),
    ProtocolError(pure_spec::rpc::Response),
}

#[derive(Debug)]
enum RpcReceiver {
    Requests(mpsc::Receiver<pure_spec::rpc::Request>),
    Ordered(mpsc::Receiver<RpcInput>),
}

/// Read end of the JSON-RPC stdin channel (filled by a reader thread).
#[derive(Debug)]
pub struct RpcIn(Mutex<RpcReceiver>);

impl RpcIn {
    pub fn new(receiver: mpsc::Receiver<pure_spec::rpc::Request>) -> Self {
        Self(Mutex::new(RpcReceiver::Requests(receiver)))
    }

    /// Include parse errors in the same queue as valid requests.
    pub fn new_ordered(receiver: mpsc::Receiver<RpcInput>) -> Self {
        Self(Mutex::new(RpcReceiver::Ordered(receiver)))
    }

    /// Drain everything that arrived since the last call.
    pub fn drain(&self) -> (Vec<pure_spec::rpc::Request>, bool) {
        let (items, closed) = self.drain_ordered();
        (
            items
                .into_iter()
                .filter_map(|item| match item {
                    RpcInput::Request(request) => Some(request),
                    RpcInput::ProtocolError(_) => None,
                })
                .collect(),
            closed,
        )
    }

    pub(crate) fn drain_ordered(&self) -> (Vec<RpcInput>, bool) {
        let Ok(receiver) = self.0.lock() else {
            return (Vec::new(), true);
        };
        let mut requests = Vec::new();
        loop {
            let next = match &*receiver {
                RpcReceiver::Requests(r) => r.try_recv().map(RpcInput::Request),
                RpcReceiver::Ordered(r) => r.try_recv(),
            };
            match next {
                Ok(request) => requests.push(request),
                Err(mpsc::TryRecvError::Empty) => return (requests, false),
                Err(mpsc::TryRecvError::Disconnected) => return (requests, true),
            }
        }
    }
}

/// Engine state that is not Bevy world data: RPC channels, logs, counters, pending actions.
/// It is a normal `Send + Sync` Bevy resource; the frame loop takes it out while `EngineCtx`
/// exists so nothing else can touch it concurrently.
#[derive(bevy::ecs::resource::Resource)]
pub struct Session {
    pub registry: Arc<CapabilityRegistry>,
    pub origin: Origin,
    pub permissions: Permissions,
    pub limits: crate::project::Limits,
    /// `true` while a script VM is executing (script callbacks cannot re-enter `script.*`).
    pub vm_busy: bool,
    pub actions: Actions,
    pub log: LogBuffer,
    pub stats: CallStats,
    pub started: Instant,
    pub frame: u64,
    pub session_id: String,
    /// Monotonic sequence for async operation ids.
    pub op_seq: u64,
    /// True when the current Pending came from a script call (terminal sends
    /// `operation_completed`); RPC/CLI frontends get the terminal response only.
    pub pending_notify: bool,
    pub world_rev: u64,
    pub(crate) pending_world_rev_bump: bool,
    pub sim_step: u64,
    /// Number of frames on which script update was dispatched.
    pub update_frames: u64,
    pub paused: bool,
    /// Set by the frame loop on a frame that advances a paused app by one step.
    pub stepping: bool,
    /// Wall-clock frames per second (exponential moving average); `0.0` until measured.
    pub fps: f64,
    /// Game-time delta of the last frame, in seconds.
    pub last_dt: f64,
    pub(crate) last_frame_at: Option<Instant>,
    pub headless: bool,
    pub project: Option<LoadedProject>,
    pub rpc_in: Option<RpcIn>,
    pub rpc_out: Option<Arc<RpcOut>>,
    /// Requests taken off the wire but not answered yet (processed in order).
    pub inbox: std::collections::VecDeque<pure_spec::rpc::Request>,
    pub(crate) wire_inbox: std::collections::VecDeque<RpcInput>,
    /// The request being served right now, so capabilities can attach pending work to it.
    pub current_request: Option<pure_spec::rpc::RequestId>,
    /// Work that needs more frames before it can be answered (screenshots, stepping, loads).
    pub pending: Option<crate::rpc::Pending>,
    /// Origin given to requests arriving over RPC / the one-shot queue.
    pub default_origin: Origin,
    pub mode: crate::engine::Mode,
    pub width: u32,
    pub height: u32,
    pub frame_limit: Option<u64>,
    pub fixed_dt: Option<f64>,
    pub exit_screenshot: Option<std::path::PathBuf>,
    pub exit_screenshot_done: bool,
    pub exit_screenshot_error: Option<EngineError>,
    /// Set to `true` when a capability handler panicked and was caught by the registry.
    pub world_tainted: bool,
    pub asset_root: std::path::PathBuf,
    /// Runtime A/B experiment state, fail-closed access scopes, exposures and causal trace.
    pub experiments: crate::experiments::ExperimentRuntime,
    /// Bounded content-addressed memory checkpoint ring (ADR-0009).
    pub checkpoints: crate::state_manager::CheckpointRing,
    /// Deterministic replay, flight recorder, seek, and divergence controller (ADR-0009).
    pub replay: crate::replay::ReplayController,
    /// Continuous invariant guards and per-frame event observation (ADR-0010).
    pub verifier: crate::verify::VerifyState,
    /// True while Phase 4 (`script_update`) is running so script-injected edge inputs can
    /// be double-buffered into next-frame Phase 1 without being dropped by Bevy PreUpdate (`E-07`).
    pub(crate) in_phase4_update: bool,
    /// Script-injected input actions buffered during Phase 4 (and scheduled macros from `input.tap`/`sequence`).
    pub(crate) scheduled_inputs: Vec<crate::caps::input::ScheduledInput>,
    /// Script errors, folded by (script, event, message).
    errors: Vec<ScriptError>,
    max_errors: usize,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("frame", &self.frame)
            .field("paused", &self.paused)
            .finish()
    }
}

impl Session {
    pub fn new(registry: Arc<CapabilityRegistry>) -> Self {
        Self {
            registry,
            origin: Origin::Host,
            permissions: Permissions::default(),
            limits: crate::project::Limits::default(),
            vm_busy: false,
            actions: Actions::default(),
            log: LogBuffer::new(crate::log_buffer::DEFAULT_CAPACITY),
            stats: CallStats::default(),
            started: Instant::now(),
            frame: 0,
            session_id: format!("s-{}", std::process::id()),
            op_seq: 0,
            pending_notify: false,
            world_rev: 0,
            pending_world_rev_bump: false,
            sim_step: 0,
            update_frames: 0,
            paused: false,
            stepping: false,
            fps: 0.0,
            last_dt: 0.0,
            last_frame_at: None,
            headless: false,
            project: None,
            rpc_in: None,
            rpc_out: None,
            inbox: std::collections::VecDeque::new(),
            wire_inbox: std::collections::VecDeque::new(),
            current_request: None,
            pending: None,
            default_origin: Origin::Cli,
            mode: crate::engine::Mode::NoRender,
            width: 1280,
            height: 720,
            frame_limit: None,
            fixed_dt: None,
            exit_screenshot: None,
            exit_screenshot_done: false,
            exit_screenshot_error: None,
            world_tainted: false,
            asset_root: std::path::PathBuf::from("assets"),
            experiments: crate::experiments::ExperimentRuntime::new(),
            checkpoints: crate::state_manager::CheckpointRing::default(),
            replay: crate::replay::ReplayController::default(),
            verifier: crate::verify::VerifyState::default(),
            in_phase4_update: false,
            scheduled_inputs: Vec::new(),
            errors: Vec::new(),
            max_errors: 50,
        }
    }

    /// Attach multi-frame work to the request being served.
    pub fn set_pending(&mut self, pending: crate::rpc::Pending) {
        self.pending_notify = self.origin.is_script();
        self.pending = Some(pending);
    }

    /// Next async operation id (`op-<session_id>-<seq>`), per protocols §6.
    pub fn next_op_id(&mut self) -> String {
        self.op_seq += 1;
        format!("op-{}-{}", self.session_id, self.op_seq)
    }

    /// Is something keeping the loop alive (a pending call, an unanswered request, a
    /// requested exit screenshot that has not been taken)?
    pub fn busy(&self) -> bool {
        // Note: an unsettled exit screenshot alone does not make the session "busy"
        // for the purpose of *starting* it; limit_reached tracks settlement separately.
        self.pending.is_some() || !self.inbox.is_empty() || !self.wire_inbox.is_empty()
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Record or fold a script failure.
    pub fn report_script_error(&mut self, error: ScriptError) {
        if let Some(existing) = self.errors.iter_mut().find(|e| {
            e.script == error.script && e.event == error.event && e.message == error.message
        }) {
            existing.count += 1;
            existing.frame = error.frame;
            return;
        }
        if self.errors.len() >= self.max_errors.max(1) {
            self.errors.remove(0);
        }
        self.errors.push(error);
    }

    pub fn script_errors(&self) -> &[ScriptError] {
        &self.errors
    }

    pub fn clear_script_errors(&mut self) -> usize {
        let count = self.errors.len();
        self.errors.clear();
        count
    }

    /// Clear errors belonging to `script_ids` that occurred strictly before `before_frame`.
    /// Errors raised during the reload itself (`frame >= before_frame`) are preserved.
    pub fn clear_script_errors_before(&mut self, script_ids: &[String], before_frame: u64) {
        self.errors
            .retain(|e| !(e.frame < before_frame && script_ids.iter().any(|id| id == &e.script)));
    }

    pub fn set_max_script_errors(&mut self, max: usize) {
        self.max_errors = max.max(1);
    }

    pub fn rpc_notify(&self, method: &str, params: Value) {
        if let Some(out) = &self.rpc_out {
            let note = pure_spec::rpc::Notification::new(method, params);
            if let Err(err) = out.send_line(&note.to_line()) {
                bevy::log::warn!("rpc notify failed: {err}");
            }
        }
    }
}

/// The capability context. `Copy` by design — see the module docs.
#[derive(Clone, Copy, Debug)]
pub struct EngineCtx {
    world: *mut World,
    session: *mut Session,
    hub: *mut ScriptHub,
}

impl EngineCtx {
    /// Capture the three frame-owned objects. The value must not outlive them.
    pub(crate) fn new(world: &mut World, session: &mut Session, hub: &mut ScriptHub) -> Self {
        Self {
            world: std::ptr::from_mut(world),
            session: std::ptr::from_mut(session),
            hub: std::ptr::from_mut(hub),
        }
    }

    /// Extract world/session pointers for publishing a hub-less callback view.
    pub(crate) fn script_view_ptrs(&self) -> (*mut World, *mut Session) {
        (self.world, self.session)
    }

    /// Construct a callback-scoped context without `ScriptHub` access.
    ///
    /// # Safety
    /// `world` and `session` must remain valid and uniquely accessed for the lifetime
    /// of the returned context.
    pub(crate) unsafe fn from_script_view(world: *mut World, session: *mut Session) -> Self {
        Self {
            world,
            session,
            hub: std::ptr::null_mut(),
        }
    }

    pub fn world(&mut self) -> &mut World {
        // SAFETY: `world` comes from a `&mut World` that outlives this value.
        unsafe { &mut *self.world }
    }

    pub fn session(&mut self) -> &mut Session {
        // SAFETY: `session` comes from a `&mut Session` that outlives this value.
        unsafe { &mut *self.session }
    }

    /// The script hub, unless a VM is executing right now (or this is a hub-less view).
    pub fn hub(&mut self) -> Result<&mut ScriptHub, EngineError> {
        if self.hub.is_null() || self.session().vm_busy {
            return Err(EngineError::invalid_state(
                "the script runtime is busy: `script.*` capabilities cannot be used from inside a script callback",
            ));
        }
        // SAFETY: `hub` is non-null, came from a `&mut ScriptHub` that outlives this value,
        // and `vm_busy` is false.
        Ok(unsafe { &mut *self.hub })
    }

    /// Run `f` with the VM marked busy. Script callbacks may call other capabilities
    /// through the bridge during `f`.
    pub fn with_vm<R>(
        &mut self,
        f: impl FnOnce(&mut EngineCtx, &mut ScriptHub) -> Result<R, EngineError>,
    ) -> Result<R, EngineError> {
        struct VmBusyGuard {
            session: *mut Session,
        }
        impl Drop for VmBusyGuard {
            fn drop(&mut self) {
                // SAFETY: `session` outlives `with_vm`.
                unsafe { (*self.session).vm_busy = false };
            }
        }
        self.hub()?;
        self.session().vm_busy = true;
        let _guard = VmBusyGuard {
            session: self.session,
        };
        // SAFETY: same non-null pointer `hub()` just validated; no other borrow is live.
        let hub = unsafe { &mut *self.hub };
        let mut inner = *self;
        f(&mut inner, hub)
    }

    /// Run `f` with the VM marked busy, like [`Self::with_vm`] but for infallible work.
    pub fn in_vm<R>(
        &mut self,
        f: impl FnOnce(&mut EngineCtx, &mut ScriptHub) -> R,
    ) -> Result<R, EngineError> {
        self.with_vm(|ctx, hub| Ok(f(ctx, hub)))
    }

    pub fn registry(&mut self) -> Arc<CapabilityRegistry> {
        self.session().registry.clone()
    }

    pub fn asset_server(&mut self) -> &AssetServer {
        self.world().resource::<AssetServer>()
    }

    /// Call a capability under the *current* origin.
    pub fn call(&mut self, name: &str, params: Value) -> Result<Value, EngineError> {
        let origin = self.session().origin.clone();
        self.call_as(origin, name, params)
    }

    /// Call a capability as `origin`. Permission checks apply to scripts.
    pub fn call_as(
        &mut self,
        origin: Origin,
        name: &str,
        params: Value,
    ) -> Result<Value, EngineError> {
        let resolved_spec = {
            let session = self.session();
            session.registry.resolve(name)?.spec().clone()
        };
        let (registry, allowed) = {
            let session = self.session();
            let allowed = if !origin.is_script() {
                true
            } else if resolved_spec.control_plane_only {
                false
            } else {
                resolved_spec.permission.as_ref().is_none_or(|tag| {
                    let sid = match &origin {
                        Origin::Script { script, .. } => script.as_str(),
                        _ => "",
                    };
                    session.permissions.grants_for(sid, tag)
                })
            };
            (session.registry.clone(), allowed)
        };
        // Central `requires` gate: after permission, before the handler.
        if allowed && let Some(req) = &resolved_spec.requires {
            let missing = self.requires_missing(req);
            if !missing.is_empty() {
                let err = EngineError::unsupported(format!(
                    "capability `{name}` requires {missing:?}, unavailable in this mode"
                ))
                .with_details(json!({
                    "missing": missing,
                    "suggested_modes": ["headless", "windowed"],
                }));
                self.record(name, &Err(err.clone()));
                return Err(err);
            }
        }
        if !allowed {
            let err = if resolved_spec.control_plane_only {
                EngineError::permission_denied(
                    "",
                    format!("capability `{name}` is control-plane only and cannot be called from scripts"),
                )
                .with_hint("call it from the CLI, RPC or MCP instead")
            } else {
                let tag = resolved_spec.permission.clone().unwrap_or_default();
                EngineError::permission_denied(
                    &tag,
                    format!(
                        "capability `{name}` requires permission `{tag}`, which this script does not have"
                    ),
                )
            };
            self.record(name, &Err(err.clone()));
            return Err(err);
        }
        if let Err(err) = crate::replay::before_capability_call(self, &origin, name) {
            self.record(name, &Err(err.clone()));
            return Err(err);
        }
        let replay_origin = origin.clone();
        let replay_params = if self.session().replay.is_capturing() {
            Some(params.clone())
        } else {
            None
        };
        struct OriginGuard {
            session: *mut Session,
            previous: Option<Origin>,
        }
        impl Drop for OriginGuard {
            fn drop(&mut self) {
                if let Some(prev) = self.previous.take() {
                    // SAFETY: `session` outlives `call_as`.
                    unsafe { (*self.session).origin = prev };
                }
            }
        }
        let previous = std::mem::replace(&mut self.session().origin, origin);
        let _origin_guard = OriginGuard {
            session: self.session,
            previous: Some(previous),
        };
        // A fresh copy for the handler: no reference to *this* EngineCtx stays alive.
        let mut inner = *self;
        let result = registry.call(&mut inner, name, params);
        drop(_origin_guard);
        if let Err(err) = &result
            && err.code == pure_spec::ErrorCode::Internal
            && err.message.contains(" panicked: ")
        {
            self.session().world_tainted = true;
        }
        if let Ok(val) = &result
            && let Some(captured_params) = &replay_params
        {
            crate::replay::on_capability_succeeded(
                self,
                &replay_origin,
                name,
                captured_params,
                val,
            );
        }
        self.record(name, &result);
        result
    }

    /// Unmet `requires` values (window/render/assets/audio) by resource existence.
    fn requires_missing(&mut self, req: &str) -> Vec<&'static str> {
        req.split(',')
            .filter_map(|raw| {
                let value = raw.trim();
                let missing = match value {
                    "window" => {
                        use bevy::ecs::query::With;
                        use bevy::window::{PrimaryWindow, Window};
                        let has = {
                            let world = self.world();
                            let mut q = world.query_filtered::<&Window, With<PrimaryWindow>>();
                            q.iter(world).next().is_some()
                        };
                        !has
                    }
                    "render" => self.session().mode == crate::engine::Mode::NoRender,
                    "assets" => self
                        .world()
                        .get_resource::<bevy::asset::AssetServer>()
                        .is_none(),
                    "audio" => !self.session().mode.renders(),
                    _ => false,
                };
                missing.then_some(match value {
                    "window" => "window",
                    "render" => "render",
                    "assets" => "assets",
                    _ => "audio",
                })
            })
            .collect()
    }

    fn record(&mut self, name: &str, result: &Result<Value, EngineError>) {
        let frame = self.frame();
        let origin = self.session().origin.label();
        let stats = &mut self.session().stats;
        stats.calls += 1;
        *stats.by_origin.entry(origin).or_default() += 1;
        *stats.by_capability.entry(name.to_string()).or_default() += 1;
        if let Err(err) = result {
            stats.errors += 1;
            stats.last_error = Some(LastError {
                capability: name.to_string(),
                code: format!("{:?}", err.code),
                message: err.message.clone(),
                frame,
            });
        }
    }

    pub fn frame(&mut self) -> u64 {
        self.session().frame
    }

    /// Write to the structured log (also mirrored to the terminal by Bevy's logger).
    pub fn log(&mut self, level: LogLevel, message: impl std::fmt::Display) {
        let text = message.to_string();
        match level {
            LogLevel::Trace => bevy::log::trace!(target: "pureengine", "{text}"),
            LogLevel::Debug => bevy::log::debug!(target: "pureengine", "{text}"),
            LogLevel::Info => bevy::log::info!(target: "pureengine", "{text}"),
            LogLevel::Warn => bevy::log::warn!(target: "pureengine", "{text}"),
            LogLevel::Error => bevy::log::error!(target: "pureengine", "{text}"),
        }
    }

    /// Record a script failure (folded) and log it once per distinct message.
    pub fn report_script_failure(
        &mut self,
        script: &str,
        language: crate::project::Language,
        failure: &ScriptFailure,
    ) {
        let frame = self.frame();
        let error = ScriptError {
            script: script.to_string(),
            language,
            event: failure.event.clone(),
            message: failure.message.clone(),
            line: failure.line,
            column: failure.column,
            source_line: failure.source_line.clone(),
            frame,
            count: 1,
        };
        let is_new = self.session().script_errors().iter().all(|e| {
            !(e.script == error.script && e.event == error.event && e.message == error.message)
        });
        self.session().report_script_error(error);
        if is_new {
            let lang = language.as_str();
            let count = self
                .session()
                .script_errors()
                .iter()
                .find(|e| {
                    e.script == script && e.event == failure.event && e.message == failure.message
                })
                .map(|e| e.count)
                .unwrap_or(1);
            bevy::log::error!(
                target: "script",
                origin = format!("{lang}:{script}"),
                "[{lang}] {script} in `{}` (x{count}): {}",
                failure.event,
                failure.message
            );
        }
    }
}

/// Wrap an error with the capability name, for display.
pub fn describe(err: &EngineError, name: &str) -> Value {
    json!({ "capability": name, "error": err.to_value() })
}
