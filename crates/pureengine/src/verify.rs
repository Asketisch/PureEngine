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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepUntilCondition {
    /// Stop when an event with this name is dispatched during the frame (e.g. `ui_click`, `key_down`).
    Event { name: String },
    /// Stop when a `data.*` key satisfies the comparison.
    Data {
        key: String,
        op: CompareOp,
        #[serde(default)]
        value: Option<Value>,
    },
    /// Stop when an entity (by `key` or `entity` id) satisfies existence or component field condition.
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
    /// Fail if `render.viewport_summary` reports any non-parent-child UI overlap.
    UiNoOverlap,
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
    pub frame_events: Vec<String>,
    /// Tracks `(rule_id, sim_step)` to avoid spamming multiple dumps for the same rule on the same step.
    dumped_keys: std::collections::HashSet<(String, u64)>,
}

impl VerifyState {
    pub fn record_events(&mut self, events: impl IntoIterator<Item = String>) {
        for name in events {
            if self.frame_events.len() < 256 {
                self.frame_events.push(name);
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
    let (ns, k) = if let Some(ns) = namespace {
        (ns, key)
    } else if let Some((ns, k)) = key.split_once('.') {
        (ns, k)
    } else {
        ("game", key)
    };
    store.get(ns, Some(k))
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
            let snap = crate::caps::render::collect_viewport_snapshot(ctx, None, &[]).ok()?;
            if let Some(overlap) = snap.ui_issues.iter().find(|i| i.kind == "overlap") {
                Some(("ui_no_overlap", overlap.detail.clone()))
            } else {
                None
            }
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

fn eval_single_condition(
    ctx: &mut EngineCtx,
    cond: &StepUntilCondition,
    baseline_errors: usize,
    frame_violations: &[InvariantViolationReport],
) -> Option<Value> {
    match cond {
        StepUntilCondition::Event { name } => {
            if ctx
                .session()
                .verifier
                .frame_events
                .iter()
                .any(|e| e == name)
            {
                Some(json!({ "kind": "event", "name": name }))
            } else {
                None
            }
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
                    comp_val.get(f)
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
