//! Continuous invariant guards and conditional `app.step_until` evaluation (ADR-0010).

#![deny(unsafe_code)]

use bevy::prelude::Transform;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    caps::{EntityRef, components, types, world::agent_entities},
    ctx::EngineCtx,
    engine::PureEntityKey,
    entity_id,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    Exists,
}

pub fn eval_compare(actual: Option<&Value>, op: CompareOp, expected: Option<&Value>) -> bool {
    match op {
        CompareOp::Exists => actual.is_some_and(|v| !v.is_null()),
        CompareOp::Eq => match (actual, expected) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
        CompareOp::Ne => match (actual, expected) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        },
        CompareOp::Gt | CompareOp::Gte | CompareOp::Lt | CompareOp::Lte => {
            let (Some(a), Some(b)) = (
                actual.and_then(Value::as_f64),
                expected.and_then(Value::as_f64),
            ) else {
                return false;
            };
            match op {
                CompareOp::Gt => a > b,
                CompareOp::Gte => a >= b,
                CompareOp::Lt => a < b,
                CompareOp::Lte => a <= b,
                _ => false,
            }
        }
    }
}

fn json_subset_matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e
            .iter()
            .all(|(k, ev)| a.get(k).is_some_and(|av| json_subset_matches(av, ev))),
        (Value::Array(a), Value::Array(e)) => {
            a.len() == e.len()
                && a.iter()
                    .zip(e.iter())
                    .all(|(av, ev)| json_subset_matches(av, ev))
        }
        _ => actual == expected,
    }
}

fn lookup_dot_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        match cur {
            Value::Object(map) => cur = map.get(seg)?,
            Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepUntilCondition {
    /// Stop when an event with this name is dispatched during the frame (with optional payload subset match).
    Event {
        name: String,
        #[serde(default)]
        payload_match: Option<Value>,
    },
    /// Stop when a `data.*` key satisfies the comparison (supports nested dot-paths like `game.summary.mode`).
    Data {
        key: String,
        op: CompareOp,
        #[serde(default)]
        value: Option<Value>,
    },
    /// Stop when an entity (by `key` or `entity` id) satisfies existence or component field condition (dot-path supported).
    Entity {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        entity: Option<String>,
        #[serde(default)]
        exists: Option<bool>,
        #[serde(default)]
        component: Option<String>,
        #[serde(default)]
        field: Option<String>,
        #[serde(default)]
        op: Option<CompareOp>,
        #[serde(default)]
        value: Option<Value>,
    },
    /// Stop when a UI node matching `key`/`text`/`role` reaches `visible`, `hidden`, `actionable`, or `text_contains`.
    Ui {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        role: Option<String>,
        /// `visible` (default), `hidden`, `actionable`, or `text_contains`.
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        contains: Option<String>,
    },
    /// Stop when a virtual/headless sound matching `path_contains` was triggered during the frame.
    Audio { path_contains: String },
    /// Stop when a new script error is recorded compared to when `app.step_until` began.
    Error {},
    /// Stop when any registered `verify.*` invariant rule is violated.
    InvariantViolation {},
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    Any,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InvariantKind {
    /// Fail if any entity `Transform` contains NaN or infinite translation/rotation/scale.
    NoNanTransform,
    /// Fail if any script errors are present.
    NoScriptErrors,
    /// Fail if agent entity count exceeds `max`.
    EntityCountMax { max: usize },
    /// Fail if `render.viewport_summary` reports any visible non-parent-child UI overlap.
    UiNoOverlap,
    /// Fail if any visible UI text overflows its container content box.
    UiNoTextOverflow,
    /// Fail if any visible UI text has WCAG 2.1 contrast below `min_ratio` (default `3.0`).
    UiMinContrast {
        #[serde(default = "default_contrast")]
        min_ratio: f32,
    },
    /// Fail if CPU Visual Readability Lint reports issues (`errors_only: true` ignores warnings).
    VisualLint {
        #[serde(default)]
        errors_only: bool,
        #[serde(default = "default_contrast")]
        min_contrast: f32,
    },
    /// Fail if tracked entity (or all entities with `Transform`) leaves `[min, max]`.
    InBounds {
        min: [f32; 3],
        max: [f32; 3],
        #[serde(default)]
        key: Option<String>,
    },
    /// Fail if a `data.*` key does NOT satisfy the comparison (skipped when key missing unless `op == exists`).
    DataRule {
        key: String,
        op: CompareOp,
        #[serde(default)]
        value: Option<Value>,
        #[serde(default)]
        require_present: bool,
    },
}

fn default_contrast() -> f32 {
    3.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantRule {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub rule: InvariantKind,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InvariantViolationReport {
    pub id: String,
    pub kind: &'static str,
    pub sim_step: u64,
    pub frame: u64,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_path: Option<String>,
}

#[derive(Debug, Default)]
pub struct VerifyState {
    pub invariants: Vec<InvariantRule>,
    pub auto_dump_incident: bool,
    pub violations: Vec<InvariantViolationReport>,
    pub frame_events: Vec<(String, Value)>,
    /// Tracks `(rule_id, sim_step)` to avoid spamming multiple dumps for the same rule on the same step.
    dumped_keys: std::collections::HashSet<(String, u64)>,
}

impl VerifyState {
    pub fn record_events(&mut self, events: impl IntoIterator<Item = String>) {
        for name in events {
            if self.frame_events.len() < 256 {
                self.frame_events.push((name, Value::Null));
            }
        }
    }

    pub fn record_events_with_payload(
        &mut self,
        events: impl IntoIterator<Item = (String, Value)>,
    ) {
        for item in events {
            if self.frame_events.len() < 256 {
                self.frame_events.push(item);
            }
        }
    }

    pub fn clear_frame_events(&mut self) {
        self.frame_events.clear();
    }

    pub fn add_rule(&mut self, rule: InvariantRule) {
        if let Some(existing) = self.invariants.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
        } else {
            self.invariants.push(rule);
        }
    }

    pub fn remove_rule(&mut self, id: &str) -> bool {
        let before = self.invariants.len();
        self.invariants.retain(|r| r.id != id);
        self.invariants.len() < before
    }

    pub fn record_violation(&mut self, report: InvariantViolationReport) {
        if self.violations.len() >= 64 {
            self.violations.remove(0);
        }
        self.violations.push(report);
    }

    pub fn clear_violations(&mut self) {
        self.violations.clear();
        self.dumped_keys.clear();
    }
}

fn find_entity_by_key(
    world: &bevy::ecs::world::World,
    key: &str,
) -> Option<bevy::ecs::entity::Entity> {
    world
        .iter_entities()
        .find(|er| er.get::<PureEntityKey>().is_some_and(|k| k.0 == key))
        .map(|er| er.id())
}

fn read_data_key(
    world: &bevy::ecs::world::World,
    namespace: Option<&str>,
    key: &str,
) -> Option<Value> {
    let store = world.get_resource::<crate::data_store::GameDataStore>()?;
    let (ns, rest) = if let Some(ns) = namespace {
        (ns, key)
    } else if let Some((ns, rest)) = key.split_once('.') {
        (ns, rest)
    } else {
        ("game", key)
    };
    if let Some(direct) = store.get(ns, Some(rest)) {
        return Some(direct);
    }
    // Support nested JSON dot-paths inside a key, e.g. `game.summary.mode`.
    if let Some((top_key, sub_path)) = rest.split_once('.') {
        let root = store.get(ns, Some(top_key))?;
        return lookup_dot_path(&root, sub_path).cloned();
    }
    None
}

fn check_rule(ctx: &mut EngineCtx, rule: &InvariantRule) -> Option<(&'static str, String)> {
    match &rule.rule {
        InvariantKind::NoNanTransform => {
            for e in agent_entities(ctx.world()) {
                if let Some(t) = ctx.world().get::<Transform>(e).copied() {
                    let bad = !t.translation.is_finite()
                        || !t.scale.is_finite()
                        || !t.rotation.is_finite();
                    if bad {
                        let key = ctx
                            .world()
                            .get::<PureEntityKey>(e)
                            .map(|k| format!(" ({})", k.0))
                            .unwrap_or_default();
                        return Some((
                            "no_nan_transform",
                            format!(
                                "entity {}{key} has non-finite Transform: pos={:?} rot={:?} scale={:?}",
                                entity_id::encode(e),
                                t.translation,
                                t.rotation,
                                t.scale
                            ),
                        ));
                    }
                }
            }
            None
        }
        InvariantKind::NoScriptErrors => {
            let errs = ctx.session().script_errors();
            if let Some(first) = errs.first() {
                Some((
                    "no_script_errors",
                    format!(
                        "{} script error(s); latest in {} ({}): {}",
                        errs.len(),
                        first.script,
                        first.event,
                        first.message
                    ),
                ))
            } else {
                None
            }
        }
        InvariantKind::EntityCountMax { max } => {
            let count = agent_entities(ctx.world()).len();
            if count > *max {
                Some((
                    "entity_count_max",
                    format!("entity count {count} exceeds max {max}"),
                ))
            } else {
                None
            }
        }
        InvariantKind::UiNoOverlap => {
            let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
            let layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), viewport);
            let issues =
                crate::headless::semantic::run_visual_lint(ctx.world(), &layout, viewport, 3.0);
            issues
                .into_iter()
                .find(|i| i.kind == "ui_overlap")
                .map(|i| ("ui_no_overlap", i.detail))
        }
        InvariantKind::UiNoTextOverflow => {
            let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
            let layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), viewport);
            let issues =
                crate::headless::semantic::run_visual_lint(ctx.world(), &layout, viewport, 3.0);
            issues
                .into_iter()
                .find(|i| i.kind == "text_overflow")
                .map(|i| ("ui_no_text_overflow", i.detail))
        }
        InvariantKind::UiMinContrast { min_ratio } => {
            let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
            let layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), viewport);
            let issues = crate::headless::semantic::run_visual_lint(
                ctx.world(),
                &layout,
                viewport,
                *min_ratio,
            );
            issues
                .into_iter()
                .find(|i| i.kind == "low_contrast")
                .map(|i| ("ui_min_contrast", i.detail))
        }
        InvariantKind::VisualLint {
            errors_only,
            min_contrast,
        } => {
            let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
            let layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), viewport);
            let issues = crate::headless::semantic::run_visual_lint(
                ctx.world(),
                &layout,
                viewport,
                *min_contrast,
            );
            issues
                .into_iter()
                .find(|i| !*errors_only || i.severity == "error")
                .map(|i| ("visual_lint", format!("[{}] {}", i.kind, i.detail)))
        }
        InvariantKind::InBounds { min, max, key } => {
            let targets = if let Some(k) = key {
                find_entity_by_key(ctx.world(), k)
                    .into_iter()
                    .collect::<Vec<_>>()
            } else {
                agent_entities(ctx.world())
            };
            for e in targets {
                if let Some(t) = ctx.world().get::<Transform>(e) {
                    let p = t.translation;
                    if p.x < min[0]
                        || p.y < min[1]
                        || p.z < min[2]
                        || p.x > max[0]
                        || p.y > max[1]
                        || p.z > max[2]
                    {
                        let label = ctx
                            .world()
                            .get::<PureEntityKey>(e)
                            .map(|k| k.0.clone())
                            .unwrap_or_else(|| entity_id::encode(e));
                        return Some((
                            "in_bounds",
                            format!(
                                "entity `{label}` at [{:.2}, {:.2}, {:.2}] left bounds {:?}..={:?}",
                                p.x, p.y, p.z, min, max
                            ),
                        ));
                    }
                }
            }
            None
        }
        InvariantKind::DataRule {
            key,
            op,
            value,
            require_present,
        } => {
            let actual = read_data_key(ctx.world(), None, key);
            if actual.is_none() && !*require_present && *op != CompareOp::Exists {
                return None;
            }
            if !eval_compare(actual.as_ref(), *op, value.as_ref()) {
                Some((
                    "data_rule",
                    format!("data key `{key}` value {actual:?} violated {op:?} {value:?}"),
                ))
            } else {
                None
            }
        }
    }
}

/// Evaluate all enabled invariants against the live world without mutating violations.
pub fn evaluate_all(ctx: &mut EngineCtx) -> Vec<InvariantViolationReport> {
    let rules = ctx.session().verifier.invariants.clone();
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    let mut found = Vec::new();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if let Some((kind, detail)) = check_rule(ctx, &rule) {
            found.push(InvariantViolationReport {
                id: rule.id,
                kind,
                sim_step,
                frame,
                detail,
                incident_path: None,
            });
        }
    }
    found
}

/// Phase 6 hook: check invariants, record violations, and optionally auto-dump an incident bundle.
pub(crate) fn phase6_check(ctx: &mut EngineCtx) -> Vec<InvariantViolationReport> {
    if ctx.session().verifier.invariants.is_empty() {
        return Vec::new();
    }
    let mut found = evaluate_all(ctx);
    let auto_dump = ctx.session().verifier.auto_dump_incident;
    for report in &mut found {
        let key = (report.id.clone(), report.sim_step);
        let first_for_step = ctx.session().verifier.dumped_keys.insert(key);
        if first_for_step {
            if auto_dump {
                let reason = format!("invariant `{}` violated: {}", report.id, report.detail);
                if let Ok(val) = crate::replay::dump_incident(ctx, None, true, Some(reason)) {
                    report.incident_path =
                        val.get("path").and_then(Value::as_str).map(str::to_string);
                }
            }
            ctx.session().verifier.record_violation(report.clone());
        }
    }
    found
}

fn find_ui_match<'a>(
    nodes: &'a [crate::headless::semantic::UiSemanticNode],
    key: Option<&str>,
    text: Option<&str>,
    role: Option<&str>,
) -> Option<&'a crate::headless::semantic::UiSemanticNode> {
    for n in nodes {
        let key_ok = key.is_none_or(|k| n.key.as_deref() == Some(k));
        let role_ok = role.is_none_or(|r| n.role == r);
        let text_ok =
            text.is_none_or(|t| n.text.as_deref() == Some(t) || n.label.as_deref() == Some(t));
        if key_ok && role_ok && text_ok {
            return Some(n);
        }
        if let Some(child_hit) = find_ui_match(&n.children, key, text, role) {
            return Some(child_hit);
        }
    }
    None
}

fn eval_single_condition(
    ctx: &mut EngineCtx,
    cond: &StepUntilCondition,
    baseline_errors: usize,
    frame_violations: &[InvariantViolationReport],
) -> Option<Value> {
    match cond {
        StepUntilCondition::Event {
            name,
            payload_match,
        } => {
            let matched = ctx
                .session()
                .verifier
                .frame_events
                .iter()
                .find(|(ev_name, payload)| {
                    ev_name == name
                        && payload_match
                            .as_ref()
                            .is_none_or(|want| json_subset_matches(payload, want))
                })
                .cloned();
            matched.map(|(_, payload)| json!({ "kind": "event", "name": name, "payload": payload }))
        }
        StepUntilCondition::Data { key, op, value } => {
            let actual = read_data_key(ctx.world(), None, key);
            if eval_compare(actual.as_ref(), *op, value.as_ref()) {
                Some(json!({ "kind": "data", "key": key, "value": actual }))
            } else {
                None
            }
        }
        StepUntilCondition::Entity {
            key,
            entity,
            exists,
            component,
            field,
            op,
            value,
        } => {
            let resolved = if let Some(k) = key {
                find_entity_by_key(ctx.world(), k)
            } else if let Some(id) = entity {
                EntityRef::Id(id.clone()).resolve(ctx.world()).ok()
            } else {
                None
            };
            if let Some(want_exists) = exists {
                if resolved.is_some() == *want_exists {
                    return Some(json!({
                        "kind": "entity",
                        "key": key,
                        "entity": resolved.map(entity_id::encode),
                        "exists": resolved.is_some(),
                    }));
                }
                return None;
            }
            let ent = resolved?;
            if let Some(comp_name) = component {
                let t = types(ctx.world());
                let (found, _) =
                    components::read_named(ctx.world(), &t, ent, std::slice::from_ref(comp_name))
                        .ok()?;
                let comp_val = found.get(comp_name)?;
                let target_val = if let Some(f) = field {
                    comp_val.get(f).or_else(|| lookup_dot_path(comp_val, f))
                } else {
                    Some(comp_val)
                };
                let cmp_op = op.unwrap_or(CompareOp::Exists);
                if eval_compare(target_val, cmp_op, value.as_ref()) {
                    return Some(json!({
                        "kind": "entity",
                        "entity": entity_id::encode(ent),
                        "key": key,
                        "component": comp_name,
                        "field": field,
                        "value": target_val.cloned(),
                    }));
                }
                None
            } else {
                Some(json!({
                    "kind": "entity",
                    "entity": entity_id::encode(ent),
                    "key": key,
                    "exists": true,
                }))
            }
        }
        StepUntilCondition::Ui {
            key,
            text,
            role,
            state,
            contains,
        } => {
            let snap =
                crate::headless::semantic::collect_semantic_snapshot(ctx, None, true, false, 3.0)
                    .ok()?;
            let found = find_ui_match(
                &snap.ui_tree,
                key.as_deref(),
                text.as_deref(),
                role.as_deref(),
            );
            let want = state.as_deref().unwrap_or("visible");
            match want {
                "hidden" => {
                    if found.is_none_or(|n| !n.visible) {
                        Some(json!({ "kind": "ui", "state": "hidden", "key": key, "text": text }))
                    } else {
                        None
                    }
                }
                "actionable" => {
                    let n = found?;
                    if n.interactable {
                        Some(
                            json!({ "kind": "ui", "state": "actionable", "entity": n.entity, "key": n.key }),
                        )
                    } else {
                        None
                    }
                }
                "text_contains" => {
                    let n = found?;
                    let needle = contains.as_deref().or(text.as_deref()).unwrap_or("");
                    if n.visible && n.text.as_deref().is_some_and(|t| t.contains(needle)) {
                        Some(
                            json!({ "kind": "ui", "state": "text_contains", "entity": n.entity, "text": n.text }),
                        )
                    } else {
                        None
                    }
                }
                _ => {
                    let n = found?;
                    if n.visible && !n.offscreen {
                        Some(
                            json!({ "kind": "ui", "state": "visible", "entity": n.entity, "key": n.key }),
                        )
                    } else {
                        None
                    }
                }
            }
        }
        StepUntilCondition::Audio { path_contains } => {
            let sim_step = ctx.session().sim_step;
            let va = ctx
                .world()
                .get_resource::<crate::headless::virtual_audio::VirtualAudioState>()?;
            va.history
                .iter()
                .rev()
                .find(|ev| {
                    ev.sim_step == sim_step
                        && ev.action == "started"
                        && ev.path.contains(path_contains.as_str())
                })
                .map(|ev| json!({ "kind": "audio", "path": ev.path, "entity": ev.entity }))
        }
        StepUntilCondition::Error {} => {
            let count = ctx.session().script_errors().len();
            if count > baseline_errors {
                Some(json!({ "kind": "error", "script_errors": count }))
            } else {
                None
            }
        }
        StepUntilCondition::InvariantViolation {} => frame_violations.first().map(|v| {
            json!({
                "kind": "invariant_violation",
                "violation": v,
            })
        }),
    }
}

/// Evaluate `app.step_until` conditions for the frame that just settled in Phase 6.
pub(crate) fn evaluate_step_until(
    ctx: &mut EngineCtx,
    conditions: &[StepUntilCondition],
    match_mode: MatchMode,
    baseline_errors: usize,
    frame_violations: &[InvariantViolationReport],
) -> Option<Value> {
    if conditions.is_empty() {
        return None;
    }
    let mut hits = Vec::new();
    for cond in conditions {
        if let Some(hit) = eval_single_condition(ctx, cond, baseline_errors, frame_violations) {
            if match_mode == MatchMode::Any {
                return Some(hit);
            }
            hits.push(hit);
        } else if match_mode == MatchMode::All {
            return None;
        }
    }
    if match_mode == MatchMode::All && hits.len() == conditions.len() {
        Some(Value::Array(hits))
    } else {
        None
    }
}
