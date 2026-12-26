//! `interact.*` — Playwright-grade semantic locators, pure-CPU hit testing, and strict actionability interactions (ADR-0013).
//!
//! Works identically across `no_render`, `headless`, and `windowed` modes with zero GPU dependencies:
//! - `interact.locate`: find UI and world entities by semantic role, key, text/substring, tag, visibility, or index.
//! - `interact.hit_test`: pure-CPU Z-ordered UI + 2D/3D raycast picking at any screen pixel coordinate.
//! - `interact.click`: strict actionability-checked click (visible, in viewport, enabled, unoccluded; `force: true` escape hatch)
//!   dispatching both pointer input and UI `Activate`.
//! - `interact.hover` / `interact.drag`: semantic or screen-coordinate pointer hover and multi-frame drag.

#![deny(unsafe_code)]

use bevy::{
    ecs::{
        entity::Entity,
        hierarchy::{ChildOf, Children},
        name::Name,
        world::World,
    },
    math::{Vec2, Vec3, Vec4},
    prelude::{Mesh2d, Mesh3d, Sprite, Visibility},
    ui::{Node, prelude::Text},
    ui_widgets::{Activate, Button},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::{
        EntityRef, Result,
        collision::PureCollider2d,
        input::{ScheduledAction, ScheduledInput, apply_mouse_button_now, apply_mouse_move_now},
        render::{global_transform_matrix, mesh_local_bounds, project_box, resolve_camera},
        spatial::{ray_aabb_3d, ray_capsule_3d},
        world::agent_entities,
    },
    ctx::EngineCtx,
    engine::PureEntityKey,
    entity_id,
    gameplay::PureCollider3d,
    headless::{
        PureSemantic,
        semantic::find_ui_occluder,
        ui_layout_cpu::{ComputedUiBox, SolvedUiLayout, point_in_ui_box, solve_ui_layout},
    },
    project::permission,
};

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

fn default_button() -> String {
    "Left".to_string()
}

fn default_drag_frames() -> u32 {
    10
}

/// Reusable semantic locator for UI and world entities (analogous to Playwright locators).
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocatorParams {
    /// Direct entity id (`"4v0"` or bare index `4`).
    #[serde(default)]
    pub entity: Option<EntityRef>,
    /// Exact `PureEntityKey` match (e.g. `"btn:start"`, `"player:hero"`).
    #[serde(default)]
    pub key: Option<String>,
    /// Semantic role (e.g. `"button"`, `"label"`, `"panel"`, `"progress_bar"`, `"player"`, `"enemy"`).
    #[serde(default)]
    pub role: Option<String>,
    /// Exact text or accessible label match.
    #[serde(default)]
    pub text: Option<String>,
    /// Case-insensitive substring match against UI text, accessible label, name, or key.
    #[serde(default)]
    pub text_contains: Option<String>,
    /// Tag in `PureSemantic.tags`.
    #[serde(default)]
    pub tag: Option<String>,
    /// Filter by effective visibility (`true` = visible only, `false` = hidden only).
    #[serde(default)]
    pub visible: Option<bool>,
    /// 0-based index when multiple elements match.
    #[serde(default)]
    pub nth: Option<usize>,
}

impl LocatorParams {
    pub fn is_empty(&self) -> bool {
        self.entity.is_none()
            && self.key.is_none()
            && self.role.is_none()
            && self.text.is_none()
            && self.text_contains.is_none()
            && self.tag.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LocatedEntity {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub domain: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub visible: bool,
    pub in_viewport: bool,
    pub disabled: bool,
    pub actionable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_point: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_pos: Option<[f32; 3]>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocateParams {
    #[serde(default)]
    pub entity: Option<EntityRef>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub text_contains: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default)]
    pub nth: Option<usize>,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

impl LocateParams {
    fn to_locator(&self) -> LocatorParams {
        LocatorParams {
            entity: self.entity.clone(),
            key: self.key.clone(),
            role: self.role.clone(),
            text: self.text.clone(),
            text_contains: self.text_contains.clone(),
            tag: self.tag.clone(),
            visible: self.visible,
            nth: self.nth,
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LocateResult {
    pub count: usize,
    pub matches: Vec<LocatedEntity>,
}

fn entity_label_id(world: &World, e: Entity) -> String {
    world
        .get::<PureEntityKey>(e)
        .map(|k| k.0.clone())
        .or_else(|| world.get::<Name>(e).map(|n| n.as_str().to_string()))
        .unwrap_or_else(|| entity_id::encode(e))
}

fn is_disabled_chain(world: &World, mut e: Entity) -> bool {
    for _ in 0..64 {
        if world.get::<PureSemantic>(e).is_some_and(|s| s.disabled) {
            return true;
        }
        let Some(p) = world.get::<ChildOf>(e).map(ChildOf::parent) else {
            break;
        };
        e = p;
    }
    false
}

fn extract_ui_text(world: &World, e: Entity) -> Option<String> {
    if let Some(t) = world.get::<Text>(e) {
        return Some(t.0.clone());
    }
    if world.get::<Button>(e).is_some()
        && let Some(children) = world.get::<Children>(e)
    {
        for &c in children.iter() {
            if let Some(t) = world.get::<Text>(c) {
                return Some(t.0.clone());
            }
        }
    }
    None
}

fn infer_role(world: &World, e: Entity) -> (String, &'static str) {
    let is_ui = world.get::<Node>(e).is_some();
    if let Some(sem) = world.get::<PureSemantic>(e)
        && !sem.role.trim().is_empty()
    {
        return (sem.role.clone(), if is_ui { "ui" } else { "world" });
    }
    if is_ui {
        if world.get::<Button>(e).is_some() {
            return ("button".to_string(), "ui");
        }
        if world.get::<Text>(e).is_some() {
            return ("label".to_string(), "ui");
        }
        if let Some(children) = world.get::<Children>(e)
            && children.len() == 1
        {
            let c = children[0];
            if let Some(cn) = world.get::<Node>(c)
                && matches!(cn.width, bevy::ui::Val::Percent(_))
                && world.get::<Text>(c).is_none()
            {
                return ("progress_bar".to_string(), "ui");
            }
        }
        return ("panel".to_string(), "ui");
    }
    if let Some(k) = world.get::<PureEntityKey>(e)
        && let Some((prefix, _)) = k.0.split_once(':')
        && !prefix.is_empty()
    {
        return (prefix.to_string(), "world");
    }
    let kind = if world.get::<Sprite>(e).is_some() {
        "sprite"
    } else if world.get::<Mesh3d>(e).is_some() {
        "mesh3d"
    } else if world.get::<Mesh2d>(e).is_some() {
        "mesh2d"
    } else if world.get::<PureCollider2d>(e).is_some() {
        "collider2d"
    } else if world.get::<PureCollider3d>(e).is_some() {
        "collider3d"
    } else {
        "entity"
    };
    (kind.to_string(), "world")
}

pub(crate) type ActionabilityResult =
    std::result::Result<[f32; 2], (String, Option<String>, Option<[f32; 2]>)>;

/// Evaluate strict UI actionability for a UI entity (shared by `ui.click` and `interact.click`).
pub(crate) fn check_ui_actionability(
    world: &World,
    layout: &SolvedUiLayout,
    entity: Entity,
) -> ActionabilityResult {
    let Some(bx) = layout.by_entity.get(&entity) else {
        return Err(("not_laid_out".to_string(), None, None));
    };
    if !bx.effective_visible {
        return Err(("hidden".to_string(), None, None));
    }
    if bx.rect[2] <= 0.0 || bx.rect[3] <= 0.0 || bx.offscreen {
        return Err(("offscreen".to_string(), None, None));
    }
    let cx = round2(bx.rect[0] + bx.rect[2] * 0.5);
    let cy = round2(bx.rect[1] + bx.rect[3] * 0.5);
    if cx < 0.0 || cy < 0.0 || cx > layout.viewport[0] as f32 || cy > layout.viewport[1] as f32 {
        return Err(("offscreen".to_string(), None, Some([cx, cy])));
    }
    if let Some(clip) = bx.clip_rect
        && (cx < clip[0] || cx > clip[0] + clip[2] || cy < clip[1] || cy > clip[1] + clip[3])
    {
        return Err(("clipped_by_ancestor".to_string(), None, Some([cx, cy])));
    }
    if is_disabled_chain(world, entity) {
        return Err(("disabled".to_string(), None, Some([cx, cy])));
    }
    if let Some(occ) = find_ui_occluder(world, layout, entity, cx, cy) {
        return Err((
            "occluded".to_string(),
            Some(entity_label_id(world, occ)),
            Some([cx, cy]),
        ));
    }
    Ok([cx, cy])
}

/// Check if any opaque visible UI overlay covers `(x, y)` (blocking clicks into the 2D/3D world).
fn find_world_ui_blocker(world: &World, layout: &SolvedUiLayout, x: f32, y: f32) -> Option<Entity> {
    for &cand in layout.draw_order.iter().rev() {
        let Some(cbox) = layout.by_entity.get(&cand) else {
            continue;
        };
        if !cbox.effective_visible {
            continue;
        }
        let blocks = cbox.opaque_background
            || world.get::<Button>(cand).is_some()
            || world.get::<PureSemantic>(cand).is_some_and(|s| {
                matches!(s.role.as_str(), "modal" | "dialog" | "button" | "overlay")
                    || s.tags.iter().any(|t| t == "modal" || t == "blocker")
            });
        if blocks && point_in_ui_box(cbox, x, y) {
            return Some(cand);
        }
    }
    None
}

/// Resolve all entities matching `locator` with full actionability diagnostics.
pub(crate) fn resolve_locator(
    ctx: &mut EngineCtx,
    locator: &LocatorParams,
    camera_ref: Option<&EntityRef>,
) -> Result<Vec<(Entity, LocatedEntity)>> {
    let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
    let world = ctx.world();
    let layout = solve_ui_layout(world, viewport);
    let cam = resolve_camera(world, viewport, camera_ref).ok();

    let candidates: Vec<Entity> = if let Some(eref) = &locator.entity {
        vec![eref.resolve(world)?]
    } else {
        agent_entities(world)
    };

    let want_role = locator.role.as_deref().map(str::to_ascii_lowercase);
    let want_contains = locator
        .text_contains
        .as_deref()
        .map(str::to_ascii_lowercase);

    let mut out = Vec::new();
    for e in candidates {
        let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
        let name = world.get::<Name>(e).map(|n| n.as_str().to_string());
        let sem = world.get::<PureSemantic>(e);
        let label = sem
            .and_then(|s| (!s.label.trim().is_empty()).then(|| s.label.clone()))
            .or_else(|| name.clone());
        let text = extract_ui_text(world, e);
        let (role, domain) = infer_role(world, e);

        if let Some(want_key) = &locator.key
            && key.as_deref() != Some(want_key.as_str())
        {
            continue;
        }
        if let Some(wr) = &want_role
            && role.to_ascii_lowercase() != *wr
        {
            continue;
        }
        if let Some(want_text) = &locator.text {
            let exact = text.as_deref() == Some(want_text.as_str())
                || label.as_deref() == Some(want_text.as_str());
            if !exact {
                continue;
            }
        }
        if let Some(sub) = &want_contains {
            let matches_any = text
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(sub))
                || label
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(sub))
                || key
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(sub));
            if !matches_any {
                continue;
            }
        }
        if let Some(tag) = &locator.tag {
            let has_tag = sem.is_some_and(|s| s.tags.iter().any(|t| t == tag));
            if !has_tag {
                continue;
            }
        }

        let disabled = is_disabled_chain(world, e);
        let row = if domain == "ui" {
            let bx: Option<&ComputedUiBox> = layout.by_entity.get(&e);
            let visible = bx.is_some_and(|b| b.effective_visible);
            let in_viewport = bx.is_some_and(|b| b.effective_visible && !b.offscreen);
            let rect = bx.map(|b| b.rect);
            let center = bx.map(|b| {
                [
                    round2(b.rect[0] + b.rect[2] * 0.5),
                    round2(b.rect[1] + b.rect[3] * 0.5),
                ]
            });
            let (actionable, reason, occluded_by) = match check_ui_actionability(world, &layout, e)
            {
                Ok(_) => (true, None, None),
                Err((r, occ, _)) => (false, Some(r), occ),
            };
            LocatedEntity {
                entity: entity_id::encode(e),
                key,
                domain: "ui".to_string(),
                role,
                label,
                text,
                visible,
                in_viewport,
                disabled,
                actionable,
                reason,
                occluded_by,
                rect,
                screen_point: center,
                world_pos: None,
            }
        } else {
            let visible = world
                .get::<Visibility>(e)
                .is_none_or(|v| *v != Visibility::Hidden);
            let mat = global_transform_matrix(world, e);
            let wp = mat.transform_point3(Vec3::ZERO);
            let (in_viewport, rect, screen_point, occluded_by, reason) = if let Some(cam) = &cam {
                let (center_local, half) = world_entity_local_bounds(world, e);
                let (sp, _ndc, r, vis, _cov) = project_box(cam, mat, center_local, half);
                let on_screen = visible && matches!(vis, "in_view" | "partial");
                let pt = [round2(sp.x), round2(sp.y)];
                let ui_blocker = if on_screen {
                    find_world_ui_blocker(world, &layout, pt[0], pt[1])
                        .map(|occ| entity_label_id(world, occ))
                } else {
                    None
                };
                let reason = if !visible {
                    Some("hidden".to_string())
                } else if !on_screen {
                    Some(vis.to_string())
                } else if disabled {
                    Some("disabled".to_string())
                } else if ui_blocker.is_some() {
                    Some("occluded_by_ui".to_string())
                } else {
                    None
                };
                (on_screen, Some(r), Some(pt), ui_blocker, reason)
            } else {
                let reason = if !visible {
                    Some("hidden".to_string())
                } else if disabled {
                    Some("disabled".to_string())
                } else {
                    Some("no_camera".to_string())
                };
                (false, None, None, None, reason)
            };
            LocatedEntity {
                entity: entity_id::encode(e),
                key,
                domain: "world".to_string(),
                role,
                label,
                text,
                visible,
                in_viewport,
                disabled,
                actionable: reason.is_none(),
                reason,
                occluded_by,
                rect,
                screen_point,
                world_pos: Some([round3(wp.x), round3(wp.y), round3(wp.z)]),
            }
        };

        if let Some(want_vis) = locator.visible
            && row.visible != want_vis
        {
            continue;
        }
        out.push((e, row));
    }

    if let Some(idx) = locator.nth {
        out = out.into_iter().nth(idx).into_iter().collect();
    }
    Ok(out)
}

fn world_entity_local_bounds(world: &World, e: Entity) -> (Vec3, Vec3) {
    if let Some(sprite) = world.get::<Sprite>(e) {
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
    } else if let Some(col) = world.get::<PureCollider2d>(e) {
        (
            Vec3::new(col.offset[0], col.offset[1], 0.0),
            Vec3::new(col.size[0] * 0.5, col.size[1] * 0.5, 0.0),
        )
    } else if let Some(col3) = world.get::<PureCollider3d>(e) {
        let half = match col3.shape.as_str() {
            "capsule" => Vec3::new(
                col3.radius,
                (col3.height * 0.5).max(col3.radius),
                col3.radius,
            ),
            "sphere" => Vec3::splat(col3.radius),
            _ => Vec3::from_array(col3.size) * 0.5,
        };
        (Vec3::from_array(col3.offset), half)
    } else if let Some(mesh3d) = world.get::<Mesh3d>(e) {
        mesh_local_bounds(world, &mesh3d.0).unwrap_or((Vec3::ZERO, Vec3::splat(0.5)))
    } else if let Some(mesh2d) = world.get::<Mesh2d>(e) {
        mesh_local_bounds(world, &mesh2d.0).unwrap_or((Vec3::ZERO, Vec3::new(16.0, 16.0, 0.0)))
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    }
}

fn locate(ctx: &mut EngineCtx, params: LocateParams) -> Result<LocateResult> {
    let loc = params.to_locator();
    let matches: Vec<LocatedEntity> = resolve_locator(ctx, &loc, params.camera.as_ref())?
        .into_iter()
        .map(|(_, row)| row)
        .collect();
    let count = matches.len();
    Ok(LocateResult { count, matches })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HitTestParams {
    /// Logical screen pixel coordinates `[x, y]` (top-left origin).
    pub screen: [f32; 2],
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HitEntry {
    pub kind: String,
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub is_button: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HitTestResult {
    pub screen: [f32; 2],
    /// `"ui"`, `"world_2d"`, `"world_3d"`, or `"none"`.
    pub hit_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit: Option<HitEntry>,
    pub stack: Vec<HitEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_point: Option<[f32; 3]>,
}

fn compute_hit_test(
    ctx: &mut EngineCtx,
    screen: [f32; 2],
    camera_ref: Option<&EntityRef>,
) -> Result<(HitTestResult, Option<Entity>)> {
    if screen.iter().any(|v| !v.is_finite()) {
        return Err(EngineError::param_error(
            "screen",
            "coordinates must be finite",
            None,
        ));
    }
    let viewport = [ctx.session().width.max(1), ctx.session().height.max(1)];
    let world = ctx.world();
    let layout = solve_ui_layout(world, viewport);

    let mut stack: Vec<(Entity, HitEntry)> = Vec::new();

    // 1. UI reverse Z-order picking.
    for &e in layout.draw_order.iter().rev() {
        let Some(bx) = layout.by_entity.get(&e) else {
            continue;
        };
        if !point_in_ui_box(bx, screen[0], screen[1]) {
            continue;
        }
        let is_button = world.get::<Button>(e).is_some();
        let has_text = world.get::<Text>(e).is_some();
        let is_sem_interactive = world
            .get::<PureSemantic>(e)
            .is_some_and(|s| matches!(s.role.as_str(), "button" | "modal" | "dialog" | "overlay"));
        if !bx.opaque_background && !is_button && !has_text && !is_sem_interactive {
            continue;
        }
        let (role, _) = infer_role(world, e);
        stack.push((
            e,
            HitEntry {
                kind: "ui".to_string(),
                entity: entity_id::encode(e),
                key: world.get::<PureEntityKey>(e).map(|k| k.0.clone()),
                role,
                text: extract_ui_text(world, e),
                is_button,
                distance: None,
            },
        ));
    }

    // 2. World picking (2D orthographic or 3D perspective raycast).
    let mut world_point: Option<[f32; 3]> = None;
    if let Ok(cam) = resolve_camera(world, viewport, camera_ref) {
        let vw = viewport[0] as f32;
        let vh = viewport[1] as f32;
        let ndc_x = screen[0] / vw * 2.0 - 1.0;
        let ndc_y = 1.0 - screen[1] / vh * 2.0;
        let near4 = cam.inv_view_proj * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
        let mid4 = cam.inv_view_proj * Vec4::new(ndc_x, ndc_y, 0.5, 1.0);
        if near4.w.abs() > 1e-6 && mid4.w.abs() > 1e-6 {
            let origin = near4.truncate() / near4.w;
            let mid = mid4.truncate() / mid4.w;
            let dir = (mid - origin).normalize_or_zero();

            if cam.projection_kind == "orthographic" {
                let wx = origin.x;
                let wy = origin.y;
                world_point = Some([round3(wx), round3(wy), 0.0]);
                let mut hits_2d: Vec<(f32, Entity, HitEntry)> = Vec::new();
                for e in agent_entities(world) {
                    if e == cam.entity || world.get::<Node>(e).is_some() {
                        continue;
                    }
                    if world
                        .get::<Visibility>(e)
                        .is_some_and(|v| *v == Visibility::Hidden)
                    {
                        continue;
                    }
                    if world.get::<Sprite>(e).is_none()
                        && world.get::<Mesh2d>(e).is_none()
                        && world.get::<PureCollider2d>(e).is_none()
                    {
                        continue;
                    }
                    let mat = global_transform_matrix(world, e);
                    let (center_local, half) = world_entity_local_bounds(world, e);
                    let wcenter = mat.transform_point3(center_local);
                    let scale = mat.to_scale_rotation_translation().0.abs();
                    let hx = half.x * scale.x;
                    let hy = half.y * scale.y;
                    if wx >= wcenter.x - hx
                        && wx <= wcenter.x + hx
                        && wy >= wcenter.y - hy
                        && wy <= wcenter.y + hy
                    {
                        let (role, _) = infer_role(world, e);
                        hits_2d.push((
                            wcenter.z,
                            e,
                            HitEntry {
                                kind: "world_2d".to_string(),
                                entity: entity_id::encode(e),
                                key: world.get::<PureEntityKey>(e).map(|k| k.0.clone()),
                                role,
                                text: world.get::<Name>(e).map(|n| n.as_str().to_string()),
                                is_button: false,
                                distance: Some(round3((cam.translation.z - wcenter.z).abs())),
                            },
                        ));
                    }
                }
                hits_2d.sort_by(|a, b| b.0.total_cmp(&a.0));
                for (_, e, entry) in hits_2d {
                    stack.push((e, entry));
                }
            } else if dir.length_squared() > 1e-6 {
                let mut hits_3d: Vec<(f32, Vec3, Entity, HitEntry)> = Vec::new();
                for e in agent_entities(world) {
                    if e == cam.entity || world.get::<Node>(e).is_some() {
                        continue;
                    }
                    if world
                        .get::<Visibility>(e)
                        .is_some_and(|v| *v == Visibility::Hidden)
                    {
                        continue;
                    }
                    if world.get::<PureCollider3d>(e).is_none() && world.get::<Mesh3d>(e).is_none()
                    {
                        continue;
                    }
                    let mat = global_transform_matrix(world, e);
                    let pos = mat.transform_point3(Vec3::ZERO);
                    let hit_t = if let Some(col) = world.get::<PureCollider3d>(e) {
                        let cpos = pos + Vec3::from_array(col.offset);
                        match col.shape.as_str() {
                            "capsule" => ray_capsule_3d(
                                origin,
                                dir,
                                cpos,
                                col.radius.max(0.01),
                                col.height.max(0.01),
                                10_000.0,
                            )
                            .map(|(t, _)| t),
                            _ => {
                                let half = Vec3::from_array(col.size) * 0.5;
                                ray_aabb_3d(origin, dir, cpos - half, cpos + half, 10_000.0)
                                    .map(|(t, _)| t)
                            }
                        }
                    } else {
                        let (cl, half) = world_entity_local_bounds(world, e);
                        let mut mn = Vec3::splat(f32::INFINITY);
                        let mut mx = Vec3::splat(f32::NEG_INFINITY);
                        for sx in [-1.0, 1.0] {
                            for sy in [-1.0, 1.0] {
                                for sz in [-1.0, 1.0] {
                                    let p = mat.transform_point3(
                                        cl + Vec3::new(sx * half.x, sy * half.y, sz * half.z),
                                    );
                                    mn = mn.min(p);
                                    mx = mx.max(p);
                                }
                            }
                        }
                        ray_aabb_3d(origin, dir, mn, mx, 10_000.0).map(|(t, _)| t)
                    };
                    if let Some(t) = hit_t {
                        let (role, _) = infer_role(world, e);
                        let pt = origin + dir * t;
                        hits_3d.push((
                            t,
                            pt,
                            e,
                            HitEntry {
                                kind: "world_3d".to_string(),
                                entity: entity_id::encode(e),
                                key: world.get::<PureEntityKey>(e).map(|k| k.0.clone()),
                                role,
                                text: world.get::<Name>(e).map(|n| n.as_str().to_string()),
                                is_button: false,
                                distance: Some(round3(t)),
                            },
                        ));
                    }
                }
                hits_3d.sort_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((_, pt, _, _)) = hits_3d.first() {
                    world_point = Some([round3(pt.x), round3(pt.y), round3(pt.z)]);
                }
                for (_, _, e, entry) in hits_3d {
                    stack.push((e, entry));
                }
            }
        }
    }

    let top_entity = stack.first().map(|(e, _)| *e);
    let entries: Vec<HitEntry> = stack.into_iter().map(|(_, h)| h).collect();
    let hit = entries.first().cloned();
    let hit_kind = hit
        .as_ref()
        .map(|h| h.kind.clone())
        .unwrap_or_else(|| "none".to_string());
    Ok((
        HitTestResult {
            screen: [round2(screen[0]), round2(screen[1])],
            hit_kind,
            hit,
            stack: entries,
            world_point,
        },
        top_entity,
    ))
}

fn hit_test(ctx: &mut EngineCtx, params: HitTestParams) -> Result<HitTestResult> {
    let (res, _) = compute_hit_test(ctx, params.screen, params.camera.as_ref())?;
    Ok(res)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractClickParams {
    /// Structured locator (or supply flat fields `entity`/`key`/`role`/`text`/`text_contains`/`tag` directly).
    #[serde(default)]
    pub locator: Option<LocatorParams>,
    /// Logical screen pixel coordinates `[x, y]` for direct screen-space click + hit-test.
    #[serde(default)]
    pub screen: Option<[f32; 2]>,
    #[serde(default)]
    pub entity: Option<EntityRef>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub text_contains: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default)]
    pub nth: Option<usize>,
    /// Mouse button (`"Left"` default, `"Right"`, `"Middle"`).
    #[serde(default = "default_button")]
    pub button: String,
    /// Bypass strict visibility/viewport/enabled/occlusion checks (default `false`).
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

impl InteractClickParams {
    fn merged_locator(&self) -> Option<LocatorParams> {
        let mut loc = self.locator.clone().unwrap_or_default();
        if self.entity.is_some() {
            loc.entity = self.entity.clone();
        }
        if self.key.is_some() {
            loc.key = self.key.clone();
        }
        if self.role.is_some() {
            loc.role = self.role.clone();
        }
        if self.text.is_some() {
            loc.text = self.text.clone();
        }
        if self.text_contains.is_some() {
            loc.text_contains = self.text_contains.clone();
        }
        if self.tag.is_some() {
            loc.tag = self.tag.clone();
        }
        if self.visible.is_some() {
            loc.visible = self.visible;
        }
        if self.nth.is_some() {
            loc.nth = self.nth;
        }
        (!loc.is_empty()).then_some(loc)
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct InteractClickResult {
    pub ok: bool,
    pub hit_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub screen: [f32; 2],
    pub button: String,
    pub triggered_ui_click: bool,
    pub forced: bool,
}

fn find_button_ancestor(world: &World, mut e: Entity) -> Option<Entity> {
    for _ in 0..8 {
        if world.get::<Button>(e).is_some() {
            return Some(e);
        }
        let Some(p) = world.get::<ChildOf>(e).map(ChildOf::parent) else {
            break;
        };
        e = p;
    }
    None
}

fn inject_pointer_click(ctx: &mut EngineCtx, screen: [f32; 2], button: &str) -> Result<()> {
    let x = f64::from(screen[0]);
    let y = f64::from(screen[1]);
    if ctx.session().in_phase4_update {
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::MouseMove { x, y, delta: None },
        });
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::MouseButton {
                button: button.to_string(),
                down: true,
            },
        });
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 1,
            action: ScheduledAction::MouseButton {
                button: button.to_string(),
                down: false,
            },
        });
    } else {
        apply_mouse_move_now(ctx, x, y, None)?;
        apply_mouse_button_now(ctx, button, true)?;
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 1,
            action: ScheduledAction::MouseButton {
                button: button.to_string(),
                down: false,
            },
        });
    }
    Ok(())
}

pub(crate) fn resolve_unique_located(
    ctx: &mut EngineCtx,
    locator: &LocatorParams,
    camera_ref: Option<&EntityRef>,
) -> Result<(Entity, LocatedEntity)> {
    let matches = resolve_locator(ctx, locator, camera_ref)?;
    match matches.len() {
        0 => Err(EngineError::not_found("locator target", format!("{locator:?}"))
            .with_hint("call `render.semantic_snapshot` or `interact.locate` to inspect available roles, keys, and texts")),
        1 => Ok(matches.into_iter().next().expect("one")),
        n => {
            let preview: Vec<Value> = matches
                .iter()
                .take(8)
                .map(|(_, m)| json!({ "entity": m.entity, "key": m.key, "role": m.role, "text": m.text }))
                .collect();
            Err(EngineError::invalid_state(format!(
                "strict locator matched {n} elements; narrow the locator or pass `nth`"
            ))
            .with_details(json!({ "matches": preview }))
            .with_hint("add `key`, `role`, `text`, `visible: true`, or `nth: 0`"))
        }
    }
}

fn click(ctx: &mut EngineCtx, params: InteractClickParams) -> Result<InteractClickResult> {
    let loc = params.merged_locator();
    if loc.is_none() && params.screen.is_none() {
        return Err(EngineError::invalid_params(
            "provide either a locator (`entity`/`key`/`role`/`text`/`locator`) or `screen: [x, y]`",
        ));
    }

    if let Some(locator) = loc {
        let (target, located) = resolve_unique_located(ctx, &locator, params.camera.as_ref())?;
        if !params.force && !located.actionable {
            let reason = located
                .reason
                .clone()
                .unwrap_or_else(|| "not_actionable".to_string());
            let mut details = serde_json::Map::new();
            details.insert("reason".to_string(), json!(reason));
            details.insert("entity".to_string(), json!(located.entity));
            if let Some(occ) = &located.occluded_by {
                details.insert("occluded_by".to_string(), json!(occ));
            }
            if let Some(pt) = located.screen_point {
                details.insert("screen".to_string(), json!(pt));
            }
            return Err(EngineError::invalid_state(format!(
                "element `{}` ({}) is not actionable: {reason}",
                located.key.as_deref().unwrap_or(&located.entity),
                located.role
            ))
            .with_details(Value::Object(details))
            .with_hint(
                "wait until visible/unoccluded, dismiss blocking panels, or pass `force: true`",
            ));
        }
        let screen = located.screen_point.unwrap_or([0.0, 0.0]);
        inject_pointer_click(ctx, screen, &params.button)?;
        let mut triggered_ui_click = false;
        if let Some(btn_entity) = find_button_ancestor(ctx.world(), target) {
            ctx.world().flush();
            ctx.world().trigger(Activate { entity: btn_entity });
            triggered_ui_click = true;
        }
        return Ok(InteractClickResult {
            ok: true,
            hit_kind: located.domain,
            entity: Some(located.entity),
            key: located.key,
            role: Some(located.role),
            text: located.text,
            screen,
            button: params.button,
            triggered_ui_click,
            forced: params.force,
        });
    }

    // Screen-coordinate click with CPU hit-testing.
    let screen = params.screen.expect("screen checked above");
    let (ht, top_entity) = compute_hit_test(ctx, screen, params.camera.as_ref())?;
    let mut triggered_ui_click = false;
    if let Some(ent) = top_entity
        && ht.hit_kind == "ui"
        && let Some(btn_entity) = find_button_ancestor(ctx.world(), ent)
    {
        if !params.force && is_disabled_chain(ctx.world(), btn_entity) {
            return Err(
                EngineError::invalid_state(format!("UI button at {screen:?} is disabled"))
                    .with_details(json!({
                        "reason": "disabled",
                        "entity": entity_id::encode(btn_entity),
                    })),
            );
        }
        inject_pointer_click(ctx, screen, &params.button)?;
        ctx.world().flush();
        ctx.world().trigger(Activate { entity: btn_entity });
        triggered_ui_click = true;
    } else {
        inject_pointer_click(ctx, screen, &params.button)?;
    }

    Ok(InteractClickResult {
        ok: true,
        hit_kind: ht.hit_kind,
        entity: ht.hit.as_ref().map(|h| h.entity.clone()),
        key: ht.hit.as_ref().and_then(|h| h.key.clone()),
        role: ht.hit.as_ref().map(|h| h.role.clone()),
        text: ht.hit.as_ref().and_then(|h| h.text.clone()),
        screen: ht.screen,
        button: params.button,
        triggered_ui_click,
        forced: params.force,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HoverParams {
    #[serde(default)]
    pub locator: Option<LocatorParams>,
    #[serde(default)]
    pub screen: Option<[f32; 2]>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HoverResult {
    pub ok: bool,
    pub screen: [f32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit: Option<HitEntry>,
}

fn hover(ctx: &mut EngineCtx, params: HoverParams) -> Result<HoverResult> {
    let screen = if let Some(loc) = &params.locator {
        let (_, located) = resolve_unique_located(ctx, loc, params.camera.as_ref())?;
        if !params.force && !located.actionable {
            return Err(EngineError::invalid_state(format!(
                "element `{}` is not hoverable: {}",
                located.key.as_deref().unwrap_or(&located.entity),
                located.reason.as_deref().unwrap_or("not_actionable")
            ))
            .with_details(json!({ "reason": located.reason })));
        }
        located.screen_point.unwrap_or([0.0, 0.0])
    } else if let Some(s) = params.screen {
        s
    } else {
        return Err(EngineError::invalid_params(
            "provide either `locator` or `screen`",
        ));
    };
    let (ht, _) = compute_hit_test(ctx, screen, params.camera.as_ref())?;
    if ctx.session().in_phase4_update {
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::MouseMove {
                x: f64::from(screen[0]),
                y: f64::from(screen[1]),
                delta: None,
            },
        });
    } else {
        apply_mouse_move_now(ctx, f64::from(screen[0]), f64::from(screen[1]), None)?;
    }
    Ok(HoverResult {
        ok: true,
        screen: ht.screen,
        hit: ht.hit,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DragParams {
    #[serde(default)]
    pub from: Option<[f32; 2]>,
    #[serde(default)]
    pub from_locator: Option<LocatorParams>,
    #[serde(default)]
    pub to: Option<[f32; 2]>,
    #[serde(default)]
    pub to_locator: Option<LocatorParams>,
    /// Number of simulation steps over which pointer movement interpolates (`1..=120`, default 10).
    #[serde(default = "default_drag_frames")]
    pub frames: u32,
    #[serde(default = "default_button")]
    pub button: String,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub camera: Option<EntityRef>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DragResult {
    pub ok: bool,
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub frames: u32,
    pub button: String,
}

fn drag(ctx: &mut EngineCtx, params: DragParams) -> Result<DragResult> {
    let from = if let Some(loc) = &params.from_locator {
        let (_, located) = resolve_unique_located(ctx, loc, params.camera.as_ref())?;
        if !params.force && !located.actionable {
            return Err(EngineError::invalid_state(format!(
                "drag source `{}` is not actionable: {}",
                located.key.as_deref().unwrap_or(&located.entity),
                located.reason.as_deref().unwrap_or("not_actionable")
            )));
        }
        located.screen_point.unwrap_or([0.0, 0.0])
    } else if let Some(s) = params.from {
        s
    } else {
        return Err(EngineError::invalid_params(
            "provide either `from` or `from_locator`",
        ));
    };

    let to = if let Some(loc) = &params.to_locator {
        let (_, located) = resolve_unique_located(ctx, loc, params.camera.as_ref())?;
        located.screen_point.unwrap_or([0.0, 0.0])
    } else if let Some(s) = params.to {
        s
    } else {
        return Err(EngineError::invalid_params(
            "provide either `to` or `to_locator`",
        ));
    };

    let frames = params.frames.clamp(1, 120);
    apply_mouse_move_now(ctx, f64::from(from[0]), f64::from(from[1]), None)?;
    apply_mouse_button_now(ctx, &params.button, true)?;
    let mut prev = from;
    for step in 1..=frames {
        let t = step as f32 / frames as f32;
        let nx = from[0] + (to[0] - from[0]) * t;
        let ny = from[1] + (to[1] - from[1]) * t;
        let dx = f64::from(nx - prev[0]);
        let dy = f64::from(ny - prev[1]);
        prev = [nx, ny];
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: step,
            action: ScheduledAction::MouseMove {
                x: f64::from(nx),
                y: f64::from(ny),
                delta: Some([dx, dy]),
            },
        });
    }
    ctx.session().scheduled_inputs.push(ScheduledInput {
        delay_frames: frames,
        action: ScheduledAction::MouseButton {
            button: params.button.clone(),
            down: false,
        },
    });
    Ok(DragResult {
        ok: true,
        from: [round2(from[0]), round2(from[1])],
        to: [round2(to[0]), round2(to[1])],
        frames,
        button: params.button,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<LocateParams, LocateResult>(
            "interact.locate",
            "Locate UI/world entities by role, key, text, tag, or visibility",
        )
        .description("Playwright-style semantic locator working in all modes including `no_render`. Reports visibility, viewport containment, occlusion, and center screen coordinates.")
        .danger(Danger::ReadOnly)
        .example("locate start button", json!({ "role": "button", "text": "Start" }))
        .example("locate by key", json!({ "key": "player:hero" }))
        .handler(locate);

    registry
        .capability::<HitTestParams, HitTestResult>(
            "interact.hit_test",
            "CPU reverse-Z UI and 2D/3D picking at screen coordinates",
        )
        .description("Returns the topmost visible hit (`ui`, `world_2d`, `world_3d`, or `none`) plus the full occluded stack behind that pixel — zero GPU required.")
        .danger(Danger::ReadOnly)
        .example("center pixel hit test", json!({ "screen": [640.0, 360.0] }))
        .handler(hit_test);

    registry
        .capability::<InteractClickParams, InteractClickResult>(
            "interact.click",
            "Click a locator or screen point with strict actionability checks",
        )
        .description("By default rejects hidden, offscreen, disabled, or occluded targets (pass `force: true` to bypass). Injects pointer input and triggers `Activate` on hit UI buttons.")
        .example("click button by role and text", json!({ "role": "button", "text": "Start" }))
        .example("click screen pixel", json!({ "screen": [640.0, 360.0] }))
        .permission(permission::INPUT_INJECT)
        .handler(click);

    registry
        .capability::<HoverParams, HoverResult>(
            "interact.hover",
            "Move cursor over a located element or screen pixel",
        )
        .example("hover screen point", json!({ "screen": [320.0, 240.0] }))
        .permission(permission::INPUT_INJECT)
        .handler(hover);

    registry
        .capability::<DragParams, DragResult>(
            "interact.drag",
            "Interpolate pointer drag over N frames between points or locators",
        )
        .example(
            "drag across viewport",
            json!({ "from": [200.0, 300.0], "to": [500.0, 300.0], "frames": 10 }),
        )
        .permission(permission::INPUT_INJECT)
        .handler(drag);
}
