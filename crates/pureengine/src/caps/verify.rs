//! `verify.*` — continuous invariant guards and automated incident diagnostics (ADR-0010).

use pure_spec::{EngineError, registry::Danger};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    caps::Result,
    ctx::EngineCtx,
    verify::{InvariantKind, InvariantRule, InvariantViolationReport},
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddParams {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub rule: InvariantKind,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveParams {
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigureParams {
    #[serde(default)]
    pub auto_dump_incident: Option<bool>,
    #[serde(default)]
    pub clear_violations: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResult {
    pub invariants: Vec<InvariantRule>,
    pub violations: Vec<InvariantViolationReport>,
    pub auto_dump_incident: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CheckResult {
    pub ok: bool,
    pub checked: usize,
    pub violations: Vec<InvariantViolationReport>,
}

fn add(ctx: &mut EngineCtx, params: AddParams) -> Result<Value> {
    if params.id.trim().is_empty() {
        return Err(EngineError::param_error(
            "id",
            "invariant id cannot be empty",
            None,
        ));
    }
    let rule = InvariantRule {
        id: params.id.clone(),
        enabled: params.enabled,
        rule: params.rule,
    };
    ctx.session().verifier.add_rule(rule.clone());
    Ok(
        json!({ "added": true, "invariant": rule, "count": ctx.session().verifier.invariants.len() }),
    )
}

fn remove(ctx: &mut EngineCtx, params: RemoveParams) -> Result<Value> {
    let removed = ctx.session().verifier.remove_rule(&params.id);
    if !removed {
        return Err(EngineError::not_found("invariant", &params.id));
    }
    Ok(json!({ "removed": true, "id": params.id }))
}

fn list(ctx: &mut EngineCtx, (): ()) -> Result<ListResult> {
    let v = &ctx.session().verifier;
    Ok(ListResult {
        invariants: v.invariants.clone(),
        violations: v.violations.clone(),
        auto_dump_incident: v.auto_dump_incident,
    })
}

fn check(ctx: &mut EngineCtx, (): ()) -> Result<CheckResult> {
    let checked = ctx
        .session()
        .verifier
        .invariants
        .iter()
        .filter(|r| r.enabled)
        .count();
    let violations = crate::verify::evaluate_all(ctx);
    Ok(CheckResult {
        ok: violations.is_empty(),
        checked,
        violations,
    })
}

fn configure(ctx: &mut EngineCtx, params: ConfigureParams) -> Result<Value> {
    if let Some(flag) = params.auto_dump_incident {
        ctx.session().verifier.auto_dump_incident = flag;
    }
    if params.clear_violations {
        ctx.session().verifier.clear_violations();
    }
    Ok(json!({
        "auto_dump_incident": ctx.session().verifier.auto_dump_incident,
        "violations": ctx.session().verifier.violations.len(),
    }))
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<AddParams, Value>(
            "verify.add",
            "Register or replace a continuous per-frame invariant guard (ADR-0010)",
        )
        .example(
            "guard against NaN transforms",
            json!({ "id": "no_nan", "rule": { "kind": "no_nan_transform" } }),
        )
        .handler(add);

    registry
        .capability::<RemoveParams, Value>(
            "verify.remove",
            "Remove a registered invariant guard by id",
        )
        .handler(remove);

    registry
        .capability::<(), ListResult>(
            "verify.list",
            "List registered invariants and recent violations",
        )
        .danger(Danger::ReadOnly)
        .handler(list);

    registry
        .capability::<(), CheckResult>(
            "verify.check",
            "Evaluate all enabled invariants immediately against the live world",
        )
        .danger(Danger::ReadOnly)
        .handler(check);

    registry
        .capability::<ConfigureParams, Value>(
            "verify.configure",
            "Configure invariant auto incident dumping and clear recorded violations",
        )
        .example("enable auto dump", json!({ "auto_dump_incident": true }))
        .handler(configure);
}
