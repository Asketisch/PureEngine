//! `render.*` — what the GPU is doing and how the frame looks.

use bevy::{
    camera::ClearColor,
    light::GlobalAmbientLight,
    prelude::{Camera, Color, Entity},
    render::{renderer::RenderAdapterInfo, view::Msaa},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    ctx::EngineCtx, engine::RenderDefaults, project::MsaaSetting, project::permission,
    reflect_json::color_from_json,
};

use super::Result;

#[derive(Debug, Serialize, JsonSchema)]
pub struct RenderInfo {
    /// `windowed`, `headless` or `no_render`.
    pub mode: &'static str,
    /// `Metal`, `Vulkan`, `Gl`, ... or `null` without a renderer.
    pub backend: Option<String>,
    /// GPU name, e.g. `Apple M2`.
    pub adapter: Option<String>,
    pub device_type: Option<String>,
    /// Off-screen resolution (headless) or the configured window size.
    pub width: u32,
    pub height: u32,
    /// `off`, `sample2`, `sample4` or `sample8`.
    pub msaa: String,
    pub cameras: usize,
}

fn msaa_label(msaa: Msaa) -> &'static str {
    match msaa {
        Msaa::Off => "off",
        Msaa::Sample2 => "sample2",
        Msaa::Sample4 => "sample4",
        Msaa::Sample8 => "sample8",
    }
}

fn info(ctx: &mut EngineCtx, (): ()) -> Result<RenderInfo> {
    let (mode, width, height) = {
        let session = ctx.session();
        (session.mode, session.width, session.height)
    };
    let world = ctx.world();
    let adapter = world.get_resource::<RenderAdapterInfo>();
    let msaa: String = world
        .get_resource::<RenderDefaults>()
        .map(|d| msaa_label(d.msaa).to_string())
        .unwrap_or_else(|| "off".to_string());
    let cameras = world
        .iter_entities()
        .filter(|reference| reference.contains::<Camera>())
        .count();
    Ok(RenderInfo {
        mode: mode.as_str(),
        backend: adapter.map(|a| format!("{:?}", a.backend)),
        adapter: adapter.map(|a| a.name.clone()),
        device_type: adapter.map(|a| format!("{:?}", a.device_type)),
        width,
        height,
        msaa,
        cameras,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorParams {
    /// `"#rrggbb"`, a CSS color name, or `[r, g, b, a]`.
    pub color: Value,
}

fn set_clear_color(ctx: &mut EngineCtx, params: ColorParams) -> Result<Value> {
    let (r, g, b, a) = color_from_json(&params.color, "color")?;
    let color = Color::srgba(r, g, b, a);
    ctx.world().init_resource::<ClearColor>();
    ctx.world().resource_mut::<ClearColor>().0 = color;
    Ok(json!({ "clear_color": [r, g, b, a] }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MsaaParams {
    /// `off`, `sample2`, `sample4` or `sample8`.
    pub msaa: MsaaSetting,
}

fn set_msaa(ctx: &mut EngineCtx, params: MsaaParams) -> Result<Value> {
    let msaa = match params.msaa {
        MsaaSetting::Off => Msaa::Off,
        MsaaSetting::Sample2 => Msaa::Sample2,
        MsaaSetting::Sample4 => Msaa::Sample4,
        MsaaSetting::Sample8 => Msaa::Sample8,
    };
    if let Some(mut defaults) = ctx.world().get_resource_mut::<RenderDefaults>() {
        defaults.msaa = msaa;
    }
    // Cameras already in the world pick it up right away.
    let cameras: Vec<Entity> = {
        let world = &*ctx.world();
        world
            .iter_entities()
            .filter(|reference| reference.contains::<Camera>())
            .map(|reference| reference.id())
            .collect()
    };
    for entity in cameras {
        if let Ok(mut target) = ctx.world().get_entity_mut(entity) {
            target.insert(msaa);
        }
    }
    Ok(json!({ "msaa": msaa_label(msaa) }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AmbientParams {
    /// Color of the light that reaches every surface.
    #[serde(default)]
    pub color: Option<Value>,
    /// How strong it is (default in Bevy: 80.0 for 3D, 0.0 without it).
    #[serde(default)]
    pub brightness: Option<f64>,
}

fn set_ambient(ctx: &mut EngineCtx, params: AmbientParams) -> Result<Value> {
    let color = match &params.color {
        Some(color) => Some(color_from_json(color, "color")?),
        None => None,
    };
    ctx.world().init_resource::<GlobalAmbientLight>();
    let mut ambient = ctx.world().resource_mut::<GlobalAmbientLight>();
    if let Some((r, g, b, a)) = color {
        ambient.color = Color::srgba(r, g, b, a);
    }
    if let Some(brightness) = params.brightness
        && brightness.is_finite()
    {
        ambient.brightness = brightness.clamp(0.0, 100_000.0) as f32;
    }
    Ok(json!({ "brightness": ambient.brightness as f64 }))
}

use std::collections::BTreeMap;

use bevy::{
    camera::Projection,
    ecs::{hierarchy::ChildOf, name::Name, system::SystemState, world::World},
    math::{Mat4, Vec2, Vec3, Vec4},
    prelude::{GlobalTransform, Mesh2d, Mesh3d, Sprite, Transform},
    transform::helper::TransformHelper,
    ui::Node,
    ui_widgets::Button,
};

use crate::{
    caps::{EntityRef, collision::PureCollider2d, world::agent_entities},
    engine::PureEntityKey,
    entity_id,
};

#[derive(Debug, Clone, Serialize, serde::Deserialize, JsonSchema)]
pub struct CameraSummary {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub projection: String,
    pub viewport: [u32; 2],
    pub translation: [f32; 3],
    pub forward: [f32; 3],
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EntityViewportRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: &'static str,
    pub world_pos: [f32; 3],
    pub ndc: [f32; 3],
    pub screen_pos: [f32; 2],
    /// `[x, y, w, h]` in viewport pixels (top-left origin).
    pub screen_rect: [f32; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collider_rect: Option<[f32; 4]>,
    /// `in_view`, `partial`, `offscreen`, or `behind_camera`.
    pub visibility: &'static str,
    /// Fraction of viewport area covered by `screen_rect` (clamped 0..1).
    pub coverage: f64,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct UiViewportRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub is_button: bool,
    /// `[x, y, w, h]` in viewport pixels (top-left origin).
    pub rect: [f32; 4],
    pub offscreen: bool,
    pub clipped: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct UiIssue {
    /// `overlap`, `out_of_bounds`, or `clipped`.
    pub kind: &'static str,
    pub entities: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ViewportSummary {
    pub camera: CameraSummary,
    pub entities: Vec<EntityViewportRow>,
    pub ui: Vec<UiViewportRow>,
    pub ui_issues: Vec<UiIssue>,
    pub grid_3x3: BTreeMap<String, Vec<String>>,
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewportSummaryParams {
    #[serde(default)]
    pub camera: Option<EntityRef>,
    /// Optional explicit entity list; empty includes all agent entities with spatial components.
    #[serde(default)]
    pub entities: Vec<EntityRef>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectParams {
    pub position: [f32; 3],
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ProjectResult {
    pub screen: [f32; 2],
    pub ndc: [f32; 3],
    pub visibility: &'static str,
    pub in_view: bool,
    pub behind_camera: bool,
    pub viewport: [u32; 2],
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnprojectParams {
    pub screen: [f32; 2],
    #[serde(default)]
    pub camera: Option<EntityRef>,
    /// Optional Z plane (`z = z_plane`) to intersect the ray with (great for 2D picking).
    #[serde(default)]
    pub z_plane: Option<f32>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct UnprojectResult {
    pub ray_origin: [f32; 3],
    pub ray_dir: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_hit: Option<[f32; 3]>,
    pub viewport: [u32; 2],
}

pub(crate) struct CameraMatrices {
    pub(crate) entity: Entity,
    pub(crate) key: Option<String>,
    pub(crate) projection_kind: String,
    pub(crate) viewport: [u32; 2],
    pub(crate) translation: Vec3,
    pub(crate) forward: Vec3,
    pub(crate) view_proj: Mat4,
    pub(crate) inv_view_proj: Mat4,
}

fn round2(v: f32) -> f32 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

fn round3(v: f32) -> f32 {
    if v.is_finite() {
        (v * 1000.0).round() / 1000.0
    } else {
        0.0
    }
}

pub(crate) fn global_transform_matrix(world: &mut World, entity: Entity) -> Mat4 {
    let computed = {
        let mut state = SystemState::<TransformHelper>::new(world);
        state
            .get_mut(world)
            .ok()
            .and_then(|helper| helper.compute_global_transform(entity).ok())
    };
    if let Some(gt) = computed {
        return gt.to_matrix();
    }
    if let Some(gt) = world.get::<GlobalTransform>(entity) {
        return gt.to_matrix();
    }
    if let Some(t) = world.get::<Transform>(entity) {
        return t.to_matrix();
    }
    Mat4::IDENTITY
}

pub(crate) fn resolve_camera(
    world: &mut World,
    viewport: [u32; 2],
    camera_ref: Option<&EntityRef>,
) -> Result<CameraMatrices> {
    let cam_entity = match camera_ref {
        Some(r) => {
            let e = r.resolve(world)?;
            if world.get::<Camera>(e).is_none() {
                return Err(EngineError::param_error(
                    "camera",
                    "entity does not have a Camera component",
                    Some("pass an entity created with Camera2d or Camera3d".into()),
                ));
            }
            e
        }
        None => {
            let cameras: Vec<Entity> = world
                .iter_entities()
                .filter(|e| e.contains::<Camera>())
                .map(|e| e.id())
                .collect();
            match cameras.as_slice() {
                [e] => *e,
                [] => {
                    return Err(EngineError::invalid_state("no camera exists in the world")
                        .with_hint("spawn a `Camera2d` or `Camera3d` first"));
                }
                _ => {
                    return Err(EngineError::invalid_state(
                        "multiple cameras exist; specify `camera`",
                    )
                    .with_hint(format!(
                        "cameras: {}",
                        cameras
                            .iter()
                            .map(|e| entity_id::encode(*e))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
        }
    };

    let vw = viewport[0].max(1) as f32;
    let vh = viewport[1].max(1) as f32;
    let (projection_kind, clip_from_view) = if let Some(proj) = world.get::<Projection>(cam_entity)
    {
        let mut copy = proj.clone();
        copy.update(vw, vh);
        let kind = match &copy {
            Projection::Orthographic(_) => "orthographic",
            Projection::Perspective(_) => "perspective",
            Projection::Custom(_) => "custom",
        };
        (kind.to_string(), copy.get_clip_from_view())
    } else if let Some(cam) = world.get::<Camera>(cam_entity) {
        ("custom".to_string(), cam.clip_from_view())
    } else {
        ("custom".to_string(), Mat4::IDENTITY)
    };
    let cam_mat = global_transform_matrix(world, cam_entity);
    let (_, rot, translation) = cam_mat.to_scale_rotation_translation();
    let forward = (rot * Vec3::NEG_Z).normalize_or_zero();
    let view_from_world = cam_mat.inverse();
    let view_proj = clip_from_view * view_from_world;
    let inv_view_proj = view_proj.inverse();
    let key = world.get::<PureEntityKey>(cam_entity).map(|k| k.0.clone());

    Ok(CameraMatrices {
        entity: cam_entity,
        key,
        projection_kind,
        viewport: [viewport[0].max(1), viewport[1].max(1)],
        translation,
        forward,
        view_proj,
        inv_view_proj,
    })
}

pub(crate) fn project_point(cam: &CameraMatrices, world_pos: Vec3) -> (Vec2, Vec3, bool) {
    let clip: Vec4 = cam.view_proj * world_pos.extend(1.0);
    let behind = clip.w <= 1e-6;
    if behind {
        return (Vec2::ZERO, Vec3::new(0.0, 0.0, -1.0), true);
    }
    let ndc = clip.truncate() / clip.w;
    let vw = cam.viewport[0] as f32;
    let vh = cam.viewport[1] as f32;
    let sx = (ndc.x + 1.0) * 0.5 * vw;
    let sy = (1.0 - ndc.y) * 0.5 * vh;
    (Vec2::new(sx, sy), ndc, false)
}

fn classify_rect(
    rect: [f32; 4],
    behind_any: bool,
    all_behind: bool,
    viewport: [u32; 2],
) -> &'static str {
    if all_behind {
        return "behind_camera";
    }
    let [x, y, w, h] = rect;
    let vw = viewport[0] as f32;
    let vh = viewport[1] as f32;
    let x1 = x + w;
    let y1 = y + h;
    if x1 <= 0.0 || y1 <= 0.0 || x >= vw || y >= vh {
        return if behind_any {
            "behind_camera"
        } else {
            "offscreen"
        };
    }
    if !behind_any && x >= 0.0 && y >= 0.0 && x1 <= vw && y1 <= vh {
        "in_view"
    } else {
        "partial"
    }
}

pub(crate) fn project_box(
    cam: &CameraMatrices,
    mat: Mat4,
    center_local: Vec3,
    half: Vec3,
) -> (Vec2, Vec3, [f32; 4], &'static str, f64) {
    let center_world = mat.transform_point3(center_local);
    let (center_screen, center_ndc, _center_behind) = project_point(cam, center_world);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut behind_any = false;
    let mut behind_count = 0usize;
    for sx in [-1.0f32, 1.0] {
        for sy in [-1.0f32, 1.0] {
            for sz in [-1.0f32, 1.0] {
                let p = mat.transform_point3(
                    center_local + Vec3::new(sx * half.x, sy * half.y, sz * half.z),
                );
                let (sp, _, behind) = project_point(cam, p);
                if behind {
                    behind_any = true;
                    behind_count += 1;
                } else {
                    min_x = min_x.min(sp.x);
                    min_y = min_y.min(sp.y);
                    max_x = max_x.max(sp.x);
                    max_y = max_y.max(sp.y);
                }
            }
        }
    }
    let all_behind = behind_count == 8;
    let rect = if all_behind || !min_x.is_finite() {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        [
            round2(min_x),
            round2(min_y),
            round2((max_x - min_x).max(0.0)),
            round2((max_y - min_y).max(0.0)),
        ]
    };
    let vis = classify_rect(rect, behind_any, all_behind, cam.viewport);
    let vw = cam.viewport[0] as f32;
    let vh = cam.viewport[1] as f32;
    let coverage = if vis == "behind_camera" || vis == "offscreen" {
        0.0
    } else {
        let ix = (rect[0] + rect[2]).min(vw) - rect[0].max(0.0);
        let iy = (rect[1] + rect[3]).min(vh) - rect[1].max(0.0);
        let area = ix.max(0.0) * iy.max(0.0);
        ((area as f64) / ((vw * vh).max(1.0) as f64) * 10_000.0).round() / 10_000.0
    };
    (center_screen, center_ndc, rect, vis, coverage)
}

pub(crate) fn mesh_local_bounds(
    world: &World,
    handle: &bevy::asset::Handle<bevy::mesh::Mesh>,
) -> Option<(Vec3, Vec3)> {
    let mesh = world
        .get_resource::<bevy::prelude::Assets<bevy::mesh::Mesh>>()?
        .get(handle)?;
    let pts = match mesh.attribute(bevy::mesh::Mesh::ATTRIBUTE_POSITION)? {
        bevy::mesh::VertexAttributeValues::Float32x3(v) => v,
        _ => return None,
    };
    if pts.is_empty() {
        return None;
    }
    let mut mn = Vec3::splat(f32::INFINITY);
    let mut mx = Vec3::splat(f32::NEG_INFINITY);
    for &[x, y, z] in pts {
        if x.is_finite() && y.is_finite() && z.is_finite() {
            let p = Vec3::new(x, y, z);
            mn = mn.min(p);
            mx = mx.max(p);
        }
    }
    if !mn.is_finite() || !mx.is_finite() {
        return None;
    }
    Some(((mn + mx) * 0.5, (mx - mn) * 0.5))
}

fn grid_cell(screen: Vec2, viewport: [u32; 2]) -> &'static str {
    let vw = viewport[0].max(1) as f32;
    let vh = viewport[1].max(1) as f32;
    let col = if screen.x < vw / 3.0 {
        0
    } else if screen.x < vw * 2.0 / 3.0 {
        1
    } else {
        2
    };
    let row = if screen.y < vh / 3.0 {
        0
    } else if screen.y < vh * 2.0 / 3.0 {
        1
    } else {
        2
    };
    match (row, col) {
        (0, 0) => "top_left",
        (0, 1) => "top_center",
        (0, 2) => "top_right",
        (1, 0) => "middle_left",
        (1, 1) => "center",
        (1, 2) => "middle_right",
        (2, 0) => "bottom_left",
        (2, 1) => "bottom_center",
        _ => "bottom_right",
    }
}

/// Compute a CPU-only semantic viewport snapshot (works in `no_render`, `headless`, and `windowed`).
pub(crate) fn collect_viewport_snapshot(
    ctx: &mut EngineCtx,
    camera_ref: Option<&EntityRef>,
    entity_refs: &[EntityRef],
) -> Result<ViewportSummary> {
    let (viewport, session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (
            [s.width.max(1), s.height.max(1)],
            s.session_id.clone(),
            s.sim_step,
            s.world_rev,
        )
    };
    let world = ctx.world();
    let cam = resolve_camera(world, viewport, camera_ref)?;

    let targets: Vec<Entity> = if entity_refs.is_empty() {
        agent_entities(world)
    } else {
        let mut out = Vec::new();
        for r in entity_refs {
            out.push(r.resolve(world)?);
        }
        out
    };

    let ui_layout = crate::headless::ui_layout_cpu::solve_ui_layout(world, viewport);

    let mut entities = Vec::new();
    let mut grid_3x3: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut ui = Vec::new();
    let mut target_ui_ids = std::collections::HashSet::new();

    for e in targets {
        if e == cam.entity {
            continue;
        }
        let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
        let name = world.get::<Name>(e).map(|n| n.as_str().to_string());
        let parent = world.get::<ChildOf>(e).map(ChildOf::parent);

        if world.get::<Node>(e).is_some() {
            let text = world.get::<bevy::prelude::Text>(e).map(|t| t.0.clone());
            let is_button = world.get::<Button>(e).is_some();
            let (rect, offscreen, clipped) = match ui_layout.by_entity.get(&e) {
                Some(b) => (b.rect, b.offscreen, b.clipped),
                None => ([0.0, 0.0, 0.0, 0.0], false, false),
            };
            let eid = entity_id::encode(e);
            target_ui_ids.insert(eid.clone());
            ui.push(UiViewportRow {
                entity: eid,
                key,
                parent: parent.map(entity_id::encode),
                text,
                is_button,
                rect,
                offscreen,
                clipped,
            });
            continue;
        }

        let has_sprite = world.get::<Sprite>(e).is_some();
        let has_mesh2d = world.get::<Mesh2d>(e).is_some();
        let has_mesh3d = world.get::<Mesh3d>(e).is_some();
        let collider = world.get::<PureCollider2d>(e).cloned();
        let has_spatial = has_sprite || has_mesh2d || has_mesh3d || collider.is_some();
        if !has_spatial && entity_refs.is_empty() {
            continue;
        }
        let kind = if has_sprite {
            "sprite"
        } else if has_mesh3d {
            "mesh3d"
        } else if has_mesh2d {
            "mesh2d"
        } else if collider.is_some() {
            "collider2d"
        } else {
            "transform"
        };
        let mat = global_transform_matrix(world, e);
        let world_pos = mat.transform_point3(Vec3::ZERO);

        let (center_local, half) = if let Some(sprite) = world.get::<Sprite>(e) {
            let size = sprite
                .custom_size
                .or_else(|| {
                    world
                        .get_resource::<bevy::prelude::Assets<bevy::image::Image>>()
                        .and_then(|imgs| imgs.get(&sprite.image))
                        .map(|img| Vec2::new(img.width() as f32, img.height() as f32))
                })
                .unwrap_or(Vec2::splat(32.0));
            let anchor_offset = world
                .get::<bevy::sprite::Anchor>(e)
                .map(|a| -a.as_vec() * size)
                .unwrap_or(Vec2::ZERO);
            (
                Vec3::new(anchor_offset.x, anchor_offset.y, 0.0),
                Vec3::new(size.x * 0.5, size.y * 0.5, 0.0),
            )
        } else if let Some(col) = &collider {
            (
                Vec3::new(col.offset[0], col.offset[1], 0.0),
                Vec3::new(col.size[0] * 0.5, col.size[1] * 0.5, 0.0),
            )
        } else if let Some(mesh3d) = world.get::<Mesh3d>(e) {
            mesh_local_bounds(world, &mesh3d.0).unwrap_or((Vec3::ZERO, Vec3::splat(0.5)))
        } else if let Some(mesh2d) = world.get::<Mesh2d>(e) {
            mesh_local_bounds(world, &mesh2d.0).unwrap_or((Vec3::ZERO, Vec3::new(16.0, 16.0, 0.0)))
        } else {
            (Vec3::ZERO, Vec3::ZERO)
        };

        let (sp, ndc, rect, vis, coverage) = project_box(&cam, mat, center_local, half);
        let collider_rect = collider.as_ref().map(|col| {
            let (_, _, r, _, _) = project_box(
                &cam,
                mat,
                Vec3::new(col.offset[0], col.offset[1], 0.0),
                Vec3::new(col.size[0] * 0.5, col.size[1] * 0.5, 0.0),
            );
            r
        });
        let label = key
            .clone()
            .or_else(|| name.clone())
            .unwrap_or_else(|| entity_id::encode(e));
        if matches!(vis, "in_view" | "partial") {
            grid_3x3
                .entry(grid_cell(sp, viewport).to_string())
                .or_default()
                .push(label);
        }
        entities.push(EntityViewportRow {
            entity: entity_id::encode(e),
            key,
            name,
            kind,
            world_pos: [
                round3(world_pos.x),
                round3(world_pos.y),
                round3(world_pos.z),
            ],
            ndc: [round3(ndc.x), round3(ndc.y), round3(ndc.z)],
            screen_pos: [round2(sp.x), round2(sp.y)],
            screen_rect: rect,
            collider_rect,
            visibility: vis,
            coverage,
        });
    }

    // Use visibility-aware, Taffy-solved visual lint for UI issues (fixes E-06 false positives).
    let filter_by_targets = !entity_refs.is_empty();
    let ui_issues: Vec<UiIssue> =
        crate::headless::semantic::run_visual_lint(world, &ui_layout, viewport, 3.0)
            .into_iter()
            .filter_map(|issue| {
                let kind = match issue.kind.as_str() {
                    "ui_out_of_bounds" => "out_of_bounds",
                    "ui_clipped" => "clipped",
                    "ui_overlap" => "overlap",
                    _ => return None,
                };
                if filter_by_targets && !issue.entities.iter().any(|id| target_ui_ids.contains(id))
                {
                    return None;
                }
                Some(UiIssue {
                    kind,
                    entities: issue.entities,
                    detail: issue.detail,
                })
            })
            .collect();

    Ok(ViewportSummary {
        camera: CameraSummary {
            entity: entity_id::encode(cam.entity),
            key: cam.key,
            projection: cam.projection_kind,
            viewport: cam.viewport,
            translation: [
                round3(cam.translation.x),
                round3(cam.translation.y),
                round3(cam.translation.z),
            ],
            forward: [
                round3(cam.forward.x),
                round3(cam.forward.y),
                round3(cam.forward.z),
            ],
        },
        entities,
        ui,
        ui_issues,
        grid_3x3,
        session_id,
        sim_step,
        world_rev,
    })
}

fn viewport_summary(ctx: &mut EngineCtx, params: ViewportSummaryParams) -> Result<ViewportSummary> {
    collect_viewport_snapshot(ctx, params.camera.as_ref(), &params.entities)
}

fn project(ctx: &mut EngineCtx, params: ProjectParams) -> Result<ProjectResult> {
    if params.position.iter().any(|v| !v.is_finite()) {
        return Err(EngineError::param_error(
            "position",
            "coordinates must be finite",
            None,
        ));
    }
    let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
    let cam = resolve_camera(ctx.world(), viewport, params.camera.as_ref())?;
    let p = Vec3::from_array(params.position);
    let (screen, ndc, behind) = project_point(&cam, p);
    let in_view = !behind
        && screen.x >= 0.0
        && screen.y >= 0.0
        && screen.x <= viewport[0] as f32
        && screen.y <= viewport[1] as f32
        && (0.0..=1.0).contains(&ndc.z);
    let visibility = if behind {
        "behind_camera"
    } else if in_view {
        "in_view"
    } else {
        "offscreen"
    };
    Ok(ProjectResult {
        screen: [round2(screen.x), round2(screen.y)],
        ndc: [round3(ndc.x), round3(ndc.y), round3(ndc.z)],
        visibility,
        in_view,
        behind_camera: behind,
        viewport: cam.viewport,
    })
}

fn unproject(ctx: &mut EngineCtx, params: UnprojectParams) -> Result<UnprojectResult> {
    if params.screen.iter().any(|v| !v.is_finite()) {
        return Err(EngineError::param_error(
            "screen",
            "coordinates must be finite",
            None,
        ));
    }
    let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
    let cam = resolve_camera(ctx.world(), viewport, params.camera.as_ref())?;
    let vw = viewport[0] as f32;
    let vh = viewport[1] as f32;
    let ndc_x = params.screen[0] / vw * 2.0 - 1.0;
    let ndc_y = 1.0 - params.screen[1] / vh * 2.0;
    // z=1.0 (near) and z=0.5 (mid) stay finite for both ortho and infinite reverse-Z perspective.
    let near4 = cam.inv_view_proj * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
    let mid4 = cam.inv_view_proj * Vec4::new(ndc_x, ndc_y, 0.5, 1.0);
    if near4.w.abs() <= 1e-6 || mid4.w.abs() <= 1e-6 {
        return Err(EngineError::invalid_state(
            "camera projection matrix is singular and cannot be unprojected",
        ));
    }
    let origin = near4.truncate() / near4.w;
    let mid = mid4.truncate() / mid4.w;
    let dir = (mid - origin).normalize_or_zero();
    let plane_hit = params.z_plane.and_then(|z| {
        if dir.z.abs() <= 1e-6 {
            return None;
        }
        let t = (z - origin.z) / dir.z;
        let hit = origin + dir * t;
        Some([round3(hit.x), round3(hit.y), round3(hit.z)])
    });
    Ok(UnprojectResult {
        ray_origin: [round3(origin.x), round3(origin.y), round3(origin.z)],
        ray_dir: [round3(dir.x), round3(dir.y), round3(dir.z)],
        plane_hit,
        viewport: cam.viewport,
    })
}

fn default_semantic_format() -> String {
    "json".to_string()
}

fn default_true() -> bool {
    true
}

fn default_min_contrast() -> f32 {
    3.0
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticSnapshotParams {
    /// Output format: `"json"` (default), `"yaml"` (ultra-compact Playwright tree), or `"both"`.
    #[serde(default = "default_semantic_format")]
    pub format: String,
    /// Include hidden (`Display::None` / `Visibility::Hidden`) entities in the tree.
    #[serde(default)]
    pub include_hidden: bool,
    /// Run pure-CPU Visual Readability Lint (WCAG contrast, text overflow, unlit 3D, Z-fighting, UI overlap).
    #[serde(default = "default_true")]
    pub include_lint: bool,
    /// Minimum WCAG 2.1 contrast ratio before reporting `low_contrast` (default 3.0).
    #[serde(default = "default_min_contrast")]
    pub min_contrast: f32,
    /// Optional named slot to store this snapshot as a baseline for `render.semantic_diff`.
    #[serde(default)]
    pub save_baseline: Option<String>,
    /// Optional camera override.
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SemanticSnapshotResult {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yaml: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<crate::headless::semantic::SemanticSnapshot>,
    pub viewport: [u32; 2],
    pub visual_lint_count: usize,
    pub sim_step: u64,
    pub world_rev: u64,
}

fn semantic_snapshot(
    ctx: &mut EngineCtx,
    params: SemanticSnapshotParams,
) -> Result<SemanticSnapshotResult> {
    let fmt = params.format.to_ascii_lowercase();
    if !matches!(fmt.as_str(), "json" | "yaml" | "both") {
        return Err(EngineError::param_error(
            "format",
            "must be `json`, `yaml`, or `both`",
            None,
        ));
    }
    let min_contrast = if params.min_contrast.is_finite() {
        params.min_contrast.clamp(1.0, 21.0)
    } else {
        3.0
    };
    let snap = crate::headless::semantic::collect_semantic_snapshot(
        ctx,
        params.camera.as_ref(),
        params.include_hidden,
        params.include_lint,
        min_contrast,
    )?;
    ctx.world()
        .init_resource::<crate::headless::SemanticBaselineStore>();
    let has_last = ctx
        .world()
        .resource::<crate::headless::SemanticBaselineStore>()
        .last_snapshot
        .is_some();
    if params.save_baseline.is_some() || !has_last {
        crate::headless::semantic::record_semantic_baseline(
            ctx,
            params.save_baseline.as_deref(),
            snap.clone(),
        );
    }
    let viewport = snap.viewport;
    let visual_lint_count = snap.visual_lint.len();
    let sim_step = snap.sim_step;
    let world_rev = snap.world_rev;
    let yaml = if fmt == "yaml" || fmt == "both" {
        Some(crate::headless::semantic::format_semantic_yaml(&snap))
    } else {
        None
    };
    let snapshot = if fmt == "json" || fmt == "both" {
        Some(snap)
    } else {
        None
    };
    Ok(SemanticSnapshotResult {
        format: fmt,
        yaml,
        snapshot,
        viewport,
        visual_lint_count,
        sim_step,
        world_rev,
    })
}

fn default_text_mode() -> String {
    "viewport".to_string()
}

fn default_text_width() -> usize {
    64
}

fn default_text_height() -> usize {
    24
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextViewParams {
    /// Projection mode: `"viewport"` (default), `"top_down"`, or `"side_xy"`.
    #[serde(default = "default_text_mode")]
    pub mode: String,
    /// Columns (`24..=140`, default 64).
    #[serde(default = "default_text_width")]
    pub width: usize,
    /// Rows (`10..=60`, default 24).
    #[serde(default = "default_text_height")]
    pub height: usize,
    /// Optional layer filter (`["ui", "entities", "tilemap"]`). Empty renders all layers.
    #[serde(default)]
    pub layers: Vec<String>,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

fn text_view(
    ctx: &mut EngineCtx,
    params: TextViewParams,
) -> Result<crate::headless::text_canvas::TextViewResult> {
    let mode = params.mode.to_ascii_lowercase();
    if !matches!(mode.as_str(), "viewport" | "top_down" | "side_xy") {
        return Err(EngineError::param_error(
            "mode",
            "must be `viewport`, `top_down`, or `side_xy`",
            None,
        ));
    }
    crate::headless::text_canvas::render_text_view(
        ctx,
        params.camera.as_ref(),
        &mode,
        params.width,
        params.height,
        &params.layers,
    )
}

fn default_move_threshold() -> f32 {
    0.05
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticDiffParams {
    /// Named baseline saved via `render.semantic_snapshot`, or omit to compare against the previous snapshot.
    #[serde(default)]
    pub baseline: Option<String>,
    /// Minimum world movement distance to report in `moved` (default 0.05).
    #[serde(default = "default_move_threshold")]
    pub move_threshold: f32,
    /// Advance the stored baseline to the new snapshot after computing the diff (default true).
    #[serde(default = "default_true")]
    pub update_baseline: bool,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

fn semantic_diff(
    ctx: &mut EngineCtx,
    params: SemanticDiffParams,
) -> Result<crate::headless::semantic::SemanticDiff> {
    let current = crate::headless::semantic::collect_semantic_snapshot(
        ctx,
        params.camera.as_ref(),
        false,
        true,
        3.0,
    )?;
    ctx.world()
        .init_resource::<crate::headless::SemanticBaselineStore>();
    let (before, last_event_seq, last_audio_seq) = {
        let store = ctx
            .world()
            .resource::<crate::headless::SemanticBaselineStore>();
        let snap = if let Some(slot) = &params.baseline {
            match store.named.get(slot) {
                Some(s) => s.clone(),
                None => {
                    return Err(EngineError::not_found("semantic baseline", slot).with_hint(
                        "save a baseline via `render.semantic_snapshot` with `save_baseline`",
                    ));
                }
            }
        } else {
            store
                .last_snapshot
                .clone()
                .unwrap_or_else(|| current.clone())
        };
        (snap, store.last_event_seq, store.last_audio_seq)
    };
    let events: Vec<Value> = ctx
        .world()
        .get_resource::<crate::events::EventHistory>()
        .map(|h| {
            h.since(last_event_seq)
                .into_iter()
                .map(|r| {
                    json!({
                        "seq": r.seq,
                        "frame": r.frame,
                        "name": r.name,
                        "payload": r.payload,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let audio_events = ctx
        .world()
        .get_resource::<crate::headless::virtual_audio::VirtualAudioState>()
        .map(|a| a.since(last_audio_seq))
        .unwrap_or_default();
    let threshold = if params.move_threshold.is_finite() {
        params.move_threshold.max(0.0)
    } else {
        0.05
    };
    let diff = crate::headless::semantic::diff_semantic_snapshots(
        &before,
        &current,
        threshold,
        events,
        audio_events,
    );
    if params.update_baseline {
        crate::headless::semantic::record_semantic_baseline(
            ctx,
            params.baseline.as_deref(),
            current,
        );
    }
    Ok(diff)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetViewportParams {
    /// Viewport width in logical pixels (`1..=8192`).
    pub width: u32,
    /// Viewport height in logical pixels (`1..=8192`).
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SetViewportResult {
    pub width: u32,
    pub height: u32,
    pub mode: &'static str,
}

fn set_viewport(ctx: &mut EngineCtx, params: SetViewportParams) -> Result<SetViewportResult> {
    if params.width == 0 || params.width > 8192 {
        return Err(EngineError::param_error(
            "width",
            "must be within 1..=8192",
            None,
        ));
    }
    if params.height == 0 || params.height > 8192 {
        return Err(EngineError::param_error(
            "height",
            "must be within 1..=8192",
            None,
        ));
    }
    let mode = {
        let s = ctx.session();
        s.width = params.width;
        s.height = params.height;
        s.pending_world_rev_bump = true;
        s.mode
    };
    if let Some(target_handle) = ctx
        .world()
        .get_resource::<crate::engine::HeadlessTarget>()
        .map(|t| t.0.clone())
        && let Some(mut images) = ctx
            .world()
            .get_resource_mut::<bevy::prelude::Assets<bevy::image::Image>>()
        && let Some(mut img) = images.get_mut(&target_handle)
    {
        *img = crate::screenshot::make_target(params.width, params.height);
    }
    if mode == crate::engine::Mode::Windowed {
        let mut q = ctx.world().query::<&mut bevy::window::Window>();
        for mut win in q.iter_mut(ctx.world()) {
            win.resolution
                .set(params.width as f32, params.height as f32);
        }
    }
    Ok(SetViewportResult {
        width: params.width,
        height: params.height,
        mode: mode.as_str(),
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), RenderInfo>(
            "render.info",
            "GPU, backend, resolution, MSAA and camera count",
        )
        .danger(Danger::ReadOnly)
        .handler(info);

    registry
        .capability::<ColorParams, Value>("render.set_clear_color", "Set the background color")
        .example("dark blue", json!({ "color": "#001133" }))
        .permission(permission::ENGINE_CONTROL)
        .handler(set_clear_color);

    registry
        .capability::<MsaaParams, Value>("render.set_msaa", "Set anti-aliasing for every camera")
        .permission(permission::ENGINE_CONTROL)
        .handler(set_msaa);

    registry
        .capability::<AmbientParams, Value>("render.set_ambient", "Adjust the ambient light")
        .description("With no ambient light, surfaces facing away from every light are black. 3D scenes usually want a brightness of a few hundred. Works in all modes including `no_render`.")
        .example("soft daylight", json!({ "color": "#ffffff", "brightness": 300.0 }))
        .permission(permission::ENGINE_CONTROL)
        .handler(set_ambient);

    registry
        .capability::<ViewportSummaryParams, ViewportSummary>(
            "render.viewport_summary",
            "CPU viewport snapshot: screen rects, 3x3 grid, Taffy UI checks",
        )
        .description("Works in all modes including `no_render`. Uses pure-CPU Taffy layout so UI checks have zero false positives.")
        .danger(Danger::ReadOnly)
        .example("full viewport snapshot", json!({}))
        .handler(viewport_summary);

    registry
        .capability::<SemanticSnapshotParams, SemanticSnapshotResult>(
            "render.semantic_snapshot",
            "Game ARIA tree, spatial semantics, and CPU Visual Lint (JSON/YAML)",
        )
        .description("Zero-GPU semantic perception for vision-less AI models: nested UI roles/occlusion/progress, camera-relative world bearings/LOS occlusion, and WCAG/overflow/unlit/Z-fighting lint.")
        .danger(Danger::ReadOnly)
        .example("compact yaml tree", json!({ "format": "yaml" }))
        .example("json with baseline", json!({ "format": "json", "save_baseline": "start" }))
        .handler(semantic_snapshot);

    registry
        .capability::<TextViewParams, crate::headless::text_canvas::TextViewResult>(
            "render.text_view",
            "CPU ASCII spatial canvas (viewport, top_down, side_xy) with legend",
        )
        .description("Zero-GPU spatial map for vision-less AI models to verify layout, level geometry, and relative placement.")
        .danger(Danger::ReadOnly)
        .example("viewport canvas", json!({ "mode": "viewport", "width": 64, "height": 20 }))
        .example("top-down map", json!({ "mode": "top_down", "width": 48, "height": 18 }))
        .handler(text_view);

    registry
        .capability::<SemanticDiffParams, crate::headless::semantic::SemanticDiff>(
            "render.semantic_diff",
            "Structured Action Delta since previous/named semantic snapshot",
        )
        .description("Reports spawned/despawned/moved entities, UI text/visibility changes, new/resolved lint issues, events, and audio cues since the baseline.")
        .danger(Danger::ReadOnly)
        .example("diff from last snapshot", json!({}))
        .handler(semantic_diff);

    registry
        .capability::<SetViewportParams, SetViewportResult>(
            "render.set_viewport",
            "Resize logical viewport at runtime for responsive UI/camera tests",
        )
        .example("mobile portrait", json!({ "width": 390, "height": 844 }))
        .permission(permission::ENGINE_CONTROL)
        .handler(set_viewport);

    registry
        .capability::<ProjectParams, ProjectResult>(
            "render.project",
            "Project a 3D/2D world position to screen pixel coordinates and NDC",
        )
        .danger(Danger::ReadOnly)
        .example("origin", json!({ "position": [0.0, 0.0, 0.0] }))
        .handler(project);

    registry
        .capability::<UnprojectParams, UnprojectResult>(
            "render.unproject",
            "Unproject a screen pixel coordinate to a world ray (and optional z_plane hit)",
        )
        .danger(Danger::ReadOnly)
        .example(
            "screen center on z=0",
            json!({ "screen": [640.0, 360.0], "z_plane": 0.0 }),
        )
        .handler(unproject);
}
