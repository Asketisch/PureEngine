//! `asset.*` — asset files, loading, and assets created at runtime.
//!
//! Assets are referenced two ways: by path relative to the project's `assets` folder
//! (`sprites/player.png`), or by the `runtime:<kind>/<n>` key returned by the
//! `asset.create_*` capabilities for things made in memory.

use std::{collections::BTreeMap, path::Path, time::Instant};

use bevy::{
    asset::{Asset, AssetServer, LoadState, RenderAssetUsages, UntypedHandle},
    image::Image,
    math::{Vec2, Vec3},
    mesh::{
        Capsule3dMeshBuilder, CircleMeshBuilder, ConeMeshBuilder, CylinderMeshBuilder,
        EllipseMeshBuilder, MeshBuilder, PlaneMeshBuilder, RectangleMeshBuilder,
        RegularPolygonMeshBuilder, TorusMeshBuilder,
    },
    pbr::StandardMaterial,
    prelude::{Assets, Transform as BevyTransform},
    sprite_render::ColorMaterial,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wgpu::{Extent3d, TextureDimension, TextureFormat};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::{Result, components, types},
    ctx::EngineCtx,
    project::permission,
    reflect_json::color_from_json,
    rpc::Pending,
    runtime_assets::RuntimeAssets,
    type_index::short_name,
};

fn default_limit() -> usize {
    500
}

fn default_sides() -> u32 {
    32
}

fn white() -> Value {
    json!("#ffffff")
}

/// Lower-case extension of a path, without the dot.
fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Tracks disk assets loaded synchronously in `Mode::NoRender` (ADR-0013).
#[derive(bevy::ecs::resource::Resource, Default)]
pub struct NoRenderAssetCache {
    pub loaded: BTreeMap<String, Option<UntypedHandle>>,
}

/// Validate that `path` is a safe relative path under `assets/` with a known extension.
pub(super) fn check_path_syntax(path: &str) -> Result<&'static str> {
    if path.trim().is_empty() {
        return Err(EngineError::param_error(
            "path",
            "the asset path is empty",
            None,
        ));
    }
    if Path::new(path).is_absolute() || path.split(['/', '\\']).any(|part| part == "..") {
        return Err(EngineError::param_error(
            "path",
            "asset paths are relative to the project's `assets` folder",
            None,
        ));
    }
    let ext = extension(path);
    crate::assets::asset_type_for_extension(&ext)
        .map(|(_, name)| name)
        .ok_or_else(|| {
            EngineError::param_error(
                "path",
                format!("`{path}` is not a loadable asset (unknown extension `.{ext}`)"),
                Some(
                    "loadable: png, jpg, webp, ktx2, glb, gltf, scn, ron, wav, mp3, flac, ogg, ttf, otf"
                        .into(),
                ),
            )
        })
}

/// Everything that requires Bevy's `AssetServer` goes through here: the renderer must be up
/// and the extension must be a known asset type. Returns the type name.
pub(super) fn check_path(ctx: &mut EngineCtx, path: &str) -> Result<&'static str> {
    if !ctx.session().mode.renders() {
        return Err(EngineError::unsupported(
            "this file asset capability needs a renderer: run with `--headless` or a window (assets from `asset.create_*`, `asset.inspect`, and `asset.load` still work in `no_render`)",
        ));
    }
    check_path_syntax(path)
}

fn state_label(state: Option<LoadState>) -> &'static str {
    match state {
        Some(LoadState::Loaded) => "loaded",
        Some(LoadState::Loading) => "loading",
        Some(LoadState::Failed(_)) => "failed",
        Some(LoadState::NotLoaded) | None => "not_loaded",
    }
}

/// Store an asset made in memory and return its `runtime:` key.
fn register_asset<A: Asset>(
    ctx: &mut EngineCtx,
    kind: &str,
    asset: A,
    bytes: u64,
    recipe: Option<pure_spec::replay::AssetRecipe>,
) -> Result<String> {
    let type_name = short_name(std::any::type_name::<A>());
    let limits = ctx.session().limits.clone();
    let (count, used) = {
        let a = ctx.world().resource::<RuntimeAssets>();
        (a.len() as u64, a.bytes_used())
    };
    if count >= limits.max_runtime_assets {
        return Err(EngineError::quota_exceeded(
            limits.max_runtime_assets,
            count,
            1,
            "runtime_assets",
        ));
    }
    if used.saturating_add(bytes) > limits.max_runtime_asset_bytes {
        return Err(EngineError::quota_exceeded(
            limits.max_runtime_asset_bytes,
            used,
            bytes,
            "runtime_bytes",
        ));
    }
    let handle = ctx.world().resource_mut::<Assets<A>>().add(asset);
    let key = ctx
        .world()
        .resource_mut::<RuntimeAssets>()
        .insert_sized_with_recipe(kind, &type_name, handle.into(), bytes, recipe);
    let origin = ctx.session().origin.clone();
    let owner = ctx
        .session()
        .experiments
        .exp_id_for_origin(&origin)
        .map(|id| crate::experiments::ScopeId::Experiment(id).owner_key())
        .or(match origin {
            crate::ctx::Origin::Script { script, .. } => Some(script),
            _ => None,
        });
    if let Some(owner) = owner {
        ctx.world()
            .resource_mut::<RuntimeAssets>()
            .set_owner(&key, owner);
    }
    Ok(key)
}
fn mesh_bytes(m: &bevy::mesh::Mesh) -> u64 {
    let v = m.count_vertices() as u64;
    let i = m.indices().map(|x| x.len() as u64).unwrap_or(0);
    v * 32 + i * 4
}
fn image_bytes(w: u32, h: u32) -> u64 {
    (w as u64) * (h as u64) * 4
}

// ------------------------------------------------------------------ files

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilesParams {
    /// Only files with this extension (`png`, `glb`, ...), without the dot.
    #[serde(default)]
    pub extension: Option<String>,
    /// Only paths containing this text (case-insensitive).
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FilesResult {
    /// The folder the paths are relative to.
    pub root: String,
    /// Matches before `limit`/`offset`.
    pub count: usize,
    /// Paths relative to the asset root, with `/` separators.
    pub files: Vec<String>,
}

fn collect(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            if depth < 16 {
                collect(root, &path, depth + 1, out);
            }
        } else if let Ok(relative) = path.strip_prefix(root) {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
        if out.len() >= 20_000 {
            return;
        }
    }
}

fn files(ctx: &mut EngineCtx, params: FilesParams) -> Result<FilesResult> {
    let root = ctx.session().asset_root.clone();
    let mut all = Vec::new();
    collect(&root, &root, 0, &mut all);
    all.sort();
    let ext = params
        .extension
        .as_deref()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase());
    let needle = params.search.as_deref().map(str::to_ascii_lowercase);
    let all: Vec<String> = all
        .into_iter()
        .filter(|path| ext.as_ref().is_none_or(|ext| extension(path) == *ext))
        .filter(|path| {
            needle
                .as_ref()
                .is_none_or(|n| path.to_ascii_lowercase().contains(n))
        })
        .collect();
    let count = all.len();
    let files = all
        .into_iter()
        .skip(params.offset)
        .take(params.limit)
        .collect();
    Ok(FilesResult {
        root: root.to_string_lossy().into_owned(),
        count,
        files,
    })
}

// ------------------------------------------------------------------ loading / status

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadParams {
    /// Asset path relative to the project's `assets` folder, e.g. `sprites/player.png`.
    pub path: String,
}

/// `asset.load`: the response arrives once the asset (and everything it depends on) is
/// loaded, so the next `world.spawn` that uses the path renders immediately.
/// In `Mode::NoRender`, decodes PNG/JPG/WebP/WAV/audio files synchronously into Bevy `Assets<T>`
/// and verifies other asset files exist on disk.
fn load(ctx: &mut EngineCtx, params: LoadParams) -> Result<Value> {
    if !ctx.session().mode.renders() {
        let asset_type = check_path_syntax(&params.path)?;
        let full = ctx.session().asset_root.join(&params.path);
        let meta = std::fs::metadata(&full).map_err(|_| {
            EngineError::not_found("asset", &params.path)
                .with_hint("check the path with `asset.files`")
        })?;
        if !meta.is_file() {
            return Err(EngineError::not_found("asset", &params.path)
                .with_hint("check the path with `asset.files`"));
        }
        let ext = extension(&params.path);
        let mut extra = serde_json::Map::new();
        let handle: Option<UntypedHandle> = match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => {
                let dyn_img = image::open(&full).map_err(|e| {
                    EngineError::io(full.display(), &std::io::Error::other(e.to_string()))
                })?;
                let rgba = dyn_img.to_rgba8();
                let (w, h) = rgba.dimensions();
                extra.insert("width".into(), json!(w));
                extra.insert("height".into(), json!(h));
                let img = Image::new(
                    Extent3d {
                        width: w.max(1),
                        height: h.max(1),
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    rgba.into_raw(),
                    TextureFormat::Rgba8UnormSrgb,
                    RenderAssetUsages::default(),
                );
                let h = ctx.world().resource_mut::<Assets<Image>>().add(img);
                Some(h.untyped())
            }
            "wav" => {
                let bytes =
                    std::fs::read(&full).map_err(|e| EngineError::io(full.display(), &e))?;
                if let Some(wav) = crate::headless::virtual_audio::parse_wav_metadata(&bytes) {
                    extra.insert("channels".into(), json!(wav.channels));
                    extra.insert("sample_rate".into(), json!(wav.sample_rate));
                    extra.insert("bits_per_sample".into(), json!(wav.bits_per_sample));
                    extra.insert("duration_secs".into(), json!(wav.duration_secs));
                }
                let h = ctx
                    .world()
                    .resource_mut::<Assets<bevy::audio::AudioSource>>()
                    .add(bevy::audio::AudioSource {
                        bytes: bytes.into(),
                    });
                Some(h.untyped())
            }
            "ogg" | "mp3" | "flac" => {
                let bytes =
                    std::fs::read(&full).map_err(|e| EngineError::io(full.display(), &e))?;
                let h = ctx
                    .world()
                    .resource_mut::<Assets<bevy::audio::AudioSource>>()
                    .add(bevy::audio::AudioSource {
                        bytes: bytes.into(),
                    });
                Some(h.untyped())
            }
            _ => None,
        };
        ctx.world()
            .get_resource_or_init::<NoRenderAssetCache>()
            .loaded
            .insert(params.path.clone(), handle);
        let mut out = serde_json::Map::new();
        out.insert("path".into(), json!(params.path));
        out.insert("asset_type".into(), json!(asset_type));
        out.insert("loaded".into(), json!(true));
        out.insert("mode".into(), json!("no_render"));
        out.insert("bytes".into(), json!(meta.len()));
        out.extend(extra);
        return Ok(Value::Object(out));
    }

    let asset_type = check_path(ctx, &params.path)?;
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    let id = ctx.session().current_request.clone();
    let op_id = ctx.session().next_op_id();
    let server = ctx.world().resource::<AssetServer>();
    let loaded = server.load_builder().load_untyped(params.path.clone());
    let handle: UntypedHandle = loaded.untyped();
    ctx.session().set_pending(Pending::Load {
        id,
        op_id: op_id.clone(),
        path: params.path.clone(),
        asset_type: asset_type.to_string(),
        handle,
        started: Instant::now(),
    });
    Ok(
        json!({ "op_id": op_id, "capability": "asset.load", "status": "accepted", "path": params.path }),
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {
    /// Asset paths or `runtime:` keys to look up. Empty: report the asset system itself.
    #[serde(default)]
    pub assets: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AssetState {
    #[serde(rename = "ref")]
    pub reference: String,
    /// `loaded`, `loading`, `not_loaded`, `not_requested` (never asked for) or `failed`.
    pub state: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_type: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StatusResult {
    /// `ready` once nothing is loading anymore.
    pub ready: bool,
    pub assets: Vec<AssetState>,
}

fn state_of(ctx: &mut EngineCtx, reference: &str) -> Result<AssetState> {
    let renders = ctx.session().mode.renders();
    if RuntimeAssets::looks_like_key(reference) {
        let world = ctx.world();
        let runtime = world
            .get_resource::<RuntimeAssets>()
            .and_then(|assets| assets.get(reference));
        let Some((handle, _)) = runtime else {
            return Err(EngineError::not_found("runtime asset", reference)
                .with_hint("`asset.list` shows every `runtime:` key of this run"));
        };
        let asset_type = world
            .get_resource::<RuntimeAssets>()
            .and_then(|assets| assets.type_name(reference))
            .map(str::to_string);
        let state = if renders {
            state_label(
                world
                    .get_resource::<AssetServer>()
                    .and_then(|server| server.get_load_state(handle.id())),
            )
        } else {
            "loaded"
        };
        return Ok(AssetState {
            reference: reference.to_string(),
            state,
            asset_type,
        });
    }
    let asset_type = check_path_syntax(reference)?;
    let state = if renders {
        let world = ctx.world();
        let path_id = bevy::asset::AssetPath::from(reference.to_string());
        let st = world
            .get_resource::<AssetServer>()
            .and_then(|server| server.get_path_id(path_id))
            .and_then(|id| {
                world
                    .get_resource::<AssetServer>()
                    .and_then(|server| server.get_load_state(id))
            });
        match st {
            Some(state) => state_label(Some(state)),
            None => "not_requested",
        }
    } else if ctx
        .world()
        .get_resource::<NoRenderAssetCache>()
        .is_some_and(|c| c.loaded.contains_key(reference))
    {
        "loaded"
    } else {
        "not_requested"
    };
    Ok(AssetState {
        reference: reference.to_string(),
        state,
        asset_type: Some(asset_type.to_string()),
    })
}

fn status(ctx: &mut EngineCtx, params: StatusParams) -> Result<StatusResult> {
    let mut assets = Vec::new();
    for reference in &params.assets {
        assets.push(state_of(ctx, reference)?);
    }
    let ready = assets
        .iter()
        .all(|asset| matches!(asset.state, "loaded" | "failed"));
    Ok(StatusResult { ready, assets })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResult {
    /// Assets created in memory during this run.
    pub runtime: Vec<RuntimeEntry>,
    pub count: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RuntimeEntry {
    #[serde(rename = "ref")]
    pub reference: String,
    pub asset_type: String,
}

fn list(ctx: &mut EngineCtx, (): ()) -> Result<ListResult> {
    let runtime: Vec<RuntimeEntry> = ctx
        .world()
        .get_resource::<RuntimeAssets>()
        .map(|assets| {
            assets
                .list()
                .into_iter()
                .map(|(reference, asset_type)| RuntimeEntry {
                    reference,
                    asset_type,
                })
                .collect()
        })
        .unwrap_or_default();
    let count = runtime.len();
    Ok(ListResult { runtime, count })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectParams {
    /// Asset path or `runtime:` key.
    #[serde(rename = "ref")]
    pub reference: String,
}

fn inspect(ctx: &mut EngineCtx, params: InspectParams) -> Result<Value> {
    if RuntimeAssets::looks_like_key(&params.reference) {
        let world = ctx.world();
        let entry = world.get_resource::<RuntimeAssets>().and_then(|assets| {
            let kind = assets.type_name(&params.reference)?.to_string();
            let (handle, type_id) = assets.get(&params.reference)?;
            Some((kind, handle.clone(), type_id))
        });
        return match entry {
            Some((kind, handle, type_id)) => {
                let mut out = serde_json::Map::new();
                out.insert("ref".into(), json!(params.reference));
                out.insert("kind".into(), json!("runtime"));
                out.insert("asset_type".into(), json!(kind));
                if type_id == std::any::TypeId::of::<Image>()
                    && let Some(img) = world
                        .get_resource::<Assets<Image>>()
                        .and_then(|a| a.get(&handle.clone().typed::<Image>()))
                {
                    out.insert("width".into(), json!(img.width()));
                    out.insert("height".into(), json!(img.height()));
                } else if type_id == std::any::TypeId::of::<bevy::audio::AudioSource>()
                    && let Some(src) = world
                        .get_resource::<Assets<bevy::audio::AudioSource>>()
                        .and_then(|a| a.get(&handle.clone().typed::<bevy::audio::AudioSource>()))
                    && let Some(wav) =
                        crate::headless::virtual_audio::parse_wav_metadata(&src.bytes)
                {
                    out.insert("channels".into(), json!(wav.channels));
                    out.insert("sample_rate".into(), json!(wav.sample_rate));
                    out.insert("bits_per_sample".into(), json!(wav.bits_per_sample));
                    out.insert("duration_secs".into(), json!(wav.duration_secs));
                }
                Ok(Value::Object(out))
            }
            None => Err(EngineError::not_found("runtime asset", &params.reference)),
        };
    }
    let asset_type = check_path_syntax(&params.reference)?;
    let full = ctx.session().asset_root.join(&params.reference);
    let bytes = std::fs::metadata(&full)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    let mut out = serde_json::Map::new();
    out.insert("ref".into(), json!(params.reference));
    out.insert("kind".into(), json!("file"));
    out.insert("exists".into(), json!(bytes.is_some()));
    out.insert("bytes".into(), json!(bytes));
    out.insert("asset_type".into(), json!(asset_type));
    if bytes.is_some() {
        let ext = extension(&params.reference);
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => {
                if let Ok(dyn_img) = image::open(&full) {
                    let rgba = dyn_img.to_rgba8();
                    out.insert("width".into(), json!(rgba.width()));
                    out.insert("height".into(), json!(rgba.height()));
                    let colors = crate::screenshot::dominant_colors(&rgba);
                    out.insert("colors".into(), json!(colors));
                }
            }
            "wav" => {
                if let Ok(raw) = std::fs::read(&full)
                    && let Some(wav) = crate::headless::virtual_audio::parse_wav_metadata(&raw)
                {
                    out.insert("channels".into(), json!(wav.channels));
                    out.insert("sample_rate".into(), json!(wav.sample_rate));
                    out.insert("bits_per_sample".into(), json!(wav.bits_per_sample));
                    out.insert("duration_secs".into(), json!(wav.duration_secs));
                }
            }
            _ => {}
        }
    }
    Ok(Value::Object(out))
}

// ------------------------------------------------------------------ procedural assets

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMeshParams {
    /// `cube`, `plane`, `sphere`, `circle`, `ellipse`, `rectangle`, `regular_polygon`,
    /// `cylinder`, `cone`, `torus` or `capsule`.
    pub shape: String,
    /// Edge of a cube, or side of a plane. Default 1.
    #[serde(default)]
    pub size: Option<f64>,
    /// Radius of spheres, circles, cylinders, cones, capsules and polygons. Default 0.5.
    #[serde(default)]
    pub radius: Option<f64>,
    /// Half-width of ellipses and rectangles. Default 0.5.
    #[serde(default)]
    pub half_width: Option<f64>,
    /// Half-height of ellipses and rectangles. Default 0.5.
    #[serde(default)]
    pub half_height: Option<f64>,
    /// Height of cylinders, cones and capsules. Default 1.
    #[serde(default)]
    pub height: Option<f64>,
    /// Tube radius of a torus. Default 0.25.
    #[serde(default)]
    pub tube_radius: Option<f64>,
    /// Sides of a regular polygon. Default 32.
    #[serde(default = "default_sides")]
    pub sides: u32,
    /// Custom mesh vertex positions (when `shape == "custom"`).
    #[serde(default)]
    pub positions: Option<Vec<[f32; 3]>>,
    /// Optional vertex normals (when `shape == "custom"`).
    #[serde(default)]
    pub normals: Option<Vec<[f32; 3]>>,
    /// Optional vertex UVs (when `shape == "custom"`).
    #[serde(default)]
    pub uvs: Option<Vec<[f32; 2]>>,
    /// Optional triangle indices (when `shape == "custom"`).
    #[serde(default)]
    pub indices: Option<Vec<u32>>,
    /// 2D elevation grid `[row][col]` (when `shape == "heightmap"`).
    #[serde(default)]
    pub heights: Option<Vec<Vec<f32>>>,
    /// Grid cell spacing in world units (when `shape == "heightmap"`). Default `1.0`.
    #[serde(default)]
    pub cell_size: Option<f64>,
    /// Multiplier applied to heightmap elevations. Default `1.0`.
    #[serde(default)]
    pub height_scale: Option<f64>,
}

const SHAPES: &str = "cube, plane, sphere, circle, ellipse, rectangle, regular_polygon, cylinder, cone, torus, capsule, custom, heightmap";

fn dimension(value: Option<f64>, fallback: f64, field: &str) -> Result<f32> {
    let value = value.unwrap_or(fallback);
    if !value.is_finite() || value <= 0.0 {
        return Err(EngineError::param_error(
            field,
            "must be a positive number",
            None,
        ));
    }
    Ok(value.min(1e6) as f32)
}

#[derive(Debug, Serialize, JsonSchema)]
struct CreatedMesh {
    #[serde(rename = "ref")]
    reference: String,
    shape: String,
    vertices: usize,
    indices: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
struct CreatedMaterial {
    #[serde(rename = "ref")]
    reference: String,
    asset_type: &'static str,
}

fn build_mesh_asset(params: &CreateMeshParams) -> Result<bevy::mesh::Mesh> {
    let size = dimension(params.size, 1.0, "size")?;
    let radius = dimension(params.radius, 0.5, "radius")?;
    let half_width = dimension(params.half_width, 0.5, "half_width")?;
    let half_height = dimension(params.half_height, 0.5, "half_height")?;
    let height = dimension(params.height, 1.0, "height")?;
    let tube_radius = dimension(params.tube_radius, 0.25, "tube_radius")?;
    let sides = params.sides.clamp(3, 256);
    let mesh = match params.shape.as_str() {
        "cube" => {
            // Default half_size 0.5 (size 1.0); scale vertices by `size`.
            bevy::mesh::CuboidMeshBuilder::default()
                .build()
                .transformed_by(BevyTransform::from_scale(Vec3::splat(size)))
        }
        "plane" => PlaneMeshBuilder::from_size(Vec2::splat(size)).build(),
        "sphere" => {
            bevy::mesh::SphereMeshBuilder::new(radius, bevy::mesh::SphereKind::default()).build()
        }
        "circle" => CircleMeshBuilder::new(radius, sides).build(),
        "ellipse" => EllipseMeshBuilder::new(half_width, half_height, sides).build(),
        "rectangle" => RectangleMeshBuilder::new(half_width * 2.0, half_height * 2.0).build(),
        "regular_polygon" => RegularPolygonMeshBuilder::new(radius, sides).build(),
        "cylinder" => CylinderMeshBuilder::new(radius, height / 2.0, sides).build(),
        "cone" => ConeMeshBuilder::new(radius, height / 2.0, sides).build(),
        "torus" => {
            TorusMeshBuilder::new((radius - tube_radius.min(radius / 2.0)).max(0.0), radius).build()
        }
        "capsule" => {
            Capsule3dMeshBuilder::new(radius, (height / 2.0).max(radius), sides, 8).build()
        }
        "custom" => {
            let positions = params.positions.clone().ok_or_else(|| {
                EngineError::param_error("positions", "required for `shape: \"custom\"`", None)
            })?;
            if positions.is_empty() || positions.len() > 65_535 {
                return Err(EngineError::param_error(
                    "positions",
                    "must contain 1..=65535 vertices",
                    None,
                ));
            }
            let vcount = positions.len();
            let mut m = bevy::mesh::Mesh::new(
                bevy::mesh::PrimitiveTopology::TriangleList,
                RenderAssetUsages::default(),
            );
            m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_POSITION, positions);
            if let Some(norms) = params.normals.clone() {
                if norms.len() != vcount {
                    return Err(EngineError::param_error(
                        "normals",
                        format!("expected {vcount} normals, got {}", norms.len()),
                        None,
                    ));
                }
                m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_NORMAL, norms);
            } else {
                m.insert_attribute(
                    bevy::mesh::Mesh::ATTRIBUTE_NORMAL,
                    vec![[0.0f32, 1.0, 0.0]; vcount],
                );
            }
            if let Some(uvs) = params.uvs.clone() {
                if uvs.len() != vcount {
                    return Err(EngineError::param_error(
                        "uvs",
                        format!("expected {vcount} uvs, got {}", uvs.len()),
                        None,
                    ));
                }
                m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_UV_0, uvs);
            }
            if let Some(idx) = params.indices.clone() {
                if idx.iter().any(|&i| i as usize >= vcount) {
                    return Err(EngineError::param_error(
                        "indices",
                        "triangle index out of range for positions",
                        None,
                    ));
                }
                m.insert_indices(bevy::mesh::Indices::U32(idx));
            }
            m
        }
        "heightmap" => {
            let heights = params.heights.as_ref().ok_or_else(|| {
                EngineError::param_error("heights", "required for `shape: \"heightmap\"`", None)
            })?;
            let rows = heights.len();
            let cols = heights.first().map(|r| r.len()).unwrap_or(0);
            if rows < 2
                || cols < 2
                || rows > 128
                || cols > 128
                || heights.iter().any(|r| r.len() != cols)
            {
                return Err(EngineError::param_error(
                    "heights",
                    "must be a rectangular grid with 2..=128 rows and cols",
                    None,
                ));
            }
            let cell = dimension(params.cell_size, 1.0, "cell_size")?;
            let scale = params.height_scale.unwrap_or(1.0) as f32;
            let ox = ((cols - 1) as f32) * cell * 0.5;
            let oz = ((rows - 1) as f32) * cell * 0.5;
            let mut positions = Vec::with_capacity(rows * cols);
            let mut uvs = Vec::with_capacity(rows * cols);
            let mut normals = Vec::with_capacity(rows * cols);
            for (r, row) in heights.iter().enumerate() {
                for (c, &h) in row.iter().enumerate() {
                    let y = if h.is_finite() { h * scale } else { 0.0 };
                    positions.push([c as f32 * cell - ox, y, r as f32 * cell - oz]);
                    uvs.push([c as f32 / (cols - 1) as f32, r as f32 / (rows - 1) as f32]);
                    let hl = if c > 0 { row[c - 1] * scale } else { y };
                    let hr = if c + 1 < cols { row[c + 1] * scale } else { y };
                    let hu = if r > 0 { heights[r - 1][c] * scale } else { y };
                    let hd = if r + 1 < rows {
                        heights[r + 1][c] * scale
                    } else {
                        y
                    };
                    let n = Vec3::new(hl - hr, 2.0 * cell, hu - hd).normalize_or_zero();
                    normals.push(n.to_array());
                }
            }
            let mut indices = Vec::with_capacity((rows - 1) * (cols - 1) * 6);
            for r in 0..(rows - 1) {
                for c in 0..(cols - 1) {
                    let i0 = (r * cols + c) as u32;
                    let i1 = i0 + 1;
                    let i2 = i0 + cols as u32;
                    let i3 = i2 + 1;
                    indices.extend_from_slice(&[i0, i2, i1, i1, i2, i3]);
                }
            }
            let mut m = bevy::mesh::Mesh::new(
                bevy::mesh::PrimitiveTopology::TriangleList,
                RenderAssetUsages::default(),
            );
            m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_POSITION, positions);
            m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_NORMAL, normals);
            m.insert_attribute(bevy::mesh::Mesh::ATTRIBUTE_UV_0, uvs);
            m.insert_indices(bevy::mesh::Indices::U32(indices));
            m
        }
        other => {
            return Err(EngineError::param_error(
                "shape",
                format!("unknown shape `{other}`"),
                Some(SHAPES.into()),
            ));
        }
    };
    Ok(mesh)
}

fn create_mesh(ctx: &mut EngineCtx, params: CreateMeshParams) -> Result<CreatedMesh> {
    let mesh = build_mesh_asset(&params)?;
    let vertices = mesh.count_vertices();
    let indices = mesh.indices().map(|indices| indices.len()).unwrap_or(0);
    let mb = mesh_bytes(&mesh);
    let recipe = pure_spec::replay::AssetRecipe::Mesh {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(ctx, "mesh", mesh, mb, Some(recipe))?;
    Ok(CreatedMesh {
        reference,
        shape: params.shape,
        vertices,
        indices,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTextureParams {
    pub width: u32,
    pub height: u32,
    /// Fill color. Default white; tint it with the sprite's or material's color.
    #[serde(default = "white")]
    pub color: Value,
}

fn build_texture_asset(params: &CreateTextureParams) -> Result<(Image, u32, u32)> {
    let width = params.width.clamp(1, 4096);
    let height = params.height.clamp(1, 4096);
    let (r, g, b, a) = color_from_json(&params.color, "color")?;
    let pixel = [
        (r * 255.0) as u8,
        (g * 255.0) as u8,
        (b * 255.0) as u8,
        (a * 255.0) as u8,
    ];
    let image = Image::new_fill(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        &pixel,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    Ok((image, width, height))
}

fn create_texture(ctx: &mut EngineCtx, params: CreateTextureParams) -> Result<Value> {
    let (image, width, height) = build_texture_asset(&params)?;
    let recipe = pure_spec::replay::AssetRecipe::Texture {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(
        ctx,
        "texture",
        image.clone(),
        image_bytes(image.width(), image.height()),
        Some(recipe),
    )?;
    Ok(json!({ "ref": reference, "width": width, "height": height }))
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMaterial2dParams {
    /// Tint of the mesh or texture.
    #[serde(default)]
    pub color: Option<Value>,
    /// Texture (asset path or `runtime:` key) multiplied with the color.
    #[serde(default)]
    pub texture: Option<String>,
}

fn build_material_2d_asset(
    ctx: &mut EngineCtx,
    params: &CreateMaterial2dParams,
) -> Result<ColorMaterial> {
    let types = types(ctx.world());
    let mut json = json!({});
    if let Some(color) = &params.color {
        json["color"] = color.clone();
    }
    if let Some(texture) = &params.texture {
        json["texture"] = json!(texture);
    }
    components::build_typed(ctx.world(), &types, &json, "fields")
}

fn create_material_2d(
    ctx: &mut EngineCtx,
    params: CreateMaterial2dParams,
) -> Result<CreatedMaterial> {
    let material = build_material_2d_asset(ctx, &params)?;
    let recipe = pure_spec::replay::AssetRecipe::Material2d {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(ctx, "material2d", material, 1024, Some(recipe))?;
    Ok(CreatedMaterial {
        reference,
        asset_type: "ColorMaterial",
    })
}

/// The fields are `StandardMaterial`'s own: `base_color`, `emissive`, `metallic`,
/// `roughness`, `unlit`, `alpha_mode`, `double_sided`, ... — `registry.describe` with that
/// name lists them all.
///
/// Contract (D-09): parameters are a *flattened* `StandardMaterial` field map — there
/// is no wrapping `fields` object, so a stray wrapper key surfaces as an unknown-field
/// error from the codec (with suggestions), not silently ignored. `deny_unknown_fields`
/// cannot apply to a flattened map; unknown-field rejection happens in `build_typed`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateMaterial3dParams {
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}

fn build_material_3d_asset(
    ctx: &mut EngineCtx,
    params: &CreateMaterial3dParams,
) -> Result<StandardMaterial> {
    let types = types(ctx.world());
    let fields = Value::Object(
        params
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    components::build_typed(ctx.world(), &types, &fields, "fields")
}

fn create_material_3d(
    ctx: &mut EngineCtx,
    params: CreateMaterial3dParams,
) -> Result<CreatedMaterial> {
    let material = build_material_3d_asset(ctx, &params)?;
    let recipe = pure_spec::replay::AssetRecipe::Material3d {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(ctx, "material", material, 4096, Some(recipe))?;
    Ok(CreatedMaterial {
        reference,
        asset_type: "StandardMaterial",
    })
}

/// Zero-side-effect validation of a checkpoint's `RuntimeAssetRecord` before atomic restore.
pub(crate) fn validate_asset_record(
    record: &pure_spec::replay::RuntimeAssetRecord,
    path: &str,
) -> Result<u64> {
    let Some(recipe) = &record.recipe else {
        return Err(EngineError::param_error(
            path,
            format!(
                "runtime asset `{}` has no deterministic recipe and cannot be recreated",
                record.key
            ),
            None,
        ));
    };
    match recipe {
        pure_spec::replay::AssetRecipe::Mesh { params } => {
            let p: CreateMeshParams = serde_json::from_value(params.clone()).map_err(|e| {
                EngineError::param_error(path, format!("invalid mesh recipe: {e}"), None)
            })?;
            let mesh = build_mesh_asset(&p)?;
            Ok(mesh_bytes(&mesh))
        }
        pure_spec::replay::AssetRecipe::Texture { params } => {
            let p: CreateTextureParams = serde_json::from_value(params.clone()).map_err(|e| {
                EngineError::param_error(path, format!("invalid texture recipe: {e}"), None)
            })?;
            let (img, _, _) = build_texture_asset(&p)?;
            Ok(image_bytes(img.width(), img.height()))
        }
        pure_spec::replay::AssetRecipe::Material2d { params } => {
            let _: CreateMaterial2dParams =
                serde_json::from_value(params.clone()).map_err(|e| {
                    EngineError::param_error(path, format!("invalid material2d recipe: {e}"), None)
                })?;
            Ok(1024)
        }
        pure_spec::replay::AssetRecipe::Material3d { params } => {
            let _: CreateMaterial3dParams =
                serde_json::from_value(params.clone()).map_err(|e| {
                    EngineError::param_error(path, format!("invalid material3d recipe: {e}"), None)
                })?;
            Ok(4096)
        }
        pure_spec::replay::AssetRecipe::PixelArt { params } => {
            let p: CreatePixelArtParams = serde_json::from_value(params.clone()).map_err(|e| {
                EngineError::param_error(path, format!("invalid pixel_art recipe: {e}"), None)
            })?;
            let (img, _, _) = build_pixel_art_asset(&p)?;
            Ok(image_bytes(img.width(), img.height()))
        }
        pure_spec::replay::AssetRecipe::Sfx { params } => {
            let p: CreateSfxParams = serde_json::from_value(params.clone()).map_err(|e| {
                EngineError::param_error(path, format!("invalid sfx recipe: {e}"), None)
            })?;
            let (wav, _, _) = build_sfx_wav(&p)?;
            Ok(wav.len() as u64)
        }
    }
}

/// Recreate a runtime asset under its exact original `runtime:<kind>/<n>` key (ADR-0009).
pub(crate) fn restore_asset_record(
    ctx: &mut EngineCtx,
    record: &pure_spec::replay::RuntimeAssetRecord,
) -> Result<()> {
    let Some(recipe) = &record.recipe else {
        return Err(EngineError::invalid_state(format!(
            "runtime asset `{}` is missing its creation recipe",
            record.key
        )));
    };
    match recipe {
        pure_spec::replay::AssetRecipe::Mesh { params } => {
            let p: CreateMeshParams = serde_json::from_value(params.clone())
                .map_err(|e| EngineError::invalid_params(format!("invalid mesh recipe: {e}")))?;
            let mesh = build_mesh_asset(&p)?;
            let bytes = mesh_bytes(&mesh);
            let handle = ctx
                .world()
                .resource_mut::<Assets<bevy::mesh::Mesh>>()
                .add(mesh);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "Mesh",
                handle.into(),
                bytes,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
        pure_spec::replay::AssetRecipe::Texture { params } => {
            let p: CreateTextureParams = serde_json::from_value(params.clone())
                .map_err(|e| EngineError::invalid_params(format!("invalid texture recipe: {e}")))?;
            let (image, _, _) = build_texture_asset(&p)?;
            let bytes = image_bytes(image.width(), image.height());
            let handle = ctx.world().resource_mut::<Assets<Image>>().add(image);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "Image",
                handle.into(),
                bytes,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
        pure_spec::replay::AssetRecipe::Material2d { params } => {
            let p: CreateMaterial2dParams =
                serde_json::from_value(params.clone()).map_err(|e| {
                    EngineError::invalid_params(format!("invalid material2d recipe: {e}"))
                })?;
            let material = build_material_2d_asset(ctx, &p)?;
            let handle = ctx
                .world()
                .resource_mut::<Assets<ColorMaterial>>()
                .add(material);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "ColorMaterial",
                handle.into(),
                1024,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
        pure_spec::replay::AssetRecipe::Material3d { params } => {
            let p: CreateMaterial3dParams =
                serde_json::from_value(params.clone()).map_err(|e| {
                    EngineError::invalid_params(format!("invalid material3d recipe: {e}"))
                })?;
            let material = build_material_3d_asset(ctx, &p)?;
            let handle = ctx
                .world()
                .resource_mut::<Assets<StandardMaterial>>()
                .add(material);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "StandardMaterial",
                handle.into(),
                4096,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
        pure_spec::replay::AssetRecipe::PixelArt { params } => {
            let p: CreatePixelArtParams = serde_json::from_value(params.clone()).map_err(|e| {
                EngineError::invalid_params(format!("invalid pixel_art recipe: {e}"))
            })?;
            let (image, _, _) = build_pixel_art_asset(&p)?;
            let bytes = image_bytes(image.width(), image.height());
            let handle = ctx.world().resource_mut::<Assets<Image>>().add(image);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "Image",
                handle.into(),
                bytes,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
        pure_spec::replay::AssetRecipe::Sfx { params } => {
            let p: CreateSfxParams = serde_json::from_value(params.clone())
                .map_err(|e| EngineError::invalid_params(format!("invalid sfx recipe: {e}")))?;
            let (wav, _, _) = build_sfx_wav(&p)?;
            let bytes = wav.len() as u64;
            let src = bevy::audio::AudioSource { bytes: wav.into() };
            let handle = ctx
                .world()
                .resource_mut::<Assets<bevy::audio::AudioSource>>()
                .add(src);
            ctx.world().resource_mut::<RuntimeAssets>().insert_with_key(
                &record.key,
                &record.kind,
                "AudioSource",
                handle.into(),
                bytes,
                record.owner.clone(),
                Some(recipe.clone()),
            );
        }
    }
    Ok(())
}

fn default_scale() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePixelArtParams {
    /// Palette mapping single-character keys (e.g. `"#"`, `"o"`) to colors. `"."` and `" "` default to transparent.
    #[serde(default)]
    pub palette: BTreeMap<String, Value>,
    /// ASCII pixel rows (e.g. 16 strings of 16 chars). Mutually exclusive with `pattern`.
    #[serde(default)]
    pub rows: Vec<String>,
    /// Nearest-neighbor integer scale factor (`1..=16`). Default `1`.
    #[serde(default = "default_scale")]
    pub scale: u32,
    /// Optional procedural pattern mode: `checker`, `gradient`, `noise`, or `rounded_panel`.
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub color: Option<Value>,
    #[serde(default)]
    pub color_b: Option<Value>,
    #[serde(default)]
    pub cell_size: Option<u32>,
    #[serde(default)]
    pub seed: Option<u64>,
}

fn rgba_u8(v: &Value, path: &str) -> Result<[u8; 4]> {
    let (r, g, b, a) = color_from_json(v, path)?;
    Ok([
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ])
}

fn build_pixel_art_asset(params: &CreatePixelArtParams) -> Result<(Image, u32, u32)> {
    let scale = params.scale.clamp(1, 16);
    let (base_w, base_h, pixels): (u32, u32, Vec<[u8; 4]>) = if let Some(pat) =
        params.pattern.as_deref()
    {
        let w = params.width.unwrap_or(32).clamp(1, 512);
        let h = params.height.unwrap_or(32).clamp(1, 512);
        let c1 = match &params.color {
            Some(v) => rgba_u8(v, "color")?,
            None => [255, 255, 255, 255],
        };
        let c2 = match &params.color_b {
            Some(v) => rgba_u8(v, "color_b")?,
            None => [40, 48, 68, 255],
        };
        let mut buf = Vec::with_capacity((w * h) as usize);
        match pat {
            "checker" => {
                let cs = params.cell_size.unwrap_or(4).max(1);
                for y in 0..h {
                    for x in 0..w {
                        buf.push(if ((x / cs) + (y / cs)).is_multiple_of(2) {
                            c1
                        } else {
                            c2
                        });
                    }
                }
            }
            "gradient" => {
                for y in 0..h {
                    let t = if h <= 1 {
                        0.0
                    } else {
                        y as f32 / (h - 1) as f32
                    };
                    for _x in 0..w {
                        buf.push([
                            (c1[0] as f32 * (1.0 - t) + c2[0] as f32 * t).round() as u8,
                            (c1[1] as f32 * (1.0 - t) + c2[1] as f32 * t).round() as u8,
                            (c1[2] as f32 * (1.0 - t) + c2[2] as f32 * t).round() as u8,
                            (c1[3] as f32 * (1.0 - t) + c2[3] as f32 * t).round() as u8,
                        ]);
                    }
                }
            }
            "noise" => {
                let mut rng =
                    pure_spec::replay::DeterministicRngStream::from_seed(params.seed.unwrap_or(42));
                for _ in 0..(w * h) {
                    let t = rng.next_f64() as f32;
                    buf.push([
                        (c1[0] as f32 * (1.0 - t) + c2[0] as f32 * t).round() as u8,
                        (c1[1] as f32 * (1.0 - t) + c2[1] as f32 * t).round() as u8,
                        (c1[2] as f32 * (1.0 - t) + c2[2] as f32 * t).round() as u8,
                        255,
                    ]);
                }
            }
            "rounded_panel" => {
                let r = (w.min(h) / 6).max(2) as f32;
                for y in 0..h {
                    for x in 0..w {
                        let dx = (x as f32 - (r - 0.5))
                            .min(0.0)
                            .abs()
                            .max((x as f32 - (w as f32 - r - 0.5)).max(0.0));
                        let dy = (y as f32 - (r - 0.5))
                            .min(0.0)
                            .abs()
                            .max((y as f32 - (h as f32 - r - 0.5)).max(0.0));
                        let d = (dx * dx + dy * dy).sqrt();
                        if d > r + 0.5 {
                            buf.push([0, 0, 0, 0]);
                        } else if x == 0 || y == 0 || x + 1 == w || y + 1 == h || d > r - 0.8 {
                            buf.push(c2);
                        } else {
                            buf.push(c1);
                        }
                    }
                }
            }
            other => {
                return Err(EngineError::param_error(
                    "pattern",
                    format!("unknown pattern `{other}`"),
                    Some("checker, gradient, noise, rounded_panel".into()),
                ));
            }
        }
        (w, h, buf)
    } else {
        if params.rows.is_empty() || params.rows.len() > 256 {
            return Err(EngineError::param_error(
                "rows",
                "supply 1..=256 ASCII rows (or specify `pattern`)",
                None,
            ));
        }
        let h = params.rows.len() as u32;
        let w = params
            .rows
            .iter()
            .map(|r| r.chars().count())
            .max()
            .unwrap_or(0) as u32;
        if w == 0 || w > 256 {
            return Err(EngineError::param_error(
                "rows",
                "row width must be in 1..=256 characters",
                None,
            ));
        }
        let mut pal: BTreeMap<char, [u8; 4]> = BTreeMap::new();
        for (k, v) in &params.palette {
            let Some(ch) = k.chars().next() else {
                continue;
            };
            if k.chars().count() != 1 {
                return Err(EngineError::param_error(
                    "palette",
                    format!("palette key `{k}` must be a single character"),
                    None,
                ));
            }
            pal.insert(ch, rgba_u8(v, &format!("palette.{k}"))?);
        }
        let mut buf = Vec::with_capacity((w * h) as usize);
        for (ry, row) in params.rows.iter().enumerate() {
            let chars: Vec<char> = row.chars().collect();
            for rx in 0..w as usize {
                let ch = chars.get(rx).copied().unwrap_or('.');
                let px = if let Some(&c) = pal.get(&ch) {
                    c
                } else if ch == '.' || ch == ' ' {
                    [0, 0, 0, 0]
                } else {
                    return Err(EngineError::param_error(
                        format!("rows[{ry}]"),
                        format!("palette character `{ch}` is undefined"),
                        Some("add it to `palette` or use `.` for transparency".into()),
                    ));
                };
                buf.push(px);
            }
        }
        (w, h, buf)
    };

    let out_w = (base_w * scale).min(4096);
    let out_h = (base_h * scale).min(4096);
    let mut raw = Vec::with_capacity((out_w * out_h * 4) as usize);
    for y in 0..out_h {
        let sy = (y / scale).min(base_h - 1);
        for x in 0..out_w {
            let sx = (x / scale).min(base_w - 1);
            raw.extend_from_slice(&pixels[(sy * base_w + sx) as usize]);
        }
    }
    let image = Image::new(
        Extent3d {
            width: out_w,
            height: out_h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        raw,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    Ok((image, out_w, out_h))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CreatedPixelArtResult {
    #[serde(rename = "ref")]
    pub reference: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

fn create_pixel_art(
    ctx: &mut EngineCtx,
    params: CreatePixelArtParams,
) -> Result<CreatedPixelArtResult> {
    let (image, width, height) = build_pixel_art_asset(&params)?;
    let bytes = image_bytes(width, height);
    let recipe = pure_spec::replay::AssetRecipe::PixelArt {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(ctx, "texture", image, bytes, Some(recipe))?;
    Ok(CreatedPixelArtResult {
        reference,
        width,
        height,
        bytes,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSfxParams {
    /// Optional chiptune preset: `jump`, `coin`, `hit`, `explosion`, `select`, `powerup`.
    #[serde(default)]
    pub preset: Option<String>,
    /// Waveform: `sine`, `square`, `saw`, `triangle`, `noise`.
    #[serde(default)]
    pub waveform: Option<String>,
    #[serde(default)]
    pub freq_start: Option<f32>,
    #[serde(default)]
    pub freq_end: Option<f32>,
    /// Duration in seconds (`0.02..=5.0`).
    #[serde(default)]
    pub duration_secs: Option<f32>,
    #[serde(default)]
    pub attack_secs: Option<f32>,
    #[serde(default)]
    pub decay_secs: Option<f32>,
    /// Peak volume (`0.0..=1.0`). Default `0.4`.
    #[serde(default)]
    pub volume: Option<f32>,
    /// Sample rate in Hz (`8000..=48000`). Default `22050`.
    #[serde(default)]
    pub sample_rate: Option<u32>,
    #[serde(default)]
    pub seed: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CreatedSfxResult {
    #[serde(rename = "ref")]
    pub reference: String,
    pub sample_rate: u32,
    pub duration_secs: f32,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

fn build_sfx_wav(params: &CreateSfxParams) -> Result<(Vec<u8>, u32, f32)> {
    let (def_wave, def_f0, def_f1, def_dur, def_atk) = match params.preset.as_deref() {
        None => ("square", 440.0, 440.0, 0.20, 0.01),
        Some("jump") => ("square", 260.0, 620.0, 0.18, 0.005),
        Some("coin") => ("square", 880.0, 1320.0, 0.22, 0.005),
        Some("hit") => ("noise", 220.0, 80.0, 0.15, 0.002),
        Some("explosion") => ("noise", 160.0, 35.0, 0.45, 0.005),
        Some("select") => ("triangle", 520.0, 740.0, 0.10, 0.004),
        Some("powerup") => ("saw", 330.0, 990.0, 0.35, 0.01),
        Some(other) => {
            return Err(EngineError::param_error(
                "preset",
                format!("unknown sfx preset `{other}`"),
                Some("jump, coin, hit, explosion, select, powerup".into()),
            ));
        }
    };
    let waveform = params.waveform.as_deref().unwrap_or(def_wave);
    if !matches!(waveform, "sine" | "square" | "saw" | "triangle" | "noise") {
        return Err(EngineError::param_error(
            "waveform",
            format!("unknown waveform `{waveform}`"),
            Some("sine, square, saw, triangle, noise".into()),
        ));
    }
    let f0 = params.freq_start.unwrap_or(def_f0).clamp(20.0, 16_000.0);
    let f1 = params.freq_end.unwrap_or(def_f1).clamp(20.0, 16_000.0);
    let dur = params.duration_secs.unwrap_or(def_dur).clamp(0.02, 5.0);
    let atk = params.attack_secs.unwrap_or(def_atk).clamp(0.0, dur * 0.5);
    let dec = params.decay_secs.unwrap_or(dur - atk).max(0.001);
    let vol = params.volume.unwrap_or(0.4).clamp(0.0, 1.0);
    let sample_rate = params.sample_rate.unwrap_or(22_050).clamp(8_000, 48_000);
    let total_samples = ((sample_rate as f32) * dur).round().max(1.0) as usize;
    let mut rng = pure_spec::replay::DeterministicRngStream::from_seed(params.seed.unwrap_or(1));
    let mut phase = 0.0f32;
    let mut pcm = Vec::with_capacity(total_samples * 2);

    for i in 0..total_samples {
        let t = i as f32 / sample_rate as f32;
        let progress = (t / dur).clamp(0.0, 1.0);
        let freq = f0 + (f1 - f0) * progress;
        phase = (phase + freq / sample_rate as f32).fract();
        let raw = match waveform {
            "sine" => (phase * std::f32::consts::TAU).sin(),
            "square" => {
                if phase < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            "saw" => phase * 2.0 - 1.0,
            "triangle" => 4.0 * (phase - 0.5).abs() - 1.0,
            "noise" => (rng.next_f64() as f32) * 2.0 - 1.0,
            _ => 0.0,
        };
        let env = if t < atk && atk > 0.0 {
            t / atk
        } else {
            (1.0 - (t - atk) / dec).clamp(0.0, 1.0)
        };
        let sample = (raw * env * vol).clamp(-1.0, 1.0);
        let s16 = (sample * i16::MAX as f32).round() as i16;
        pcm.extend_from_slice(&s16.to_le_bytes());
    }

    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    Ok((wav, sample_rate, dur))
}

fn create_sfx(ctx: &mut EngineCtx, params: CreateSfxParams) -> Result<CreatedSfxResult> {
    let (wav, sample_rate, dur) = build_sfx_wav(&params)?;
    let bytes = wav.len() as u64;
    let src = bevy::audio::AudioSource { bytes: wav.into() };
    let recipe = pure_spec::replay::AssetRecipe::Sfx {
        params: serde_json::to_value(&params).unwrap_or(Value::Null),
    };
    let reference = register_asset(ctx, "sfx", src, bytes, Some(recipe))?;
    Ok(CreatedSfxResult {
        reference,
        sample_rate,
        duration_secs: dur,
        bytes,
        preset: params.preset,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseParams {
    #[serde(rename = "ref")]
    pub reference: String,
    /// Accepted for spec compatibility; release only unregisters the runtime
    /// key (live handles keep working until their assets are dropped).
    #[serde(default)]
    pub force: bool,
}
fn release(ctx: &mut EngineCtx, params: ReleaseParams) -> Result<Value> {
    let mut assets = ctx.world().resource_mut::<RuntimeAssets>();
    match assets.remove(&params.reference) {
        Some(bytes) => Ok(json!({"ref":params.reference,"released":true,"bytes":bytes})),
        None => Err(EngineError::not_found("runtime asset", &params.reference)),
    }
}
pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<FilesParams, FilesResult>(
            "asset.files",
            "List asset files under the project's assets folder",
        )
        .danger(Danger::ReadOnly)
        .example("textures", json!({ "extension": "png" }))
        .permission(permission::FS_READ)
        .handler(files);

    registry
        .capability::<StatusParams, StatusResult>(
            "asset.status",
            "Load state of asset paths or `runtime:` keys",
        )
        .danger(Danger::ReadOnly)
        .handler(status);

    registry
        .capability::<(), ListResult>(
            "asset.list",
            "Assets created at runtime with their `runtime:` keys",
        )
        .danger(Danger::ReadOnly)
        .handler(list);

    registry
        .capability::<InspectParams, Value>(
            "asset.inspect",
            "What a reference is: a file (and whether it exists) or a runtime asset",
        )
        .danger(Danger::ReadOnly)
        .positional("ref")
        .permission(permission::FS_READ)
        .handler(inspect);

    registry
        .capability::<LoadParams, Value>("asset.load", "Load a file asset (async with renderer, sync decode/verify in `no_render`)")
        .description("Returns `{ \"path\", \"loaded\": true, \"asset_type\" }` when done, or `NOT_FOUND` when missing/failed. In `no_render`, decodes images/audio synchronously and validates file existence.")
        .example("a sprite sheet", json!({ "path": "sprites/player.png" }))
        .permission(permission::FS_READ)
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .handler(load);

    registry
        .capability::<CreateMeshParams, CreatedMesh>("asset.create_mesh", "Make a primitive, custom, or heightmap mesh and get its `runtime:` key")
        .description("Use the key as the `Mesh3d` / `Mesh2d` component. Scale and position come from `Transform`.")
        .example("a unit cube", json!({ "shape": "cube" }))
        .example("a ball", json!({ "shape": "sphere", "radius": 0.5 }))
        .handler(create_mesh);

    registry
        .capability::<CreateTextureParams, Value>(
            "asset.create_texture",
            "Make a solid-color texture and get its `runtime:` key",
        )
        .example("white 64x64", json!({ "width": 64, "height": 64 }))
        .handler(create_texture);

    registry
        .capability::<CreatePixelArtParams, CreatedPixelArtResult>(
            "asset.create_pixel_art",
            "Generate a procedural pixel-art sprite or pattern texture (restorable via AssetRecipe)",
        )
        .example(
            "4x4 heart sprite",
            json!({
                "palette": { "#": "#ff3366" },
                "rows": ["#..#", "####", ".##.", "...."],
                "scale": 4
            }),
        )
        .handler(create_pixel_art);

    registry
        .capability::<CreateSfxParams, CreatedSfxResult>(
            "asset.create_sfx",
            "Synthesize a deterministic retro PCM WAV sound effect (`runtime:sfx/<n>`, restorable via AssetRecipe)",
        )
        .example("coin preset", json!({ "preset": "coin" }))
        .handler(create_sfx);

    registry
        .capability::<CreateMaterial2dParams, CreatedMaterial>(
            "asset.create_material_2d",
            "Make a 2D material (color, optional texture)",
        )
        .handler(create_material_2d);

    registry
        .capability::<CreateMaterial3dParams, CreatedMaterial>("asset.create_material_3d", "Make a PBR material from `StandardMaterial` fields")
        .description("Fields are `StandardMaterial`'s own, passed FLAT (no wrapping `fields` object): `registry.describe { \"name\": \"StandardMaterial\" }` lists them; unknown fields are rejected with suggestions. The key goes into `MeshMaterial3d<StandardMaterial>`.")
        .example("matte red", json!({ "base_color": "#ff0000", "perceptual_roughness": 0.9 }))
        .handler(create_material_3d);
    registry
        .capability::<ReleaseParams, Value>(
            "asset.release",
            "Release a runtime asset and reclaim quota",
        )
        .example("drop a mesh", json!({"ref":"runtime:mesh/1"}))
        .handler(release);
}
