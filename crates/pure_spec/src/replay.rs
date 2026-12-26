//! PureEngine game data management, high-fidelity checkpoints, and deterministic replay
//! contracts (ADR-0009).
//!
//! Kept in `pure_spec` with zero Bevy dependencies so `pureengine`, `pureengine_cli`
//! offline tools (`pure replay inspect/diff/pack/unpack`), MCP tools, and external agents
//! share one canonical wire format, hashing algorithm, deterministic PRNG, and field-level
//! diff engine.

use std::collections::{BTreeMap, HashMap};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::experiment::sha256_hex;

pub const CHECKPOINT_FORMAT: &str = "pureengine.checkpoint";
pub const CHECKPOINT_VERSION: u32 = 1;
pub const REPLAY_FORMAT: &str = "pureengine.replay";
pub const REPLAY_VERSION: u32 = 1;
pub const REPLAY_BUNDLE_FORMAT: &str = "pureengine.replay_bundle";
pub const REPLAY_BUNDLE_VERSION: u32 = 1;

// ------------------------------------------------------------------ Deterministic PRNG

/// Cross-platform bit-exact deterministic PRNG stream (SplitMix64 seeding + Xoshiro256++).
///
/// The full internal state is JSON-serializable so checkpoints and replay restores
/// resume random sequences without drift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeterministicRngStream {
    pub seed: u64,
    pub state: [u64; 4],
    pub draws: u64,
}

fn splitmix64(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl DeterministicRngStream {
    pub fn from_seed(seed: u64) -> Self {
        let mut sm = seed;
        let mut state = [
            splitmix64(&mut sm),
            splitmix64(&mut sm),
            splitmix64(&mut sm),
            splitmix64(&mut sm),
        ];
        if state == [0, 0, 0, 0] {
            state[0] = 0x9E37_79B9_7F4A_7C15;
        }
        Self {
            seed,
            state,
            draws: 0,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = self.state[0]
            .wrapping_add(self.state[3])
            .rotate_left(23)
            .wrapping_add(self.state[0]);
        let t = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);
        self.draws = self.draws.saturating_add(1);
        result
    }

    /// Uniform float in `[0.0, 1.0)` using the top 53 bits.
    pub fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn next_bool(&mut self) -> bool {
        (self.next_u64() >> 63) != 0
    }

    /// Unbiased inclusive integer in `[min, max]`. Returns `None` if `min > max`.
    pub fn next_range_i64(&mut self, min: i64, max: i64) -> Option<i64> {
        if min > max {
            return None;
        }
        let span = max.abs_diff(min);
        if span == u64::MAX {
            return Some(self.next_u64() as i64);
        }
        let width = span + 1;
        let zone = u64::MAX - (u64::MAX % width);
        loop {
            let candidate = self.next_u64();
            if candidate < zone {
                let offset = candidate % width;
                return Some(min.wrapping_add_unsigned(offset));
            }
        }
    }
}

// ------------------------------------------------------------------ Canonical JSON & Hashing

/// Recursively normalize JSON so object keys are sorted and integral floats / `-0.0` unify with integers.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => value.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Value::Number(i.into());
            }
            if let Some(u) = n.as_u64() {
                return Value::Number(u.into());
            }
            if let Some(f) = n.as_f64() {
                if f == 0.0 {
                    return Value::Number(0i64.into());
                }
                if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
                    return Value::Number((f as i64).into());
                }
            }
            value.clone()
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by_key(|(a, _)| *a);
            let mut out = Map::with_capacity(map.len());
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
    }
}

/// Deterministic UTF-8 JSON bytes for hashing and byte-size accounting.
pub fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let canonical = canonicalize_json(value);
    serde_json::to_vec(&canonical).unwrap_or_default()
}

/// SHA-256 hex digest (`sha256:<64-hex>`) of canonicalized JSON.
pub fn canonical_json_hash(value: &Value) -> String {
    format!("sha256:{}", sha256_hex(&canonical_json_bytes(value)))
}

/// SHA-256 hex digest (`sha256:<64-hex>`) of any serializable value.
pub fn canonical_hash<T: Serialize>(item: &T) -> String {
    let value = serde_json::to_value(item).unwrap_or(Value::Null);
    canonical_json_hash(&value)
}

// ------------------------------------------------------------------ Checkpoint V1

/// Creation recipe for a procedural `runtime:` asset so it can be recreated identically
/// across process boundaries with the exact original `runtime:<kind>/<n>` key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssetRecipe {
    Mesh { params: Value },
    Texture { params: Value },
    Material2d { params: Value },
    Material3d { params: Value },
    PixelArt { params: Value },
    Sfx { params: Value },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeAssetRecord {
    pub key: String,
    pub kind: String,
    pub type_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<AssetRecipe>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeAssetsSnapshot {
    #[serde(default)]
    pub counters: BTreeMap<String, u64>,
    #[serde(default)]
    pub entries: Vec<RuntimeAssetRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClockSnapshot {
    pub virtual_elapsed_nanos: u64,
    pub fixed_delta_nanos: u64,
    pub fixed_overstep_nanos: u64,
    pub max_delta_nanos: u64,
    pub time_scale: f64,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_dt_override: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputSnapshot {
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub mouse_buttons: Vec<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointEntity {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ui_button: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_target_camera: Option<String>,
    #[serde(default)]
    pub components: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentStateSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_snapshot_hash: Option<String>,
    #[serde(default)]
    pub overrides: BTreeMap<String, crate::experiment::VariantOverride>,
}

/// Per-domain SHA-256 hashes of authoritative simulation state.
///
/// Breaking down the digest by domain lets divergence reports immediately pinpoint
/// whether drift started in ECS, DataStore, RNG, Resources, RuntimeAssets, Input,
/// Clock, or Script snapshot state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateHashBreakdown {
    pub combined: String,
    pub ecs: String,
    pub resources: String,
    pub runtime_assets: String,
    pub data_store: String,
    pub rng: String,
    pub input: String,
    pub clock: String,
    pub scripts: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointV1 {
    pub format: String,
    pub version: u32,
    pub sim_step: u64,
    pub frame: u64,
    pub world_rev: u64,
    pub clock: ClockSnapshot,
    pub input: InputSnapshot,
    pub runtime_assets: RuntimeAssetsSnapshot,
    pub entities: Vec<CheckpointEntity>,
    #[serde(default)]
    pub resources: BTreeMap<String, Value>,
    #[serde(default)]
    pub data_store: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default)]
    pub rng_streams: BTreeMap<String, DeterministicRngStream>,
    #[serde(default)]
    pub script_states: BTreeMap<String, Value>,
    #[serde(default)]
    pub experiments: ExperimentStateSnapshot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub hashes: StateHashBreakdown,
}

/// Rewrite entity id strings matching `id_map` inside arbitrary component JSON so that
/// ECS canonical hashing and cross-restore diffing are invariant to Bevy entity generation
/// bumps (`4v0` -> `4v1`) after `world.clear` + `restore`.
fn rewrite_entity_refs_in_value(value: &Value, id_map: &HashMap<&str, String>) -> Value {
    match value {
        Value::String(s) => match id_map.get(s.as_str()) {
            Some(canon) => Value::String(canon.clone()),
            None => value.clone(),
        },
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewrite_entity_refs_in_value(item, id_map))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let new_k = id_map.get(k.as_str()).cloned().unwrap_or_else(|| k.clone());
                out.insert(new_k, rewrite_entity_refs_in_value(v, id_map));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Produce a generation-invariant canonical representation of `entities` for hashing and diffing.
///
/// Entities are ordered deterministically by `(logical_key, unique_name, parent_signature,
/// content_signature)` so anonymous UI/world entities survive checkpoint restores without
/// permutation drift (`E-09`), and every entity id reference (`entity`, `parent`, and any
/// matching string value inside components) is normalized to `e#<ordinal>`, `name:<name>`,
/// or `key:<logical_key>`.
fn canonical_entities_view<'a>(
    entities: &'a [CheckpointEntity],
) -> (Vec<(String, Value)>, HashMap<&'a str, String>) {
    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    for e in entities {
        if e.logical_key.is_none()
            && let Some(n) = e.name.as_deref()
        {
            *name_counts.entry(n).or_default() += 1;
        }
    }

    // Build an anchor map for keyed and uniquely-named entities; ephemeral anonymous ids are
    // scrubbed to `"@anon"` while computing structural signatures so iteration order never leaks.
    let mut anchor_map: HashMap<&'a str, String> = HashMap::with_capacity(entities.len());
    for e in entities {
        let anchor = if let Some(key) = &e.logical_key {
            format!("key:{key}")
        } else if let Some(name) = e.name.as_deref()
            && name_counts.get(name).copied().unwrap_or(0) == 1
        {
            format!("name:{name}")
        } else {
            "@anon".to_string()
        };
        anchor_map.insert(e.entity.as_str(), anchor);
    }

    let mut comp_sigs: Vec<String> = Vec::with_capacity(entities.len());
    let mut raw_index: HashMap<&'a str, usize> = HashMap::with_capacity(entities.len());
    for (idx, e) in entities.iter().enumerate() {
        raw_index.insert(e.entity.as_str(), idx);
        let mut comps = Map::new();
        for (comp_name, comp_val) in &e.components {
            comps.insert(
                comp_name.clone(),
                canonicalize_json(&rewrite_entity_refs_in_value(comp_val, &anchor_map)),
            );
        }
        let mut owners = e.owners.clone();
        owners.sort();
        let cam_anchor = e
            .ui_target_camera
            .as_deref()
            .and_then(|c| anchor_map.get(c))
            .cloned();
        let sig_doc = serde_json::json!({
            "logical_key": e.logical_key,
            "name": e.name,
            "owners": owners,
            "ui_button": e.ui_button,
            "ui_target_camera": cam_anchor,
            "components": Value::Object(comps),
        });
        comp_sigs.push(canonical_json_hash(&sig_doc));
    }

    let parent_sigs: Vec<String> = entities
        .iter()
        .map(|e| {
            let mut chain = Vec::new();
            let mut cur = e.parent.as_deref();
            for _ in 0..16 {
                let Some(p) = cur else { break };
                let anchor = anchor_map.get(p).map(String::as_str).unwrap_or("@missing");
                if anchor != "@anon" {
                    chain.push(anchor.to_string());
                    break;
                }
                if let Some(&pidx) = raw_index.get(p) {
                    chain.push(comp_sigs[pidx].clone());
                    cur = entities[pidx].parent.as_deref();
                } else {
                    chain.push("@missing".to_string());
                    break;
                }
            }
            chain.join("/")
        })
        .collect();

    let mut ordered: Vec<(usize, &'a CheckpointEntity)> = entities.iter().enumerate().collect();
    ordered.sort_by(|(idx_a, a), (idx_b, b)| {
        let unique_name_a = a.logical_key.is_none()
            && a.name
                .as_deref()
                .is_some_and(|n| name_counts.get(n).copied().unwrap_or(0) == 1);
        let unique_name_b = b.logical_key.is_none()
            && b.name
                .as_deref()
                .is_some_and(|n| name_counts.get(n).copied().unwrap_or(0) == 1);
        let ka = (
            a.logical_key.is_none(),
            a.logical_key.as_deref().unwrap_or(""),
            !unique_name_a,
            a.name.as_deref().unwrap_or(""),
            parent_sigs[*idx_a].as_str(),
            comp_sigs[*idx_a].as_str(),
            *idx_a,
        );
        let kb = (
            b.logical_key.is_none(),
            b.logical_key.as_deref().unwrap_or(""),
            !unique_name_b,
            b.name.as_deref().unwrap_or(""),
            parent_sigs[*idx_b].as_str(),
            comp_sigs[*idx_b].as_str(),
            *idx_b,
        );
        ka.cmp(&kb)
    });

    // Assign stable canonical ids.
    let mut id_map: HashMap<&'a str, String> = HashMap::with_capacity(ordered.len());
    let mut labels: Vec<String> = Vec::with_capacity(ordered.len());
    for (ord, (_, e)) in ordered.iter().enumerate() {
        let label = if let Some(key) = &e.logical_key {
            format!("key:{key}")
        } else if let Some(name) = e.name.as_deref()
            && name_counts.get(name).copied().unwrap_or(0) == 1
        {
            format!("name:{name}")
        } else {
            format!("e#{ord}")
        };
        id_map.insert(e.entity.as_str(), label.clone());
        labels.push(label);
    }

    let rows = ordered
        .into_iter()
        .zip(labels)
        .map(|((_, e), label)| {
            let parent = e
                .parent
                .as_deref()
                .map(|p| id_map.get(p).cloned().unwrap_or_else(|| p.to_string()));
            let ui_target_camera = e
                .ui_target_camera
                .as_deref()
                .map(|c| id_map.get(c).cloned().unwrap_or_else(|| c.to_string()));
            let mut comps = Map::new();
            for (comp_name, comp_val) in &e.components {
                comps.insert(
                    comp_name.clone(),
                    canonicalize_json(&rewrite_entity_refs_in_value(comp_val, &id_map)),
                );
            }
            let mut owners = e.owners.clone();
            owners.sort();
            let row = serde_json::json!({
                "id": label,
                "logical_key": e.logical_key,
                "name": e.name,
                "parent": parent,
                "owners": owners,
                "ui_button": e.ui_button,
                "ui_target_camera": ui_target_camera,
                "components": Value::Object(comps),
            });
            (label, row)
        })
        .collect();
    (rows, id_map)
}

impl CheckpointV1 {
    /// Recompute all per-domain SHA-256 digests and `hashes.combined`.
    pub fn compute_hashes(&mut self) -> StateHashBreakdown {
        let (rows, id_map) = canonical_entities_view(&self.entities);
        let ecs_view: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
        let ecs = canonical_json_hash(&Value::Array(ecs_view));
        let resources = canonical_hash(&self.resources);
        let runtime_assets = canonical_hash(&self.runtime_assets);
        let data_store_val = rewrite_entity_refs_in_value(
            &serde_json::to_value(&self.data_store).unwrap_or(Value::Null),
            &id_map,
        );
        let data_store = canonical_json_hash(&data_store_val);
        let rng = canonical_hash(&self.rng_streams);
        let mut input_sorted = self.input.clone();
        input_sorted.keys.sort();
        input_sorted.mouse_buttons.sort();
        let input = canonical_hash(&input_sorted);
        let clock = canonical_json_hash(&serde_json::json!({
            "virtual_elapsed_nanos": self.clock.virtual_elapsed_nanos,
            "fixed_delta_nanos": self.clock.fixed_delta_nanos,
            "fixed_overstep_nanos": self.clock.fixed_overstep_nanos,
            "max_delta_nanos": self.clock.max_delta_nanos,
            "time_scale": self.clock.time_scale,
        }));
        let scripts_val = rewrite_entity_refs_in_value(
            &serde_json::to_value(&self.script_states).unwrap_or(Value::Null),
            &id_map,
        );
        let scripts = canonical_json_hash(&scripts_val);
        let combined = canonical_json_hash(&serde_json::json!({
            "sim_step": self.sim_step,
            "ecs": ecs,
            "resources": resources,
            "runtime_assets": runtime_assets,
            "data_store": data_store,
            "rng": rng,
            "input": input,
            "clock": clock,
            "scripts": scripts,
            "experiments": self.experiments,
        }));
        let breakdown = StateHashBreakdown {
            combined,
            ecs,
            resources,
            runtime_assets,
            data_store,
            rng,
            input,
            clock,
            scripts,
        };
        self.hashes = breakdown.clone();
        breakdown
    }

    /// Recompute hashes and verify they match the recorded `self.hashes.combined`.
    pub fn verify_integrity(&self) -> bool {
        let mut copy = self.clone();
        let expected = self.hashes.combined.clone();
        copy.compute_hashes().combined == expected
    }
}

// ------------------------------------------------------------------ Replay Journal & Bundle

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordedOp {
    pub capability: String,
    pub params: Value,
    pub origin: String,
    /// If the op created an entity (`world.spawn`, `ui.button`, `ui.label`), the recorded
    /// entity id so cross-instance replay can remap subsequent references accurately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_entity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordedWindowInput {
    Key {
        key: String,
        down: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    MouseButton {
        button: String,
        down: bool,
    },
    MouseMove {
        x: f64,
        y: f64,
        delta: [f64; 2],
    },
    MouseWheel {
        x: f64,
        y: f64,
        unit: String,
    },
    UiClick {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_name: Option<String>,
        entity: String,
    },
}

/// One frame of recorded external stimuli and exact timing (stored per line in `journal.jsonl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JournalFrame {
    pub frame: u64,
    pub sim_step: u64,
    pub dt_nanos: u64,
    pub elapsed_nanos: u64,
    pub paused: bool,
    pub stepping: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_ops: Vec<RecordedOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub window_inputs: Vec<RecordedWindowInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeyframeIndexEntry {
    pub sim_step: u64,
    pub frame: u64,
    pub state_hash: String,
    pub blob_hash: String,
    pub journal_line: usize,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(default)]
    pub scripts_sha256: BTreeMap<String, String>,
    #[serde(default)]
    pub assets_sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayManifest {
    pub format: String,
    pub version: u32,
    pub replay_id: String,
    pub engine_version: String,
    pub bevy_version: String,
    pub mode: String,
    pub keyframe_interval: u64,
    pub initial_step: u64,
    pub final_step: u64,
    pub total_journal_frames: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_blob_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_blob_hash: Option<String>,
    #[serde(default)]
    pub keyframes: Vec<KeyframeIndexEntry>,
    #[serde(default)]
    pub fingerprint: ProjectFingerprint,
    #[serde(default)]
    pub incident: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Out-of-band diagnostics attached to crash/test-failure incident bundles (`diagnostics.json`).
/// Never hashed into authoritative state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IncidentDiagnostics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub world_tainted: bool,
    pub frame: u64,
    pub sim_step: u64,
    pub world_rev: u64,
    #[serde(default)]
    pub script_errors: Vec<Value>,
    #[serde(default)]
    pub recent_logs: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_stats: Option<Value>,
}

/// Self-contained single-file replay/incident bundle (`*.purereplay.json`) with zero external
/// archive dependencies and top-level SHA-256 integrity verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayBundleV1 {
    pub format: String,
    pub version: u32,
    pub manifest: ReplayManifest,
    /// Map of `blob_hash` -> `CheckpointV1`.
    pub blobs: BTreeMap<String, CheckpointV1>,
    pub journal: Vec<JournalFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<IncidentDiagnostics>,
    pub integrity_sha256: String,
}

impl ReplayBundleV1 {
    pub fn seal(
        manifest: ReplayManifest,
        blobs: BTreeMap<String, CheckpointV1>,
        journal: Vec<JournalFrame>,
        diagnostics: Option<IncidentDiagnostics>,
    ) -> Self {
        let mut bundle = Self {
            format: REPLAY_BUNDLE_FORMAT.to_string(),
            version: REPLAY_BUNDLE_VERSION,
            manifest,
            blobs,
            journal,
            diagnostics,
            integrity_sha256: String::new(),
        };
        bundle.integrity_sha256 = bundle.compute_integrity_sha256();
        bundle
    }

    pub fn compute_integrity_sha256(&self) -> String {
        canonical_json_hash(&serde_json::json!({
            "format": self.format,
            "version": self.version,
            "manifest": self.manifest,
            "blobs": self.blobs,
            "journal": self.journal,
            "diagnostics": self.diagnostics,
        }))
    }

    pub fn verify_integrity(&self) -> bool {
        self.format == REPLAY_BUNDLE_FORMAT
            && self.version == REPLAY_BUNDLE_VERSION
            && self.integrity_sha256 == self.compute_integrity_sha256()
    }
}

// ------------------------------------------------------------------ Field-level State Diff

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldDiff {
    pub domain: String,
    pub path: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StateDiff {
    pub equal: bool,
    pub expected_step: u64,
    pub actual_step: u64,
    pub expected_hash: String,
    pub actual_hash: String,
    #[serde(default)]
    pub diverged_domains: Vec<String>,
    #[serde(default)]
    pub changes: Vec<FieldDiff>,
    pub truncated: bool,
}

fn diff_json_values(
    domain: &str,
    path: &str,
    expected: &Value,
    actual: &Value,
    out: &mut Vec<FieldDiff>,
    max_changes: usize,
) {
    if out.len() >= max_changes || expected == actual {
        return;
    }
    match (expected, actual) {
        (Value::Object(ea), Value::Object(ab)) => {
            let mut keys: Vec<&String> = ea.keys().chain(ab.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                if out.len() >= max_changes {
                    return;
                }
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (ea.get(key), ab.get(key)) {
                    (Some(ev), Some(av)) => {
                        diff_json_values(domain, &child_path, ev, av, out, max_changes);
                    }
                    (Some(ev), None) => out.push(FieldDiff {
                        domain: domain.to_string(),
                        path: child_path,
                        kind: "removed".to_string(),
                        expected: Some(ev.clone()),
                        actual: None,
                    }),
                    (None, Some(av)) => out.push(FieldDiff {
                        domain: domain.to_string(),
                        path: child_path,
                        kind: "added".to_string(),
                        expected: None,
                        actual: Some(av.clone()),
                    }),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(ea), Value::Array(ab)) => {
            let max_len = ea.len().max(ab.len());
            for i in 0..max_len {
                if out.len() >= max_changes {
                    return;
                }
                let child_path = format!("{path}[{i}]");
                match (ea.get(i), ab.get(i)) {
                    (Some(ev), Some(av)) => {
                        diff_json_values(domain, &child_path, ev, av, out, max_changes);
                    }
                    (Some(ev), None) => out.push(FieldDiff {
                        domain: domain.to_string(),
                        path: child_path,
                        kind: "removed".to_string(),
                        expected: Some(ev.clone()),
                        actual: None,
                    }),
                    (None, Some(av)) => out.push(FieldDiff {
                        domain: domain.to_string(),
                        path: child_path,
                        kind: "added".to_string(),
                        expected: None,
                        actual: Some(av.clone()),
                    }),
                    (None, None) => {}
                }
            }
        }
        _ => out.push(FieldDiff {
            domain: domain.to_string(),
            path: path.to_string(),
            kind: "changed".to_string(),
            expected: Some(expected.clone()),
            actual: Some(actual.clone()),
        }),
    }
}

/// Compare two authoritative checkpoints at field-path granularity, normalizing entity ids
/// so generation shifts do not create false diffs.
pub fn diff_checkpoints(
    expected: &CheckpointV1,
    actual: &CheckpointV1,
    max_changes: usize,
) -> StateDiff {
    let limit = max_changes.max(1);
    let mut diverged_domains = Vec::new();
    let mut changes = Vec::new();

    let (exp_rows, exp_id_map) = canonical_entities_view(&expected.entities);
    let (act_rows, act_id_map) = canonical_entities_view(&actual.entities);

    if expected.hashes.ecs != actual.hashes.ecs {
        diverged_domains.push("ecs".to_string());
        let exp_map: BTreeMap<String, Value> = exp_rows.into_iter().collect();
        let act_map: BTreeMap<String, Value> = act_rows.into_iter().collect();
        let exp_obj = Value::Object(exp_map.into_iter().collect());
        let act_obj = Value::Object(act_map.into_iter().collect());
        diff_json_values("ecs", "entities", &exp_obj, &act_obj, &mut changes, limit);
    }
    if expected.hashes.resources != actual.hashes.resources {
        diverged_domains.push("resources".to_string());
        let e = canonicalize_json(&serde_json::to_value(&expected.resources).unwrap_or_default());
        let a = canonicalize_json(&serde_json::to_value(&actual.resources).unwrap_or_default());
        diff_json_values("resources", "resources", &e, &a, &mut changes, limit);
    }
    if expected.hashes.runtime_assets != actual.hashes.runtime_assets {
        diverged_domains.push("runtime_assets".to_string());
        let e =
            canonicalize_json(&serde_json::to_value(&expected.runtime_assets).unwrap_or_default());
        let a =
            canonicalize_json(&serde_json::to_value(&actual.runtime_assets).unwrap_or_default());
        diff_json_values(
            "runtime_assets",
            "runtime_assets",
            &e,
            &a,
            &mut changes,
            limit,
        );
    }
    if expected.hashes.data_store != actual.hashes.data_store {
        diverged_domains.push("data_store".to_string());
        let e = canonicalize_json(&rewrite_entity_refs_in_value(
            &serde_json::to_value(&expected.data_store).unwrap_or_default(),
            &exp_id_map,
        ));
        let a = canonicalize_json(&rewrite_entity_refs_in_value(
            &serde_json::to_value(&actual.data_store).unwrap_or_default(),
            &act_id_map,
        ));
        diff_json_values("data_store", "data_store", &e, &a, &mut changes, limit);
    }
    if expected.hashes.rng != actual.hashes.rng {
        diverged_domains.push("rng".to_string());
        let e = canonicalize_json(&serde_json::to_value(&expected.rng_streams).unwrap_or_default());
        let a = canonicalize_json(&serde_json::to_value(&actual.rng_streams).unwrap_or_default());
        diff_json_values("rng", "rng_streams", &e, &a, &mut changes, limit);
    }
    if expected.hashes.input != actual.hashes.input {
        diverged_domains.push("input".to_string());
        let e = canonicalize_json(&serde_json::to_value(&expected.input).unwrap_or_default());
        let a = canonicalize_json(&serde_json::to_value(&actual.input).unwrap_or_default());
        diff_json_values("input", "input", &e, &a, &mut changes, limit);
    }
    if expected.hashes.clock != actual.hashes.clock {
        diverged_domains.push("clock".to_string());
        let e = canonicalize_json(&serde_json::to_value(&expected.clock).unwrap_or_default());
        let a = canonicalize_json(&serde_json::to_value(&actual.clock).unwrap_or_default());
        diff_json_values("clock", "clock", &e, &a, &mut changes, limit);
    }
    if expected.hashes.scripts != actual.hashes.scripts {
        diverged_domains.push("scripts".to_string());
        let e = canonicalize_json(&rewrite_entity_refs_in_value(
            &serde_json::to_value(&expected.script_states).unwrap_or_default(),
            &exp_id_map,
        ));
        let a = canonicalize_json(&rewrite_entity_refs_in_value(
            &serde_json::to_value(&actual.script_states).unwrap_or_default(),
            &act_id_map,
        ));
        diff_json_values("scripts", "script_states", &e, &a, &mut changes, limit);
    }
    if expected.sim_step != actual.sim_step {
        diverged_domains.push("sim_step".to_string());
        if changes.len() < limit {
            changes.push(FieldDiff {
                domain: "sim_step".to_string(),
                path: "sim_step".to_string(),
                kind: "changed".to_string(),
                expected: Some(Value::from(expected.sim_step)),
                actual: Some(Value::from(actual.sim_step)),
            });
        }
    }

    let equal = expected.hashes.combined == actual.hashes.combined && diverged_domains.is_empty();
    let truncated = changes.len() >= limit;
    StateDiff {
        equal,
        expected_step: expected.sim_step,
        actual_step: actual.sim_step,
        expected_hash: expected.hashes.combined.clone(),
        actual_hash: actual.hashes.combined.clone(),
        diverged_domains,
        changes,
        truncated,
    }
}

/// Parse newline-delimited JSONL journal frames, safely dropping a truncated final line
/// left behind by a hard crash or power loss.
pub fn parse_journal_jsonl(text: &str) -> Result<(Vec<JournalFrame>, bool), String> {
    let mut frames = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let last_idx = lines.len().saturating_sub(1);
    let mut truncated_tail = false;

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<JournalFrame>(trimmed) {
            Ok(frame) => frames.push(frame),
            Err(err) => {
                if idx == last_idx {
                    truncated_tail = true;
                    break;
                }
                return Err(format!("corrupt journal line {}: {err}", idx + 1));
            }
        }
    }
    Ok((frames, truncated_tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deterministic_rng_is_repeatable_and_resumable() {
        let mut a = DeterministicRngStream::from_seed(42);
        let mut b = DeterministicRngStream::from_seed(42);
        let seq_a: Vec<u64> = (0..10).map(|_| a.next_u64()).collect();
        let seq_b: Vec<u64> = (0..10).map(|_| b.next_u64()).collect();
        assert_eq!(seq_a, seq_b);

        // Snapshot mid-stream via JSON and resume.
        let saved = serde_json::to_string(&a).unwrap();
        let mut restored: DeterministicRngStream = serde_json::from_str(&saved).unwrap();
        for _ in 0..20 {
            assert_eq!(a.next_u64(), restored.next_u64());
            assert_eq!(a.next_f64().to_bits(), restored.next_f64().to_bits());
        }
        assert_eq!(a.draws, restored.draws);

        // Inclusive range bounds and invalid bounds.
        assert_eq!(a.next_range_i64(5, 3), None);
        for _ in 0..50 {
            let v = a.next_range_i64(-3, 7).unwrap();
            assert!((-3..=7).contains(&v));
        }
    }

    #[test]
    fn canonical_hash_is_generation_invariant_and_sensitive_to_seventh_decimal() {
        let mut cp1 = sample_checkpoint("4v0", "5v0", 1.1234567);
        let mut cp2 = sample_checkpoint("99v7", "100v3", 1.1234567);
        assert_eq!(cp1.compute_hashes().combined, cp2.compute_hashes().combined);
        assert!(cp1.verify_integrity());

        // Anti-false-green: changing the 7th decimal digit must change hash & produce exact diff.
        let mut cp3 = sample_checkpoint("99v7", "100v3", 1.1234568);
        cp3.compute_hashes();
        assert_ne!(cp1.hashes.combined, cp3.hashes.combined);
        let diff = diff_checkpoints(&cp1, &cp3, 32);
        assert!(!diff.equal);
        assert_eq!(diff.diverged_domains, vec!["ecs".to_string()]);
        assert!(
            diff.changes
                .iter()
                .any(|c| c.path.contains("key:player") && c.path.contains("translation[0]")),
            "unexpected diff: {:?}",
            diff.changes
        );
    }

    #[test]
    fn parse_journal_tolerates_truncated_tail_but_rejects_mid_corruption() {
        let f1 = JournalFrame {
            frame: 1,
            sim_step: 1,
            dt_nanos: 16_666_666,
            elapsed_nanos: 16_666_666,
            paused: false,
            stepping: false,
            external_ops: vec![],
            window_inputs: vec![],
            state_hash: None,
        };
        let line1 = serde_json::to_string(&f1).unwrap();
        let text_truncated = format!("{line1}\n{{\"frame\":2,\"sim_st");
        let (frames, truncated) = parse_journal_jsonl(&text_truncated).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(truncated);

        let text_mid_corrupt = format!("{{\"bad\":\n{line1}\n");
        assert!(parse_journal_jsonl(&text_mid_corrupt).is_err());
    }

    #[test]
    fn replay_bundle_integrity_detects_tampering() {
        let mut cp = sample_checkpoint("1v0", "2v0", 0.5);
        cp.compute_hashes();
        let blob_hash = cp.hashes.combined.clone();
        let manifest = ReplayManifest {
            format: REPLAY_FORMAT.into(),
            version: REPLAY_VERSION,
            replay_id: "r1".into(),
            engine_version: "0.1.0".into(),
            bevy_version: "0.20.1".into(),
            mode: "no_render".into(),
            keyframe_interval: 60,
            initial_step: 0,
            final_step: 0,
            total_journal_frames: 0,
            initial_blob_hash: Some(blob_hash.clone()),
            final_blob_hash: Some(blob_hash.clone()),
            keyframes: vec![],
            fingerprint: ProjectFingerprint::default(),
            incident: false,
            notes: None,
        };
        let mut blobs = BTreeMap::new();
        blobs.insert(blob_hash, cp);
        let mut bundle = ReplayBundleV1::seal(manifest, blobs, vec![], None);
        assert!(bundle.verify_integrity());
        bundle.manifest.notes = Some("tampered".into());
        assert!(!bundle.verify_integrity());
    }

    #[test]
    fn float_roundtrip_preserves_checkpoint_sha256_integrity_e10() {
        let mut cp = sample_checkpoint("1v0", "2v0", 481.09999988199996);
        cp.data_store.insert(
            "game".to_string(),
            BTreeMap::from([(
                "pos".to_string(),
                json!({"x": 481.09999988199996_f64, "t": 0.1 + 0.2, "a": 0.30000001192092896_f64}),
            )]),
        );
        cp.compute_hashes();
        let encoded = serde_json::to_string_pretty(&cp).unwrap();
        let decoded: CheckpointV1 = serde_json::from_str(&encoded).unwrap();
        assert!(
            decoded.verify_integrity(),
            "checkpoint lost SHA-256 integrity after JSON round-trip (missing serde_json float_roundtrip)"
        );
    }

    #[test]
    fn canonicalize_json_unifies_integral_floats_and_integers_e11() {
        let int_doc = json!({"frame": 3, "gold": 15000, "zero": 0, "neg": -42});
        let float_doc = json!({"frame": 3.0, "gold": 15000.0, "zero": -0.0, "neg": -42.0});
        assert_eq!(
            canonical_json_hash(&int_doc),
            canonical_json_hash(&float_doc),
            "integral floats and integers must produce identical canonical hashes"
        );
        // Fractional floats must remain distinct.
        assert_ne!(
            canonical_json_hash(&json!({"v": 3.0})),
            canonical_json_hash(&json!({"v": 3.5}))
        );
    }

    #[test]
    fn canonical_entities_view_is_invariant_to_anonymous_entity_order_e09() {
        let make_cp = |reverse_children: bool| {
            let btn_a = CheckpointEntity {
                entity: "10v0".into(),
                logical_key: Some("btn:start".into()),
                name: None,
                parent: None,
                owners: vec!["scripts/main.ts".into()],
                ui_button: true,
                ui_target_camera: None,
                components: BTreeMap::from([("Node".into(), json!({"width": {"Px": 120.0}}))]),
            };
            let btn_b = CheckpointEntity {
                entity: "11v0".into(),
                logical_key: Some("btn:quit".into()),
                name: None,
                parent: None,
                owners: vec!["scripts/main.ts".into()],
                ui_button: true,
                ui_target_camera: None,
                components: BTreeMap::from([("Node".into(), json!({"width": {"Px": 120.0}}))]),
            };
            let child_a = CheckpointEntity {
                entity: if reverse_children { "50v1" } else { "20v0" }.into(),
                logical_key: None,
                name: None,
                parent: Some("10v0".into()),
                owners: vec!["scripts/main.ts".into()],
                ui_button: false,
                ui_target_camera: None,
                components: BTreeMap::from([("Text".into(), json!("Start"))]),
            };
            let child_b = CheckpointEntity {
                entity: if reverse_children { "51v1" } else { "21v0" }.into(),
                logical_key: None,
                name: None,
                parent: Some("11v0".into()),
                owners: vec!["scripts/main.ts".into()],
                ui_button: false,
                ui_target_camera: None,
                components: BTreeMap::from([("Text".into(), json!("Quit"))]),
            };
            let mut entities = vec![btn_a, btn_b];
            if reverse_children {
                entities.push(child_b);
                entities.push(child_a);
            } else {
                entities.push(child_a);
                entities.push(child_b);
            }
            let mut cp = sample_checkpoint("1v0", "2v0", 0.5);
            cp.entities = entities;
            cp.compute_hashes();
            cp
        };
        let cp1 = make_cp(false);
        let cp2 = make_cp(true);
        assert_eq!(
            cp1.hashes.ecs, cp2.hashes.ecs,
            "reordering anonymous UI child entities must not alter canonical ECS hash"
        );
        assert_eq!(cp1.hashes.combined, cp2.hashes.combined);
    }

    fn sample_checkpoint(cam_id: &str, player_id: &str, x: f64) -> CheckpointV1 {
        let mut cam_comps = BTreeMap::new();
        cam_comps.insert("Camera2d".to_string(), json!({}));
        let mut player_comps = BTreeMap::new();
        player_comps.insert(
            "Transform".to_string(),
            json!({"translation": [x, 0.0, 0.0]}),
        );
        player_comps.insert("UiTargetCamera".to_string(), json!(cam_id));
        CheckpointV1 {
            format: CHECKPOINT_FORMAT.to_string(),
            version: CHECKPOINT_VERSION,
            sim_step: 10,
            frame: 10,
            world_rev: 5,
            clock: ClockSnapshot::default(),
            input: InputSnapshot::default(),
            runtime_assets: RuntimeAssetsSnapshot::default(),
            entities: vec![
                CheckpointEntity {
                    entity: cam_id.to_string(),
                    logical_key: Some("camera".to_string()),
                    name: Some("cam".to_string()),
                    parent: None,
                    owners: vec![],
                    ui_button: false,
                    ui_target_camera: None,
                    components: cam_comps,
                },
                CheckpointEntity {
                    entity: player_id.to_string(),
                    logical_key: Some("player".to_string()),
                    name: Some("player".to_string()),
                    parent: Some(cam_id.to_string()),
                    owners: vec!["scripts/main.ts".to_string()],
                    ui_button: false,
                    ui_target_camera: Some(cam_id.to_string()),
                    components: player_comps,
                },
            ],
            resources: BTreeMap::new(),
            data_store: BTreeMap::new(),
            rng_streams: BTreeMap::new(),
            script_states: BTreeMap::new(),
            experiments: ExperimentStateSnapshot::default(),
            warnings: vec![],
            hashes: StateHashBreakdown::default(),
        }
    }
}
