//! Engine-independent contracts for scalable A/B experimentation (ADR-0008).
//!
//! Holds the strict manifest schemas (`catalog.toml`, `feature.toml`, `flows.toml`,
//! `tombstones.toml`), the deterministic Google-style overlapping diversion engine,
//! static validation rules, contract fingerprinting, pairwise covering-array generation,
//! and the reserved [`BundleLoader`] abstraction (v1 local/build-time only).

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::EngineError;

/// Maximum traffic basis points (100.00%).
pub const MAX_BPS: u32 = 10_000;

/// Default maximum TTL for an experiment (days).
pub const DEFAULT_MAX_TTL_DAYS: u64 = 90;

// ---------------------------------------------------------------------------
// Minimal pure-Rust FIPS 180-4 SHA-256 (zero external dependencies)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Compute SHA-256 digest of `data`.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Lowercase hex encoding of SHA-256 digest.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Deterministic basis-point hash in `0..10_000`.
pub fn hash_bps(diversion_id: &str, scope_id: &str, salt: &str) -> u32 {
    let input = format!("{diversion_id}:{scope_id}:{salt}");
    let digest = sha256_bytes(input.as_bytes());
    let n = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    (n % (MAX_BPS as u64)) as u32
}

// ---------------------------------------------------------------------------
// Manifest schemas (`deny_unknown_fields` on every struct)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentCatalog {
    pub schema_version: u32,
    #[serde(default)]
    pub vault: Option<VaultConfig>,
    #[serde(default)]
    pub domains: BTreeMap<String, DomainSpec>,
    #[serde(default)]
    pub layers: BTreeMap<String, LayerSpec>,
    #[serde(default)]
    pub parameters: BTreeMap<String, ParameterSpec>,
    #[serde(default)]
    pub slots: BTreeMap<String, SlotSpec>,
    #[serde(default)]
    pub events: BTreeMap<String, EventSpec>,
    #[serde(default)]
    pub components: BTreeMap<String, ComponentSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VaultConfig {
    pub archive_repo: String,
    pub cas_store: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DomainMode {
    #[default]
    Overlapping,
    NonOverlapping,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DomainSpec {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub traffic_bps: u32,
    #[serde(default)]
    pub mode: DomainMode,
    #[serde(default)]
    pub salt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayerMode {
    #[default]
    Experiment,
    Launch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FreezeScope {
    Boot,
    Session,
    #[default]
    Match,
    SaveSlot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayerSpec {
    pub domain: String,
    #[serde(default)]
    pub salt: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub freeze_scope: FreezeScope,
    #[serde(default)]
    pub mode: LayerMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParameterType {
    Bool,
    I64,
    F64,
    String,
    Json,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParameterSpec {
    pub layer: String,
    #[serde(rename = "type")]
    pub param_type: ParameterType,
    pub default: Value,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotTier {
    ParamOnly,
    PolicySlot,
    FeatureScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotHostKind {
    Rust,
    Script,
    #[default]
    RustAndScript,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotSpec {
    pub layer: String,
    pub tier: SlotTier,
    #[serde(default)]
    pub host_kind: SlotHostKind,
    #[serde(default = "default_arity")]
    pub arity: String,
    #[serde(default)]
    pub input_schema: Option<String>,
    #[serde(default)]
    pub output_schema: Option<String>,
    #[serde(default = "default_impl_none")]
    pub default_impl: String,
    #[serde(default)]
    pub listener_events: Vec<String>,
    #[serde(default = "default_one")]
    pub contract_version: u32,
}

fn default_arity() -> String {
    "one_of_n".into()
}

fn default_impl_none() -> String {
    "none".into()
}

fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventSpec {
    #[serde(default)]
    pub payload_schema: Option<String>,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComponentSpec {
    #[serde(default)]
    pub commutative_write: bool,
    #[serde(default)]
    pub merge_strategy: Option<String>,
}

// ---------------------------------------------------------------------------
// Per-experiment `feature.toml`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeatureState {
    #[default]
    Draft,
    Active,
    Launching,
    Archiving,
    Archived,
    Promoted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PersistentSavePolicy {
    #[default]
    Ephemeral,
    ExplicitDowngrade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RustSchedulePhase {
    #[default]
    Phase4Simulation,
    Phase5Propagation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeatureManifest {
    pub feature: FeatureMeta,
    pub experiment: ExperimentBinding,
    #[serde(default)]
    pub rust: Option<RustBinding>,
    #[serde(default)]
    pub blast_radius: BlastRadius,
    #[serde(default)]
    pub assets: Option<AssetsSection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeatureMeta {
    pub id: String,
    pub owner: String,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default)]
    pub state: FeatureState,
    pub tier: SlotTier,
    #[serde(default)]
    pub is_kill_switch: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentBinding {
    pub domain: String,
    pub layer: String,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub slot_contract_hash: String,
    #[serde(default)]
    pub freeze_scope: FreezeScope,
    #[serde(default)]
    pub variants: Vec<VariantSpec>,
    /// Launch-layer parameter overrides (applied when layer mode is `launch`).
    #[serde(default)]
    pub param_overrides: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VariantSpec {
    pub id: String,
    pub weight_bps: u32,
    #[serde(rename = "impl", default = "default_impl_none")]
    pub implementation: String,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RustBinding {
    pub crate_path: String,
    pub cargo_feature: String,
    pub system_set: String,
    #[serde(default)]
    pub schedule_phase: RustSchedulePhase,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlastRadius {
    #[serde(default)]
    pub reads_components: Vec<String>,
    #[serde(default)]
    pub writes_components: Vec<String>,
    #[serde(default)]
    pub reads_resources: Vec<String>,
    #[serde(default)]
    pub writes_resources: Vec<String>,
    #[serde(default)]
    pub reads_parameters: Vec<String>,
    #[serde(default)]
    pub emits_events: Vec<String>,
    #[serde(default)]
    pub subscribes_events: Vec<String>,
    #[serde(default)]
    pub capabilities_grants: Vec<String>,
    #[serde(default)]
    pub persistent_save_policy: PersistentSavePolicy,
    #[serde(default)]
    pub downgrade_fn: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AssetsSection {
    pub exclusive_root: String,
}

// ---------------------------------------------------------------------------
// `flows.toml` & `tombstones.toml`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowCatalog {
    pub schema_version: u32,
    #[serde(default)]
    pub flows: Vec<FlowSpec>,
    #[serde(default)]
    pub waivers: Vec<WaiverEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowSpec {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub terminals: Vec<String>,
    #[serde(default)]
    pub complexity_budget: FlowComplexityBudget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowComplexityBudget {
    #[serde(default = "default_max_layers")]
    pub max_active_layers: usize,
    #[serde(default = "default_max_slots")]
    pub max_structural_slots: usize,
    #[serde(default = "default_max_hops")]
    pub max_event_hops: usize,
    #[serde(default)]
    pub max_indirect_cross_layer_edges: usize,
}

impl Default for FlowComplexityBudget {
    fn default() -> Self {
        Self {
            max_active_layers: default_max_layers(),
            max_structural_slots: default_max_slots(),
            max_event_hops: default_max_hops(),
            max_indirect_cross_layer_edges: 0,
        }
    }
}

fn default_max_layers() -> usize {
    6
}
fn default_max_slots() -> usize {
    3
}
fn default_max_hops() -> usize {
    4
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaiverRule {
    IndirectCrossLayerInterference,
    ComplexityBudget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaiverEntry {
    pub id: String,
    pub rule: WaiverRule,
    pub target: String,
    pub edge_or_metric: String,
    pub owner: String,
    pub reason: String,
    pub expires_at: String,
}

impl WaiverEntry {
    pub fn is_active_on(&self, today: &str) -> bool {
        today <= self.expires_at.as_str()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TombstoneLedger {
    #[serde(default)]
    pub entries: Vec<TombstoneEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TombstoneKind {
    Experiment,
    Parameter,
    Slot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TombstoneOutcome {
    Archived,
    Promoted,
    Deprecated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TombstoneEntry {
    pub kind: TombstoneKind,
    pub id: String,
    pub outcome: TombstoneOutcome,
    pub retired_at: String,
    #[serde(default)]
    pub vault_tag: String,
    #[serde(default)]
    pub contract_hash: String,
}

// ---------------------------------------------------------------------------
// BundleLoader abstraction (v1 local/build-time; future signed remote bundles)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    pub bundle_id: String,
    pub exp_id: String,
    pub layer_id: String,
    pub schema_version: u32,
    pub slot_contract_hash: String,
    pub content_sha256: String,
    #[serde(default)]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedBundle {
    pub manifest: BundleManifest,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Engine-independent feature bundle loader.
/// v1 implementations only mount local verified directories / build-time artifacts.
pub trait BundleLoader {
    fn list_available(&self) -> Vec<BundleManifest>;
    fn load_verified(&self, manifest: &BundleManifest) -> Result<LoadedBundle, EngineError>;
}

// ---------------------------------------------------------------------------
// Deterministic Diversion Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiversionContext {
    pub diversion_id: String,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub client_version: Option<String>,
    /// Debug / headless test overrides (`layer_id -> (exp_id, variant_id)`).
    #[serde(default)]
    pub overrides: BTreeMap<String, VariantOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VariantOverride {
    pub exp_id: String,
    pub variant_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveLayerAssignment {
    pub domain: String,
    pub layer: String,
    pub exp_id: String,
    pub variant_id: String,
    pub slot: Option<String>,
    pub implementation: String,
    pub freeze_scope: FreezeScope,
    pub bucket_bps: u32,
    pub overridden: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedAssignmentSnapshot {
    pub catalog_version: u32,
    pub diversion_id: String,
    pub snapshot_hash: String,
    pub selected_domains: Vec<String>,
    pub active_layers: BTreeMap<String, ActiveLayerAssignment>,
    pub effective_params: BTreeMap<String, Value>,
    pub effective_slots: BTreeMap<String, String>,
    pub overridden: bool,
}

pub struct DiversionEngine;

impl DiversionEngine {
    /// Deterministically resolve assignments for a player/diversion context.
    ///
    /// Order:
    /// 1. Seed defaults from `catalog.parameters` and `catalog.slots`.
    /// 2. Overlay any active `Launch` layer experiments (`mode == Launch`).
    /// 3. Route down the domain tree using independent SHA-256 buckets.
    /// 4. For each layer in a selected domain, select at most one active experiment
    ///    and one variant inside that layer.
    /// 5. Apply explicit test overrides (setting `overridden = true`).
    pub fn resolve(
        catalog: &ExperimentCatalog,
        features: &[FeatureManifest],
        ctx: &DiversionContext,
    ) -> ResolvedAssignmentSnapshot {
        let mut effective_params: BTreeMap<String, Value> = catalog
            .parameters
            .iter()
            .map(|(k, v)| (k.clone(), v.default.clone()))
            .collect();
        let mut effective_slots: BTreeMap<String, String> = catalog
            .slots
            .iter()
            .map(|(k, v)| (k.clone(), v.default_impl.clone()))
            .collect();
        let mut active_layers: BTreeMap<String, ActiveLayerAssignment> = BTreeMap::new();
        let mut overridden = false;

        // Launch layers overlay baseline defaults before active experiment layers run.
        let mut launch_features: Vec<&FeatureManifest> = features
            .iter()
            .filter(|f| {
                matches!(
                    f.feature.state,
                    FeatureState::Launching | FeatureState::Active
                ) && catalog
                    .layers
                    .get(&f.experiment.layer)
                    .is_some_and(|l| l.mode == LayerMode::Launch)
            })
            .collect();
        launch_features.sort_by(|a, b| a.feature.id.cmp(&b.feature.id));
        for feat in launch_features {
            for (k, v) in &feat.experiment.param_overrides {
                effective_params.insert(k.clone(), v.clone());
            }
            if let Some(slot_id) = &feat.experiment.slot
                && let Some(variant) = feat
                    .experiment
                    .variants
                    .iter()
                    .find(|v| v.id != "control")
                    .or_else(|| feat.experiment.variants.first())
            {
                effective_slots.insert(slot_id.clone(), variant.implementation.clone());
                for (k, v) in &variant.params {
                    effective_params.insert(k.clone(), v.clone());
                }
            }
        }

        // Route mutually exclusive sibling domains under each parent.
        let selected_domains = Self::select_domains(catalog, &ctx.diversion_id);
        let selected_set: BTreeSet<&str> = selected_domains.iter().map(String::as_str).collect();

        // Collect active experiment features per layer (deterministic ordering).
        let mut by_layer: BTreeMap<&str, Vec<&FeatureManifest>> = BTreeMap::new();
        for feat in features {
            if feat.feature.state != FeatureState::Active {
                continue;
            }
            if !selected_set.contains(feat.experiment.domain.as_str()) {
                continue;
            }
            if catalog
                .layers
                .get(&feat.experiment.layer)
                .is_some_and(|l| l.mode == LayerMode::Launch)
            {
                continue;
            }
            by_layer
                .entry(feat.experiment.layer.as_str())
                .or_default()
                .push(feat);
        }
        for list in by_layer.values_mut() {
            list.sort_by(|a, b| a.feature.id.cmp(&b.feature.id));
        }

        for (layer_id, layer) in &catalog.layers {
            if layer.mode == LayerMode::Launch {
                continue;
            }
            if !selected_set.contains(layer.domain.as_str()) {
                continue;
            }
            let bucket = hash_bps(&ctx.diversion_id, layer_id, &layer.salt);

            // Explicit test override takes precedence on this layer.
            if let Some(ovr) = ctx.overrides.get(layer_id) {
                if let Some(feat) = features.iter().find(|f| f.feature.id == ovr.exp_id)
                    && let Some(variant) = feat
                        .experiment
                        .variants
                        .iter()
                        .find(|v| v.id == ovr.variant_id)
                {
                    overridden = true;
                    Self::apply_variant(
                        layer_id,
                        layer,
                        feat,
                        variant,
                        bucket,
                        true,
                        &mut active_layers,
                        &mut effective_params,
                        &mut effective_slots,
                    );
                }
                continue;
            }

            let Some(layer_feats) = by_layer.get(layer_id.as_str()) else {
                continue;
            };
            // Partition the 0..10_000 layer bucket sequentially across active experiments/variants.
            let mut cursor: u32 = 0;
            'pick: for feat in layer_feats {
                for variant in &feat.experiment.variants {
                    let end = cursor.saturating_add(variant.weight_bps);
                    if bucket >= cursor && bucket < end {
                        Self::apply_variant(
                            layer_id,
                            layer,
                            feat,
                            variant,
                            bucket,
                            false,
                            &mut active_layers,
                            &mut effective_params,
                            &mut effective_slots,
                        );
                        break 'pick;
                    }
                    cursor = end;
                }
            }
        }

        // Canonical snapshot hash over sorted JSON representation.
        let hash_payload = serde_json::json!({
            "catalog_version": catalog.schema_version,
            "diversion_id": ctx.diversion_id,
            "selected_domains": selected_domains,
            "active_layers": active_layers,
            "effective_params": effective_params,
            "effective_slots": effective_slots,
            "overridden": overridden,
        });
        let snapshot_hash = format!("sha256:{}", sha256_hex(hash_payload.to_string().as_bytes()));

        ResolvedAssignmentSnapshot {
            catalog_version: catalog.schema_version,
            diversion_id: ctx.diversion_id.clone(),
            snapshot_hash,
            selected_domains,
            active_layers,
            effective_params,
            effective_slots,
            overridden,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_variant(
        layer_id: &str,
        layer: &LayerSpec,
        feat: &FeatureManifest,
        variant: &VariantSpec,
        bucket: u32,
        is_override: bool,
        active_layers: &mut BTreeMap<String, ActiveLayerAssignment>,
        effective_params: &mut BTreeMap<String, Value>,
        effective_slots: &mut BTreeMap<String, String>,
    ) {
        if let Some(slot_id) = &feat.experiment.slot {
            effective_slots.insert(slot_id.clone(), variant.implementation.clone());
        }
        for (k, v) in &variant.params {
            effective_params.insert(k.clone(), v.clone());
        }
        active_layers.insert(
            layer_id.to_string(),
            ActiveLayerAssignment {
                domain: layer.domain.clone(),
                layer: layer_id.to_string(),
                exp_id: feat.feature.id.clone(),
                variant_id: variant.id.clone(),
                slot: feat.experiment.slot.clone(),
                implementation: variant.implementation.clone(),
                freeze_scope: feat.experiment.freeze_scope,
                bucket_bps: bucket,
                overridden: is_override,
            },
        );
    }

    fn select_domains(catalog: &ExperimentCatalog, diversion_id: &str) -> Vec<String> {
        let mut selected = Vec::new();
        // Root domains have parent == None.
        let mut roots: Vec<(&String, &DomainSpec)> = catalog
            .domains
            .iter()
            .filter(|(_, d)| d.parent.is_none())
            .collect();
        roots.sort_by_key(|(k, _)| *k);

        let mut queue: Vec<String> = roots.into_iter().map(|(k, _)| k.clone()).collect();
        while let Some(parent_id) = queue.pop() {
            selected.push(parent_id.clone());
            let mut children: Vec<(&String, &DomainSpec)> = catalog
                .domains
                .iter()
                .filter(|(_, d)| d.parent.as_deref() == Some(parent_id.as_str()))
                .collect();
            children.sort_by_key(|(k, _)| *k);
            if children.is_empty() {
                continue;
            }
            let salt = catalog
                .domains
                .get(&parent_id)
                .map(|d| d.salt.as_str())
                .unwrap_or("");
            let bucket = hash_bps(diversion_id, &parent_id, salt);
            let mut cursor = 0u32;
            for (child_id, child_spec) in children {
                let end = cursor.saturating_add(child_spec.traffic_bps);
                if bucket >= cursor && bucket < end {
                    queue.push(child_id.clone());
                    break;
                }
                cursor = end;
            }
        }
        selected.sort();
        selected
    }
}

// ---------------------------------------------------------------------------
// Contract Fingerprinting
// ---------------------------------------------------------------------------

/// Compute a deterministic fingerprint of a slot contract and its listener events.
pub fn compute_slot_contract_hash(catalog: &ExperimentCatalog, slot_id: &str) -> Option<String> {
    let slot = catalog.slots.get(slot_id)?;
    let events: BTreeMap<&str, Option<&EventSpec>> = slot
        .listener_events
        .iter()
        .map(|e| (e.as_str(), catalog.events.get(e.as_str())))
        .collect();
    let payload = serde_json::json!({
        "slot_id": slot_id,
        "slot": slot,
        "listener_events": events,
    });
    Some(format!(
        "sha256:{}",
        sha256_hex(payload.to_string().as_bytes())
    ))
}

// ---------------------------------------------------------------------------
// Static Validation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentDiagnostic {
    pub severity: DiagnosticSeverity,
    pub rule: String,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ExperimentDiagnostic {
    pub fn error(
        rule: impl Into<String>,
        target: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            rule: rule.into(),
            target: target.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn warning(
        rule: impl Into<String>,
        target: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            rule: rule.into(),
            target: target.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

pub fn is_valid_experiment_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() < 3 || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Validate catalog invariants, experiment manifests, tombstones, TTLs, and
/// cross-layer write exclusivity.
///
/// `today` is an ISO date string `"YYYY-MM-DD"`.
pub fn validate_catalog_and_features(
    catalog: &ExperimentCatalog,
    features: &[FeatureManifest],
    tombstones: &TombstoneLedger,
    today: &str,
) -> Vec<ExperimentDiagnostic> {
    let mut diags = Vec::new();

    // 1. Tombstone lookup sets.
    let dead_exps: BTreeSet<&str> = tombstones
        .entries
        .iter()
        .filter(|e| e.kind == TombstoneKind::Experiment)
        .map(|e| e.id.as_str())
        .collect();
    let dead_params: BTreeSet<&str> = tombstones
        .entries
        .iter()
        .filter(|e| e.kind == TombstoneKind::Parameter)
        .map(|e| e.id.as_str())
        .collect();
    let dead_slots: BTreeSet<&str> = tombstones
        .entries
        .iter()
        .filter(|e| e.kind == TombstoneKind::Slot)
        .map(|e| e.id.as_str())
        .collect();

    // 2. Domain traffic sums.
    let mut children_bps: BTreeMap<&str, u32> = BTreeMap::new();
    for (id, d) in &catalog.domains {
        if d.traffic_bps > MAX_BPS {
            diags.push(ExperimentDiagnostic::error(
                "domain_traffic_overflow",
                id,
                format!("domain traffic_bps {} exceeds {MAX_BPS}", d.traffic_bps),
            ));
        }
        if let Some(parent) = &d.parent {
            if !catalog.domains.contains_key(parent) {
                diags.push(ExperimentDiagnostic::error(
                    "unknown_domain_parent",
                    id,
                    format!("domain `{id}` references unknown parent `{parent}`"),
                ));
            }
            *children_bps.entry(parent.as_str()).or_default() += d.traffic_bps;
        }
    }
    for (parent, sum) in children_bps {
        if sum > MAX_BPS {
            diags.push(ExperimentDiagnostic::error(
                "domain_children_traffic_exceeded",
                parent,
                format!("child domains under `{parent}` sum to {sum} bps (> {MAX_BPS})"),
            ));
        }
    }

    // 3. Layer salts uniqueness and domain validity.
    let mut seen_salts: BTreeMap<&str, &str> = BTreeMap::new();
    for (layer_id, layer) in &catalog.layers {
        if !catalog.domains.contains_key(&layer.domain) {
            diags.push(ExperimentDiagnostic::error(
                "unknown_layer_domain",
                layer_id,
                format!(
                    "layer `{layer_id}` references unknown domain `{}`",
                    layer.domain
                ),
            ));
        }
        if layer.mode != LayerMode::Launch {
            if layer.salt.is_empty() {
                diags.push(ExperimentDiagnostic::error(
                    "missing_layer_salt",
                    layer_id,
                    format!("layer `{layer_id}` must define a non-empty independent salt"),
                ));
            } else if let Some(prev) = seen_salts.insert(layer.salt.as_str(), layer_id.as_str()) {
                diags.push(ExperimentDiagnostic::error(
                    "reused_layer_salt",
                    layer_id,
                    format!("layer `{layer_id}` reuses salt already assigned to `{prev}`"),
                ));
            }
        }
    }

    // 4. Parameter/slot bindings and tombstone reuse checks.
    for (param_id, param) in &catalog.parameters {
        if dead_params.contains(param_id.as_str()) {
            diags.push(ExperimentDiagnostic::error(
                "tombstone_reuse",
                param_id,
                format!("parameter `{param_id}` is retired in tombstones.toml"),
            ));
        }
        if !catalog.layers.contains_key(&param.layer) {
            diags.push(ExperimentDiagnostic::error(
                "unknown_parameter_layer",
                param_id,
                format!(
                    "parameter `{param_id}` references unknown layer `{}`",
                    param.layer
                ),
            ));
        }
        if !param_value_matches_type(&param.default, param.param_type) {
            diags.push(ExperimentDiagnostic::error(
                "parameter_type_mismatch",
                param_id,
                format!(
                    "default value does not match declared type {:?}",
                    param.param_type
                ),
            ));
        }
    }
    for (slot_id, slot) in &catalog.slots {
        if dead_slots.contains(slot_id.as_str()) {
            diags.push(ExperimentDiagnostic::error(
                "tombstone_reuse",
                slot_id,
                format!("slot `{slot_id}` is retired in tombstones.toml"),
            ));
        }
        if !catalog.layers.contains_key(&slot.layer) {
            diags.push(ExperimentDiagnostic::error(
                "unknown_slot_layer",
                slot_id,
                format!("slot `{slot_id}` references unknown layer `{}`", slot.layer),
            ));
        }
        if slot.arity != "one_of_n" {
            diags.push(ExperimentDiagnostic::error(
                "invalid_slot_arity",
                slot_id,
                format!(
                    "slot `{slot_id}` has arity `{}`; only `one_of_n` is allowed (split multi-step overrides into explicit pipeline stages)",
                    slot.arity
                ),
            ));
        }
        for ev in &slot.listener_events {
            if !catalog.events.contains_key(ev) {
                diags.push(ExperimentDiagnostic::error(
                    "unregistered_event",
                    slot_id,
                    format!("slot `{slot_id}` listener event `{ev}` is not in [events]"),
                ));
            }
        }
    }

    // 5. Feature manifests: ID format, tombstone lock, TTL, layer/slot exclusivity,
    //    weight budget, save policy, parameter ownership, event registration.
    let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
    let mut layer_weights: BTreeMap<&str, u32> = BTreeMap::new();
    // (domain, component_or_resource_name) -> BTreeSet<layer_id>
    let mut comp_writers: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    let mut res_writers: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();

    for feat in features {
        let id = feat.feature.id.as_str();
        if !is_valid_experiment_id(id) {
            diags.push(ExperimentDiagnostic::error(
                "invalid_experiment_id",
                id,
                format!("experiment id `{id}` must match ^[a-z][a-z0-9_]{{2,63}}$"),
            ));
        }
        if !seen_ids.insert(id) {
            diags.push(ExperimentDiagnostic::error(
                "duplicate_experiment_id",
                id,
                format!("duplicate experiment id `{id}`"),
            ));
        }
        if dead_exps.contains(id) {
            diags.push(
                ExperimentDiagnostic::error(
                    "tombstone_reuse",
                    id,
                    format!("experiment id `{id}` is permanently locked in tombstones.toml"),
                )
                .with_hint("choose a new versioned experiment id instead of reusing a retired one"),
            );
        }
        if feat.feature.state == FeatureState::Active
            && !feat.feature.is_kill_switch
            && !today.is_empty()
            && !feat.feature.expires_at.is_empty()
            && feat.feature.expires_at.as_str() < today
        {
            diags.push(
                ExperimentDiagnostic::error(
                    "experiment_ttl_expired",
                    id,
                    format!(
                        "active experiment `{id}` expired on {} (today: {today})",
                        feat.feature.expires_at
                    ),
                )
                .with_hint("archive/promote the experiment with `pure exp archive` or renew TTL"),
            );
        }

        if let Some(layer) = catalog.layers.get(&feat.experiment.layer) {
            if layer.domain != feat.experiment.domain {
                diags.push(ExperimentDiagnostic::error(
                    "layer_domain_mismatch",
                    id,
                    format!(
                        "experiment `{id}` declares domain `{}` but layer `{}` belongs to `{}`",
                        feat.experiment.domain, feat.experiment.layer, layer.domain
                    ),
                ));
            }
        } else {
            diags.push(ExperimentDiagnostic::error(
                "unknown_experiment_layer",
                id,
                format!(
                    "experiment `{id}` references unknown layer `{}`",
                    feat.experiment.layer
                ),
            ));
        }

        if let Some(slot_id) = &feat.experiment.slot {
            match catalog.slots.get(slot_id) {
                None => diags.push(ExperimentDiagnostic::error(
                    "unknown_experiment_slot",
                    id,
                    format!("experiment `{id}` references unknown slot `{slot_id}`"),
                )),
                Some(slot) if slot.layer != feat.experiment.layer => {
                    diags.push(ExperimentDiagnostic::error(
                        "slot_layer_mismatch",
                        id,
                        format!(
                            "slot `{slot_id}` belongs to layer `{}`, but experiment `{id}` binds to `{}`",
                            slot.layer, feat.experiment.layer
                        ),
                    ));
                }
                Some(_) => {}
            }
        }

        // Check exclusive parameter ownership when a variant overrides a parameter.
        if feat.feature.state == FeatureState::Active {
            for variant in &feat.experiment.variants {
                *layer_weights
                    .entry(feat.experiment.layer.as_str())
                    .or_default() += variant.weight_bps;
                for param_key in variant.params.keys() {
                    match catalog.parameters.get(param_key) {
                        None => diags.push(ExperimentDiagnostic::error(
                            "unknown_parameter",
                            id,
                            format!(
                                "variant `{}` overrides unknown parameter `{param_key}`",
                                variant.id
                            ),
                        )),
                        Some(param) if param.layer != feat.experiment.layer => {
                            diags.push(ExperimentDiagnostic::error(
                                "cross_layer_parameter_override",
                                id,
                                format!(
                                    "parameter `{param_key}` belongs exclusively to layer `{}`, cannot be overridden by layer `{}`",
                                    param.layer, feat.experiment.layer
                                ),
                            ));
                        }
                        Some(param) => {
                            if !param_value_matches_type(
                                &variant.params[param_key],
                                param.param_type,
                            ) {
                                diags.push(ExperimentDiagnostic::error(
                                    "parameter_type_mismatch",
                                    id,
                                    format!(
                                        "variant `{}` sets parameter `{param_key}` with wrong type (expected {:?})",
                                        variant.id, param.param_type
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }

        // Save policy enforcement.
        if feat.blast_radius.persistent_save_policy == PersistentSavePolicy::ExplicitDowngrade
            && feat.blast_radius.downgrade_fn.trim().is_empty()
        {
            diags.push(ExperimentDiagnostic::error(
                "missing_downgrade_fn",
                id,
                format!("experiment `{id}` uses explicit_downgrade but `downgrade_fn` is empty"),
            ));
        }

        // Registered event check (builtin engine lifecycle events allowed).
        for ev in feat
            .blast_radius
            .emits_events
            .iter()
            .chain(feat.blast_radius.subscribes_events.iter())
        {
            if is_builtin_engine_event(ev) {
                continue;
            }
            if !catalog.events.contains_key(ev) {
                diags.push(ExperimentDiagnostic::error(
                    "unregistered_event",
                    id,
                    format!("experiment `{id}` references unregistered event `{ev}`"),
                ));
            }
        }

        // Cross-layer direct write collection for active experiments.
        if feat.feature.state == FeatureState::Active {
            for comp in &feat.blast_radius.writes_components {
                comp_writers
                    .entry((feat.experiment.domain.as_str(), comp.as_str()))
                    .or_default()
                    .insert(feat.experiment.layer.as_str());
            }
            for res in &feat.blast_radius.writes_resources {
                res_writers
                    .entry((feat.experiment.domain.as_str(), res.as_str()))
                    .or_default()
                    .insert(feat.experiment.layer.as_str());
            }
        }
    }

    for (layer_id, total_bps) in layer_weights {
        if total_bps > MAX_BPS {
            diags.push(ExperimentDiagnostic::error(
                "layer_weight_exceeded",
                layer_id,
                format!(
                    "active experiments in layer `{layer_id}` sum to {total_bps} bps (> {MAX_BPS})"
                ),
            ));
        }
    }

    // 6. Direct cross-layer write conflicts (excluding commutative_write components).
    for ((domain, comp), layers) in comp_writers {
        if layers.len() > 1 {
            let commutative = catalog
                .components
                .get(comp)
                .is_some_and(|c| c.commutative_write);
            if !commutative {
                let list: Vec<&str> = layers.into_iter().collect();
                diags.push(
                    ExperimentDiagnostic::error(
                        "cross_layer_write_conflict",
                        comp,
                        format!(
                            "component `{comp}` in domain `{domain}` is written by multiple layers: {}",
                            list.join(", ")
                        ),
                    )
                    .with_hint("move conflicting experiments to the same layer, or mark the component `commutative_write = true` in catalog.toml"),
                );
            }
        }
    }
    for ((domain, res), layers) in res_writers {
        if layers.len() > 1 {
            let list: Vec<&str> = layers.into_iter().collect();
            diags.push(ExperimentDiagnostic::error(
                "cross_layer_write_conflict",
                res,
                format!(
                    "resource `{res}` in domain `{domain}` is written by multiple layers: {}",
                    list.join(", ")
                ),
            ));
        }
    }

    diags
}

pub fn is_builtin_engine_event(name: &str) -> bool {
    matches!(
        name,
        "init"
            | "reload"
            | "unload"
            | "update"
            | "screenshot"
            | "operation_completed"
            | "asset_loaded"
            | "asset_load_failed"
            | "scene_spawned"
            | "key_down"
            | "key_up"
            | "mouse_move"
            | "mouse_down"
            | "mouse_up"
            | "wheel"
    )
}

fn param_value_matches_type(value: &Value, expected: ParameterType) -> bool {
    match expected {
        ParameterType::Bool => value.is_boolean(),
        ParameterType::I64 => value.is_i64(),
        ParameterType::F64 => value.is_f64() || value.is_i64() || value.is_u64(),
        ParameterType::String => value.is_string(),
        ParameterType::Json => true,
    }
}

// ---------------------------------------------------------------------------
// Pairwise (2-wise) covering-array generator for headless combination testing
// ---------------------------------------------------------------------------

/// One test case mapping `layer_id -> VariantOverride`.
pub type PairwiseCase = BTreeMap<String, VariantOverride>;

/// Generate a compact 2-wise covering array across all active layers and their variants.
/// Every pair of `(layer_a: variant_a, layer_b: variant_b)` appears in at least one case.
pub fn generate_pairwise_matrix(features: &[FeatureManifest]) -> Vec<PairwiseCase> {
    let mut layer_options: BTreeMap<String, Vec<VariantOverride>> = BTreeMap::new();
    for feat in features {
        if feat.feature.state != FeatureState::Active {
            continue;
        }
        let entry = layer_options
            .entry(feat.experiment.layer.clone())
            .or_default();
        for v in &feat.experiment.variants {
            entry.push(VariantOverride {
                exp_id: feat.feature.id.clone(),
                variant_id: v.id.clone(),
            });
        }
    }

    let layers: Vec<(String, Vec<VariantOverride>)> = layer_options.into_iter().collect();
    if layers.is_empty() {
        return Vec::new();
    }
    if layers.len() == 1 {
        return layers[0]
            .1
            .iter()
            .map(|opt| {
                let mut m = BTreeMap::new();
                m.insert(layers[0].0.clone(), opt.clone());
                m
            })
            .collect();
    }

    // Track all uncovered pairs: (li, vi, lj, vj) with li < lj.
    let mut uncovered: BTreeSet<(usize, usize, usize, usize)> = BTreeSet::new();
    for i in 0..layers.len() {
        for j in (i + 1)..layers.len() {
            for vi in 0..layers[i].1.len() {
                for vj in 0..layers[j].1.len() {
                    uncovered.insert((i, vi, j, vj));
                }
            }
        }
    }

    let mut cases = Vec::new();
    while !uncovered.is_empty() {
        // Seed row with the first uncovered pair.
        let (seed_i, seed_vi, seed_j, seed_vj) = *uncovered.iter().next().expect("non-empty");
        let mut row: Vec<Option<usize>> = vec![None; layers.len()];
        row[seed_i] = Some(seed_vi);
        row[seed_j] = Some(seed_vj);

        // Greedily pick remaining columns to maximize newly covered pairs.
        for col in 0..layers.len() {
            if row[col].is_some() {
                continue;
            }
            let mut best_v = 0usize;
            let mut best_gain = 0usize;
            for v in 0..layers[col].1.len() {
                let mut gain = 0usize;
                for (other_col, other_v) in row.iter().enumerate() {
                    if let Some(ov) = other_v {
                        let key = if col < other_col {
                            (col, v, other_col, *ov)
                        } else {
                            (other_col, *ov, col, v)
                        };
                        if uncovered.contains(&key) {
                            gain += 1;
                        }
                    }
                }
                if gain > best_gain {
                    best_gain = gain;
                    best_v = v;
                }
            }
            row[col] = Some(best_v);
        }

        // Remove all pairs covered by this row.
        for i in 0..layers.len() {
            for j in (i + 1)..layers.len() {
                let vi = row[i].unwrap_or(0);
                let vj = row[j].unwrap_or(0);
                uncovered.remove(&(i, vi, j, vj));
            }
        }

        let mut case_map = BTreeMap::new();
        for (i, (layer_id, opts)) in layers.iter().enumerate() {
            let v = row[i].unwrap_or(0);
            case_map.insert(layer_id.clone(), opts[v].clone());
        }
        cases.push(case_map);
    }

    cases
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_catalog() -> ExperimentCatalog {
        let mut domains = BTreeMap::new();
        domains.insert(
            "default".into(),
            DomainSpec {
                description: "root".into(),
                parent: None,
                traffic_bps: 10_000,
                mode: DomainMode::Overlapping,
                salt: "root_salt".into(),
            },
        );
        domains.insert(
            "overlapping_default".into(),
            DomainSpec {
                description: "overlap".into(),
                parent: Some("default".into()),
                traffic_bps: 10_000,
                mode: DomainMode::Overlapping,
                salt: "ov_salt".into(),
            },
        );

        let mut layers = BTreeMap::new();
        layers.insert(
            "layer.combat".into(),
            LayerSpec {
                domain: "overlapping_default".into(),
                salt: "combat_salt_1".into(),
                owner: "combat".into(),
                freeze_scope: FreezeScope::Match,
                mode: LayerMode::Experiment,
            },
        );
        layers.insert(
            "layer.economy".into(),
            LayerSpec {
                domain: "overlapping_default".into(),
                salt: "economy_salt_2".into(),
                owner: "econ".into(),
                freeze_scope: FreezeScope::Match,
                mode: LayerMode::Experiment,
            },
        );
        layers.insert(
            "layer.launch".into(),
            LayerSpec {
                domain: "default".into(),
                salt: String::new(),
                owner: "core".into(),
                freeze_scope: FreezeScope::Boot,
                mode: LayerMode::Launch,
            },
        );

        let mut parameters = BTreeMap::new();
        parameters.insert(
            "combat.crit".into(),
            ParameterSpec {
                layer: "layer.combat".into(),
                param_type: ParameterType::F64,
                default: json!(1.5),
                min: Some(1.0),
                max: Some(5.0),
                description: "crit".into(),
            },
        );
        parameters.insert(
            "economy.gold_mult".into(),
            ParameterSpec {
                layer: "layer.economy".into(),
                param_type: ParameterType::F64,
                default: json!(1.0),
                min: None,
                max: None,
                description: "gold".into(),
            },
        );

        let mut slots = BTreeMap::new();
        slots.insert(
            "slot.combat.policy".into(),
            SlotSpec {
                layer: "layer.combat".into(),
                tier: SlotTier::PolicySlot,
                host_kind: SlotHostKind::RustAndScript,
                arity: "one_of_n".into(),
                input_schema: None,
                output_schema: None,
                default_impl: "core::default_dmg".into(),
                listener_events: vec!["combat:done".into()],
                contract_version: 1,
            },
        );

        let mut events = BTreeMap::new();
        events.insert(
            "combat:done".into(),
            EventSpec {
                payload_schema: None,
                owner: "combat".into(),
                description: "".into(),
            },
        );

        ExperimentCatalog {
            schema_version: 1,
            vault: None,
            domains,
            layers,
            parameters,
            slots,
            events,
            components: BTreeMap::new(),
        }
    }

    fn mk_feature(id: &str, layer: &str, slot: Option<&str>) -> FeatureManifest {
        FeatureManifest {
            feature: FeatureMeta {
                id: id.into(),
                owner: "team".into(),
                created_at: "2026-12-01".into(),
                expires_at: "2027-03-01".into(),
                state: FeatureState::Active,
                tier: SlotTier::PolicySlot,
                is_kill_switch: false,
            },
            experiment: ExperimentBinding {
                domain: "overlapping_default".into(),
                layer: layer.into(),
                slot: slot.map(str::to_string),
                slot_contract_hash: String::new(),
                freeze_scope: FreezeScope::Match,
                variants: vec![
                    VariantSpec {
                        id: "control".into(),
                        weight_bps: 5000,
                        implementation: "core::default_dmg".into(),
                        params: BTreeMap::new(),
                    },
                    VariantSpec {
                        id: "treatment".into(),
                        weight_bps: 5000,
                        implementation: "exp::new_dmg".into(),
                        params: BTreeMap::new(),
                    },
                ],
                param_overrides: BTreeMap::new(),
            },
            rust: None,
            blast_radius: BlastRadius::default(),
            assets: None,
        }
    }

    #[test]
    fn sha256_matches_nist_abc() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn diversion_is_deterministic_uniform_and_orthogonal() {
        let cat = sample_catalog();
        let mut f1 = mk_feature("exp_combat_a", "layer.combat", Some("slot.combat.policy"));
        f1.experiment.variants[1]
            .params
            .insert("combat.crit".into(), json!(2.0));
        let mut f2 = mk_feature("exp_econ_b", "layer.economy", None);
        f2.experiment.variants[1]
            .params
            .insert("economy.gold_mult".into(), json!(1.25));
        let features = vec![f1, f2];

        let s1 = DiversionEngine::resolve(
            &cat,
            &features,
            &DiversionContext {
                diversion_id: "player_42".into(),
                ..Default::default()
            },
        );
        let s2 = DiversionEngine::resolve(
            &cat,
            &features,
            &DiversionContext {
                diversion_id: "player_42".into(),
                ..Default::default()
            },
        );
        assert_eq!(s1.snapshot_hash, s2.snapshot_hash);

        // Statistical check across 10,000 synthetic players: uniformity & cross-layer independence.
        let n = 10_000usize;
        let mut c_treat = 0usize;
        let mut e_treat = 0usize;
        let mut both = 0usize;
        for i in 0..n {
            let snap = DiversionEngine::resolve(
                &cat,
                &features,
                &DiversionContext {
                    diversion_id: format!("u_{i}"),
                    ..Default::default()
                },
            );
            let ct = snap
                .active_layers
                .get("layer.combat")
                .is_some_and(|a| a.variant_id == "treatment");
            let et = snap
                .active_layers
                .get("layer.economy")
                .is_some_and(|a| a.variant_id == "treatment");
            if ct {
                c_treat += 1;
            }
            if et {
                e_treat += 1;
            }
            if ct && et {
                both += 1;
            }
        }
        let pc = c_treat as f64 / n as f64;
        let pe = e_treat as f64 / n as f64;
        let pboth = both as f64 / n as f64;
        assert!((pc - 0.5).abs() < 0.03, "combat treatment ratio={pc}");
        assert!((pe - 0.5).abs() < 0.03, "economy treatment ratio={pe}");
        assert!(
            (pboth - pc * pe).abs() < 0.02,
            "layers not independent: pboth={pboth}, pc*pe={}",
            pc * pe
        );
    }

    #[test]
    fn launch_layer_overrides_baseline_and_releases_experiment_layer() {
        let cat = sample_catalog();
        let mut launch = mk_feature("exp_launch_crit", "layer.launch", None);
        launch.experiment.domain = "default".into();
        launch.feature.state = FeatureState::Launching;
        launch
            .experiment
            .param_overrides
            .insert("combat.crit".into(), json!(2.2));
        let snap = DiversionEngine::resolve(
            &cat,
            &[launch],
            &DiversionContext {
                diversion_id: "u_99".into(),
                ..Default::default()
            },
        );
        assert_eq!(snap.effective_params["combat.crit"], json!(2.2));
        assert!(!snap.active_layers.contains_key("layer.combat"));
    }

    #[test]
    fn validation_catches_conflicts_tombstone_and_cross_layer_param() {
        let cat = sample_catalog();
        let mut f1 = mk_feature("exp_retired", "layer.combat", Some("slot.combat.policy"));
        f1.blast_radius.writes_components = vec!["Health".into()];
        // Illegal cross-layer parameter override.
        f1.experiment.variants[1]
            .params
            .insert("economy.gold_mult".into(), json!(2.0));
        // Expired TTL.
        f1.feature.expires_at = "2026-01-01".into();

        let mut f2 = mk_feature("exp_econ_bad", "layer.economy", None);
        f2.blast_radius.writes_components = vec!["Health".into()];

        let tombstones = TombstoneLedger {
            entries: vec![TombstoneEntry {
                kind: TombstoneKind::Experiment,
                id: "exp_retired".into(),
                outcome: TombstoneOutcome::Archived,
                retired_at: "2026-10-01".into(),
                vault_tag: "archive/2026/exp_retired".into(),
                contract_hash: "sha256:00".into(),
            }],
        };

        let diags = validate_catalog_and_features(&cat, &[f1, f2], &tombstones, "2026-12-24");
        let rules: BTreeSet<&str> = diags.iter().map(|d| d.rule.as_str()).collect();
        assert!(
            rules.contains("tombstone_reuse"),
            "missing tombstone_reuse: {rules:?}"
        );
        assert!(
            rules.contains("experiment_ttl_expired"),
            "missing ttl check: {rules:?}"
        );
        assert!(
            rules.contains("cross_layer_parameter_override"),
            "missing cross-layer param: {rules:?}"
        );
        assert!(
            rules.contains("cross_layer_write_conflict"),
            "missing cross-layer write conflict: {rules:?}"
        );
    }

    #[test]
    fn commutative_component_allows_multi_layer_write() {
        let mut cat = sample_catalog();
        cat.components.insert(
            "DamageModifierQueue".into(),
            ComponentSpec {
                commutative_write: true,
                merge_strategy: Some("ordered_append_by_stage".into()),
            },
        );
        let mut f1 = mk_feature("exp_a", "layer.combat", None);
        f1.blast_radius.writes_components = vec!["DamageModifierQueue".into()];
        let mut f2 = mk_feature("exp_b", "layer.economy", None);
        f2.blast_radius.writes_components = vec!["DamageModifierQueue".into()];
        let diags = validate_catalog_and_features(
            &cat,
            &[f1, f2],
            &TombstoneLedger::default(),
            "2026-12-24",
        );
        assert!(
            diags.iter().all(|d| d.rule != "cross_layer_write_conflict"),
            "unexpected conflict: {diags:?}"
        );
    }

    #[test]
    fn pairwise_covers_all_pairs_compactly_for_12_layers() {
        let features: Vec<FeatureManifest> = (0..12)
            .map(|i| mk_feature(&format!("exp_l{i}"), &format!("layer.l{i}"), None))
            .collect();
        let cases = generate_pairwise_matrix(&features);
        // Full cartesian product is 2^12 = 4096; 2-wise must be dramatically smaller.
        assert!(cases.len() <= 16, "pairwise too big: {}", cases.len());
        for i in 0..12 {
            for j in (i + 1)..12 {
                let li = format!("layer.l{i}");
                let lj = format!("layer.l{j}");
                for vi in ["control", "treatment"] {
                    for vj in ["control", "treatment"] {
                        let covered = cases
                            .iter()
                            .any(|c| c[&li].variant_id == vi && c[&lj].variant_id == vj);
                        assert!(covered, "uncovered pair ({li}={vi}, {lj}={vj})");
                    }
                }
            }
        }
    }
}
