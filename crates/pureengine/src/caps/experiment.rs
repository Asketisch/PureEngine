//! `experiment.*` — runtime A/B experiment queries, exposures, scope attach/detach,
//! debug overrides, and causal tracing (ADR-0008).

use pure_spec::{
    EngineError, Value,
    flow_graph::{CausalTraceEvent, TraceAction},
    registry::Danger,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Result;
use crate::{
    ctx::EngineCtx,
    experiments::{
        AttachedFeatureScope, ExposureEvent, FeatureAccessScope, cleanup_scope_world,
        sync_active_experiments,
    },
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParamParams {
    pub key: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ParamResult {
    pub key: String,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_id: Option<String>,
}

fn read_param(ctx: &mut EngineCtx, params: ParamParams) -> Result<ParamResult> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let rt = &mut ctx.session().experiments;
    rt.check_param_read(&origin, &params.key)?;

    let value = rt
        .snapshot
        .effective_params
        .get(&params.key)
        .cloned()
        .or_else(|| {
            rt.catalog
                .as_ref()
                .and_then(|c| c.parameters.get(&params.key))
                .map(|p| p.default.clone())
        })
        .ok_or_else(|| EngineError::not_found("experiment_parameter", &params.key))?;

    let layer = rt
        .catalog
        .as_ref()
        .and_then(|c| c.parameters.get(&params.key))
        .map(|p| p.layer.clone());

    let (exp_id, variant_id) = if let Some(ref l) = layer {
        let hit = rt
            .snapshot
            .active_layers
            .get(l)
            .map(|a| (a.exp_id.clone(), a.variant_id.clone()));
        if let Some((eid, vid)) = hit {
            rt.record_exposure(&session_id, sim_step, world_rev, &eid, &vid, l, &params.key);
            (Some(eid), Some(vid))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    Ok(ParamResult {
        key: params.key,
        value,
        layer,
        exp_id,
        variant_id,
    })
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AssignmentResult {
    pub diversion_id: String,
    pub snapshot_hash: String,
    pub overridden: bool,
    pub active_layers: Value,
    pub attached_scopes: Vec<AttachedFeatureScope>,
}

fn assignment(ctx: &mut EngineCtx, _params: EmptyParams) -> Result<AssignmentResult> {
    let rt = &ctx.session().experiments;
    Ok(AssignmentResult {
        diversion_id: rt.snapshot.diversion_id.clone(),
        snapshot_hash: rt.snapshot.snapshot_hash.clone(),
        overridden: rt.snapshot.overridden,
        active_layers: serde_json::to_value(&rt.snapshot.active_layers).unwrap_or(json!({})),
        attached_scopes: rt.attached_scopes.values().cloned().collect(),
    })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExposuresResult {
    pub exposures: Vec<ExposureEvent>,
}

fn exposures(ctx: &mut EngineCtx, _params: EmptyParams) -> Result<ExposuresResult> {
    Ok(ExposuresResult {
        exposures: ctx.session().experiments.exposures.clone(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverrideParams {
    pub layer: String,
    pub exp_id: String,
    pub variant_id: String,
}

fn override_layer(ctx: &mut EngineCtx, params: OverrideParams) -> Result<AssignmentResult> {
    let snap = ctx.session().experiments.override_layer(
        &params.layer,
        &params.exp_id,
        &params.variant_id,
    )?;
    sync_active_experiments(ctx.world(), snap);
    assignment(ctx, EmptyParams {})
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachParams {
    pub exp_id: String,
    #[serde(default)]
    pub variant_id: Option<String>,
    #[serde(default)]
    pub script_ids: Vec<String>,
}

fn attach_feature(ctx: &mut EngineCtx, params: AttachParams) -> Result<AttachedFeatureScope> {
    if ctx.session().vm_busy {
        return Err(EngineError::invalid_state(
            "cannot attach experiment feature while script VM is executing",
        ));
    }
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let manifest = ctx
        .session()
        .experiments
        .features
        .iter()
        .find(|f| f.feature.id == params.exp_id)
        .cloned()
        .ok_or_else(|| EngineError::not_found("experiment", &params.exp_id))?;

    let variant_id = params
        .variant_id
        .or_else(|| {
            ctx.session()
                .experiments
                .snapshot
                .active_layers
                .get(&manifest.experiment.layer)
                .filter(|a| a.exp_id == manifest.feature.id)
                .map(|a| a.variant_id.clone())
        })
        .or_else(|| manifest.experiment.variants.first().map(|v| v.id.clone()))
        .unwrap_or_else(|| "default".into());

    let scope_guard = FeatureAccessScope::from_manifest(&manifest);
    for sid in &params.script_ids {
        ctx.session()
            .experiments
            .scopes_by_script
            .insert(sid.replace('\\', "/"), scope_guard.clone());
    }

    let attached = AttachedFeatureScope {
        exp_id: manifest.feature.id.clone(),
        variant_id: variant_id.clone(),
        layer_id: manifest.experiment.layer.clone(),
        slot: manifest.experiment.slot.clone(),
        script_ids: params.script_ids,
        attached_at_rev: world_rev,
    };
    let rt = &mut ctx.session().experiments;
    rt.attached_scopes
        .insert(manifest.feature.id.clone(), attached.clone());
    rt.record_exposure(
        &session_id,
        sim_step,
        world_rev,
        &manifest.feature.id,
        &variant_id,
        &manifest.experiment.layer,
        &format!("attach:{}", manifest.feature.id),
    );
    rt.record_trace(
        &session_id,
        sim_step,
        world_rev,
        &manifest.feature.id,
        TraceAction::ScopeAttach,
        &format!("variant:{}:{variant_id}", manifest.feature.id),
    );
    Ok(attached)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetachParams {
    pub exp_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DetachResult {
    pub exp_id: String,
    pub despawned_entities: usize,
    pub freed_assets: usize,
    pub unloaded_scripts: usize,
}

fn detach_feature(ctx: &mut EngineCtx, params: DetachParams) -> Result<DetachResult> {
    if ctx.session().vm_busy {
        return Err(EngineError::invalid_state(
            "cannot detach experiment feature while script VM is executing",
        ));
    }
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let removed = ctx
        .session()
        .experiments
        .attached_scopes
        .remove(&params.exp_id);
    let mut unloaded_scripts = 0usize;
    let mut scope_scripts = Vec::new();
    if let Some(scope) = removed {
        scope_scripts = scope.script_ids.clone();
        for sid in &scope.script_ids {
            let norm = sid.replace('\\', "/");
            ctx.session().experiments.scopes_by_script.remove(&norm);
            if ctx.with_vm(|inner, hub| hub.unload(inner, sid)).is_ok() {
                unloaded_scripts += 1;
            }
        }
    }
    let (despawned_entities, freed_assets) =
        cleanup_scope_world(ctx.world(), &params.exp_id, &scope_scripts);
    ctx.session().experiments.record_trace(
        &session_id,
        sim_step,
        world_rev,
        &params.exp_id,
        TraceAction::ScopeDetach,
        &params.exp_id,
    );
    Ok(DetachResult {
        exp_id: params.exp_id,
        despawned_entities,
        freed_assets,
        unloaded_scripts,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceParams {
    /// `"start"`, `"stop"`, `"dump"`, `"clear"`, or `"status"`.
    pub action: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TraceResult {
    pub enabled: bool,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<CausalTraceEvent>,
}

fn trace_ctrl(ctx: &mut EngineCtx, params: TraceParams) -> Result<TraceResult> {
    let rt = &mut ctx.session().experiments;
    let events = match params.action.as_str() {
        "start" => {
            rt.trace_enabled = true;
            Vec::new()
        }
        "stop" => {
            rt.trace_enabled = false;
            Vec::new()
        }
        "clear" => {
            rt.trace_events.clear();
            Vec::new()
        }
        "dump" => rt.trace_events.clone(),
        "status" => Vec::new(),
        other => {
            return Err(EngineError::param_error(
                "action",
                format!("unknown trace action `{other}`"),
                Some("expected one of: start, stop, dump, clear, status".into()),
            ));
        }
    };
    Ok(TraceResult {
        enabled: rt.trace_enabled,
        count: rt.trace_events.len(),
        events,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<ParamParams, ParamResult>(
            "experiment.param",
            "Read a frozen experiment parameter and idempotently record exposure",
        )
        .danger(Danger::ReadOnly)
        .example(
            "read crit multiplier",
            json!({ "key": "combat.crit_multiplier" }),
        )
        .handler(read_param);

    registry
        .capability::<EmptyParams, AssignmentResult>(
            "experiment.assignment",
            "Return the current frozen experiment assignment snapshot and attached scopes",
        )
        .danger(Danger::ReadOnly)
        .handler(assignment);

    registry
        .capability::<EmptyParams, ExposuresResult>(
            "experiment.exposures",
            "Return idempotent exposure events recorded during this session",
        )
        .danger(Danger::ReadOnly)
        .handler(exposures);

    registry
        .capability::<OverrideParams, AssignmentResult>(
            "experiment.override",
            "Override a layer assignment in debug or headless sessions",
        )
        .danger(Danger::Mutating)
        .control_plane_only()
        .example(
            "force treatment",
            json!({ "layer": "layer.combat_core", "exp_id": "exp_demo", "variant_id": "treatment" }),
        )
        .handler(override_layer);

    registry
        .capability::<AttachParams, AttachedFeatureScope>(
            "experiment.attach_feature",
            "Attach an experiment feature scope at a stable boundary",
        )
        .danger(Danger::Mutating)
        .control_plane_only()
        .example("attach scope", json!({ "exp_id": "exp_demo" }))
        .handler(attach_feature);

    registry
        .capability::<DetachParams, DetachResult>(
            "experiment.detach_feature",
            "Detach an experiment feature scope and reclaim ScopeOwned entities/assets/VMs",
        )
        .danger(Danger::Destructive)
        .control_plane_only()
        .example("detach scope", json!({ "exp_id": "exp_demo" }))
        .handler(detach_feature);

    registry
        .capability::<TraceParams, TraceResult>(
            "experiment.trace",
            "Control or dump the on-demand CausalTraceCollector",
        )
        .danger(Danger::Mutating)
        .control_plane_only()
        .example("start trace", json!({ "action": "start" }))
        .handler(trace_ctrl);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pure_spec::{
        ErrorCode,
        experiment::{
            BlastRadius, DomainMode, DomainSpec, ExperimentBinding, ExperimentCatalog,
            FeatureManifest, FeatureMeta, FeatureState, FreezeScope, LayerMode, LayerSpec,
            ParameterSpec, ParameterType, SlotTier, VariantSpec,
        },
        flow_graph::{BusinessFlowGraph, FlowSlice, compare_static_vs_runtime_trace},
        json,
    };

    use crate::{caps::TestCtx, ctx::Origin, runtime_assets::RuntimeAssets};

    fn setup_catalog() -> (ExperimentCatalog, Vec<FeatureManifest>) {
        let mut domains = BTreeMap::new();
        domains.insert(
            "ov".into(),
            DomainSpec {
                description: "".into(),
                parent: None,
                traffic_bps: 10_000,
                mode: DomainMode::Overlapping,
                salt: "root".into(),
            },
        );
        let mut layers = BTreeMap::new();
        layers.insert(
            "layer.match".into(),
            LayerSpec {
                domain: "ov".into(),
                salt: "msalt".into(),
                owner: "t".into(),
                freeze_scope: FreezeScope::Match,
                mode: LayerMode::Experiment,
            },
        );
        layers.insert(
            "layer.boot".into(),
            LayerSpec {
                domain: "ov".into(),
                salt: "bsalt".into(),
                owner: "t".into(),
                freeze_scope: FreezeScope::Boot,
                mode: LayerMode::Experiment,
            },
        );
        let mut parameters = BTreeMap::new();
        parameters.insert(
            "combat.crit".into(),
            ParameterSpec {
                layer: "layer.match".into(),
                param_type: ParameterType::F64,
                default: json!(1.5),
                min: Some(1.0),
                max: Some(5.0),
                description: "".into(),
            },
        );
        parameters.insert(
            "boot.flag".into(),
            ParameterSpec {
                layer: "layer.boot".into(),
                param_type: ParameterType::Bool,
                default: json!(false),
                min: None,
                max: None,
                description: "".into(),
            },
        );
        let cat = ExperimentCatalog {
            schema_version: 1,
            vault: None,
            domains,
            layers,
            parameters,
            slots: BTreeMap::new(),
            events: BTreeMap::new(),
            components: BTreeMap::new(),
        };
        let feat = FeatureManifest {
            feature: FeatureMeta {
                id: "exp_demo".into(),
                owner: "team".into(),
                created_at: "2026-12-01".into(),
                expires_at: "2027-03-01".into(),
                state: FeatureState::Active,
                tier: SlotTier::FeatureScope,
                is_kill_switch: false,
            },
            experiment: ExperimentBinding {
                domain: "ov".into(),
                layer: "layer.match".into(),
                slot: None,
                slot_contract_hash: String::new(),
                freeze_scope: FreezeScope::Match,
                variants: vec![VariantSpec {
                    id: "treatment".into(),
                    weight_bps: 10_000,
                    implementation: "scripts/main.ts".into(),
                    params: BTreeMap::from([("combat.crit".into(), json!(2.5))]),
                }],
                param_overrides: BTreeMap::new(),
            },
            rust: None,
            blast_radius: BlastRadius {
                reads_components: vec!["Transform".into()],
                writes_components: vec!["BountyMark".into()],
                reads_parameters: vec!["combat.crit".into()],
                ..Default::default()
            },
            assets: None,
        };
        (cat, vec![feat])
    }

    #[test]
    fn scope_guard_blocks_undeclared_write_and_detach_reclaims_all() {
        let mut tctx = TestCtx::new();
        let (cat, feats) = setup_catalog();
        tctx.with(|ctx, _hub| {
            ctx.session().experiments.configure(cat, feats, "u1");
            // Attach experiment scope and enable tracing.
            ctx.call(
                "experiment.attach_feature",
                json!({
                    "exp_id": "exp_demo",
                    "script_ids": ["experiments/active/exp_demo/scripts/main.ts"]
                }),
            )
            .expect("attach ok");
            ctx.call("experiment.trace", json!({ "action": "start" }))
                .expect("trace start");

            let exp_origin = Origin::script("ts", "experiments/active/exp_demo/scripts/main.ts");
            // Undeclared component write must fail-closed with PERMISSION_DENIED.
            let err = ctx
                .call_as(
                    exp_origin.clone(),
                    "world.spawn",
                    json!({ "components": { "SecretHealth": { "hp": 100 } } }),
                )
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::PermissionDenied);
            assert_eq!(err.details["reason"], "scope_violation");

            // Undeclared parameter read must also fail-closed.
            let p_err = ctx
                .call_as(
                    exp_origin.clone(),
                    "experiment.param",
                    json!({ "key": "boot.flag" }),
                )
                .unwrap_err();
            assert_eq!(p_err.code, ErrorCode::PermissionDenied);

            // Declared write + runtime asset creation succeed and are tagged to exp:exp_demo.
            let spawned = ctx
                .call_as(
                    exp_origin.clone(),
                    "world.spawn",
                    json!({ "components": { "BountyMark": { "active": true } } }),
                )
                .expect("declared spawn ok");
            let ent_id = spawned["entity"].as_str().unwrap().to_string();

            let handle = ctx
                .world()
                .resource_mut::<bevy::asset::Assets<bevy::image::Image>>()
                .add(bevy::image::Image::default());
            let key = ctx.world().resource_mut::<RuntimeAssets>().insert_sized(
                "image",
                "Image",
                handle.into(),
                1024,
            );
            ctx.world()
                .resource_mut::<RuntimeAssets>()
                .set_owner(&key, "exp:exp_demo".into());

            // Declared param read records exposure idempotently.
            let p1 = ctx
                .call_as(
                    exp_origin.clone(),
                    "experiment.param",
                    json!({ "key": "combat.crit" }),
                )
                .unwrap();
            assert_eq!(p1["value"], json!(2.5));
            let _p2 = ctx
                .call_as(
                    exp_origin,
                    "experiment.param",
                    json!({ "key": "combat.crit" }),
                )
                .unwrap();
            let exps = ctx.call("experiment.exposures", json!({})).unwrap();
            assert_eq!(exps["exposures"].as_array().unwrap().len(), 1);

            // Trace dump + static drift detection catches undeclared runtime edge.
            let dump = ctx
                .call("experiment.trace", json!({ "action": "dump" }))
                .unwrap();
            let events: Vec<_> =
                serde_json::from_value(dump["events"].clone()).expect("trace events");
            let empty_slice = FlowSlice {
                origin: "slot:x".into(),
                diversion_id: Some("u1".into()),
                snapshot_hash: None,
                folded_params: true,
                nodes: BusinessFlowGraph::default().nodes,
                edges: Vec::new(),
                effective_params: BTreeMap::new(),
            };
            let drift = compare_static_vs_runtime_trace(&empty_slice, &events);
            assert!(!drift.undeclared_runtime_edges.is_empty());

            // Detach must despawn owned entity and free owned runtime asset bytes.
            let detach = ctx
                .call("experiment.detach_feature", json!({ "exp_id": "exp_demo" }))
                .unwrap();
            assert_eq!(detach["despawned_entities"], 1);
            assert_eq!(detach["freed_assets"], 1);
            assert_eq!(ctx.world().resource::<RuntimeAssets>().bytes_used(), 0);
            let get_after = ctx.call("world.get", json!({ "entity": ent_id }));
            assert_eq!(get_after.unwrap_err().code, ErrorCode::StaleEntity);
        });
    }

    #[test]
    fn control_plane_only_blocks_scripts_and_freeze_scope_protects_boot_layer() {
        let mut tctx = TestCtx::new();
        let (cat, feats) = setup_catalog();
        tctx.with(|ctx, _hub| {
            ctx.session().experiments.configure(cat.clone(), feats.clone(), "u1");
            let err = ctx
                .call_as(
                    Origin::script("ts", "scripts/main.ts"),
                    "experiment.override",
                    json!({ "layer": "layer.match", "exp_id": "exp_demo", "variant_id": "treatment" }),
                )
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::PermissionDenied);

            // Freeze a boot parameter value, then apply an incoming snapshot at `Match` boundary.
            ctx.session()
                .experiments
                .snapshot
                .effective_params
                .insert("boot.flag".into(), json!(true));
            let mut incoming = ctx.session().experiments.snapshot.clone();
            incoming
                .effective_params
                .insert("boot.flag".into(), json!(false));
            incoming
                .effective_params
                .insert("combat.crit".into(), json!(4.0));
            ctx.session()
                .experiments
                .apply_snapshot_at_boundary(incoming, FreezeScope::Match);
            // Boot parameter MUST stay frozen; Match parameter updates.
            assert_eq!(
                ctx.session().experiments.snapshot.effective_params["boot.flag"],
                json!(true)
            );
            assert_eq!(
                ctx.session().experiments.snapshot.effective_params["combat.crit"],
                json!(4.0)
            );
        });
    }
}
