//! The re-entrancy bridge: how a script callback reaches the engine.
//!
//! VM callbacks come from C (Lua / QuickJS) and cannot carry a Rust context pointer
//! through their signatures, so the frame loop publishes the active [`EngineCtx`] on the
//! main thread for the duration of a frame. Hosts call [`call`] (or [`with_active`]) from
//! inside a callback.
//!
//! Soundness contract (the only `unsafe` in the engine beyond raw-pointer accessors):
//! * `activate` is called exactly once per frame on the thread that owns the `EngineCtx`,
//!   and the guard is dropped before the `EngineCtx` itself.
//! * While a guard is alive, no reference derived from the *original* `EngineCtx` is used
//!   concurrently with a `with_active` borrow. Engine code only holds borrows of *copies*
//!   of the context (see [`crate::ctx`]), and `EngineCtx` is never written after
//!   construction.
//! * Borrowed pointees (`World`, `Session`) follow stack discipline: a frame never touches
//!   a borrow it held across a nested call. `EngineCtx` accessors take `&mut self`, so the
//!   borrow checker enforces this for any single binding.

// `unsafe` is confined to this module's raw-pointer accessors; each block states its invariant.
#![allow(unsafe_code)]

use std::cell::Cell;

use pure_spec::{EngineError, Value};

use crate::ctx::{EngineCtx, Origin};

thread_local! {
    static ACTIVE: Cell<*mut EngineCtx> = const { Cell::new(std::ptr::null_mut()) };
}

/// Publishes `ctx` for the current thread until dropped.
#[must_use = "dropping the guard immediately unpublishes the context"]
pub struct ActiveGuard {
    previous: *mut EngineCtx,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.with(|cell| cell.set(self.previous));
    }
}

/// Make `ctx` reachable from script callbacks until the returned guard is dropped.
pub fn activate(ctx: &mut EngineCtx) -> ActiveGuard {
    let previous = ACTIVE.with(|cell| cell.replace(std::ptr::from_mut(ctx)));
    ActiveGuard { previous }
}

/// True while a frame is running on this thread.
pub fn is_active() -> bool {
    !ACTIVE.with(Cell::get).is_null()
}

/// Run `f` with the active context, or fail with `INVALID_STATE` outside a frame.
pub fn with_active<R>(f: impl FnOnce(&mut EngineCtx) -> R) -> Result<R, EngineError> {
    let pointer = ACTIVE.with(Cell::get);
    if pointer.is_null() {
        return Err(EngineError::invalid_state(
            "no engine frame is running on this thread; capabilities can only be called from a script callback",
        ));
    }
    // SAFETY: `pointer` was created from a `&mut EngineCtx` by `activate` and the guard that
    // will unpublish it is still alive, so the pointee outlives this call. The context is
    // never written after construction and no other borrow of this `EngineCtx` value is
    // in use while a script callback runs.
    Ok(f(unsafe { &mut *pointer }))
}

/// Call a capability as the current script.
pub fn call(name: &str, params: Value) -> Result<Value, EngineError> {
    with_active(|ctx| ctx.call(name, params))?
}

/// Call a capability as an explicit origin.
pub fn call_as(origin: Origin, name: &str, params: Value) -> Result<Value, EngineError> {
    with_active(|ctx| ctx.call_as(origin, name, params))?
}

/// `(name, summary)` of every capability, for building language-side proxies.
pub fn catalog() -> Result<Vec<(String, String)>, EngineError> {
    with_active(|ctx| {
        let registry = ctx.registry();
        registry
            .iter()
            .map(|spec| (spec.name.clone(), spec.summary.clone()))
            .collect()
    })
}
