//! Authoritative state governance, content-addressed `CheckpointRing` memory pool,
//! high-fidelity checkpoint capture, and two-phase atomic world restore (ADR-0009).

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use bevy::{
    ecs::{entity::Entity, hierarchy::ChildOf, name::Name, reflect::AppTypeRegistry, world::World},
    input::{
        ButtonInput,
        keyboard::KeyCode,
        mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseButton},
    },
    time::{Fixed, Time, Virtual},
    transform::components::{GlobalTransform, Transform},
    ui::UiTargetCamera,
    ui_widgets::Button,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{
    EngineError,
    replay::{
        AssetRecipe, CHECKPOINT_FORMAT, CHECKPOINT_VERSION, CheckpointEntity, CheckpointV1,
        ClockSnapshot, ExperimentStateSnapshot, InputSnapshot, StateHashBreakdown,
        canonical_json_bytes,
    },
};

use crate::{
    caps::{
        asset as caps_asset,
        components::{self, Class},
        scene::remap_entities,
        types,
        world::agent_entities,
    },
    ctx::EngineCtx,
    data_store::{self, DeterministicRngRes, GameDataStore},
    engine::{PureEntityKey, ScriptOwned},
    entity_id,
    events::EventQueue,
    runtime_assets::RuntimeAssets,
    type_index::{TypeEntry, TypeKind},
};

/// Whitelisted reflectable global resources included in authoritative checkpoints.
pub const CHECKPOINT_RESOURCES: &[&str] = &["ClearColor", "GlobalAmbientLight"];

// ------------------------------------------------------------------ Memory Ring (D4)

#[derive(Debug, Clone)]
struct CheckpointBlob {
    checkpoint: CheckpointV1,
    bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RingSlot {
    pub slot_id: String,
    pub sim_step: u64,
    pub frame: u64,
    pub blob_hash: String,
    pub journal_line: usize,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointRingStats {
    pub slots_used: usize,
    pub pinned_slots: usize,
    pub unique_blobs: usize,
    pub bytes_used: u64,
    pub evicted_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_min_step: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_max_step: Option<u64>,
}

/// Content-addressed bounded memory pool for in-process checkpoints and flight recorder
/// keyframes (ADR-0009 §3).
///
/// Enforces both `max_checkpoint_slots` and `max_checkpoint_bytes`. Oldest non-pinned
/// slots are evicted first while keeping the remaining rolling window coherent.
#[derive(Debug, Default)]
pub struct CheckpointRing {
    blobs: BTreeMap<String, Arc<CheckpointBlob>>,
    slots: VecDeque<RingSlot>,
    seq: u64,
    evicted_count: u64,
    /// Maps each entity ID spawned by the most recent restore back to the checkpoint ID it originated from.
    live_to_origin: HashMap<String, String>,
}

impl CheckpointRing {
    pub fn bytes_used(&self) -> u64 {
        self.blobs.values().map(|b| b.bytes).sum()
    }

    pub fn slots(&self) -> &VecDeque<RingSlot> {
        &self.slots
    }

    pub fn stats(&self) -> CheckpointRingStats {
        let pinned_slots = self.slots.iter().filter(|s| s.pinned).count();
        let window_min_step = self.slots.iter().map(|s| s.sim_step).min();
        let window_max_step = self.slots.iter().map(|s| s.sim_step).max();
        CheckpointRingStats {
            slots_used: self.slots.len(),
            pinned_slots,
            unique_blobs: self.blobs.len(),
            bytes_used: self.bytes_used(),
            evicted_count: self.evicted_count,
            window_min_step,
            window_max_step,
        }
    }

    /// Insert a checkpoint into the bounded ring buffer.
    ///
    /// Returns `(inserted_slot, new_window_min_step)` so callers (such as the flight
    /// recorder journal) can drop orphaned journal entries older than `new_window_min_step`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        checkpoint: CheckpointV1,
        journal_line: usize,
        pinned: bool,
        label: Option<String>,
        max_slots: usize,
        max_bytes: u64,
    ) -> Result<(RingSlot, Option<u64>), EngineError> {
        let max_slots = max_slots.max(1);
        let max_bytes = max_bytes.max(1);
        let blob_hash = checkpoint.hashes.combined.clone();
        let blob_bytes = if let Some(existing) = self.blobs.get(&blob_hash) {
            existing.bytes
        } else {
            let val = serde_json::to_value(&checkpoint).unwrap_or(Value::Null);
            canonical_json_bytes(&val).len() as u64
        };

        if blob_bytes > max_bytes {
            return Err(EngineError::quota_exceeded(
                max_bytes,
                self.bytes_used(),
                blob_bytes,
                "checkpoint_bytes",
            ));
        }

        // Insert blob (deduplicated by hash) and slot.
        let inserted_new_blob = !self.blobs.contains_key(&blob_hash);
        if inserted_new_blob {
            self.blobs.insert(
                blob_hash.clone(),
                Arc::new(CheckpointBlob {
                    checkpoint: checkpoint.clone(),
                    bytes: blob_bytes,
                }),
            );
        }

        self.seq = self.seq.saturating_add(1);
        let slot = RingSlot {
            slot_id: format!("cp-{}", self.seq),
            sim_step: checkpoint.sim_step,
            frame: checkpoint.frame,
            blob_hash: blob_hash.clone(),
            journal_line,
            pinned,
            label,
            bytes: blob_bytes,
        };
        self.slots.push_back(slot.clone());

        // Enforce dual caps by evicting oldest non-pinned slots (never evicting the one just added).
        while self.slots.len() > max_slots || self.bytes_used() > max_bytes {
            let victim_idx = self
                .slots
                .iter()
                .enumerate()
                .take(self.slots.len().saturating_sub(1))
                .find(|(_, s)| !s.pinned)
                .map(|(i, _)| i);
            let Some(idx) = victim_idx else {
                // Roll back the just-inserted slot so pinned bookmarks are never violated.
                self.slots.pop_back();
                self.gc_blobs();
                return Err(EngineError::quota_exceeded(
                    if self.slots.len() >= max_slots {
                        max_slots as u64
                    } else {
                        max_bytes
                    },
                    if self.slots.len() >= max_slots {
                        self.slots.len() as u64
                    } else {
                        self.bytes_used()
                    },
                    if self.slots.len() >= max_slots {
                        1
                    } else {
                        blob_bytes
                    },
                    if self.slots.len() >= max_slots {
                        "checkpoint_slots"
                    } else {
                        "checkpoint_bytes"
                    },
                ));
            };
            self.slots.remove(idx);
            self.evicted_count = self.evicted_count.saturating_add(1);
            self.gc_blobs();
        }

        let min_step = self.slots.iter().map(|s| s.sim_step).min();
        Ok((slot, min_step))
    }

    pub fn get_slot(&self, slot_id: &str) -> Option<(&RingSlot, &CheckpointV1)> {
        let slot = self.slots.iter().find(|s| s.slot_id == slot_id)?;
        let blob = self.blobs.get(&slot.blob_hash)?;
        Some((slot, &blob.checkpoint))
    }

    pub fn get_blob(&self, blob_hash: &str) -> Option<&CheckpointV1> {
        self.blobs.get(blob_hash).map(|b| &b.checkpoint)
    }

    pub fn latest(&self) -> Option<(&RingSlot, &CheckpointV1)> {
        let slot = self.slots.back()?;
        let blob = self.blobs.get(&slot.blob_hash)?;
        Some((slot, &blob.checkpoint))
    }

    /// Find the highest-step slot whose `sim_step <= target_step`.
    pub fn find_latest_at_or_before(&self, target_step: u64) -> Option<(&RingSlot, &CheckpointV1)> {
        let slot = self
            .slots
            .iter()
            .filter(|s| s.sim_step <= target_step)
            .max_by_key(|s| (s.sim_step, s.journal_line))?;
        let blob = self.blobs.get(&slot.blob_hash)?;
        Some((slot, &blob.checkpoint))
    }

    pub fn clear_unpinned(&mut self) {
        self.slots.retain(|s| s.pinned);
        self.gc_blobs();
    }

    pub fn clear_all(&mut self) {
        self.slots.clear();
        self.blobs.clear();
    }

    fn gc_blobs(&mut self) {
        let live: HashSet<&str> = self.slots.iter().map(|s| s.blob_hash.as_str()).collect();
        self.blobs.retain(|hash, _| live.contains(hash.as_str()));
    }
}

// ------------------------------------------------------------------ Capture (D1 + D2)

fn capture_clock(ctx: &mut EngineCtx) -> ClockSnapshot {
    let (paused, fixed_dt_override) = {
        let s = ctx.session();
        (s.paused, s.fixed_dt)
    };
    let world = ctx.world();
    let (virtual_elapsed_nanos, max_delta_nanos, time_scale) = world
        .get_resource::<Time<Virtual>>()
        .map(|t| {
            (
                t.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                t.max_delta().as_nanos().min(u64::MAX as u128) as u64,
                t.relative_speed() as f64,
            )
        })
        .unwrap_or((0, 250_000_000, 1.0));
    let (fixed_delta_nanos, fixed_overstep_nanos) = world
        .get_resource::<Time<Fixed>>()
        .map(|t| {
            (
                t.timestep().as_nanos().min(u64::MAX as u128) as u64,
                t.overstep().as_nanos().min(u64::MAX as u128) as u64,
            )
        })
        .unwrap_or((16_666_667, 0));
    ClockSnapshot {
        virtual_elapsed_nanos,
        fixed_delta_nanos,
        fixed_overstep_nanos,
        max_delta_nanos,
        time_scale,
        paused,
        fixed_dt_override,
    }
}

fn capture_input(world: &World) -> InputSnapshot {
    let mut keys: Vec<String> = world
        .get_resource::<ButtonInput<KeyCode>>()
        .map(|b| b.get_pressed().map(|k| format!("{k:?}")).collect())
        .unwrap_or_default();
    keys.sort();
    let mut mouse_buttons: Vec<String> = world
        .get_resource::<ButtonInput<MouseButton>>()
        .map(|b| b.get_pressed().map(|m| format!("{m:?}")).collect())
        .unwrap_or_default();
    mouse_buttons.sort();
    InputSnapshot {
        keys,
        mouse_buttons,
    }
}

fn capture_resources(
    world: &World,
    types: &crate::caps::Types,
) -> Result<BTreeMap<String, Value>, EngineError> {
    let mut out = BTreeMap::new();
    for &res_name in CHECKPOINT_RESOURCES {
        let Ok(entry) = types.index.resolve_kind(res_name, TypeKind::Resource) else {
            continue;
        };
        let Some(component_id) = world.components().get_id(entry.type_id) else {
            continue;
        };
        let Some(entity) = world.resource_entities().get(component_id) else {
            continue;
        };
        if let Some(value) = components::read_exact(world, types, entity, entry)? {
            out.insert(entry.name.clone(), value);
        }
    }
    Ok(out)
}

/// Capture the full D1 + D2 authoritative simulation state into a lossless `CheckpointV1`.
pub fn capture_checkpoint(
    ctx: &mut EngineCtx,
    include_scripts: bool,
) -> Result<CheckpointV1, EngineError> {
    let (sim_step, frame, world_rev, experiments) = {
        let s = ctx.session();
        let exp_snap = ExperimentStateSnapshot {
            active_snapshot_hash: (!s.experiments.snapshot.snapshot_hash.is_empty())
                .then(|| s.experiments.snapshot.snapshot_hash.clone()),
            overrides: s.experiments.diversion_ctx.overrides.clone(),
        };
        (s.sim_step, s.frame, s.world_rev, exp_snap)
    };
    let clock = capture_clock(ctx);

    let types = types(ctx.world());
    let (entities, resources, runtime_assets, input, data_store, rng_streams, mut warnings) = {
        let world: &World = ctx.world();
        let selected = agent_entities(world);
        let mut rows = Vec::with_capacity(selected.len());
        for entity in selected {
            let names: Vec<String> = components::names_of(world, &types, entity, false)
                .into_iter()
                .filter(|name| !matches!(name.as_str(), "ChildOf" | "Children" | "GlobalTransform"))
                .collect();
            let (mut comps, _) = components::read_named_exact(world, &types, entity, &names)?;
            comps.remove("ChildOf");
            comps.remove("Children");
            comps.remove("GlobalTransform");
            let reference = world.get_entity(entity).ok();
            let logical_key = reference
                .and_then(|r| r.get::<PureEntityKey>())
                .map(|k| k.0.clone())
                .filter(|s| !s.is_empty());
            let name = reference
                .and_then(|r| r.get::<Name>())
                .map(|n| n.as_str().to_string());
            let parent = reference
                .and_then(|r| r.get::<ChildOf>())
                .map(|c| entity_id::encode(c.parent()));
            let owners = reference
                .and_then(|r| r.get::<ScriptOwned>())
                .map(|o| o.0.clone())
                .unwrap_or_default();
            let ui_button = reference.is_some_and(|r| r.contains::<Button>());
            let ui_target_camera = reference
                .and_then(|r| r.get::<UiTargetCamera>())
                .map(|c| entity_id::encode(c.entity()));
            rows.push(CheckpointEntity {
                entity: entity_id::encode(entity),
                logical_key,
                name,
                parent,
                owners,
                ui_button,
                ui_target_camera,
                components: comps,
            });
        }

        let resources = capture_resources(world, &types)?;
        let runtime_assets = world
            .get_resource::<RuntimeAssets>()
            .map(RuntimeAssets::export_snapshot)
            .unwrap_or_default();
        let mut warnings = Vec::new();
        for rec in &runtime_assets.entries {
            if rec.recipe.is_none() {
                warnings.push(format!(
                    "runtime asset `{}` has no creation recipe and cannot be recreated cross-process",
                    rec.key
                ));
            }
        }
        let input = capture_input(world);
        let data_store = world
            .get_resource::<GameDataStore>()
            .map(GameDataStore::export)
            .unwrap_or_default();
        let rng_streams = world
            .get_resource::<DeterministicRngRes>()
            .map(DeterministicRngRes::export)
            .unwrap_or_default();
        (
            rows,
            resources,
            runtime_assets,
            input,
            data_store,
            rng_streams,
            warnings,
        )
    };

    let script_states = if include_scripts && !ctx.session().vm_busy {
        ctx.with_vm(|ctx, hub| hub.collect_snapshots(ctx))?
    } else {
        if include_scripts && ctx.session().vm_busy {
            warnings.push(
                "script snapshot hooks skipped because capture occurred inside a script callback"
                    .to_string(),
            );
        }
        BTreeMap::new()
    };

    let mut checkpoint = CheckpointV1 {
        format: CHECKPOINT_FORMAT.to_string(),
        version: CHECKPOINT_VERSION,
        sim_step,
        frame,
        world_rev,
        clock,
        input,
        runtime_assets,
        entities,
        resources,
        data_store,
        rng_streams,
        script_states,
        experiments,
        warnings,
        hashes: StateHashBreakdown::default(),
    };
    checkpoint.compute_hashes();
    Ok(checkpoint)
}

// ------------------------------------------------------------------ Two-Phase Atomic Restore

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RestoreReport {
    pub restored_entities: usize,
    pub restored_runtime_assets: usize,
    pub restored_resources: usize,
    pub sim_step: u64,
    pub world_rev: u64,
    pub state_hash: String,
    pub entity_map: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmanaged_scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn build_script_entity_map(
    entity_map: &BTreeMap<String, String>,
    prev_live_to_origin: &HashMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = entity_map.clone();
    for (prev_live, origin) in prev_live_to_origin {
        if let Some(new_id) = entity_map.get(origin) {
            out.entry(prev_live.clone())
                .or_insert_with(|| new_id.clone());
        }
    }
    out
}

struct PlannedEntity<'a> {
    old: String,
    logical_key: Option<String>,
    name: Option<String>,
    parent: Option<String>,
    owners: Vec<String>,
    ui_button: bool,
    ui_target_camera: Option<String>,
    rust: Vec<(&'a TypeEntry, Value)>,
    scripts: Vec<(String, Value)>,
}

fn check_parent_cycles(entities: &[CheckpointEntity]) -> Result<(), EngineError> {
    let parent_by_id: HashMap<&str, Option<&str>> = entities
        .iter()
        .map(|e| (e.entity.as_str(), e.parent.as_deref()))
        .collect();
    for e in entities {
        let mut seen = HashSet::new();
        seen.insert(e.entity.as_str());
        let mut cur = e.parent.as_deref();
        while let Some(p) = cur {
            if !parent_by_id.contains_key(p) {
                return Err(EngineError::param_error(
                    "entities",
                    format!(
                        "entity `{}` references parent `{p}`, which is not part of this checkpoint",
                        e.entity
                    ),
                    None,
                ));
            }
            if !seen.insert(p) {
                return Err(EngineError::param_error(
                    "entities",
                    format!("parent cycle detected involving entity `{}`", e.entity),
                    None,
                )
                .with_details(json!({ "reason": "parent_cycle", "entity": e.entity })));
            }
            cur = parent_by_id.get(p).copied().flatten();
        }
    }
    Ok(())
}

fn restore_time_resources(world: &mut World, clock: &ClockSnapshot) {
    let virtual_elapsed = Duration::from_nanos(clock.virtual_elapsed_nanos);
    let max_delta = Duration::from_nanos(clock.max_delta_nanos.max(1));
    let fixed_delta = Duration::from_nanos(clock.fixed_delta_nanos.max(1));
    let fixed_overstep = Duration::from_nanos(clock.fixed_overstep_nanos);

    let mut vt = Time::<Virtual>::default();
    // Temporarily disable clamping/scaling so elapsed time restores verbatim even when > max_delta.
    vt.set_max_delta(Duration::MAX);
    vt.set_relative_speed(1.0);
    if !virtual_elapsed.is_zero() {
        vt.advance_by(virtual_elapsed);
        vt.advance_by(Duration::ZERO);
    }
    vt.set_max_delta(max_delta);
    vt.set_relative_speed(clock.time_scale as f32);
    let generic = vt.as_generic();
    world.insert_resource(vt);
    world.insert_resource(generic);

    let mut ft = Time::<Fixed>::from_duration(fixed_delta);
    if !fixed_overstep.is_zero() {
        ft.accumulate_overstep(fixed_overstep);
    }
    world.insert_resource(ft);
}

/// Immediately recompute `GlobalTransform` for restored entities so spatial queries and
/// observations are consistent even before the next Phase 5 `TransformSystems::Propagate`.
fn sync_restored_global_transforms(world: &mut World, restored: &[Entity]) {
    let mut updates: Vec<(Entity, GlobalTransform)> = Vec::with_capacity(restored.len());
    for &entity in restored {
        if world.get::<Transform>(entity).is_none() {
            continue;
        }
        let mut chain = Vec::new();
        let mut cur = Some(entity);
        let mut depth = 0usize;
        while let Some(e) = cur {
            if depth > 256 {
                break;
            }
            depth += 1;
            if let Some(t) = world.get::<Transform>(e) {
                chain.push(*t);
            }
            cur = world.get::<ChildOf>(e).map(ChildOf::parent);
        }
        let mut global = GlobalTransform::IDENTITY;
        for t in chain.into_iter().rev() {
            global = global.mul_transform(t);
        }
        updates.push((entity, global));
    }
    for (entity, global) in updates {
        if let Ok(mut e) = world.get_entity_mut(entity) {
            e.insert(global);
        }
    }
}

/// Two-phase atomic world restore from a `CheckpointV1` (ADR-0009).
///
/// Phase 1 validates format, version, integrity, quotas, recipes, hierarchy, component
/// classifications, input codes, and builds all new assets/components before deleting any
/// existing entity. Any failure leaves the live world 100% unchanged.
pub fn restore_checkpoint(
    ctx: &mut EngineCtx,
    checkpoint: &CheckpointV1,
    reason: &str,
    strict: bool,
) -> Result<RestoreReport, EngineError> {
    // ---- Phase 1: Zero Side-Effect Validation ----
    if checkpoint.format != CHECKPOINT_FORMAT || checkpoint.version != CHECKPOINT_VERSION {
        return Err(EngineError::unsupported(format!(
            "unsupported checkpoint format `{}` v{} (expected `{CHECKPOINT_FORMAT}` v{CHECKPOINT_VERSION})",
            checkpoint.format, checkpoint.version
        ))
        .with_details(json!({
            "reason": "checkpoint_version",
            "found": checkpoint.version,
            "format": checkpoint.format,
        })));
    }
    if !checkpoint.hashes.combined.is_empty() && !checkpoint.verify_integrity() {
        return Err(EngineError::param_error(
            "hashes.combined",
            "checkpoint integrity check failed: state hash does not match checkpoint contents",
            Some("checkpoint may have been corrupted or edited without recomputing hashes".into()),
        ));
    }

    let limits = ctx.session().limits.clone();
    if checkpoint.entities.len() as u64 > limits.max_entities {
        return Err(EngineError::quota_exceeded(
            limits.max_entities,
            0,
            checkpoint.entities.len() as u64,
            "entities",
        ));
    }
    if checkpoint.runtime_assets.entries.len() as u64 > limits.max_runtime_assets {
        return Err(EngineError::quota_exceeded(
            limits.max_runtime_assets,
            0,
            checkpoint.runtime_assets.entries.len() as u64,
            "runtime_assets",
        ));
    }
    let mut est_asset_bytes = 0u64;
    for (i, rec) in checkpoint.runtime_assets.entries.iter().enumerate() {
        let bytes =
            caps_asset::validate_asset_record(rec, &format!("runtime_assets.entries[{i}]"))?;
        est_asset_bytes = est_asset_bytes.saturating_add(bytes);
    }
    if est_asset_bytes > limits.max_runtime_asset_bytes {
        return Err(EngineError::quota_exceeded(
            limits.max_runtime_asset_bytes,
            0,
            est_asset_bytes,
            "runtime_bytes",
        ));
    }
    let data_bytes = data_store::serialized_size(&checkpoint.data_store);
    if data_bytes > limits.max_data_store_bytes {
        return Err(EngineError::quota_exceeded(
            limits.max_data_store_bytes,
            0,
            data_bytes,
            "data_store",
        ));
    }

    let mut seen_ids = HashSet::with_capacity(checkpoint.entities.len());
    for (i, row) in checkpoint.entities.iter().enumerate() {
        if !seen_ids.insert(row.entity.as_str()) {
            return Err(EngineError::param_error(
                format!("entities[{i}].entity"),
                format!("duplicate entity id `{}` in checkpoint", row.entity),
                None,
            ));
        }
    }
    check_parent_cycles(&checkpoint.entities)?;
    for (i, row) in checkpoint.entities.iter().enumerate() {
        if let Some(cam) = &row.ui_target_camera
            && !seen_ids.contains(cam.as_str())
        {
            return Err(EngineError::param_error(
                format!("entities[{i}].ui_target_camera"),
                format!("ui_target_camera `{cam}` is not present in checkpoint"),
                None,
            ));
        }
    }

    let types = types(ctx.world());

    // Pre-parse input codes so bad input names abort before mutating the world.
    let mut parsed_keys = Vec::with_capacity(checkpoint.input.keys.len());
    for (i, k) in checkpoint.input.keys.iter().enumerate() {
        let code: KeyCode =
            components::build_typed(ctx.world(), &types, &json!(k), &format!("input.keys[{i}]"))?;
        parsed_keys.push(code);
    }
    let mut parsed_mouse_buttons = Vec::with_capacity(checkpoint.input.mouse_buttons.len());
    for (i, b) in checkpoint.input.mouse_buttons.iter().enumerate() {
        let button: MouseButton = components::build_typed(
            ctx.world(),
            &types,
            &json!(b),
            &format!("input.mouse_buttons[{i}]"),
        )?;
        parsed_mouse_buttons.push(button);
    }

    // Classify all entity components before mutating anything.
    let mut plan: Vec<PlannedEntity<'_>> = Vec::with_capacity(checkpoint.entities.len());
    for (i, row) in checkpoint.entities.iter().enumerate() {
        let class =
            components::classify_map(&types, ctx.world(), &row.components).map_err(|mut e| {
                e.message = format!("entities[{i}]: {}", e.message);
                e
            })?;
        let mut rust = Vec::new();
        let mut scripts = Vec::new();
        for (name, c) in class {
            let key = name.to_string();
            match c {
                Class::Rust(entry) => rust.push((entry, row.components[&key].clone())),
                Class::Script => scripts.push((key.clone(), row.components[&key].clone())),
            }
        }
        plan.push(PlannedEntity {
            old: row.entity.clone(),
            logical_key: row.logical_key.clone(),
            name: row.name.clone(),
            parent: row.parent.clone(),
            owners: row.owners.clone(),
            ui_button: row.ui_button,
            ui_target_camera: row.ui_target_camera.clone(),
            rust,
            scripts,
        });
    }

    // ---- Phase 2: Transactional Staging & Atomic Commit ----
    let old_entities = agent_entities(ctx.world());
    let saved_runtime_assets = {
        let mut res = ctx.world().resource_mut::<RuntimeAssets>();
        std::mem::take(&mut *res)
    };

    // Rebuild runtime assets in dependency order: Texture/PixelArt/Mesh/Sfx first, then Material2d/Material3d.
    let mut ordered_assets: Vec<&pure_spec::replay::RuntimeAssetRecord> =
        checkpoint.runtime_assets.entries.iter().collect();
    ordered_assets.sort_by_key(|rec| match rec.recipe {
        Some(AssetRecipe::Texture { .. } | AssetRecipe::PixelArt { .. }) => 0u8,
        Some(AssetRecipe::Mesh { .. } | AssetRecipe::Sfx { .. }) => 1u8,
        Some(AssetRecipe::Material2d { .. }) => 2u8,
        Some(AssetRecipe::Material3d { .. }) => 3u8,
        None => 4u8,
    });
    for rec in ordered_assets {
        if let Err(err) = caps_asset::restore_asset_record(ctx, rec) {
            *ctx.world().resource_mut::<RuntimeAssets>() = saved_runtime_assets;
            return Err(err);
        }
    }
    ctx.world()
        .resource_mut::<RuntimeAssets>()
        .set_counters(checkpoint.runtime_assets.counters.clone());

    // Spawn skeleton entities and build ALL components before despawning old entities.
    let mut entity_map: BTreeMap<String, String> = BTreeMap::new();
    let mut entities_by_old: HashMap<String, Entity> = HashMap::with_capacity(plan.len());
    let mut staged: Vec<(Entity, PlannedEntity<'_>)> = Vec::with_capacity(plan.len());
    for item in plan {
        let entity = ctx.world().spawn(()).id();
        entities_by_old.insert(item.old.clone(), entity);
        entity_map.insert(item.old.clone(), entity_id::encode(entity));
        staged.push((entity, item));
    }

    let type_registry = ctx.world().resource::<AppTypeRegistry>().clone();
    let mut built_rows = Vec::with_capacity(staged.len());
    let build_result: Result<(), EngineError> = (|| {
        for (entity, item) in staged {
            let mut built = Vec::with_capacity(item.rust.len());
            for (entry, mut value) in item.rust {
                {
                    let guard = type_registry.read();
                    if let Some(info) = guard.get(entry.type_id).map(|reg| reg.type_info()) {
                        remap_entities(&guard, info, &mut value, &entity_map);
                    }
                }
                let val = components::build(ctx.world(), &types, entry, &value)?;
                built.push((entry, val));
            }
            built_rows.push((
                entity,
                item.logical_key,
                item.name,
                item.parent,
                item.owners,
                item.ui_button,
                item.ui_target_camera,
                built,
                item.scripts,
            ));
        }
        Ok(())
    })();

    if let Err(err) = build_result {
        for (_, entity) in entities_by_old {
            let _ = ctx.world().despawn(entity);
        }
        *ctx.world().resource_mut::<RuntimeAssets>() = saved_runtime_assets;
        return Err(err);
    }

    // Prepare global resources before committing.
    let mut warnings = Vec::new();
    let mut prepared_resources = Vec::new();
    let res_build: Result<(), EngineError> = (|| {
        for (res_name, value) in &checkpoint.resources {
            let entry = types.index.resolve_kind(res_name, TypeKind::Resource)?;
            let Some(cid) = ctx.world().components().get_id(entry.type_id) else {
                warnings.push(format!(
                    "resource `{res_name}` is not present in this mode; skipped during restore"
                ));
                continue;
            };
            let Some(res_ent) = ctx.world().resource_entities().get(cid) else {
                warnings.push(format!(
                    "resource `{res_name}` is not initialized in this mode; skipped during restore"
                ));
                continue;
            };
            let prepared = components::prepare(ctx.world(), &types, res_ent, entry, value)?;
            prepared_resources.push((res_ent, entry, prepared));
        }
        Ok(())
    })();
    if let Err(err) = res_build {
        for (_, entity) in entities_by_old {
            let _ = ctx.world().despawn(entity);
        }
        *ctx.world().resource_mut::<RuntimeAssets>() = saved_runtime_assets;
        return Err(err);
    }

    // ---- Commit Point (infallible) ----
    let mut new_entities_list = Vec::with_capacity(built_rows.len());
    for (entity, logical_key, name, parent, owners, ui_button, ui_target_camera, built, scripts) in
        built_rows
    {
        new_entities_list.push(entity);
        let _ = components::write_all(ctx.world(), &types, entity, &built);
        let script_iter = scripts.iter().map(|(n, v)| (n.as_str(), v));
        let _ = components::write_scripts(ctx.world(), entity, script_iter);
        if let Ok(mut target) = ctx.world().get_entity_mut(entity) {
            if let Some(key) = logical_key.filter(|k| !k.is_empty()) {
                target.insert(PureEntityKey(key));
            }
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                target.insert(Name::new(name));
            }
            if !owners.is_empty() {
                target.insert(ScriptOwned(owners));
            }
            if ui_button {
                target.insert(Button);
            }
            if let Some(old_cam) = ui_target_camera
                && let Some(&new_cam) = entities_by_old.get(old_cam.as_str())
            {
                target.insert(UiTargetCamera(new_cam));
            }
            if let Some(old_parent) = parent
                && let Some(&new_parent) = entities_by_old.get(old_parent.as_str())
            {
                target.insert(ChildOf(new_parent));
            }
        }
    }

    // Remove previous world's agent entities.
    for old_ent in old_entities {
        let _ = ctx.world().despawn(old_ent);
    }

    // Commit global resources.
    let restored_resources = prepared_resources.len();
    for (res_ent, entry, prepared) in prepared_resources {
        let _ = components::write_all(ctx.world(), &types, res_ent, &[(entry, prepared)]);
    }

    // Restore input hold state and clear transient input deltas/events.
    if let Some(mut kb) = ctx.world().get_resource_mut::<ButtonInput<KeyCode>>() {
        kb.reset_all();
        for code in parsed_keys {
            kb.press(code);
        }
        kb.clear();
    }
    if let Some(mut mb) = ctx.world().get_resource_mut::<ButtonInput<MouseButton>>() {
        mb.reset_all();
        for button in parsed_mouse_buttons {
            mb.press(button);
        }
        mb.clear();
    }
    if let Some(mut motion) = ctx.world().get_resource_mut::<AccumulatedMouseMotion>() {
        motion.delta = bevy::math::Vec2::ZERO;
    }
    if let Some(mut scroll) = ctx.world().get_resource_mut::<AccumulatedMouseScroll>() {
        scroll.delta = bevy::math::Vec2::ZERO;
    }
    if let Some(mut eq) = ctx.world().get_resource_mut::<EventQueue>() {
        eq.0.clear();
    }
    if let Some(mut hist) = ctx
        .world()
        .get_resource_mut::<crate::events::EventHistory>()
    {
        hist.entries.clear();
        hist.next_seq = 0;
    }
    if let Some(mut sq) = ctx
        .world()
        .get_resource_mut::<crate::events::ScriptDeliveryQueue>()
    {
        sq.0.clear();
    }
    if let Some(mut va) = ctx
        .world()
        .get_resource_mut::<crate::headless::virtual_audio::VirtualAudioState>()
    {
        va.active.clear();
        va.history.clear();
        va.next_seq = 0;
    }
    if let Some(mut sb) = ctx
        .world()
        .get_resource_mut::<crate::headless::SemanticBaselineStore>()
    {
        sb.last_snapshot = None;
        sb.named.clear();
        sb.last_event_seq = 0;
        sb.last_audio_seq = 0;
    }

    // Restore authoritative data store & deterministic RNG.
    if let Some(mut store) = ctx.world().get_resource_mut::<GameDataStore>() {
        let _ = store.replace_all(checkpoint.data_store.clone(), limits.max_data_store_bytes);
    }
    if let Some(mut rng) = ctx.world().get_resource_mut::<DeterministicRngRes>() {
        rng.replace_all(checkpoint.rng_streams.clone());
    }

    // Restore clock & session simulation counters.
    restore_time_resources(ctx.world(), &checkpoint.clock);
    {
        let session = ctx.session();
        session.sim_step = checkpoint.sim_step;
        session.world_rev = checkpoint.world_rev;
        session.paused = checkpoint.clock.paused;
        session.fixed_dt = checkpoint.clock.fixed_dt_override;
        session.actions.steps = 0;
        session.stepping = false;
        session.scheduled_inputs.clear();
        session.experiments.diversion_ctx.overrides = checkpoint.experiments.overrides.clone();
    }

    // Recompute GlobalTransform immediately (D3 derived state refresh).
    sync_restored_global_transforms(ctx.world(), &new_entities_list);

    // Build script-facing entity_map with aliases from the prior restore's live IDs so
    // restoring the same checkpoint repeatedly (e.g. per-test isolation or save-slot reloads)
    // still remaps handles cached by scripts during earlier restores.
    let script_entity_map = {
        let ring = &mut ctx.session().checkpoints;
        let map = build_script_entity_map(&entity_map, &ring.live_to_origin);
        ring.live_to_origin = entity_map
            .iter()
            .map(|(old_id, new_id)| (new_id.clone(), old_id.clone()))
            .collect();
        map
    };

    // Deliver script restore hooks & state_restored event.
    let unmanaged_scripts = if !ctx.session().vm_busy {
        let unmanaged = ctx
            .with_vm(|ctx, hub| {
                Ok(hub.dispatch_restore(
                    ctx,
                    &checkpoint.script_states,
                    &script_entity_map,
                    checkpoint.sim_step,
                    reason,
                ))
            })
            .unwrap_or_default();
        let _ = ctx.in_vm(|ctx, hub| {
            hub.emit(
                ctx,
                "state_restored",
                json!({
                    "sim_step": checkpoint.sim_step,
                    "reason": reason,
                    "restored_entities": entity_map.len(),
                    "entity_map": script_entity_map,
                }),
            );
        });
        unmanaged
    } else {
        Vec::new()
    };

    if strict && !unmanaged_scripts.is_empty() {
        warnings.push(format!(
            "strict data hygiene: loaded script(s) without `restore` hook: {}",
            unmanaged_scripts.join(", ")
        ));
    }

    let restored_runtime_assets = ctx
        .world()
        .get_resource::<RuntimeAssets>()
        .map_or(0, RuntimeAssets::len);

    Ok(RestoreReport {
        restored_entities: entity_map.len(),
        restored_runtime_assets,
        restored_resources,
        sim_step: checkpoint.sim_step,
        world_rev: checkpoint.world_rev,
        state_hash: checkpoint.hashes.combined.clone(),
        entity_map,
        unmanaged_scripts,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::TestCtx;

    #[test]
    fn high_fidelity_checkpoint_cross_instance_restore_matches_hash_and_preserves_ui_assets_rng() {
        let mut world_a = TestCtx::new();
        let cp_json = world_a
            .with(|ctx, _| {
                let mesh = ctx
                    .call("asset.create_mesh", json!({ "shape": "cube", "size": 2.0 }))
                    .unwrap()["ref"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let tex = ctx
                    .call(
                        "asset.create_texture",
                        json!({ "width": 16, "height": 16, "color": "#2266cc" }),
                    )
                    .unwrap()["ref"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let mat = ctx
                    .call(
                        "asset.create_material_2d",
                        json!({ "color": "#ffffff", "texture": tex }),
                    )
                    .unwrap()["ref"]
                    .as_str()
                    .unwrap()
                    .to_string();
                ctx.call(
                    "world.spawn",
                    json!({
                        "name": "hero",
                        "components": {
                            "PureEntityKey": "hero",
                            "Transform": { "translation": [1.1234567, -2.7654321, 0.0] },
                            "Mesh2d": mesh,
                            "MeshMaterial2d<ColorMaterial>": mat,
                            "Health": { "hp": 87 }
                        }
                    }),
                )
                .unwrap();
                let btn = ctx
                    .call(
                        "ui.button",
                        json!({ "text": "Go", "position": [10, 10], "size": [80, 30] }),
                    )
                    .unwrap()["entity"]
                    .as_str()
                    .unwrap()
                    .to_string();
                ctx.call(
                    "world.set",
                    json!({ "entity": btn, "components": { "PureEntityKey": "go_btn" } }),
                )
                .unwrap();
                ctx.call(
                    "data.set",
                    json!({ "namespace": "game", "key": "score", "value": 99 }),
                )
                .unwrap();
                ctx.call("data.rng_seed", json!({ "stream": "loot", "seed": 777 }))
                    .unwrap();
                let draw1 = ctx
                    .call("data.rng_next", json!({ "stream": "loot", "kind": "u64" }))
                    .unwrap()["value"]
                    .as_u64()
                    .unwrap();
                ctx.call("input.key", json!({ "key": "KeyW", "down": true }))
                    .unwrap();
                ctx.session().sim_step = 40;
                ctx.session().world_rev = 12;

                let cp = ctx
                    .call(
                        "state.checkpoint",
                        json!({ "inline": true, "pinned": true }),
                    )
                    .unwrap();
                let next_draw_a = ctx
                    .call("data.rng_next", json!({ "stream": "loot", "kind": "u64" }))
                    .unwrap()["value"]
                    .as_u64()
                    .unwrap();
                (cp, draw1, next_draw_a)
            })
            .unwrap();

        let (cp_resp, _draw1, next_draw_a) = cp_json;
        let orig_hash = cp_resp["state_hash"].as_str().unwrap().to_string();
        let checkpoint_obj = cp_resp["checkpoint"].clone();

        // Restore into a completely fresh Engine world (cross-process equivalent).
        let mut world_b = TestCtx::new();
        world_b
            .with(|ctx, _| {
                let report = ctx
                    .call("state.restore", json!({ "checkpoint": checkpoint_obj }))
                    .unwrap();
                assert_eq!(report["sim_step"], 40);
                assert_eq!(report["restored_runtime_assets"], 3);

                // Canonical state hash immediately after restore must equal original hash exactly.
                let hash_after = ctx.call("state.hash", json!({})).unwrap();
                assert_eq!(
                    hash_after["state_hash"].as_str().unwrap(),
                    orig_hash,
                    "restored hashes: {:?}",
                    hash_after["hashes"]
                );

                // Exact float precision preserved beyond 6 decimals.
                let hero_id = ctx
                    .call("world.entities", json!({ "name": "hero" }))
                    .unwrap()["entities"][0]["entity"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let hero_ent = entity_id::resolve(ctx.world(), &json!(hero_id)).unwrap();
                let t = ctx.world().get::<Transform>(hero_ent).unwrap();
                assert!((t.translation.x - 1.1234567_f32).abs() < 1e-7);

                // Runtime assets kept exact original keys.
                assert!(
                    ctx.call("asset.inspect", json!({ "ref": "runtime:mesh/1" }))
                        .is_ok()
                );
                assert!(
                    ctx.call("asset.inspect", json!({ "ref": "runtime:texture/1" }))
                        .is_ok()
                );
                assert!(
                    ctx.call("asset.inspect", json!({ "ref": "runtime:material2d/1" }))
                        .is_ok()
                );

                // Held key input & DataStore preserved.
                let keys = ctx.call("input.state", json!({})).unwrap();
                assert_eq!(keys["keys"], json!(["KeyW"]));
                let score = ctx
                    .call("data.get", json!({ "namespace": "game", "key": "score" }))
                    .unwrap();
                assert_eq!(score["value"], 99);

                // Restored UI button fires global observer on `ui.click`.
                let btns = ctx
                    .call("world.query", json!({ "with": ["PureEntityKey"] }))
                    .unwrap();
                let btn_id = btns["matches"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["components"]["PureEntityKey"] == "go_btn")
                    .unwrap()["entity"]
                    .as_str()
                    .unwrap()
                    .to_string();
                ctx.call("ui.click", json!({ "entity": btn_id })).unwrap();
                let queued = &ctx.world().resource::<EventQueue>().0;
                assert!(
                    queued
                        .iter()
                        .any(|(ev, p)| ev == "ui_click" && p["entity"] == btn_id),
                    "expected ui_click after restore, got {queued:?}"
                );

                // Deterministic RNG resumes exact same sequence as world_a.
                let next_draw_b = ctx
                    .call("data.rng_next", json!({ "stream": "loot", "kind": "u64" }))
                    .unwrap()["value"]
                    .as_u64()
                    .unwrap();
                assert_eq!(next_draw_a, next_draw_b);
            })
            .unwrap();
    }

    #[test]
    fn failed_restore_rolls_back_with_zero_world_mutation_and_quotas_enforced() {
        let mut tc = TestCtx::new();
        tc.with(|ctx, _| {
            ctx.call(
                "world.spawn",
                json!({ "name": "survivor", "components": { "Transform": {} } }),
            )
            .unwrap();
            let valid = ctx
                .call("state.checkpoint", json!({ "inline": true }))
                .unwrap()["checkpoint"]
                .clone();

            // Corrupt a runtime asset recipe inside checkpoint and recompute? No: first check tamper rejection.
            let mut tampered = valid.clone();
            tampered["sim_step"] = json!(999);
            let err = ctx
                .call("state.restore", json!({ "checkpoint": tampered }))
                .unwrap_err();
            assert_eq!(err.code, pure_spec::ErrorCode::InvalidParams);

            // Corrupt entity component value with matching hash to exercise Phase-2 rollback.
            let mut bad_cp: CheckpointV1 = serde_json::from_value(valid).unwrap();
            bad_cp.entities[0]
                .components
                .insert("Transform".into(), json!({ "no_such_field": 123 }));
            bad_cp.compute_hashes();
            let err = restore_checkpoint(ctx, &bad_cp, "test", false).unwrap_err();
            assert_eq!(err.code, pure_spec::ErrorCode::InvalidParams);

            // Survivor entity is still untouched and count is still 1.
            let list = ctx.call("world.entities", json!({})).unwrap();
            assert_eq!(list["count"], 1);
            assert_eq!(list["entities"][0]["name"], "survivor");

            // DataStore quota enforcement (anti-false-green).
            ctx.session().limits.max_data_store_bytes = 64;
            let big = "x".repeat(200);
            let qerr = ctx
                .call(
                    "data.set",
                    json!({ "namespace": "game", "key": "big", "value": big }),
                )
                .unwrap_err();
            assert_eq!(qerr.code, pure_spec::ErrorCode::QuotaExceeded);
        });
    }

    #[test]
    fn checkpoint_ring_enforces_slots_and_bytes_and_protects_pinned() {
        let mut ring = CheckpointRing::default();
        let make_cp = |step: u64| {
            let mut cp = CheckpointV1 {
                format: CHECKPOINT_FORMAT.into(),
                version: CHECKPOINT_VERSION,
                sim_step: step,
                frame: step,
                world_rev: step,
                clock: ClockSnapshot::default(),
                input: InputSnapshot::default(),
                runtime_assets: Default::default(),
                entities: vec![],
                resources: BTreeMap::new(),
                data_store: BTreeMap::new(),
                rng_streams: BTreeMap::new(),
                script_states: BTreeMap::new(),
                experiments: ExperimentStateSnapshot::default(),
                warnings: vec![],
                hashes: StateHashBreakdown::default(),
            };
            cp.compute_hashes();
            cp
        };
        // Pin step 0, then add rolling steps 1..=5 with max_slots = 3.
        ring.insert(make_cp(0), 0, true, Some("base".into()), 3, 1024 * 1024)
            .unwrap();
        for s in 1..=5 {
            ring.insert(make_cp(s), s as usize, false, None, 3, 1024 * 1024)
                .unwrap();
        }
        assert_eq!(ring.slots().len(), 3);
        assert_eq!(ring.stats().evicted_count, 3);
        // Pinned step 0 survived, plus latest 4 and 5.
        let steps: Vec<u64> = ring.slots().iter().map(|s| s.sim_step).collect();
        assert_eq!(steps, vec![0, 4, 5]);
        assert_eq!(ring.find_latest_at_or_before(3).unwrap().0.sim_step, 0);
        assert_eq!(ring.find_latest_at_or_before(4).unwrap().0.sim_step, 4);
    }

    #[test]
    fn repeated_restore_remaps_previous_live_ids_for_scripts() {
        let mut r1_map = BTreeMap::new();
        r1_map.insert("89v0".to_string(), "128v0".to_string());
        let first_script_map = build_script_entity_map(&r1_map, &HashMap::new());
        assert_eq!(
            first_script_map.get("89v0").map(String::as_str),
            Some("128v0")
        );
        assert_eq!(first_script_map.len(), 1);

        let mut prev = HashMap::new();
        prev.insert("128v0".to_string(), "89v0".to_string());
        let mut r2_map = BTreeMap::new();
        r2_map.insert("89v0".to_string(), "165v0".to_string());
        let second_script_map = build_script_entity_map(&r2_map, &prev);
        assert_eq!(
            second_script_map.get("89v0").map(String::as_str),
            Some("165v0")
        );
        assert_eq!(
            second_script_map.get("128v0").map(String::as_str),
            Some("165v0")
        );

        // Verify live_to_origin advances across back-to-back state.restore calls.
        let mut tc = TestCtx::new();
        tc.with(|ctx, _| {
            let spawned = ctx
                .call(
                    "world.spawn",
                    json!({ "name": "hero", "components": { "Transform": {} } }),
                )
                .unwrap();
            let orig = spawned["entity"].as_str().unwrap().to_string();
            let cp = ctx
                .call("state.checkpoint", json!({ "inline": true }))
                .unwrap()["checkpoint"]
                .clone();

            let r1 = ctx
                .call("state.restore", json!({ "checkpoint": cp }))
                .unwrap();
            let r1_id = r1["entity_map"][&orig].as_str().unwrap().to_string();
            assert_eq!(
                ctx.session()
                    .checkpoints
                    .live_to_origin
                    .get(&r1_id)
                    .map(String::as_str),
                Some(orig.as_str())
            );

            let r2 = ctx
                .call("state.restore", json!({ "checkpoint": cp }))
                .unwrap();
            let r2_id = r2["entity_map"][&orig].as_str().unwrap().to_string();
            assert_ne!(r1_id, r2_id);
            // Canonical report entity_map remains checkpoint_id -> new_id only.
            assert!(r2["entity_map"].get(&r1_id).is_none());
            assert_eq!(
                ctx.session()
                    .checkpoints
                    .live_to_origin
                    .get(&r2_id)
                    .map(String::as_str),
                Some(orig.as_str())
            );
            assert!(
                !ctx.session()
                    .checkpoints
                    .live_to_origin
                    .contains_key(&r1_id)
            );
        });
    }
}
