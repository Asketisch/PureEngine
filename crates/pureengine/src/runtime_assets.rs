//! Assets created at runtime (procedural meshes, materials, textures) and their
//! stable, human-readable references.
//!
//! A `Handle` created in memory has no path, so it cannot be named in JSON. The engine
//! registers it here under a key such as `runtime:mesh/1`; that key is what agents and
//! scripts put into `Mesh3d`, `Sprite.image`, ... and what the codec prints back out.

use std::collections::BTreeMap;

use bevy::{
    asset::{UntypedAssetId, UntypedHandle},
    ecs::resource::Resource,
};
use serde_json::{Value, json};

/// Prefix of every runtime asset reference.
pub const SCHEME: &str = "runtime:";

#[derive(Resource, Default)]
pub struct RuntimeAssets {
    by_key: BTreeMap<String, Entry>,
    by_id: BTreeMap<AssetKey, String>,
    counters: BTreeMap<String, u64>,
}

struct Entry {
    handle: UntypedHandle,
    /// TypeId of the asset the handle points to.
    asset_type: std::any::TypeId,
    /// Short label of the asset type, e.g. `Mesh`.
    type_name: String,
    bytes: u64,
    pub owner: Option<String>,
}

impl RuntimeAssets {
    /// Register `handle` under `runtime:<kind>/<n>` and return the key.
    pub fn insert(&mut self, kind: &str, type_name: &str, handle: UntypedHandle) -> String {
        self.insert_sized(kind, type_name, handle, 0)
    }
    pub fn insert_sized(
        &mut self,
        kind: &str,
        type_name: &str,
        handle: UntypedHandle,
        bytes: u64,
    ) -> String {
        let kind = kind.trim_matches('/');
        let n = self.counters.entry(kind.to_string()).or_default();
        *n += 1;
        let key = format!("{SCHEME}{kind}/{n}");
        self.by_id.insert(id_key(&handle.id()), key.clone());
        let asset_type = handle.type_id();
        self.by_key.insert(
            key.clone(),
            Entry {
                handle,
                asset_type,
                type_name: type_name.to_string(),
                bytes,
                owner: None,
            },
        );
        key
    }

    pub fn set_owner(&mut self, key: &str, owner: String) {
        if let Some(e) = self.by_key.get_mut(key) {
            e.owner = Some(owner);
        }
    }
    pub fn keys_owned_by(&self, owner: &str) -> Vec<String> {
        self.by_key
            .iter()
            .filter(|(_, e)| e.owner.as_deref() == Some(owner))
            .map(|(k, _)| k.clone())
            .collect()
    }
    pub fn bytes_used(&self) -> u64 {
        self.by_key.values().map(|e| e.bytes).sum()
    }
    pub fn remove(&mut self, key: &str) -> Option<u64> {
        let e = self.by_key.remove(key)?;
        self.by_id.retain(|_, v| v != key);
        Some(e.bytes)
    }
    pub fn get(&self, key: &str) -> Option<(UntypedHandle, std::any::TypeId)> {
        self.by_key
            .get(key)
            .map(|e| (e.handle.clone(), e.asset_type))
    }

    pub fn type_name(&self, key: &str) -> Option<&str> {
        self.by_key.get(key).map(|e| e.type_name.as_str())
    }

    /// The key an asset was registered under, if any.
    pub fn key_of(&self, id: impl Into<UntypedAssetId>) -> Option<&str> {
        self.by_id.get(&id_key(&id.into())).map(String::as_str)
    }

    /// Whether the string has the runtime scheme (even if the key is unknown).
    pub fn looks_like_key(text: &str) -> bool {
        text.starts_with(SCHEME)
    }

    /// `(key, type name, load state label)` of every runtime asset.
    pub fn list(&self) -> Vec<(String, String)> {
        self.by_key
            .iter()
            .map(|(k, e)| (k.clone(), e.type_name.clone()))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    pub fn to_value(&self) -> Value {
        let by_type: BTreeMap<&str, usize> =
            self.by_key.values().fold(BTreeMap::new(), |mut acc, e| {
                *acc.entry(e.type_name.as_str()).or_default() += 1;
                acc
            });
        json!({ "count": self.len(), "by_type": by_type })
    }
}

#[derive(Ord, PartialOrd, Eq, PartialEq)]
enum AssetKey {
    Index { type_hash: u64, bits: u64 },
    Uuid { type_hash: u64, bits: u128 },
}
fn type_hash(t: std::any::TypeId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}
fn id_key(id: &UntypedAssetId) -> AssetKey {
    match id {
        UntypedAssetId::Index { type_id, index } => AssetKey::Index {
            type_hash: type_hash(*type_id),
            bits: index.to_bits(),
        },
        UntypedAssetId::Uuid { type_id, uuid } => AssetKey::Uuid {
            type_hash: type_hash(*type_id),
            bits: uuid.as_u128(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_detection() {
        assert!(RuntimeAssets::looks_like_key("runtime:mesh/1"));
        assert!(!RuntimeAssets::looks_like_key("assets/a.png"));
    }
}
