//! Engine-managed authoritative game data store (`GameDataStore`) and deterministic
//! multi-stream PRNG (`DeterministicRngRes`) (ADR-0009).
//!
//! Both live in D1 (Authoritative Simulation State): every mutation updates `world_rev`,
//! enforces `[limits].max_data_store_bytes`, enters `CheckpointV1` and `state_hash`, and
//! rolls back atomically on checkpoint restore.

use std::collections::BTreeMap;

use bevy::ecs::resource::Resource;
use serde_json::{Value, json};

use pure_spec::{
    EngineError,
    experiment::sha256_bytes,
    replay::{DeterministicRngStream, canonical_json_bytes},
};

/// Default deterministic seed when a stream is drawn before an explicit `data.rng_seed`.
const DEFAULT_SEED: u64 = 0x5055_5245_454E_4749;

/// Structured namespaced key-value game data store (D1 authoritative state).
#[derive(Resource, Debug, Clone, Default)]
pub struct GameDataStore {
    namespaces: BTreeMap<String, BTreeMap<String, Value>>,
    bytes_used: u64,
    rev: u64,
}

impl GameDataStore {
    pub fn bytes_used(&self) -> u64 {
        self.bytes_used
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn validate_name(label: &str, name: &str) -> Result<(), EngineError> {
        if name.is_empty() || name.len() > 128 {
            return Err(EngineError::param_error(
                label,
                format!("{label} must be 1..=128 characters"),
                None,
            ));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
        {
            return Err(EngineError::param_error(
                label,
                format!(
                    "{label} `{name}` contains invalid characters (allowed: ASCII letters, digits, `_`, `-`, `.`, `:`, `/`)"
                ),
                None,
            ));
        }
        Ok(())
    }

    pub fn get(&self, namespace: &str, key: Option<&str>) -> Option<Value> {
        let ns = self.namespaces.get(namespace)?;
        match key {
            Some(k) => ns.get(k).cloned(),
            None => Some(Value::Object(
                ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            )),
        }
    }

    /// Write a key inside `namespace` after pre-checking `max_bytes` with zero side effects on overflow.
    pub fn set(
        &mut self,
        namespace: &str,
        key: &str,
        value: Value,
        max_bytes: u64,
    ) -> Result<u64, EngineError> {
        Self::validate_name("namespace", namespace)?;
        Self::validate_name("key", key)?;
        let mut candidate = self.namespaces.clone();
        candidate
            .entry(namespace.to_string())
            .or_default()
            .insert(key.to_string(), value);
        let new_bytes = serialized_size(&candidate);
        if new_bytes > max_bytes {
            return Err(EngineError::quota_exceeded(
                max_bytes,
                self.bytes_used,
                new_bytes.saturating_sub(self.bytes_used).max(1),
                "data_store",
            ));
        }
        self.namespaces = candidate;
        self.bytes_used = new_bytes;
        self.rev = self.rev.saturating_add(1);
        Ok(self.bytes_used)
    }

    /// Delete one key or an entire namespace. Returns whether anything was removed.
    pub fn delete(&mut self, namespace: &str, key: Option<&str>) -> bool {
        let removed = match key {
            Some(k) => {
                let mut hit = false;
                if let Some(ns) = self.namespaces.get_mut(namespace) {
                    hit = ns.remove(k).is_some();
                    if ns.is_empty() {
                        self.namespaces.remove(namespace);
                    }
                }
                hit
            }
            None => self.namespaces.remove(namespace).is_some(),
        };
        if removed {
            self.bytes_used = serialized_size(&self.namespaces);
            self.rev = self.rev.saturating_add(1);
        }
        removed
    }

    pub fn list(&self, namespace: Option<&str>) -> Value {
        match namespace {
            Some(ns) => {
                let keys: Vec<&String> = self
                    .namespaces
                    .get(ns)
                    .map(|m| m.keys().collect())
                    .unwrap_or_default();
                json!({
                    "namespace": ns,
                    "keys": keys,
                    "count": keys.len(),
                    "bytes_used": self.bytes_used,
                    "rev": self.rev,
                })
            }
            None => {
                let namespaces: BTreeMap<&String, Vec<&String>> = self
                    .namespaces
                    .iter()
                    .map(|(ns, map)| (ns, map.keys().collect()))
                    .collect();
                let key_count: usize = self.namespaces.values().map(BTreeMap::len).sum();
                json!({
                    "namespaces": namespaces,
                    "namespace_count": self.namespaces.len(),
                    "key_count": key_count,
                    "bytes_used": self.bytes_used,
                    "rev": self.rev,
                })
            }
        }
    }

    pub fn export(&self) -> BTreeMap<String, BTreeMap<String, Value>> {
        self.namespaces.clone()
    }

    pub fn replace_all(
        &mut self,
        data: BTreeMap<String, BTreeMap<String, Value>>,
        max_bytes: u64,
    ) -> Result<(), EngineError> {
        let new_bytes = serialized_size(&data);
        if new_bytes > max_bytes {
            return Err(EngineError::quota_exceeded(
                max_bytes,
                self.bytes_used,
                new_bytes,
                "data_store",
            ));
        }
        self.namespaces = data;
        self.bytes_used = new_bytes;
        self.rev = self.rev.saturating_add(1);
        Ok(())
    }
}

pub fn serialized_size(data: &BTreeMap<String, BTreeMap<String, Value>>) -> u64 {
    let val = serde_json::to_value(data).unwrap_or(Value::Null);
    canonical_json_bytes(&val).len() as u64
}

/// Engine-managed named deterministic PRNG streams (D1 authoritative state).
#[derive(Resource, Debug, Clone, Default)]
pub struct DeterministicRngRes {
    streams: BTreeMap<String, DeterministicRngStream>,
}

impl DeterministicRngRes {
    fn default_seed_for(stream: &str) -> u64 {
        if stream == "default" {
            return DEFAULT_SEED;
        }
        let digest = sha256_bytes(format!("pureengine.rng:{stream}").as_bytes());
        u64::from_le_bytes(digest[..8].try_into().unwrap_or([1; 8]))
    }

    pub fn seed(&mut self, stream: &str, seed: u64) -> &DeterministicRngStream {
        let rng = DeterministicRngStream::from_seed(seed);
        self.streams.insert(stream.to_string(), rng);
        self.streams.get(stream).expect("just inserted")
    }

    pub fn stream_mut(&mut self, stream: &str) -> &mut DeterministicRngStream {
        self.streams
            .entry(stream.to_string())
            .or_insert_with(|| DeterministicRngStream::from_seed(Self::default_seed_for(stream)))
    }

    pub fn export(&self) -> BTreeMap<String, DeterministicRngStream> {
        self.streams.clone()
    }

    pub fn replace_all(&mut self, streams: BTreeMap<String, DeterministicRngStream>) {
        self.streams = streams;
    }
}
