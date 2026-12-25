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

/// Everything that loads from a file goes through here: the renderer must be up (it owns
/// the asset server) and the extension must be a known asset type. Returns the type name.
pub(super) fn check_path(ctx: &mut EngineCtx, path: &str) -> Result<&'static str> {
    if !ctx.session().mode.renders() {
        return Err(EngineError::unsupported(
            "file assets need a renderer: run with `--headless` or a window (assets from `asset.create_*` still work here)",
        ));
    }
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
    crate::assets::asset_type_for_extension(&ext).map(|(_, name)| name).ok_or_else(|| {
        EngineError::param_error(
            "path",
            format!("`{path}` is not a loadable asset (unknown extension `.{ext}`)"),
            Some("loadable: png, jpg, webp, ktx2, glb, gltf, scn, ron, wav, mp3, flac, ogg, ttf, otf".into()),
        )
    })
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
fn load(ctx: &mut EngineCtx, params: LoadParams) -> Result<Value> {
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
    let world = ctx.world();
    if RuntimeAssets::looks_like_key(reference) {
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
        let state = world
            .get_resource::<AssetServer>()
            .and_then(|server| server.get_load_state(handle.id()));
        return Ok(AssetState {
            reference: reference.to_string(),
            state: state_label(state),
            asset_type,
        });
    }
    let asset_type = check_path(ctx, reference)?;
    let state = {
        let world = ctx.world();
        let path_id = bevy::asset::AssetPath::from(reference.to_string());
        world
            .get_resource::<AssetServer>()
            .and_then(|server| server.get_path_id(path_id))
            .and_then(|id| {
                world
                    .get_resource::<AssetServer>()
                    .and_then(|server| server.get_load_state(id))
            })
    };
    let state = match state {
        Some(state) => state_label(Some(state)),
        None => "not_requested",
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
        let kind = ctx
            .world()
            .get_resource::<RuntimeAssets>()
            .and_then(|assets| assets.type_name(&params.reference));
        return match kind {
            Some(kind) => {
                Ok(json!({ "ref": params.reference, "kind": "runtime", "asset_type": kind }))
            }
            None => Err(EngineError::not_found("runtime asset", &params.reference)),
        };
    }
    let asset_type = check_path(ctx, &params.reference)?;
    let full = ctx.session().asset_root.join(&params.reference);
    let bytes = std::fs::metadata(&full)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    Ok(
        json!({ "ref": params.reference, "kind": "file", "exists": bytes.is_some(), "bytes": bytes, "asset_type": asset_type }),
    )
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
}

const SHAPES: &str = "cube, plane, sphere, circle, ellipse, rectangle, regular_polygon, cylinder, cone, torus, capsule";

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
    }
    Ok(())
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
        .capability::<LoadParams, Value>("asset.load", "Load a file asset and wait until it and its dependencies are ready")
        .description("Returns `{ \"path\", \"loaded\": true, \"asset_type\" }` when done, or `NOT_FOUND` when the loader failed (the loader's message is in `log.errors`).")
        .example("a sprite sheet", json!({ "path": "sprites/player.png" }))
        .permission(permission::FS_READ)
        .requires("assets")
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .handler(load);

    registry
        .capability::<CreateMeshParams, CreatedMesh>("asset.create_mesh", "Make a primitive mesh and get its `runtime:` key")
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
