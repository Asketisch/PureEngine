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
    let Some(mut ambient) = ctx.world().get_resource_mut::<GlobalAmbientLight>() else {
        return Err(EngineError::unsupported(
            "`render.set_ambient` needs a renderer: run with `--headless` or a window",
        ));
    };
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

use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::{
    asset::Assets,
    camera::{Projection, primitives::MeshAabb},
    ecs::{
        hierarchy::{ChildOf, Children},
        name::Name,
        system::SystemState,
        world::World,
    },
    math::{Mat4, Vec2, Vec3, Vec4},
    mesh::Mesh,
    prelude::{GlobalTransform, Mesh2d, Mesh3d, Sprite, Transform},
    transform::helper::TransformHelper,
    ui::{
        AlignItems, ComputedNode, Display, FlexDirection, JustifyContent, Node, PositionType,
        UiGlobalTransform, Val,
    },
    ui_widgets::Button,
};

use crate::{
    caps::{EntityRef, collision::PureCollider2d, world::agent_entities},
    engine::PureEntityKey,
    entity_id,
};

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct CameraSummary {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub projection: &'static str,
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

struct CameraMatrices {
    entity: Entity,
    key: Option<String>,
    projection_kind: &'static str,
    viewport: [u32; 2],
    translation: Vec3,
    forward: Vec3,
    view_proj: Mat4,
    inv_view_proj: Mat4,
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

fn global_transform_matrix(world: &mut World, entity: Entity) -> Mat4 {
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

fn resolve_camera(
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
        (kind, copy.get_clip_from_view())
    } else if let Some(cam) = world.get::<Camera>(cam_entity) {
        ("custom", cam.clip_from_view())
    } else {
        ("custom", Mat4::IDENTITY)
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

fn project_point(cam: &CameraMatrices, world_pos: Vec3) -> (Vec2, Vec3, bool) {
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

fn project_box(
    cam: &CameraMatrices,
    mat: Mat4,
    center_local: Vec3,
    half: Vec3,
) -> (Vec2, Vec3, [f32; 4], &'static str, f64) {
    let center_world = mat.transform_point3(center_local);
    let (center_screen, center_ndc, center_behind) = project_point(cam, center_world);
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
    let all_behind = behind_count == 8 || center_behind && behind_count >= 4;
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

fn val_px(val: Val, full: f32) -> f32 {
    match val {
        Val::Px(v) => v,
        Val::Percent(p) => full * p / 100.0,
        Val::Vw(p) => full * p / 100.0,
        Val::Vh(p) => full * p / 100.0,
        _ => 0.0,
    }
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let ax1 = a[0] + a[2];
    let ay1 = a[1] + a[3];
    let bx1 = b[0] + b[2];
    let by1 = b[1] + b[3];
    a[2] > 0.0
        && a[3] > 0.0
        && b[2] > 0.0
        && b[3] > 0.0
        && a[0] < bx1
        && ax1 > b[0]
        && a[1] < by1
        && ay1 > b[1]
}

fn is_ancestor(world: &World, ancestor: Entity, mut candidate: Entity) -> bool {
    let mut guard = 0usize;
    while let Some(parent) = world.get::<ChildOf>(candidate).map(ChildOf::parent) {
        if parent == ancestor {
            return true;
        }
        candidate = parent;
        guard += 1;
        if guard > 128 {
            break;
        }
    }
    false
}

fn estimate_ui_size(
    world: &World,
    e: Entity,
    node: &Node,
    basis_w: f32,
    basis_h: f32,
) -> (f32, f32) {
    let mut w = val_px(node.width, basis_w);
    let mut h = val_px(node.height, basis_h);
    if w <= 0.0
        && let Some(t) = world.get::<bevy::prelude::Text>(e)
    {
        let fs = world
            .get::<bevy::text::TextFont>(e)
            .map(|f| match f.font_size {
                bevy::text::FontSize::Px(px) => px,
                _ => 20.0,
            })
            .unwrap_or(20.0);
        w = (t.0.chars().count().max(1) as f32) * fs * 0.55;
        if h <= 0.0 {
            h = fs * 1.25;
        }
    }
    (w.max(0.0), h.max(0.0))
}

fn computed_ui_rect(world: &World, e: Entity) -> Option<[f32; 4]> {
    let computed = world.get::<ComputedNode>(e)?;
    let ugt = world.get::<UiGlobalTransform>(e)?;
    if computed.size.x > 0.0 && computed.size.y > 0.0 {
        let inv = if computed.inverse_scale_factor > 0.0 {
            computed.inverse_scale_factor
        } else {
            1.0
        };
        let size = computed.size * inv;
        let center = ugt.affine().translation * inv;
        Some([
            round2(center.x - size.x * 0.5),
            round2(center.y - size.y * 0.5),
            round2(size.x),
            round2(size.y),
        ])
    } else {
        None
    }
}

fn fallback_ui_rect(
    world: &World,
    e: Entity,
    vw: f32,
    vh: f32,
    cache: &mut HashMap<Entity, [f32; 4]>,
    depth: usize,
) -> [f32; 4] {
    if let Some(&cached) = cache.get(&e) {
        return cached;
    }
    if depth > 64 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    if let Some(exact) = computed_ui_rect(world, e) {
        cache.insert(e, exact);
        return exact;
    }
    let Some(node) = world.get::<Node>(e) else {
        return [0.0, 0.0, 0.0, 0.0];
    };
    let parent = world
        .get::<ChildOf>(e)
        .map(ChildOf::parent)
        .filter(|&p| world.get::<Node>(p).is_some());

    let rect = if let Some(p) = parent {
        let [px, py, pw, ph] = fallback_ui_rect(world, p, vw, vh, cache, depth + 1);
        let basis_w = if pw > 0.0 { pw } else { vw };
        let basis_h = if ph > 0.0 { ph } else { vh };
        let (w, h) = estimate_ui_size(world, e, node, basis_w, basis_h);
        if node.position_type == PositionType::Absolute {
            let x = px + val_px(node.left, basis_w);
            let y = py + val_px(node.top, basis_h);
            [round2(x), round2(y), round2(w), round2(h)]
        } else if let Some(pnode) = world.get::<Node>(p) {
            let pad_l = val_px(pnode.padding.left, basis_w);
            let pad_t = val_px(pnode.padding.top, basis_h);
            let pad_r = val_px(pnode.padding.right, basis_w);
            let pad_b = val_px(pnode.padding.bottom, basis_h);
            let inner_w = (pw - pad_l - pad_r).max(0.0);
            let inner_h = (ph - pad_t - pad_b).max(0.0);

            let is_col = matches!(
                pnode.flex_direction,
                FlexDirection::Column | FlexDirection::ColumnReverse
            );
            let gap = if pnode.display == Display::Flex {
                if is_col {
                    val_px(pnode.row_gap, basis_h)
                } else {
                    val_px(pnode.column_gap, basis_w)
                }
            } else {
                0.0
            };

            let mut sibling_offset = 0.0f32;
            let mut total_main = 0.0f32;
            let mut flow_count = 0usize;
            if let Some(children) = world.get::<Children>(p) {
                let mut seen_self = false;
                for &child in children.iter() {
                    let Some(cnode) = world.get::<Node>(child) else {
                        continue;
                    };
                    if cnode.position_type == PositionType::Absolute {
                        continue;
                    }
                    let (cw, ch) = estimate_ui_size(world, child, cnode, basis_w, basis_h);
                    let main_sz = if is_col { ch } else { cw };
                    if child == e {
                        seen_self = true;
                        sibling_offset = total_main;
                    }
                    if flow_count > 0 {
                        total_main += gap;
                        if !seen_self {
                            sibling_offset = total_main;
                        }
                    }
                    total_main += main_sz;
                    flow_count += 1;
                }
            }

            let align_offset = |avail: f32, sz: f32, center: bool, end: bool| {
                if center && avail > 0.0 {
                    (avail - sz) * 0.5
                } else if end && avail > 0.0 {
                    avail - sz
                } else {
                    0.0
                }
            };
            let main_center = matches!(pnode.justify_content, JustifyContent::Center);
            let main_end = matches!(
                pnode.justify_content,
                JustifyContent::FlexEnd | JustifyContent::End
            );
            let cross_center = matches!(pnode.align_items, AlignItems::Center);
            let cross_end = matches!(pnode.align_items, AlignItems::FlexEnd | AlignItems::End);

            let (x, y) = if is_col {
                let oy = align_offset(inner_h, total_main, main_center, main_end) + sibling_offset;
                let ox = align_offset(inner_w, w, cross_center, cross_end);
                (
                    px + pad_l + ox + val_px(node.left, basis_w),
                    py + pad_t + oy + val_px(node.top, basis_h),
                )
            } else {
                let ox = align_offset(inner_w, total_main, main_center, main_end) + sibling_offset;
                let oy = align_offset(inner_h, h, cross_center, cross_end);
                (
                    px + pad_l + ox + val_px(node.left, basis_w),
                    py + pad_t + oy + val_px(node.top, basis_h),
                )
            };
            [round2(x), round2(y), round2(w), round2(h)]
        } else {
            [round2(px), round2(py), round2(w), round2(h)]
        }
    } else {
        let x = if node.position_type == PositionType::Absolute {
            val_px(node.left, vw)
        } else {
            0.0
        };
        let y = if node.position_type == PositionType::Absolute {
            val_px(node.top, vh)
        } else {
            0.0
        };
        let (w, h) = estimate_ui_size(world, e, node, vw, vh);
        [round2(x), round2(y), round2(w), round2(h)]
    };
    cache.insert(e, rect);
    rect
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

    let mut entities = Vec::new();
    let mut grid_3x3: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut ui = Vec::new();
    let mut ui_entity_ids = Vec::new();
    let mut ui_rect_cache: HashMap<Entity, [f32; 4]> = HashMap::new();
    let vw = viewport[0] as f32;
    let vh = viewport[1] as f32;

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
            let rect = fallback_ui_rect(world, e, vw, vh, &mut ui_rect_cache, 0);
            let offscreen = rect[0] + rect[2] <= 0.0
                || rect[1] + rect[3] <= 0.0
                || rect[0] >= vw
                || rect[1] >= vh;
            let clipped = !offscreen
                && (rect[0] < 0.0
                    || rect[1] < 0.0
                    || rect[0] + rect[2] > vw
                    || rect[1] + rect[3] > vh);
            ui_entity_ids.push(e);
            ui.push(UiViewportRow {
                entity: entity_id::encode(e),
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
            let size = sprite.custom_size.unwrap_or(Vec2::splat(32.0));
            (Vec3::ZERO, Vec3::new(size.x * 0.5, size.y * 0.5, 0.0))
        } else if let Some(col) = &collider {
            (
                Vec3::new(col.offset[0], col.offset[1], 0.0),
                Vec3::new(col.size[0] * 0.5, col.size[1] * 0.5, 0.0),
            )
        } else if let Some(mesh3d) = world.get::<Mesh3d>(e) {
            world
                .get_resource::<Assets<Mesh>>()
                .and_then(|assets| assets.get(&mesh3d.0))
                .and_then(MeshAabb::get_aabb)
                .map(|aabb| (Vec3::from(aabb.center), Vec3::from(aabb.half_extents)))
                .unwrap_or((Vec3::ZERO, Vec3::splat(0.5)))
        } else if has_mesh2d {
            (Vec3::ZERO, Vec3::new(16.0, 16.0, 0.0))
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

    let mut ui_issues = Vec::new();
    let mut reported_pairs = HashSet::new();
    for (i, row) in ui.iter().enumerate() {
        if row.offscreen {
            ui_issues.push(UiIssue {
                kind: "out_of_bounds",
                entities: vec![row.entity.clone()],
                detail: format!(
                    "UI rect {:?} is completely outside viewport {}x{}",
                    row.rect, viewport[0], viewport[1]
                ),
            });
        } else if row.clipped {
            ui_issues.push(UiIssue {
                kind: "clipped",
                entities: vec![row.entity.clone()],
                detail: format!(
                    "UI rect {:?} extends past viewport {}x{}",
                    row.rect, viewport[0], viewport[1]
                ),
            });
        }
        for (j, other) in ui.iter().enumerate().skip(i + 1) {
            let ea = ui_entity_ids[i];
            let eb = ui_entity_ids[j];
            if is_ancestor(world, ea, eb) || is_ancestor(world, eb, ea) {
                continue;
            }
            if rects_overlap(row.rect, other.rect) && reported_pairs.insert((i, j)) {
                ui_issues.push(UiIssue {
                    kind: "overlap",
                    entities: vec![row.entity.clone(), other.entity.clone()],
                    detail: format!("UI rects {:?} and {:?} overlap", row.rect, other.rect),
                });
            }
        }
    }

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
        .description("With no ambient light, surfaces facing away from every light are black. 3D scenes usually want a brightness of a few hundred.")
        .example("soft daylight", json!({ "color": "#ffffff", "brightness": 300.0 }))
        .permission(permission::ENGINE_CONTROL)
        .requires("render")
        .handler(set_ambient);

    registry
        .capability::<ViewportSummaryParams, ViewportSummary>(
            "render.viewport_summary",
            "CPU semantic viewport snapshot: screen rects, visibility, 3x3 grid, and UI overlap checks",
        )
        .description("Works in all modes including `no_render`. Gives low-token spatial awareness of camera framing and UI layout issues.")
        .danger(Danger::ReadOnly)
        .example("full viewport snapshot", json!({}))
        .handler(viewport_summary);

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
