//! Runtime A/B experiment state, scope isolation, exposure ledger, and causal tracing (ADR-0008).
//!
//! Keeps experiment isolation orthogonal to Bevy's core systems:
//! - Non-experiment scripts are unaffected (ADR-0007 R1/R3 stays intact).
//! - Experiment scripts get a fail-closed [`FeatureAccessScope`] checked inside `EngineCtx::call_as`
//!   and `world.*` handlers.
//! - Entities & runtime assets created under an active experiment scope carry `exp:<exp_id>`
//!   ownership so [`detach_scope`] reclaims them cleanly with zero leaks.
//! - Native Rust ECS systems plug in via [`ExperimentSlotPlugin`] and [`experiment_active`].

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use bevy::ecs::{resource::Resource, system::Res, world::World};
use pure_spec::{
    EngineError, Value,
    experiment::{
        ActiveLayerAssignment, DiversionContext, DiversionEngine, ExperimentCatalog,
        FeatureManifest, FeatureState, FlowCatalog, FreezeScope, ResolvedAssignmentSnapshot,
        TombstoneLedger, VariantOverride,
    },
    flow_graph::{CausalTraceEvent, TraceAction},
    json,
};
use serde::{Deserialize, Serialize};

use crate::{ctx::Origin, engine::ScriptOwned, runtime_assets::RuntimeAssets};

/// Prefix used inside [`ScriptOwned`] and [`RuntimeAssets`] owners for experiment scopes.
pub const EXP_OWNER_PREFIX: &str = "exp:";

/// Ownership scope identifier for cleanup and attribution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeId {
    Script(String),
    Experiment(String),
}

impl ScopeId {
    pub fn owner_key(&self) -> String {
        match self {
            Self::Script(id) => id.clone(),
            Self::Experiment(id) => format!("{EXP_OWNER_PREFIX}{id}"),
        }
    }
}

/// Mirror of the frozen assignment snapshot readable by native Bevy ECS systems.
#[derive(Resource, Debug, Clone, Default)]
pub struct ActiveExperiments(pub ResolvedAssignmentSnapshot);

impl ActiveExperiments {
    pub fn is_active(&self, exp_id: &str) -> bool {
        self.0.active_layers.values().any(|a| a.exp_id == exp_id)
    }

    pub fn is_variant_active(&self, exp_id: &str, variant_id: &str) -> bool {
        self.0
            .active_layers
            .values()
            .any(|a| a.exp_id == exp_id && a.variant_id == variant_id)
    }

    pub fn param(&self, key: &str) -> Option<&Value> {
        self.0.effective_params.get(key)
    }
}

/// Trait implemented by native Rust ECS experiment sub-crates (Tier 2 / Tier 3).
///
/// Core crates never depend on experiment crates; the outer assembly binary enables
/// optional Cargo features and registers matching [`ExperimentSlotPlugin`] impls.
pub trait ExperimentSlotPlugin: Send + Sync {
    fn exp_id(&self) -> &'static str;
    fn layer_id(&self) -> &'static str;
    fn slot_id(&self) -> Option<&'static str> {
        None
    }
    fn register(&self, app: &mut bevy::app::App);
}

/// Bevy run condition guarding native Rust experiment `SystemSet`s.
pub fn experiment_active(
    exp_id: &'static str,
) -> impl Fn(Option<Res<ActiveExperiments>>) -> bool + Clone {
    move |res: Option<Res<ActiveExperiments>>| res.is_some_and(|r| r.is_active(exp_id))
}

/// Fail-closed blast-radius guard enforced on scripts belonging to an experiment scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeatureAccessScope {
    pub exp_id: String,
    pub layer_id: String,
    pub reads_components: BTreeSet<String>,
    pub writes_components: BTreeSet<String>,
    pub reads_resources: BTreeSet<String>,
    pub writes_resources: BTreeSet<String>,
    pub reads_parameters: BTreeSet<String>,
    pub emits_events: BTreeSet<String>,
    pub subscribes_events: BTreeSet<String>,
}

impl FeatureAccessScope {
    pub fn from_manifest(manifest: &FeatureManifest) -> Self {
        let br = &manifest.blast_radius;
        let mut reads_parameters: BTreeSet<String> = br.reads_parameters.iter().cloned().collect();
        for v in &manifest.experiment.variants {
            for k in v.params.keys() {
                reads_parameters.insert(k.clone());
            }
        }
        Self {
            exp_id: manifest.feature.id.clone(),
            layer_id: manifest.experiment.layer.clone(),
            reads_components: br.reads_components.iter().cloned().collect(),
            writes_components: br.writes_components.iter().cloned().collect(),
            reads_resources: br.reads_resources.iter().cloned().collect(),
            writes_resources: br.writes_resources.iter().cloned().collect(),
            reads_parameters,
            emits_events: br.emits_events.iter().cloned().collect(),
            subscribes_events: br.subscribes_events.iter().cloned().collect(),
        }
    }

    fn violation(&self, access: &str, target: &str) -> EngineError {
        EngineError::permission_denied(
            "",
            format!(
                "experiment `{}` attempted undeclared {access} on `{target}`",
                self.exp_id
            ),
        )
        .with_hint(format!(
            "declare `{target}` in experiments/active/{}/feature.toml under [blast_radius]",
            self.exp_id
        ))
        .with_details(json!({
            "reason": "scope_violation",
            "scope": self.exp_id,
            "layer": self.layer_id,
            "access": access,
            "target": target,
        }))
    }
}

/// Idempotent exposure record emitted when a parameter or feature scope is actually triggered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExposureEvent {
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
    pub exp_id: String,
    pub variant_id: String,
    pub layer_id: String,
    pub trigger: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachedFeatureScope {
    pub exp_id: String,
    pub variant_id: String,
    pub layer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    pub script_ids: Vec<String>,
    pub attached_at_rev: u64,
}

/// Runtime experiment controller stored on [`crate::ctx::Session`].
#[derive(Debug, Default)]
pub struct ExperimentRuntime {
    pub catalog: Option<ExperimentCatalog>,
    pub flows: Option<FlowCatalog>,
    pub features: Vec<FeatureManifest>,
    pub tombstones: TombstoneLedger,
    pub diversion_ctx: DiversionContext,
    pub snapshot: ResolvedAssignmentSnapshot,
    pub attached_scopes: BTreeMap<String, AttachedFeatureScope>,
    pub scopes_by_script: BTreeMap<String, FeatureAccessScope>,
    pub active_scope_override: Option<String>,
    pub exposures: Vec<ExposureEvent>,
    exposure_keys: BTreeSet<(String, String, String, String)>,
    pub trace_enabled: bool,
    pub trace_events: Vec<CausalTraceEvent>,
    pub max_trace_events: usize,
}

impl ExperimentRuntime {
    pub fn new() -> Self {
        Self {
            max_trace_events: 10_000,
            ..Default::default()
        }
    }

    /// Load `experiments/{catalog,flows,tombstones}.toml` and `experiments/active/*/feature.toml`
    /// if present under `project_root`. Missing `experiments/` is a silent no-op.
    pub fn load_from_project(project_root: &Path) -> Result<Option<Self>, EngineError> {
        let exp_dir = project_root.join("experiments");
        let catalog_path = exp_dir.join("catalog.toml");
        if !catalog_path.is_file() {
            return Ok(None);
        }
        let cat_raw = std::fs::read_to_string(&catalog_path)
            .map_err(|e| EngineError::io(catalog_path.display(), &e))?;
        let catalog: ExperimentCatalog = toml::from_str(&cat_raw).map_err(|e| {
            EngineError::invalid_params(format!("invalid experiments/catalog.toml: {e}"))
        })?;

        let flows_path = exp_dir.join("flows.toml");
        let flows = if flows_path.is_file() {
            let raw = std::fs::read_to_string(&flows_path)
                .map_err(|e| EngineError::io(flows_path.display(), &e))?;
            Some(toml::from_str::<FlowCatalog>(&raw).map_err(|e| {
                EngineError::invalid_params(format!("invalid experiments/flows.toml: {e}"))
            })?)
        } else {
            None
        };

        let tomb_path = exp_dir.join("tombstones.toml");
        let tombstones = if tomb_path.is_file() {
            let raw = std::fs::read_to_string(&tomb_path)
                .map_err(|e| EngineError::io(tomb_path.display(), &e))?;
            toml::from_str::<TombstoneLedger>(&raw).map_err(|e| {
                EngineError::invalid_params(format!("invalid experiments/tombstones.toml: {e}"))
            })?
        } else {
            TombstoneLedger::default()
        };

        let mut features = Vec::new();
        let active_dir = exp_dir.join("active");
        if active_dir.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(&active_dir)
                .map_err(|e| EngineError::io(active_dir.display(), &e))?
                .flatten()
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let manifest_path = entry.path().join("feature.toml");
                if manifest_path.is_file() {
                    let raw = std::fs::read_to_string(&manifest_path)
                        .map_err(|e| EngineError::io(manifest_path.display(), &e))?;
                    let feat: FeatureManifest = toml::from_str(&raw).map_err(|e| {
                        EngineError::invalid_params(format!(
                            "invalid {}: {e}",
                            manifest_path.display()
                        ))
                    })?;
                    features.push(feat);
                }
            }
        }

        let mut rt = Self::new();
        rt.diversion_ctx = DiversionContext {
            diversion_id: std::env::var("PURE_DIVERSION_ID").unwrap_or_else(|_| "local-dev".into()),
            ..Default::default()
        };
        rt.snapshot = DiversionEngine::resolve(&catalog, &features, &rt.diversion_ctx);
        for feat in &features {
            if feat.feature.state == FeatureState::Active {
                rt.register_feature_scripts(feat);
            }
        }
        rt.catalog = Some(catalog);
        rt.flows = flows;
        rt.features = features;
        rt.tombstones = tombstones;
        Ok(Some(rt))
    }

    pub fn configure(
        &mut self,
        catalog: ExperimentCatalog,
        features: Vec<FeatureManifest>,
        diversion_id: impl Into<String>,
    ) {
        self.diversion_ctx = DiversionContext {
            diversion_id: diversion_id.into(),
            ..Default::default()
        };
        self.snapshot = DiversionEngine::resolve(&catalog, &features, &self.diversion_ctx);
        self.scopes_by_script.clear();
        for feat in &features {
            if feat.feature.state == FeatureState::Active {
                self.register_feature_scripts(feat);
            }
        }
        self.catalog = Some(catalog);
        self.features = features;
    }

    fn register_feature_scripts(&mut self, feat: &FeatureManifest) {
        let scope = FeatureAccessScope::from_manifest(feat);
        for v in &feat.experiment.variants {
            if v.implementation != "none" && !v.implementation.is_empty() {
                let norm = v.implementation.replace('\\', "/");
                let full = format!("experiments/active/{}/{norm}", feat.feature.id);
                self.scopes_by_script.insert(full, scope.clone());
            }
        }
    }

    /// Resolve the active [`FeatureAccessScope`] for `origin`, if any.
    /// Non-experiment scripts return `None` (ADR-0007 unaffected).
    pub fn scope_for_origin(&self, origin: &Origin) -> Option<&FeatureAccessScope> {
        if let Origin::Script { script, .. } = origin {
            let norm = script.replace('\\', "/");
            if let Some(scope) = self.scopes_by_script.get(&norm) {
                return Some(scope);
            }
            if let Some(rest) = norm.strip_prefix("experiments/active/")
                && let Some(exp_id) = rest.split('/').next()
            {
                return self.scope_for_exp(exp_id);
            }
        }
        None
    }

    pub fn scope_for_exp(&self, exp_id: &str) -> Option<&FeatureAccessScope> {
        self.scopes_by_script.values().find(|s| s.exp_id == exp_id)
    }

    /// Infer active experiment scope id from `origin`, used to tag owned entities/assets.
    pub fn exp_id_for_origin(&self, origin: &Origin) -> Option<String> {
        if let Some(ovr) = &self.active_scope_override {
            return Some(ovr.clone());
        }
        self.scope_for_origin(origin).map(|s| s.exp_id.clone())
    }

    /// Fail-closed check for component writes from an experiment origin.
    pub fn check_component_write(
        &self,
        origin: &Origin,
        component: &str,
    ) -> Result<(), EngineError> {
        let Some(scope) = self.scope_for_origin(origin) else {
            return Ok(());
        };
        if scope.writes_components.contains(component) {
            return Ok(());
        }
        Err(scope.violation("write_component", component))
    }

    /// Fail-closed check for component reads from an experiment origin.
    pub fn check_component_read(
        &self,
        origin: &Origin,
        component: &str,
    ) -> Result<(), EngineError> {
        let Some(scope) = self.scope_for_origin(origin) else {
            return Ok(());
        };
        if scope.reads_components.contains(component) || scope.writes_components.contains(component)
        {
            return Ok(());
        }
        Err(scope.violation("read_component", component))
    }

    /// Fail-closed check for resource reads/writes from an experiment origin.
    pub fn check_resource_access(
        &self,
        origin: &Origin,
        resource: &str,
        write: bool,
    ) -> Result<(), EngineError> {
        let Some(scope) = self.scope_for_origin(origin) else {
            return Ok(());
        };
        let ok = if write {
            scope.writes_resources.contains(resource)
        } else {
            scope.reads_resources.contains(resource) || scope.writes_resources.contains(resource)
        };
        if ok {
            return Ok(());
        }
        Err(scope.violation(
            if write {
                "write_resource"
            } else {
                "read_resource"
            },
            resource,
        ))
    }

    /// Fail-closed check for parameter reads from an experiment origin.
    pub fn check_param_read(&self, origin: &Origin, param: &str) -> Result<(), EngineError> {
        let Some(scope) = self.scope_for_origin(origin) else {
            return Ok(());
        };
        if scope.reads_parameters.contains(param) {
            return Ok(());
        }
        // Also allow parameters owned by the experiment's own layer.
        if let Some(cat) = &self.catalog
            && cat
                .parameters
                .get(param)
                .is_some_and(|p| p.layer == scope.layer_id)
        {
            return Ok(());
        }
        Err(scope.violation("read_parameter", param))
    }

    /// Apply an updated assignment snapshot respecting `FreezeScope`.
    /// Layers frozen more strictly than `boundary` keep their existing assignment.
    pub fn apply_snapshot_at_boundary(
        &mut self,
        incoming: ResolvedAssignmentSnapshot,
        boundary: FreezeScope,
    ) {
        let Some(cat) = &self.catalog else {
            self.snapshot = incoming;
            return;
        };
        let rank = |s: FreezeScope| -> u8 {
            match s {
                FreezeScope::Match => 0,
                FreezeScope::Session => 1,
                FreezeScope::Boot => 2,
                FreezeScope::SaveSlot => 3,
            }
        };
        let boundary_rank = rank(boundary);

        let mut next_layers: BTreeMap<String, ActiveLayerAssignment> = BTreeMap::new();
        for (layer_id, spec) in &cat.layers {
            if rank(spec.freeze_scope) > boundary_rank {
                // Keep frozen layer untouched.
                if let Some(prev) = self.snapshot.active_layers.get(layer_id) {
                    next_layers.insert(layer_id.clone(), prev.clone());
                }
            } else if let Some(new_a) = incoming.active_layers.get(layer_id) {
                next_layers.insert(layer_id.clone(), new_a.clone());
            }
        }
        let mut next_params = self.snapshot.effective_params.clone();
        for (param_key, pspec) in &cat.parameters {
            let freeze = cat
                .layers
                .get(&pspec.layer)
                .map(|l| l.freeze_scope)
                .unwrap_or(FreezeScope::Match);
            if rank(freeze) <= boundary_rank
                && let Some(v) = incoming.effective_params.get(param_key)
            {
                next_params.insert(param_key.clone(), v.clone());
            }
        }
        let mut next_slots = self.snapshot.effective_slots.clone();
        for (slot_key, sspec) in &cat.slots {
            let freeze = cat
                .layers
                .get(&sspec.layer)
                .map(|l| l.freeze_scope)
                .unwrap_or(FreezeScope::Match);
            if rank(freeze) <= boundary_rank
                && let Some(v) = incoming.effective_slots.get(slot_key)
            {
                next_slots.insert(slot_key.clone(), v.clone());
            }
        }

        self.snapshot = ResolvedAssignmentSnapshot {
            catalog_version: incoming.catalog_version,
            diversion_id: incoming.diversion_id,
            snapshot_hash: incoming.snapshot_hash,
            selected_domains: incoming.selected_domains,
            active_layers: next_layers,
            effective_params: next_params,
            effective_slots: next_slots,
            overridden: incoming.overridden,
        };
    }

    /// Override a layer's assignment (debug / headless verification only).
    pub fn override_layer(
        &mut self,
        layer_id: &str,
        exp_id: &str,
        variant_id: &str,
    ) -> Result<ResolvedAssignmentSnapshot, EngineError> {
        let cat = self
            .catalog
            .as_ref()
            .ok_or_else(|| EngineError::invalid_state("no experiment catalog is loaded"))?;
        if !cat.layers.contains_key(layer_id) {
            return Err(EngineError::not_found("layer", layer_id));
        }
        let feat = self
            .features
            .iter()
            .find(|f| f.feature.id == exp_id)
            .ok_or_else(|| EngineError::not_found("experiment", exp_id))?;
        if !feat.experiment.variants.iter().any(|v| v.id == variant_id) {
            return Err(EngineError::not_found("variant", variant_id));
        }
        self.diversion_ctx.overrides.insert(
            layer_id.to_string(),
            VariantOverride {
                exp_id: exp_id.to_string(),
                variant_id: variant_id.to_string(),
            },
        );
        self.snapshot = DiversionEngine::resolve(cat, &self.features, &self.diversion_ctx);
        Ok(self.snapshot.clone())
    }

    /// Idempotently record exposure for an actually triggered experiment/variant.
    #[allow(clippy::too_many_arguments)]
    pub fn record_exposure(
        &mut self,
        session_id: &str,
        sim_step: u64,
        world_rev: u64,
        exp_id: &str,
        variant_id: &str,
        layer_id: &str,
        trigger: &str,
    ) {
        let key = (
            session_id.to_string(),
            exp_id.to_string(),
            variant_id.to_string(),
            layer_id.to_string(),
        );
        if !self.exposure_keys.insert(key) {
            return;
        }
        self.exposures.push(ExposureEvent {
            session_id: session_id.to_string(),
            sim_step,
            world_rev,
            exp_id: exp_id.to_string(),
            variant_id: variant_id.to_string(),
            layer_id: layer_id.to_string(),
            trigger: trigger.to_string(),
        });
        self.record_trace(
            session_id,
            sim_step,
            world_rev,
            exp_id,
            TraceAction::ParamExposure,
            trigger,
        );
    }

    /// Record a causal trace event when tracing is enabled (zero allocation when disabled).
    pub fn record_trace(
        &mut self,
        session_id: &str,
        sim_step: u64,
        world_rev: u64,
        scope_id: &str,
        action: TraceAction,
        target: &str,
    ) {
        if !self.trace_enabled {
            return;
        }
        if self.trace_events.len() >= self.max_trace_events.max(1) {
            self.trace_events.remove(0);
        }
        self.trace_events.push(CausalTraceEvent {
            session_id: session_id.to_string(),
            sim_step,
            world_rev,
            scope_id: scope_id.to_string(),
            action,
            target: target.to_string(),
        });
    }
}

/// Tag `entity` with an experiment scope owner so `detach_scope` cleans it up.
pub fn mark_entity_scope(world: &mut World, entity: bevy::ecs::entity::Entity, exp_id: &str) {
    let key = ScopeId::Experiment(exp_id.to_string()).owner_key();
    let Ok(mut e) = world.get_entity_mut(entity) else {
        return;
    };
    let mut owners = e
        .get::<ScriptOwned>()
        .map(|s| s.0.clone())
        .unwrap_or_default();
    if !owners.iter().any(|o| o == &key) {
        owners.push(key);
        e.insert(ScriptOwned(owners));
    }
}

/// Decrement ownership for `exp:<exp_id>` (and any script IDs belonging to that detached
/// scope), despawning entities and freeing runtime assets whose owner list becomes empty.
/// Co-ownership by unrelated scripts is preserved.
pub fn cleanup_scope_world(
    world: &mut World,
    exp_id: &str,
    extra_script_ids: &[String],
) -> (usize, usize) {
    let key = ScopeId::Experiment(exp_id.to_string()).owner_key();
    let mut keys: BTreeSet<String> = extra_script_ids
        .iter()
        .map(|s| s.replace('\\', "/"))
        .collect();
    keys.insert(key);
    let mut victims = Vec::new();
    let mut updates = Vec::new();
    let mut q =
        bevy::ecs::query::QueryState::<(bevy::ecs::entity::Entity, &ScriptOwned)>::new(world);
    for (ent, owned) in q.iter(world) {
        if owned.0.iter().any(|o| keys.contains(o)) {
            let remaining: Vec<String> = owned
                .0
                .iter()
                .filter(|o| !keys.contains(*o))
                .cloned()
                .collect();
            if remaining.is_empty() {
                victims.push(ent);
            } else {
                updates.push((ent, remaining));
            }
        }
    }
    for (ent, remaining) in updates {
        if let Ok(mut e) = world.get_entity_mut(ent) {
            e.insert(ScriptOwned(remaining));
        }
    }
    let mut despawned = 0usize;
    for ent in victims {
        if world.despawn(ent) {
            despawned += 1;
        }
    }

    let mut freed_assets = 0usize;
    let mut asset_keys = Vec::new();
    if let Some(assets) = world.get_resource::<RuntimeAssets>() {
        for owner in &keys {
            asset_keys.extend(assets.keys_owned_by(owner));
        }
    }
    asset_keys.sort();
    asset_keys.dedup();
    if let Some(mut assets) = world.get_resource_mut::<RuntimeAssets>() {
        for k in asset_keys {
            if assets.remove(&k).is_some() {
                freed_assets += 1;
            }
        }
    }
    (despawned, freed_assets)
}

/// Sync the Bevy `ActiveExperiments` resource with the current snapshot.
pub fn sync_active_experiments(world: &mut World, snapshot: ResolvedAssignmentSnapshot) {
    if let Some(mut res) = world.get_resource_mut::<ActiveExperiments>() {
        res.0 = snapshot;
    } else {
        world.insert_resource(ActiveExperiments(snapshot));
    }
}
