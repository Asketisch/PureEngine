//! `data.*` — engine-managed game data store and deterministic RNG streams (ADR-0009).
//!
//! All data written here belongs to D1 (Authoritative Simulation State): it is quota-checked,
//! hashed into `state.hash`, snapshotted/restored atomically by `state.checkpoint`/`state.restore`,
//! and can be persisted atomically to `.pure/data/<slot>.json`.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger, replay::canonical_json_bytes};

use crate::{
    caps::Result,
    ctx::EngineCtx,
    data_store::{DeterministicRngRes, GameDataStore},
    path_guard,
    project::permission,
};

fn default_namespace() -> String {
    "game".to_string()
}

fn default_rng_stream() -> String {
    "default".to_string()
}

fn default_rng_kind() -> String {
    "f64".to_string()
}

// ------------------------------------------------------------------ GameDataStore

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataGetParams {
    /// Logical namespace (default `"game"`).
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Specific key to read; omit to return the entire namespace object.
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataGetResult {
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub exists: bool,
    pub value: Value,
    pub rev: u64,
}

fn get(ctx: &mut EngineCtx, params: DataGetParams) -> Result<DataGetResult> {
    GameDataStore::validate_name("namespace", &params.namespace)?;
    if let Some(k) = &params.key {
        GameDataStore::validate_name("key", k)?;
    }
    let store = ctx.world().resource::<GameDataStore>();
    let value = store.get(&params.namespace, params.key.as_deref());
    Ok(DataGetResult {
        namespace: params.namespace,
        key: params.key,
        exists: value.is_some(),
        value: value.unwrap_or(Value::Null),
        rev: store.rev(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataSetParams {
    /// Logical namespace (default `"game"`).
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataSetResult {
    pub namespace: String,
    pub key: String,
    pub bytes_used: u64,
    pub rev: u64,
}

fn set(ctx: &mut EngineCtx, params: DataSetParams) -> Result<DataSetResult> {
    let max_bytes = ctx.session().limits.max_data_store_bytes;
    let bytes_used = ctx.world().resource_mut::<GameDataStore>().set(
        &params.namespace,
        &params.key,
        params.value,
        max_bytes,
    )?;
    let rev = ctx.world().resource::<GameDataStore>().rev();
    ctx.session().pending_world_rev_bump = true;
    Ok(DataSetResult {
        namespace: params.namespace,
        key: params.key,
        bytes_used,
        rev,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataDeleteParams {
    /// Logical namespace (default `"game"`).
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Specific key to delete; omit to clear the entire namespace.
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataDeleteResult {
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub deleted: bool,
    pub bytes_used: u64,
    pub rev: u64,
}

fn delete(ctx: &mut EngineCtx, params: DataDeleteParams) -> Result<DataDeleteResult> {
    GameDataStore::validate_name("namespace", &params.namespace)?;
    if let Some(k) = &params.key {
        GameDataStore::validate_name("key", k)?;
    }
    let removed = ctx
        .world()
        .resource_mut::<GameDataStore>()
        .delete(&params.namespace, params.key.as_deref());
    if removed {
        ctx.session().pending_world_rev_bump = true;
    }
    let store = ctx.world().resource::<GameDataStore>();
    Ok(DataDeleteResult {
        namespace: params.namespace,
        key: params.key,
        deleted: removed,
        bytes_used: store.bytes_used(),
        rev: store.rev(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataListParams {
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataListResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespaces: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_count: Option<usize>,
    pub bytes_used: u64,
    pub rev: u64,
}

fn list(ctx: &mut EngineCtx, params: DataListParams) -> Result<DataListResult> {
    if let Some(ns) = &params.namespace {
        GameDataStore::validate_name("namespace", ns)?;
    }
    let raw = ctx
        .world()
        .resource::<GameDataStore>()
        .list(params.namespace.as_deref());
    Ok(DataListResult {
        namespace: raw
            .get("namespace")
            .and_then(Value::as_str)
            .map(str::to_string),
        keys: raw
            .get("keys")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        count: raw.get("count").and_then(Value::as_u64).map(|n| n as usize),
        namespaces: raw
            .get("namespaces")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        namespace_count: raw
            .get("namespace_count")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        key_count: raw
            .get("key_count")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        bytes_used: raw.get("bytes_used").and_then(Value::as_u64).unwrap_or(0),
        rev: raw.get("rev").and_then(Value::as_u64).unwrap_or(0),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataSaveParams {
    /// Slot name or relative path under `.pure/data/` (e.g. `"slot1.json"`).
    pub path: String,
    /// Optional namespace subset; omit to save all namespaces.
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedDataFile {
    format: String,
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    data: BTreeMap<String, BTreeMap<String, Value>>,
    sha256: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataSaveResult {
    pub path: String,
    pub bytes: usize,
    pub sha256: String,
}

fn save(ctx: &mut EngineCtx, params: DataSaveParams) -> Result<DataSaveResult> {
    let root = path_guard::project_root(ctx);
    let target = path_guard::resolve_output(&root, Path::new(&params.path), "data")?;
    let exported = {
        let store = ctx.world().resource::<GameDataStore>();
        match &params.namespace {
            Some(ns) => {
                GameDataStore::validate_name("namespace", ns)?;
                let mut map = BTreeMap::new();
                if let Some(full) = store.export().remove(ns) {
                    map.insert(ns.clone(), full);
                }
                map
            }
            None => store.export(),
        }
    };
    let hash = pure_spec::replay::canonical_hash(&exported);
    let doc = PersistedDataFile {
        format: "pureengine.data".to_string(),
        version: 1,
        namespace: params.namespace.clone(),
        data: exported,
        sha256: hash.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|e| EngineError::internal(format!("encode data file: {e}")))?;
    path_guard::atomic_write(&target, &bytes)?;
    Ok(DataSaveResult {
        path: target.to_string_lossy().into_owned(),
        bytes: bytes.len(),
        sha256: hash,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DataLoadParams {
    /// Slot name or relative path under `.pure/data/`.
    pub path: String,
    /// When `true` (default), merge loaded namespaces into existing data; `false` replaces all.
    #[serde(default = "default_true")]
    pub merge: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DataLoadResult {
    pub path: String,
    pub bytes_used: u64,
    pub sha256: String,
}

fn load(ctx: &mut EngineCtx, params: DataLoadParams) -> Result<DataLoadResult> {
    let root = path_guard::project_root(ctx);
    let target = path_guard::resolve_domain_read(&root, Path::new(&params.path), "data")?;
    let raw =
        std::fs::read_to_string(&target).map_err(|e| EngineError::io(target.display(), &e))?;
    let doc: PersistedDataFile = serde_json::from_str(&raw).map_err(|e| {
        EngineError::param_error(
            "path",
            format!("invalid data file `{}`: {e}", params.path),
            None,
        )
    })?;
    if doc.format != "pureengine.data" || doc.version != 1 {
        return Err(EngineError::unsupported(format!(
            "unsupported data file format `{}` v{}",
            doc.format, doc.version
        )));
    }
    let actual_hash = pure_spec::replay::canonical_hash(&doc.data);
    if actual_hash != doc.sha256 {
        return Err(EngineError::param_error(
            "path",
            "data file integrity mismatch: sha256 does not match payload",
            None,
        ));
    }
    let max_bytes = ctx.session().limits.max_data_store_bytes;
    let next = if params.merge {
        let mut current = ctx.world().resource::<GameDataStore>().export();
        for (ns, kvs) in doc.data {
            let entry = current.entry(ns).or_default();
            for (k, v) in kvs {
                entry.insert(k, v);
            }
        }
        current
    } else {
        doc.data
    };
    let bytes =
        canonical_json_bytes(&serde_json::to_value(&next).unwrap_or(Value::Null)).len() as u64;
    ctx.world()
        .resource_mut::<GameDataStore>()
        .replace_all(next, max_bytes)?;
    ctx.session().pending_world_rev_bump = true;
    Ok(DataLoadResult {
        path: target.to_string_lossy().into_owned(),
        bytes_used: bytes,
        sha256: actual_hash,
    })
}

// ------------------------------------------------------------------ Deterministic RNG

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RngSeedParams {
    #[serde(default = "default_rng_stream")]
    pub stream: String,
    pub seed: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RngSeedResult {
    pub stream: String,
    pub seed: u64,
    pub draws: u64,
}

fn rng_seed(ctx: &mut EngineCtx, params: RngSeedParams) -> Result<RngSeedResult> {
    GameDataStore::validate_name("stream", &params.stream)?;
    let s = ctx
        .world()
        .resource_mut::<DeterministicRngRes>()
        .seed(&params.stream, params.seed)
        .clone();
    ctx.session().pending_world_rev_bump = true;
    Ok(RngSeedResult {
        stream: params.stream,
        seed: s.seed,
        draws: s.draws,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RngNextParams {
    #[serde(default = "default_rng_stream")]
    pub stream: String,
    /// Output kind: `"f64"` (default, `[0, 1)`), `"u64"`, `"bool"`, or `"range"` (inclusive `[min, max]`).
    #[serde(default = "default_rng_kind")]
    pub kind: String,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RngNextResult {
    pub stream: String,
    pub kind: String,
    pub value: Value,
    pub draws: u64,
}

fn rng_next(ctx: &mut EngineCtx, params: RngNextParams) -> Result<RngNextResult> {
    GameDataStore::validate_name("stream", &params.stream)?;
    let (value, draws) = {
        let mut res = ctx.world().resource_mut::<DeterministicRngRes>();
        let stream = res.stream_mut(&params.stream);
        let val = match params.kind.as_str() {
            "f64" => json!(stream.next_f64()),
            "u64" => json!(stream.next_u64()),
            "bool" => json!(stream.next_bool()),
            "range" => {
                let min = params.min.ok_or_else(|| {
                    EngineError::param_error("min", "`range` requires `min` and `max`", None)
                })?;
                let max = params.max.ok_or_else(|| {
                    EngineError::param_error("max", "`range` requires `min` and `max`", None)
                })?;
                let v = stream.next_range_i64(min, max).ok_or_else(|| {
                    EngineError::param_error("min", "`min` must be <= `max`", None)
                })?;
                json!(v)
            }
            other => {
                return Err(EngineError::param_error(
                    "kind",
                    format!("unknown rng kind `{other}`"),
                    Some("use `f64`, `u64`, `bool`, or `range`".into()),
                ));
            }
        };
        (val, stream.draws)
    };
    ctx.session().pending_world_rev_bump = true;
    Ok(RngNextResult {
        stream: params.stream,
        kind: params.kind,
        value,
        draws,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<DataGetParams, DataGetResult>(
            "data.get",
            "Read a key or namespace from the managed authoritative game data store",
        )
        .danger(Danger::ReadOnly)
        .example("read score", json!({ "namespace": "game", "key": "score" }))
        .handler(get);

    registry
        .capability::<DataSetParams, DataSetResult>(
            "data.set",
            "Write a JSON value to the managed authoritative game data store",
        )
        .example(
            "set score",
            json!({ "namespace": "game", "key": "score", "value": 10 }),
        )
        .handler(set);

    registry
        .capability::<DataDeleteParams, DataDeleteResult>(
            "data.delete",
            "Delete a key or namespace from the managed game data store",
        )
        .example("delete key", json!({ "namespace": "game", "key": "score" }))
        .handler(delete);

    registry
        .capability::<DataListParams, DataListResult>(
            "data.list",
            "List namespaces, keys, and memory usage of the managed game data store",
        )
        .danger(Danger::ReadOnly)
        .handler(list);

    registry
        .capability::<DataSaveParams, DataSaveResult>(
            "data.save",
            "Atomically persist managed game data to `.pure/data/`",
        )
        .example("save slot", json!({ "path": "slot1.json" }))
        .permission(permission::FS_WRITE)
        .handler(save);

    registry
        .capability::<DataLoadParams, DataLoadResult>(
            "data.load",
            "Load persisted game data from `.pure/data/`",
        )
        .example("load slot", json!({ "path": "slot1.json" }))
        .permission(permission::FS_READ)
        .handler(load);

    registry
        .capability::<RngSeedParams, RngSeedResult>(
            "data.rng_seed",
            "Seed or reset a named deterministic PRNG stream",
        )
        .example(
            "seed default stream",
            json!({ "stream": "default", "seed": 42 }),
        )
        .handler(rng_seed);

    registry
        .capability::<RngNextParams, RngNextResult>(
            "data.rng_next",
            "Draw the next deterministic random value from a named stream",
        )
        .example(
            "draw 1..=6",
            json!({ "stream": "default", "kind": "range", "min": 1, "max": 6 }),
        )
        .handler(rng_next);
}
