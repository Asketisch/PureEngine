//! Which asset type owns a file extension.
//!
//! Used for two things: giving an immediate, precise error when a JSON field gets the
//! wrong kind of file (`"player.png"` in a `Mesh3d`), and choosing the asset type for
//! `asset.load` when the caller only passes a path.

use std::{any::TypeId, collections::BTreeMap, sync::OnceLock};

use bevy::{
    asset::Asset,
    audio::AudioSource,
    gltf::Gltf,
    image::{Image, TextureAtlasLayout},
    text::Font,
    world_serialization::WorldAsset,
};

/// One (asset type, extensions) pair in the table below.
struct Owner {
    type_id: TypeId,
    /// Short name shown to agents.
    name: &'static str,
    extensions: &'static [&'static str],
}

macro_rules! owners {
    ($(($ty:ty, $name:literal, [$($ext:literal),* $(,)?])),* $(,)?) => {
        &[$(Owner { type_id: TypeId::of::<$ty>(), name: $name, extensions: &[$($ext),*] }),*]
    };
}

const OWNERS: &[Owner] = owners![
    (
        Image,
        "Image",
        [
            "png", "jpg", "jpeg", "webp", "gif", "bmp", "tga", "tif", "tiff", "exr", "hdr", "dds",
            "ktx2", "qoi", "pnm", "ico"
        ]
    ),
    (Gltf, "Gltf", ["glb", "gltf"]),
    (WorldAsset, "WorldAsset", ["scn", "ron"]),
    (
        AudioSource,
        "AudioSource",
        ["ogg", "wav", "flac", "mp3", "aac", "mp4"]
    ),
    (Font, "Font", ["ttf", "otf", "woff", "woff2"]),
    (TextureAtlasLayout, "TextureAtlasLayout", ["atlas"]),
];

fn table() -> &'static BTreeMap<&'static str, &'static Owner> {
    static TABLE: OnceLock<BTreeMap<&'static str, &'static Owner>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = BTreeMap::new();
        for owner in OWNERS {
            for ext in owner.extensions {
                map.insert(*ext, owner);
            }
        }
        map
    })
}

/// The asset type that loads files with this extension.
pub fn owner_by_extension(ext: &str) -> Option<&'static TypeId> {
    table().get(ext).map(|owner| &owner.type_id)
}

/// `(type id, type name)` for an extension, e.g. `png` → `Image`.
pub fn asset_type_for_extension(ext: &str) -> Option<(TypeId, &'static str)> {
    table().get(ext).map(|owner| (owner.type_id, owner.name))
}

/// The name this table uses for an asset type, if it knows it.
pub fn name_of(type_id: TypeId) -> Option<&'static str> {
    OWNERS
        .iter()
        .find(|owner| owner.type_id == type_id)
        .map(|owner| owner.name)
}

/// A default value of an asset type by `TypeId` — the reflect-free construction path for
/// asset types listed here. Returns `None` for types the table does not know.
pub fn asset_type_path(type_id: TypeId) -> Option<&'static str> {
    name_of(type_id)
}

/// Compile-time proof that the listed types really are assets.
const _: () = {
    #[allow(dead_code)]
    fn assert_asset<T: Asset>() {}
    #[allow(dead_code)]
    fn check() {
        assert_asset::<Image>();
        assert_asset::<Gltf>();
        assert_asset::<WorldAsset>();
        assert_asset::<AudioSource>();
        assert_asset::<Font>();
        assert_asset::<TextureAtlasLayout>();
    }
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_their_owner() {
        assert_eq!(
            asset_type_for_extension("png").map(|(_, n)| n),
            Some("Image")
        );
        assert_eq!(
            asset_type_for_extension("glb").map(|(_, n)| n),
            Some("Gltf")
        );
        assert!(owner_by_extension("zip").is_none());
        assert!(name_of(TypeId::of::<Image>()).is_some());
    }
}
