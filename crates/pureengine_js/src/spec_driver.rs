//! Built-in Playwright-style out-of-process Spec Runner VM (`pure:test`) powered by QuickJS + `oxc` (ADR-0013).
//!
//! Runs `tests/*.spec.{ts,js}` files without Node.js:
//! - Transpiles TypeScript via `oxc` (reusing `pureengine_js::transpile`).
//! - Provides the virtual `"pure:test"` module (`describe`, `test`/`it`, `.skip`/`.only`,
//!   `beforeEach`, `afterEach`, `expect` with auto-waiting frame matchers, and `game` facade).
//! - Records a bounded Action Timeline with structured Action Deltas for Failure Trace Dossiers.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pure_spec::{EngineError, Value as JsonValue};
use rquickjs::{
    Context, Ctx, Error as JsError, Runtime, Value as JsValue,
    function::{Function, Opt},
    loader::{ImportAttributes, Loader, Resolver},
    module::{Declared, Module},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{js_error_message, js_value_to_json, json_to_js, reset_deadline, transpile};

const MAX_TIMELINE_ENTRIES: usize = 30;

/// One recorded spec action in the per-case bounded timeline (for Failure Trace Dossiers).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecActionEntry {
    pub seq: usize,
    pub action: String,
    pub params: JsonValue,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_summary: Option<String>,
}

/// Result of a single `test(...)` case inside a `.spec.{ts,js}` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecCaseResult {
    pub suite: String,
    pub name: String,
    pub full_name: String,
    /// `"passed"`, `"failed"`, or `"skipped"`.
    pub status: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<SpecActionEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_path: Option<String>,
}

/// Configuration for running one spec file.
#[derive(Debug, Clone)]
pub struct SpecRunConfig {
    /// Optional substring filter matching `full_name`.
    pub filter: Option<String>,
    /// Per-case JS execution timeout in milliseconds (default 30_000).
    pub timeout_ms: u64,
    /// Default `withinFrames` budget for auto-waiting `expect(...)` matchers (default 60).
    pub default_wait_frames: u32,
}

impl Default for SpecRunConfig {
    fn default() -> Self {
        Self {
            filter: None,
            timeout_ms: 30_000,
            default_wait_frames: 60,
        }
    }
}

/// Aggregate result of running one `.spec.{ts,js}` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecRunResult {
    pub file: String,
    pub ok: bool,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub duration_ms: u64,
    pub cases: Vec<SpecCaseResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
}

/// Host bridge implemented by the CLI runner to execute capabilities against an in-process `Engine`.
pub trait SpecHostBridge: 'static {
    /// Execute a capability on the live engine (pumping pending operations to completion).
    fn call(&mut self, method: &str, params: JsonValue) -> Result<JsonValue, EngineError>;
    /// Restore the pre-test clean checkpoint before each case for millisecond-fast isolation.
    fn reset_to_checkpoint(&mut self) -> Result<(), EngineError>;
    /// Capture Failure Trace Dossier on case failure; optionally returns the written trace file path.
    fn on_case_failure(&mut self, case: &SpecCaseResult) -> Option<String>;
}

const PURE_TEST_PRELUDE_JS: &str = r#"
const __suites = [];
const __cases = [];
let __beforeStack = [];
let __afterStack = [];

function __currentSuite() {
  return __suites.join(" > ");
}

export function describe(name, fn) {
  __suites.push(String(name));
  const prevBefore = __beforeStack.slice();
  const prevAfter = __afterStack.slice();
  try {
    fn();
  } finally {
    __suites.pop();
    __beforeStack = prevBefore;
    __afterStack = prevAfter;
  }
}

export function beforeEach(fn) {
  __beforeStack.push(fn);
}

export function afterEach(fn) {
  __afterStack.push(fn);
}

function __registerCase(name, fn, mode) {
  const suite = __currentSuite();
  const fullName = suite ? `${suite} > ${name}` : String(name);
  __cases.push({
    suite,
    name: String(name),
    fullName,
    fn,
    mode,
    beforeEach: __beforeStack.slice(),
    afterEach: __afterStack.slice(),
  });
}

export function test(name, fn) {
  __registerCase(name, fn, "normal");
}
test.skip = function (name, fn) {
  __registerCase(name, fn, "skip");
};
test.only = function (name, fn) {
  __registerCase(name, fn, "only");
};
export const it = test;

function __deepEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!__deepEqual(a[i], b[i])) return false;
    }
    return true;
  }
  if (typeof a === "object") {
    const ka = Object.keys(a);
    const kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (const k of ka) {
      if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
      if (!__deepEqual(a[k], b[k])) return false;
    }
    return true;
  }
  return false;
}

function __subsetMatch(actual, expected) {
  if (expected === null || typeof expected !== "object") {
    return __deepEqual(actual, expected);
  }
  if (actual === null || typeof actual !== "object") return false;
  if (Array.isArray(expected)) {
    if (!Array.isArray(actual) || actual.length < expected.length) return false;
    for (let i = 0; i < expected.length; i++) {
      if (!__subsetMatch(actual[i], expected[i])) return false;
    }
    return true;
  }
  for (const k of Object.keys(expected)) {
    if (!__subsetMatch(actual[k], expected[k])) return false;
  }
  return true;
}

function __normalizeLocator(input) {
  if (input && typeof input === "object" && input.__pureLocator) {
    return Object.assign({}, input.query);
  }
  if (typeof input === "string") {
    if (input.includes(":")) return { key: input };
    return { text: input };
  }
  if (input && typeof input === "object") {
    return Object.assign({}, input);
  }
  throw new Error(`Invalid locator: ${JSON.stringify(input)}`);
}

function __makeLocator(query) {
  const q = Object.assign({}, query);
  return {
    __pureLocator: true,
    query: q,
    nth(index) {
      return __makeLocator(Object.assign({}, q, { nth: index }));
    },
    first() {
      return __makeLocator(Object.assign({}, q, { nth: 0 }));
    },
    all() {
      const res = __pure_host_call("interact.locate", q, false);
      return res.matches || [];
    },
    count() {
      const res = __pure_host_call("interact.locate", q, false);
      return res.count || 0;
    },
    isVisible() {
      const matches = this.all();
      return matches.length > 0 && matches.some((m) => m.visible);
    },
    isActionable() {
      const matches = this.all();
      return matches.length === 1 && Boolean(matches[0].actionable);
    },
    text() {
      const matches = this.all();
      if (matches.length === 0) return null;
      return matches[0].text ?? matches[0].label ?? null;
    },
    click(opts) {
      const params = Object.assign({ locator: q }, opts || {});
      return __pure_host_call("interact.click", params, true);
    },
    hover(opts) {
      const params = Object.assign({ locator: q }, opts || {});
      return __pure_host_call("interact.hover", params, true);
    },
    dragTo(target, opts) {
      const params = Object.assign({ from_locator: q }, opts || {});
      if (Array.isArray(target)) {
        params.to = target;
      } else {
        params.to_locator = __normalizeLocator(target);
      }
      return __pure_host_call("interact.drag", params, true);
    },
  };
}

export const game = {
  __pureGame: true,
  call(capability, params) {
    const mutating = !capability.startsWith("render.")
      && !capability.startsWith("system.")
      && !capability.startsWith("registry.")
      && capability !== "world.get"
      && capability !== "world.query"
      && capability !== "world.observe"
      && capability !== "event.recent"
      && capability !== "audio.history"
      && capability !== "audio.list"
      && capability !== "interact.locate"
      && capability !== "interact.hit_test";
    return __pure_host_call(capability, params || {}, mutating);
  },
  locator(query) {
    return __makeLocator(__normalizeLocator(query));
  },
  step(frames = 1, dt) {
    const params = { frames };
    if (dt !== undefined) params.dt = dt;
    return __pure_host_call("app.step", params, true);
  },
  stepUntil(until, maxFrames = 120, matchMode = "any") {
    return __pure_host_call(
      "app.step_until",
      {
        max_frames: maxFrames,
        until: Array.isArray(until) ? until : [until],
        match_mode: matchMode,
      },
      true,
    );
  },
  click(target, opts) {
    if (Array.isArray(target)) {
      return __pure_host_call(
        "interact.click",
        Object.assign({ screen: target }, opts || {}),
        true,
      );
    }
    const loc = __normalizeLocator(target);
    return __pure_host_call(
      "interact.click",
      Object.assign({ locator: loc }, opts || {}),
      true,
    );
  },
  hover(target, opts) {
    if (Array.isArray(target)) {
      return __pure_host_call(
        "interact.hover",
        Object.assign({ screen: target }, opts || {}),
        true,
      );
    }
    const loc = __normalizeLocator(target);
    return __pure_host_call(
      "interact.hover",
      Object.assign({ locator: loc }, opts || {}),
      true,
    );
  },
  drag(from, to, opts) {
    const params = Object.assign({}, opts || {});
    if (Array.isArray(from)) params.from = from;
    else params.from_locator = __normalizeLocator(from);
    if (Array.isArray(to)) params.to = to;
    else params.to_locator = __normalizeLocator(to);
    return __pure_host_call("interact.drag", params, true);
  },
  tap(key, holdFrames = 2) {
    return __pure_host_call("input.tap", { key, hold_frames: holdFrames }, true);
  },
  typeText(text, framesPerChar = 2) {
    return __pure_host_call(
      "input.type_text",
      { text, frames_per_char: framesPerChar },
      true,
    );
  },
  sequence(steps) {
    return __pure_host_call("input.sequence", { steps }, true);
  },
  hitTest(x, y) {
    return __pure_host_call("interact.hit_test", { screen: [x, y] }, false);
  },
  locate(query) {
    return __pure_host_call("interact.locate", __normalizeLocator(query), false);
  },
  snapshot(opts) {
    return __pure_host_call("render.semantic_snapshot", opts || { format: "json" }, false);
  },
  textView(opts) {
    return __pure_host_call("render.text_view", opts || {}, false);
  },
  diff(opts) {
    return __pure_host_call("render.semantic_diff", opts || {}, false);
  },
  visualLint(minContrast = 3.0) {
    const res = __pure_host_call(
      "render.semantic_snapshot",
      { format: "json", include_lint: true, min_contrast: minContrast },
      false,
    );
    return (res.snapshot && res.snapshot.visual_lint) || [];
  },
  observe(opts) {
    return __pure_host_call("world.observe", opts || {}, false);
  },
  data(key, namespace) {
    if (key === undefined) {
      return __pure_host_call("data.snapshot", namespace ? { namespace } : {}, false);
    }
    const params = namespace ? { key, namespace } : { key };
    const got = __pure_host_call("data.get", params, false);
    return got ? got.value : null;
  },
  setData(key, value) {
    return __pure_host_call("data.set", { key, value }, true);
  },
  events(opts) {
    return __pure_host_call("event.recent", opts || {}, false);
  },
  emit(name, payload) {
    return __pure_host_call("event.emit", { name, payload: payload ?? null }, true);
  },
  audioHistory(opts) {
    return __pure_host_call("audio.history", opts || {}, false);
  },
  audioList() {
    return __pure_host_call("audio.list", {}, false);
  },
  setViewport(width, height) {
    return __pure_host_call("render.set_viewport", { width, height }, true);
  },
  screenshot(opts) {
    return __pure_host_call("app.screenshot", opts || {}, false);
  },
  checkpoint(label) {
    return __pure_host_call("state.checkpoint", label ? { label } : {}, false);
  },
  restore(checkpointOrId) {
    if (typeof checkpointOrId === "string") {
      if (checkpointOrId.endsWith(".json") || checkpointOrId.includes("/")) {
        return __pure_host_call("state.restore", { path: checkpointOrId }, true);
      }
      return __pure_host_call("state.restore", { id: checkpointOrId }, true);
    }
    return __pure_host_call("state.restore", { checkpoint: checkpointOrId }, true);
  },
};

function __pollUntil(withinFrames, checkFn) {
  const budget = Math.max(0, Math.floor(withinFrames ?? __pure_default_wait_frames));
  let last = checkFn();
  if (last.ok) return last;
  for (let i = 0; i < budget; i++) {
    __pure_host_call("app.step", { frames: 1 }, false);
    last = checkFn();
    if (last.ok) return last;
  }
  return last;
}

function __buildExpect(subject, negated) {
  const check = (cond, msg) => {
    const pass = negated ? !cond : cond;
    if (!pass) {
      throw new Error(negated ? `Expected NOT: ${msg}` : msg);
    }
  };

  const api = {
    get not() {
      return __buildExpect(subject, !negated);
    },
    toBe(expected) {
      check(
        Object.is(subject, expected),
        `Expected ${JSON.stringify(subject)} to be ${JSON.stringify(expected)}`,
      );
    },
    toEqual(expected) {
      check(
        __deepEqual(subject, expected),
        `Expected ${JSON.stringify(subject)} to equal ${JSON.stringify(expected)}`,
      );
    },
    toMatchObject(expected) {
      check(
        __subsetMatch(subject, expected),
        `Expected ${JSON.stringify(subject)} to match ${JSON.stringify(expected)}`,
      );
    },
    toBeTruthy() {
      check(Boolean(subject), `Expected ${JSON.stringify(subject)} to be truthy`);
    },
    toBeFalsy() {
      check(!subject, `Expected ${JSON.stringify(subject)} to be falsy`);
    },
    toBeDefined() {
      check(subject !== undefined, `Expected value to be defined`);
    },
    toBeNull() {
      check(subject === null, `Expected ${JSON.stringify(subject)} to be null`);
    },
    toBeGreaterThan(n) {
      check(subject > n, `Expected ${subject} > ${n}`);
    },
    toBeGreaterThanOrEqual(n) {
      check(subject >= n, `Expected ${subject} >= ${n}`);
    },
    toBeLessThan(n) {
      check(subject < n, `Expected ${subject} < ${n}`);
    },
    toBeLessThanOrEqual(n) {
      check(subject <= n, `Expected ${subject} <= ${n}`);
    },
    toHaveLength(n) {
      const len = subject && subject.length;
      check(len === n, `Expected length ${n}, got ${len}`);
    },
    toContain(item) {
      const ok =
        typeof subject === "string"
          ? subject.includes(String(item))
          : Array.isArray(subject) && subject.some((x) => __deepEqual(x, item));
      check(ok, `Expected ${JSON.stringify(subject)} to contain ${JSON.stringify(item)}`);
    },
    // --- Playwright-style auto-waiting locator matchers ---
    toBeVisible(opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const vis = matches.some((m) => m.visible);
        const ok = negated ? !vis : vis;
        return { ok, loc };
      });
      if (!res.ok) {
        throw new Error(
          `Locator ${JSON.stringify(q)} ${negated ? "remained visible" : "did not become visible"} (matches=${JSON.stringify(res.loc.matches || [])})`,
        );
      }
    },
    toBeHidden(opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const hidden = matches.length === 0 || matches.every((m) => !m.visible);
        const ok = negated ? !hidden : hidden;
        return { ok, loc };
      });
      if (!res.ok) {
        throw new Error(
          `Locator ${JSON.stringify(q)} ${negated ? "remained hidden" : "did not become hidden"} (matches=${JSON.stringify(res.loc.matches || [])})`,
        );
      }
    },
    toBeActionable(opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const act = matches.length === 1 && Boolean(matches[0].actionable);
        const ok = negated ? !act : act;
        return { ok, loc };
      });
      if (!res.ok) {
        throw new Error(
          `Locator ${JSON.stringify(q)} ${negated ? "remained actionable" : "did not become actionable"} (matches=${JSON.stringify(res.loc.matches || [])})`,
        );
      }
    },
    toBeInView(opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const inView = matches.some((m) => m.in_viewport);
        const ok = negated ? !inView : inView;
        return { ok, loc };
      });
      if (!res.ok) {
        throw new Error(
          `Locator ${JSON.stringify(q)} ${negated ? "remained in viewport" : "did not enter viewport"} (matches=${JSON.stringify(res.loc.matches || [])})`,
        );
      }
    },
    toHaveText(expected, opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const found = matches.some((m) => m.text === expected || m.label === expected);
        const ok = negated ? !found : found;
        return { ok, loc };
      });
      if (!res.ok) {
        const actual = (res.loc.matches || []).map((m) => m.text ?? m.label);
        throw new Error(
          `Locator ${JSON.stringify(q)} expected text ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
        );
      }
    },
    toContainText(substr, opts) {
      const q = __normalizeLocator(subject);
      const needle = String(substr).toLowerCase();
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const matches = loc.matches || [];
        const found = matches.some((m) => {
          const t = String(m.text ?? m.label ?? "").toLowerCase();
          return t.includes(needle);
        });
        const ok = negated ? !found : found;
        return { ok, loc };
      });
      if (!res.ok) {
        const actual = (res.loc.matches || []).map((m) => m.text ?? m.label);
        throw new Error(
          `Locator ${JSON.stringify(q)} expected text containing ${JSON.stringify(substr)}, got ${JSON.stringify(actual)}`,
        );
      }
    },
    toHaveCount(expectedCount, opts) {
      const q = __normalizeLocator(subject);
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const loc = __pure_host_call("interact.locate", q, false);
        const count = loc.count || 0;
        const ok = negated ? count !== expectedCount : count === expectedCount;
        return { ok, count };
      });
      if (!res.ok) {
        throw new Error(
          `Locator ${JSON.stringify(q)} expected count ${expectedCount}, got ${res.count}`,
        );
      }
    },
    // --- Game-level blind verification matchers ---
    toHaveNoIssues(opts) {
      const strict = Boolean(opts && opts.strict);
      const minContrast = (opts && opts.minContrast) ?? 3.0;
      const snap = __pure_host_call(
        "render.semantic_snapshot",
        { format: "json", include_lint: true, min_contrast: minContrast },
        false,
      );
      const issues = ((snap.snapshot && snap.snapshot.visual_lint) || []).filter(
        (i) => strict || i.severity === "error",
      );
      check(
        issues.length === 0,
        `Expected 0 visual lint issues, got ${issues.length}: ${JSON.stringify(issues)}`,
      );
    },
    toHaveEvent(eventName, payloadMatch, opts) {
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const hist = __pure_host_call("event.recent", { name: eventName, limit: 100 }, false);
        const evs = hist.events || [];
        const matched = evs.some(
          (e) => payloadMatch === undefined || __subsetMatch(e.payload, payloadMatch),
        );
        const ok = negated ? !matched : matched;
        return { ok, evs };
      });
      if (!res.ok) {
        throw new Error(
          `Expected event "${eventName}"${payloadMatch !== undefined ? ` matching ${JSON.stringify(payloadMatch)}` : ""}, saw ${JSON.stringify(res.evs.slice(-5))}`,
        );
      }
    },
    toContainSound(pathSubstr, opts) {
      const needle = String(pathSubstr).toLowerCase();
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const hist = __pure_host_call("audio.history", { limit: 100 }, false);
        const evs = hist.events || [];
        const matched = evs.some(
          (e) =>
            String(e.path || "")
              .toLowerCase()
              .includes(needle) && (opts && (opts.action || opts.kind) ? e.action === (opts.action || opts.kind) : true),
        );
        const ok = negated ? !matched : matched;
        return { ok, evs };
      });
      if (!res.ok) {
        throw new Error(
          `Expected audio cue matching "${pathSubstr}", saw ${JSON.stringify(res.evs.slice(-5))}`,
        );
      }
    },
    toHaveData(key, expected, opts) {
      const res = __pollUntil(opts && opts.withinFrames, () => {
        const got = __pure_host_call("data.get", { key }, false);
        const val = got ? got.value : undefined;
        const matched = __deepEqual(val, expected);
        const ok = negated ? !matched : matched;
        return { ok, val };
      });
      if (!res.ok) {
        throw new Error(
          `Expected data["${key}"] to equal ${JSON.stringify(expected)}, got ${JSON.stringify(res.val)}`,
        );
      }
    },
  };
  return api;
}

export function expect(subject) {
  return __buildExpect(subject, false);
}

globalThis.__pure_get_cases = () =>
  __cases.map((c, idx) => ({
    index: idx,
    suite: c.suite,
    name: c.name,
    fullName: c.fullName,
    mode: c.mode,
  }));

globalThis.__pure_run_case = (index) => {
  const c = __cases[index];
  for (const fn of c.beforeEach) {
    fn(game);
  }
  let err = null;
  try {
    c.fn(game);
  } catch (e) {
    err = e;
  } finally {
    for (let i = c.afterEach.length - 1; i >= 0; i--) {
      try {
        c.afterEach[i](game);
      } catch (afterErr) {
        if (!err) err = afterErr;
      }
    }
  }
  if (err) throw err;
};
"#;

struct SpecResolver {
    sources: Arc<BTreeMap<String, String>>,
}

impl Resolver for SpecResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name == "pure:test" {
            return Ok("pure:test".to_string());
        }
        if self.sources.contains_key(name) {
            return Ok(name.to_string());
        }
        let resolved = crate::resolve_relative_module(&self.sources, base, name);
        if let Some(hit) = resolved {
            return Ok(hit);
        }
        Err(JsError::new_resolving(base, name))
    }
}

struct SpecLoader {
    sources: Arc<BTreeMap<String, String>>,
}

impl Loader for SpecLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        if name == "pure:test" {
            return Module::declare(ctx.clone(), name, PURE_TEST_PRELUDE_JS);
        }
        let Some(body) = self.sources.get(name) else {
            return Err(JsError::new_loading(name));
        };
        Module::declare(ctx.clone(), name, body.as_str())
    }
}

fn map_host_err<'js>(ctx: &Ctx<'js>, err: EngineError) -> JsError {
    let msg = format!("{:?}: {}", err.code, err.message);
    rquickjs::Exception::throw_message(ctx, &msg)
}

fn bind_host_call<'js, B: SpecHostBridge>(
    ctx: &Ctx<'js>,
    bridge_for_call: Rc<RefCell<Option<B>>>,
    timeline_for_call: Rc<RefCell<Vec<SpecActionEntry>>>,
    deadline_for_call: Arc<Mutex<Instant>>,
    timeout_ms: u64,
) -> Result<Function<'js>, JsError> {
    Function::new(
        ctx.clone(),
        move |c: Ctx<'js>,
              method: String,
              params: Opt<JsValue<'js>>,
              record_action: Opt<bool>|
              -> Result<JsValue<'js>, JsError> {
            let json_params = params
                .0
                .as_ref()
                .map(js_value_to_json)
                .transpose()
                .map_err(|e| map_host_err(&c, e))?
                .unwrap_or_else(|| json!({}));
            let track = record_action.0.unwrap_or(false);
            reset_deadline(&deadline_for_call, timeout_ms);
            let mut borrow = bridge_for_call.borrow_mut();
            let Some(host) = borrow.as_mut() else {
                return Err(rquickjs::Exception::throw_message(
                    &c,
                    "spec bridge is unavailable",
                ));
            };
            if track {
                let _ = host.call(
                    "render.semantic_snapshot",
                    json!({ "format": "json", "include_lint": false }),
                );
            }
            let call_res = host.call(&method, json_params.clone());
            if track {
                let delta_summary = if call_res.is_ok() {
                    host.call("render.semantic_diff", json!({}))
                        .ok()
                        .and_then(|v| {
                            v.get("summary")
                                .and_then(JsonValue::as_str)
                                .map(str::to_string)
                        })
                } else {
                    None
                };
                let mut tl = timeline_for_call.borrow_mut();
                let seq = tl.last().map_or(1, |e| e.seq + 1);
                if tl.len() >= MAX_TIMELINE_ENTRIES {
                    tl.remove(0);
                }
                tl.push(SpecActionEntry {
                    seq,
                    action: method.clone(),
                    params: json_params,
                    ok: call_res.is_ok(),
                    error: call_res.as_ref().err().map(|e| e.message.clone()),
                    delta_summary,
                });
            }
            reset_deadline(&deadline_for_call, timeout_ms);
            match call_res {
                Ok(val) => Ok(json_to_js(&c, &val)),
                Err(e) => Err(map_host_err(&c, e)),
            }
        },
    )
}

/// Run a Playwright-style `.spec.{ts,js}` file against `bridge`, returning both the structured
/// results and the bridge instance back to the caller (zero `unsafe`).
pub fn run_spec_file<B: SpecHostBridge>(
    file_id: &str,
    source: &str,
    extra_modules: &BTreeMap<String, String>,
    config: &SpecRunConfig,
    bridge: B,
) -> (SpecRunResult, B) {
    let started = Instant::now();
    let bridge_cell: Rc<RefCell<Option<B>>> = Rc::new(RefCell::new(Some(bridge)));
    let timeline_cell: Rc<RefCell<Vec<SpecActionEntry>>> = Rc::new(RefCell::new(Vec::new()));

    let mut run_result = SpecRunResult {
        file: file_id.to_string(),
        ok: true,
        passed: 0,
        failed: 0,
        skipped: 0,
        duration_ms: 0,
        cases: Vec::new(),
        load_error: None,
    };

    let js_source = match transpile(source, file_id) {
        Ok(s) => s,
        Err(e) => {
            run_result.ok = false;
            run_result.load_error = Some(e.message);
            run_result.duration_ms = started.elapsed().as_millis() as u64;
            let b = bridge_cell.borrow_mut().take().expect("bridge");
            return (run_result, b);
        }
    };

    let mut sources = BTreeMap::new();
    for (spec, text) in extra_modules {
        let is_ts = spec.ends_with(".ts") || spec.ends_with(".mts") || spec.ends_with(".cts");
        let body = if is_ts {
            match transpile(text, spec) {
                Ok(s) => s,
                Err(e) => {
                    run_result.ok = false;
                    run_result.load_error = Some(format!("transpile `{spec}`: {}", e.message));
                    run_result.duration_ms = started.elapsed().as_millis() as u64;
                    let b = bridge_cell.borrow_mut().take().expect("bridge");
                    return (run_result, b);
                }
            }
        } else {
            text.clone()
        };
        sources.insert(spec.clone(), body);
    }
    sources.insert(file_id.to_string(), js_source.clone());

    let runtime = match Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            run_result.ok = false;
            run_result.load_error = Some(format!("cannot create spec JS runtime: {e}"));
            let b = bridge_cell.borrow_mut().take().expect("bridge");
            return (run_result, b);
        }
    };
    runtime.set_memory_limit(128 * 1024 * 1024);
    runtime.set_max_stack_size(2 * 1024 * 1024);

    let deadline = Arc::new(Mutex::new(
        Instant::now() + Duration::from_millis(config.timeout_ms.max(1000)),
    ));
    let interrupt_deadline = deadline.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        interrupt_deadline
            .lock()
            .map_or(true, |d| Instant::now() > *d)
    })));

    let shared_sources = Arc::new(sources);
    runtime.set_loader(
        SpecResolver {
            sources: shared_sources.clone(),
        },
        SpecLoader {
            sources: shared_sources,
        },
    );

    let context = match Context::full(&runtime) {
        Ok(c) => c,
        Err(e) => {
            run_result.ok = false;
            run_result.load_error = Some(format!("cannot create spec JS context: {e}"));
            let b = bridge_cell.borrow_mut().take().expect("bridge");
            return (run_result, b);
        }
    };

    let default_wait = config.default_wait_frames;
    let timeout_ms = config.timeout_ms.max(1000);

    let eval_err: Option<String> = context.with(|ctx| {
        let globals = ctx.globals();
        if let Err(e) = globals.set("__pure_default_wait_frames", default_wait) {
            return Some(format!("init wait frames: {e}"));
        }
        let host_call = match bind_host_call(
            &ctx,
            bridge_cell.clone(),
            timeline_cell.clone(),
            deadline.clone(),
            timeout_ms,
        ) {
            Ok(f) => f,
            Err(e) => return Some(format!("init host call: {e}")),
        };
        if let Err(e) = globals.set("__pure_host_call", host_call) {
            return Some(format!("bind host call: {e}"));
        }

        // Evaluate the spec module (registers describe/test cases).
        reset_deadline(&deadline, timeout_ms);
        match Module::evaluate(ctx.clone(), file_id, js_source.as_str()) {
            Ok(promise) => match promise.finish::<()>() {
                Ok(()) | Err(JsError::WouldBlock) => None,
                Err(e) => Some(js_error_message(&ctx, &e)),
            },
            Err(e) => Some(js_error_message(&ctx, &e)),
        }
    });

    if let Some(err) = eval_err {
        run_result.ok = false;
        run_result.load_error = Some(err);
        run_result.duration_ms = started.elapsed().as_millis() as u64;
        let b = bridge_cell.borrow_mut().take().expect("bridge");
        return (run_result, b);
    }

    // Collect registered cases from JS.
    #[derive(Deserialize)]
    struct JsCaseMeta {
        index: usize,
        suite: String,
        name: String,
        #[serde(rename = "fullName")]
        full_name: String,
        mode: String,
    }

    let metas: Vec<JsCaseMeta> = context.with(|ctx| {
        let getter: Function = match ctx.globals().get("__pure_get_cases") {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        let val: JsValue = match getter.call(()) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        js_value_to_json(&val)
            .ok()
            .and_then(|j| serde_json::from_value(j).ok())
            .unwrap_or_default()
    });

    let has_only = metas.iter().any(|m| m.mode == "only");
    let filter_lc = config.filter.as_deref().map(str::to_ascii_lowercase);

    for meta in metas {
        let case_start = Instant::now();
        let filtered_out = filter_lc
            .as_ref()
            .is_some_and(|f| !meta.full_name.to_ascii_lowercase().contains(f));
        if meta.mode == "skip" || (has_only && meta.mode != "only") || filtered_out {
            run_result.skipped += 1;
            run_result.cases.push(SpecCaseResult {
                suite: meta.suite,
                name: meta.name,
                full_name: meta.full_name,
                status: "skipped".to_string(),
                duration_ms: 0,
                error: None,
                timeline: Vec::new(),
                trace_path: None,
            });
            continue;
        }

        // Reset engine to clean checkpoint before each test case.
        timeline_cell.borrow_mut().clear();
        let reset_err = {
            let mut borrow = bridge_cell.borrow_mut();
            borrow
                .as_mut()
                .expect("bridge")
                .reset_to_checkpoint()
                .err()
                .map(|e| format!("checkpoint reset failed: {}", e.message))
        };

        let case_err = if let Some(re) = reset_err {
            Some(re)
        } else {
            context.with(|ctx| {
                reset_deadline(&deadline, timeout_ms);
                let runner: Function = match ctx.globals().get("__pure_run_case") {
                    Ok(f) => f,
                    Err(e) => return Some(format!("missing __pure_run_case: {e}")),
                };
                match runner.call::<(usize,), JsValue>((meta.index,)) {
                    Ok(_) => None,
                    Err(e) => Some(js_error_message(&ctx, &e)),
                }
            })
        };

        let duration_ms = case_start.elapsed().as_millis() as u64;
        let timeline = timeline_cell.borrow().clone();
        if let Some(err) = case_err {
            run_result.failed += 1;
            run_result.ok = false;
            let mut case_res = SpecCaseResult {
                suite: meta.suite,
                name: meta.name,
                full_name: meta.full_name,
                status: "failed".to_string(),
                duration_ms,
                error: Some(err),
                timeline,
                trace_path: None,
            };
            let trace_path = bridge_cell
                .borrow_mut()
                .as_mut()
                .expect("bridge")
                .on_case_failure(&case_res);
            case_res.trace_path = trace_path;
            run_result.cases.push(case_res);
        } else {
            run_result.passed += 1;
            run_result.cases.push(SpecCaseResult {
                suite: meta.suite,
                name: meta.name,
                full_name: meta.full_name,
                status: "passed".to_string(),
                duration_ms,
                error: None,
                timeline,
                trace_path: None,
            });
        }
    }

    run_result.duration_ms = started.elapsed().as_millis() as u64;
    let bridge = bridge_cell.borrow_mut().take().expect("bridge");
    (run_result, bridge)
}
