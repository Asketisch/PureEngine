//! Game ARIA Semantic Accessibility Tree, Visual Readability CPU Lint, and Action Delta Diff (ADR-0013).
//!
//! Designed as the "eyes" for vision-less (text-only) AI models in zero-GPU headless environments:
//! - Nested UI accessibility tree with roles, visibility, disabled state, Z-order, and occlusion (`occluded_by`).
//! - 2D/3D spatial scene semantic rows with relative bearing, camera distance, and line-of-sight occlusion.
//! - Pure-CPU Visual Readability Lint: WCAG 2.1 text contrast, text overflow, unlit 3D scenes,
//!   2D Z-fighting, degenerate scale, and visible-only UI overlap/clipping.
//! - Compact Playwright-style YAML output (`to_yaml`) and low-token frame-to-frame `SemanticDiff`.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use bevy::{
    camera::ClearColor,
    ecs::{
        entity::Entity,
        hierarchy::{ChildOf, Children},
        name::Name,
        world::World,
    },
    light::{DirectionalLight, GlobalAmbientLight, PointLight, SpotLight},
    math::{Vec2, Vec3},
    prelude::{BackgroundColor, Color, Mesh2d, Mesh3d, Sprite, Transform, Visibility},
    text::TextColor,
    ui::{Node, Val, prelude::Text},
    ui_widgets::Button,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    caps::{
        EntityRef, Result,
        collision::PureCollider2d,
        render::{
            CameraSummary, global_transform_matrix, mesh_local_bounds, project_box, resolve_camera,
        },
        spatial::{ray_aabb_3d, ray_capsule_3d},
        world::agent_entities,
    },
    ctx::EngineCtx,
    engine::PureEntityKey,
    entity_id,
    gameplay::PureCollider3d,
    headless::{
        PureSemantic, SemanticBaselineStore,
        ui_layout_cpu::{ComputedUiBox, SolvedUiLayout, point_in_ui_box, solve_ui_layout},
        virtual_audio::{AudioHistoryEvent, VirtualAudioState},
    },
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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UiSemanticNode {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Inferred or explicit role: `button`, `progress_bar`, `label`, `dialog`, `modal`, `panel`, etc.
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub rect: [f32; 4],
    pub z_order: [i32; 3],
    pub visible: bool,
    pub offscreen: bool,
    pub clipped: bool,
    pub disabled: bool,
    pub interactable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_value: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiSemanticNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorldSemanticRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub kind: String,
    pub visible: bool,
    pub world_pos: [f32; 3],
    pub screen_pos: [f32; 2],
    pub screen_rect: [f32; 4],
    /// `in_view`, `partial`, `offscreen`, `behind_camera`, or `hidden`.
    pub visibility: String,
    pub coverage: f64,
    pub distance_from_camera: f32,
    /// Relative bearing in camera space: `center`, `left`, `right`, `above`, `below`, `behind`, etc.
    pub bearing: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VisualLintIssue {
    /// `ui_overlap`, `ui_out_of_bounds`, `ui_clipped`, `text_overflow`, `low_contrast`,
    /// `unlit_3d_scene`, `z_fighting_2d`, `degenerate_scale`.
    pub kind: String,
    /// `error` or `warning`.
    pub severity: String,
    pub entities: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SemanticSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraSummary>,
    pub viewport: [u32; 2],
    pub ui_tree: Vec<UiSemanticNode>,
    pub world_entities: Vec<WorldSemanticRow>,
    pub visual_lint: Vec<VisualLintIssue>,
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
}

/// Relative luminance according to WCAG 2.1 (sRGB 0..1 channels).
fn relative_luminance(c: Color) -> f32 {
    let s = c.to_srgba();
    let lin = |ch: f32| {
        let ch = ch.clamp(0.0, 1.0);
        if ch <= 0.03928 {
            ch / 12.92
        } else {
            ((ch + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(s.red) + 0.7152 * lin(s.green) + 0.0722 * lin(s.blue)
}

/// WCAG 2.1 contrast ratio (`1.0..=21.0`).
pub fn wcag_contrast_ratio(fg: Color, bg: Color) -> f32 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Resolve nearest opaque background color for a UI text entity (walks `ChildOf` chain, falls back to `ClearColor`).
fn resolve_effective_bg(world: &World, mut entity: Entity) -> Color {
    for _ in 0..64 {
        if let Some(bg) = world.get::<BackgroundColor>(entity)
            && bg.0.to_srgba().alpha >= 0.25
        {
            return bg.0;
        }
        let Some(parent) = world.get::<ChildOf>(entity).map(ChildOf::parent) else {
            break;
        };
        entity = parent;
    }
    world
        .get_resource::<ClearColor>()
        .map(|c| c.0)
        .unwrap_or(Color::srgb(0.1, 0.1, 0.1))
}

fn is_ancestor(world: &World, ancestor: Entity, mut candidate: Entity) -> bool {
    for _ in 0..128 {
        let Some(p) = world.get::<ChildOf>(candidate).map(ChildOf::parent) else {
            return false;
        };
        if p == ancestor {
            return true;
        }
        candidate = p;
    }
    false
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > 0.0
        && a[3] > 0.0
        && b[2] > 0.0
        && b[3] > 0.0
        && a[0] < b[0] + b[2]
        && a[0] + a[2] > b[0]
        && a[1] < b[1] + b[3]
        && a[1] + a[3] > b[1]
}

fn rect_overlap_ratio(subject: [f32; 4], cover: [f32; 4]) -> f32 {
    let area = subject[2].max(0.0) * subject[3].max(0.0);
    if area <= 1e-4 {
        return 0.0;
    }
    let ix = (subject[0] + subject[2]).min(cover[0] + cover[2]) - subject[0].max(cover[0]);
    let iy = (subject[1] + subject[3]).min(cover[1] + cover[3]) - subject[1].max(cover[1]);
    if ix <= 0.0 || iy <= 0.0 {
        return 0.0;
    }
    (ix * iy) / area
}

fn entity_label_id(world: &World, e: Entity) -> String {
    world
        .get::<PureEntityKey>(e)
        .map(|k| k.0.clone())
        .or_else(|| world.get::<Name>(e).map(|n| n.as_str().to_string()))
        .unwrap_or_else(|| entity_id::encode(e))
}

/// Find the topmost visible UI entity covering point `(x, y)` that is NOT `target` or a descendant of `target`.
pub fn find_ui_occluder(
    world: &World,
    layout: &SolvedUiLayout,
    target: Entity,
    x: f32,
    y: f32,
) -> Option<Entity> {
    let target_box = layout.by_entity.get(&target)?;
    for &cand in layout.draw_order.iter().rev() {
        if cand == target {
            break;
        }
        if is_ancestor(world, target, cand) {
            continue;
        }
        let Some(cbox) = layout.by_entity.get(&cand) else {
            continue;
        };
        if cbox.z_order <= target_box.z_order {
            continue;
        }
        if !cbox.effective_visible {
            continue;
        }
        // Only nodes that draw a background, are buttons, or are explicitly modal/dialog occlude clicks.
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

fn infer_ui_role(world: &World, e: Entity) -> String {
    if let Some(sem) = world.get::<PureSemantic>(e)
        && !sem.role.trim().is_empty()
    {
        return sem.role.clone();
    }
    if world.get::<Button>(e).is_some() {
        return "button".to_string();
    }
    if world.get::<Text>(e).is_some() {
        return "label".to_string();
    }
    // Detect `ui.progress_bar` pattern: container with 1 child whose width is `Val::Percent(_)`.
    if let Some(children) = world.get::<Children>(e)
        && children.len() == 1
    {
        let child = children[0];
        if let Some(cnode) = world.get::<Node>(child)
            && matches!(cnode.width, Val::Percent(_))
            && world.get::<Text>(child).is_none()
        {
            return "progress_bar".to_string();
        }
    }
    "panel".to_string()
}

fn infer_progress_value(world: &World, e: Entity) -> Option<f32> {
    let children = world.get::<Children>(e)?;
    if children.len() != 1 {
        return None;
    }
    let child = children[0];
    let cnode = world.get::<Node>(child)?;
    if let Val::Percent(p) = cnode.width
        && world.get::<Text>(child).is_none()
    {
        return Some(round3((p / 100.0).clamp(0.0, 1.0)));
    }
    None
}

fn infer_ui_text(world: &World, e: Entity) -> Option<String> {
    if let Some(t) = world.get::<Text>(e) {
        return Some(t.0.clone());
    }
    if world.get::<Button>(e).is_some()
        && let Some(children) = world.get::<Children>(e)
    {
        for &child in children.iter() {
            if let Some(t) = world.get::<Text>(child) {
                return Some(t.0.clone());
            }
        }
    }
    None
}

fn is_entity_disabled(world: &World, mut e: Entity) -> bool {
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

fn infer_world_role(world: &World, e: Entity, kind: &str) -> String {
    if let Some(sem) = world.get::<PureSemantic>(e)
        && !sem.role.trim().is_empty()
    {
        return sem.role.clone();
    }
    if let Some(k) = world.get::<PureEntityKey>(e)
        && let Some((prefix, _)) = k.0.split_once(':')
        && !prefix.is_empty()
    {
        return prefix.to_string();
    }
    kind.to_string()
}

fn relative_bearing(screen: Vec2, viewport: [u32; 2], behind: bool) -> String {
    if behind {
        return "behind".to_string();
    }
    let vw = viewport[0].max(1) as f32;
    let vh = viewport[1].max(1) as f32;
    let horiz = if screen.x < vw * 0.33 {
        "left"
    } else if screen.x > vw * 0.67 {
        "right"
    } else {
        "center"
    };
    let vert = if screen.y < vh * 0.33 {
        "top"
    } else if screen.y > vh * 0.67 {
        "bottom"
    } else {
        "middle"
    };
    match (vert, horiz) {
        ("middle", "center") => "center".to_string(),
        ("middle", h) => h.to_string(),
        (v, "center") => v.to_string(),
        (v, h) => format!("{v}_{h}"),
    }
}

/// Run the full pure-CPU Visual Readability Lint over the solved UI layout and world entities.
pub fn run_visual_lint(
    world: &World,
    layout: &SolvedUiLayout,
    viewport: [u32; 2],
    min_contrast: f32,
) -> Vec<VisualLintIssue> {
    let mut issues = Vec::new();
    let vw = viewport[0].max(1) as f32;
    let vh = viewport[1].max(1) as f32;

    // 1. UI bounds, clipping, overlap (visible nodes only; skips ancestor/descendant and modal overlays),
    //    text overflow, and WCAG text contrast.
    let visible_ui: Vec<&ComputedUiBox> = layout
        .draw_order
        .iter()
        .filter_map(|e| layout.by_entity.get(e))
        .filter(|b| b.effective_visible && b.rect[2] > 0.0 && b.rect[3] > 0.0)
        .collect();

    let is_overlay = |e: Entity| -> bool {
        world
            .get::<bevy::ui::GlobalZIndex>(e)
            .is_some_and(|z| z.0 > 0)
            || world.get::<PureSemantic>(e).is_some_and(|s| {
                matches!(s.role.as_str(), "modal" | "dialog" | "overlay")
                    || s.tags.iter().any(|t| t == "modal" || t == "overlay")
            })
    };

    let mut reported_pairs: HashSet<(Entity, Entity)> = HashSet::new();
    for (i, a) in visible_ui.iter().enumerate() {
        let a_id = entity_id::encode(a.entity);
        let a_label = entity_label_id(world, a.entity);
        let offscreen = a.rect[0] + a.rect[2] <= 0.0
            || a.rect[1] + a.rect[3] <= 0.0
            || a.rect[0] >= vw
            || a.rect[1] >= vh;
        let clipped = !offscreen
            && (a.rect[0] < 0.0
                || a.rect[1] < 0.0
                || a.rect[0] + a.rect[2] > vw
                || a.rect[1] + a.rect[3] > vh);
        if offscreen {
            issues.push(VisualLintIssue {
                kind: "ui_out_of_bounds".into(),
                severity: "error".into(),
                entities: vec![a_id.clone()],
                detail: format!(
                    "UI `{a_label}` rect {:?} is completely outside viewport {}x{}",
                    a.rect, viewport[0], viewport[1]
                ),
            });
        } else if clipped {
            issues.push(VisualLintIssue {
                kind: "ui_clipped".into(),
                severity: "warning".into(),
                entities: vec![a_id.clone()],
                detail: format!(
                    "UI `{a_label}` rect {:?} extends past viewport {}x{}",
                    a.rect, viewport[0], viewport[1]
                ),
            });
        }

        // Text overflow & WCAG contrast checks.
        if let Some(txt) = world.get::<Text>(a.entity)
            && !txt.0.trim().is_empty()
        {
            if let Some([iw, ih]) = a.intrinsic_text_size {
                // Compare against parent box if text node is auto-sized inside a fixed container (e.g. button).
                let bound = a
                    .parent
                    .and_then(|p| layout.by_entity.get(&p))
                    .map(|pb| pb.content_rect)
                    .unwrap_or(a.content_rect);
                if bound[2] > 1.0 && bound[3] > 1.0 && (iw > bound[2] + 4.0 || ih > bound[3] + 4.0)
                {
                    issues.push(VisualLintIssue {
                        kind: "text_overflow".into(),
                        severity: "warning".into(),
                        entities: vec![a_id.clone()],
                        detail: format!(
                            "text `{}` estimated {:.0}x{:.0}px exceeds container content {:.0}x{:.0}px",
                            txt.0.chars().take(32).collect::<String>(),
                            iw,
                            ih,
                            bound[2],
                            bound[3]
                        ),
                    });
                }
            }
            if let Some(tc) = world.get::<TextColor>(a.entity) {
                let bg = resolve_effective_bg(world, a.entity);
                let ratio = wcag_contrast_ratio(tc.0, bg);
                if ratio < min_contrast {
                    issues.push(VisualLintIssue {
                        kind: "low_contrast".into(),
                        severity: "warning".into(),
                        entities: vec![a_id.clone()],
                        detail: format!(
                            "UI text `{}` contrast ratio {:.2}:1 is below {:.1}:1 minimum",
                            txt.0.chars().take(24).collect::<String>(),
                            ratio,
                            min_contrast
                        ),
                    });
                }
            }
        }

        // Pairwise non-ancestor overlap checks on same stacking layer (ignores intentional modals).
        for b in visible_ui.iter().skip(i + 1) {
            if is_ancestor(world, a.entity, b.entity) || is_ancestor(world, b.entity, a.entity) {
                continue;
            }
            // Different GlobalZIndex layers or explicit modal/dialog overlays are intentional stacking.
            if a.z_order.0 != b.z_order.0 || is_overlay(a.entity) || is_overlay(b.entity) {
                continue;
            }
            let pair = if a.entity < b.entity {
                (a.entity, b.entity)
            } else {
                (b.entity, a.entity)
            };
            if rects_overlap(a.rect, b.rect) && reported_pairs.insert(pair) {
                issues.push(VisualLintIssue {
                    kind: "ui_overlap".into(),
                    severity: "error".into(),
                    entities: vec![a_id.clone(), entity_id::encode(b.entity)],
                    detail: format!(
                        "UI `{a_label}` {:?} overlaps `{}` {:?}",
                        a.rect,
                        entity_label_id(world, b.entity),
                        b.rect
                    ),
                });
            }
        }
    }

    // 2. World spatial sanity: unlit 3D scene, degenerate scale, 2D Z-fighting.
    let all = agent_entities(world);
    let mut visible_mesh3d_count = 0usize;
    let mut light_count = 0usize;
    let mut sprites_2d: Vec<(Entity, [f32; 4], f32)> = Vec::new();

    for &e in &all {
        if world.get::<DirectionalLight>(e).is_some()
            || world.get::<PointLight>(e).is_some()
            || world.get::<SpotLight>(e).is_some()
        {
            light_count += 1;
        }
        let hidden = world
            .get::<Visibility>(e)
            .is_some_and(|v| *v == Visibility::Hidden);
        if hidden {
            continue;
        }
        if world.get::<Mesh3d>(e).is_some() {
            visible_mesh3d_count += 1;
        }
        let is_visual = world.get::<Sprite>(e).is_some()
            || world.get::<Mesh2d>(e).is_some()
            || world.get::<Mesh3d>(e).is_some();
        if is_visual
            && let Some(t) = world.get::<Transform>(e)
            && (t.scale.x.abs() < 1e-4 || t.scale.y.abs() < 1e-4 || t.scale.z.abs() < 1e-4)
        {
            issues.push(VisualLintIssue {
                kind: "degenerate_scale".into(),
                severity: "warning".into(),
                entities: vec![entity_id::encode(e)],
                detail: format!(
                    "entity `{}` has near-zero Transform.scale {:?}",
                    entity_label_id(world, e),
                    t.scale.to_array()
                ),
            });
        }
        if let Some(sp) = world.get::<Sprite>(e)
            && let Some(t) = world.get::<Transform>(e)
            && sp.color.to_srgba().alpha > 0.01
        {
            let sz = sp.custom_size.unwrap_or(Vec2::splat(32.0));
            let w = (sz.x * t.scale.x.abs()).max(0.0);
            let h = (sz.y * t.scale.y.abs()).max(0.0);
            let r = [t.translation.x - w * 0.5, t.translation.y - h * 0.5, w, h];
            sprites_2d.push((e, r, t.translation.z));
        }
    }

    if visible_mesh3d_count > 0 && light_count == 0 {
        let ambient_on = world
            .get_resource::<GlobalAmbientLight>()
            .is_some_and(|a| a.brightness > 0.0);
        if !ambient_on {
            issues.push(VisualLintIssue {
                kind: "unlit_3d_scene".into(),
                severity: "warning".into(),
                entities: Vec::new(),
                detail: format!(
                    "{visible_mesh3d_count} visible Mesh3d entity(ies) exist with no lights and zero ambient brightness (scene will render black)"
                ),
            });
        }
    }

    // Cap 2D Z-fighting pairs to avoid O(N^2) blowups in dense scenes.
    let mut zf_reported = 0usize;
    for i in 0..sprites_2d.len().min(128) {
        for j in (i + 1)..sprites_2d.len().min(128) {
            let (ea, ra, za) = sprites_2d[i];
            let (eb, rb, zb) = sprites_2d[j];
            if (za - zb).abs() <= 1e-4 && rects_overlap(ra, rb) && zf_reported < 16 {
                zf_reported += 1;
                issues.push(VisualLintIssue {
                    kind: "z_fighting_2d".into(),
                    severity: "warning".into(),
                    entities: vec![entity_id::encode(ea), entity_id::encode(eb)],
                    detail: format!(
                        "2D sprites `{}` and `{}` overlap at identical z={:.3}",
                        entity_label_id(world, ea),
                        entity_label_id(world, eb),
                        za
                    ),
                });
            }
        }
    }

    issues
}

/// Collect a complete Game ARIA Semantic Snapshot (works in `no_render`, `headless`, and `windowed`).
pub fn collect_semantic_snapshot(
    ctx: &mut EngineCtx,
    camera_ref: Option<&EntityRef>,
    include_hidden: bool,
    include_lint: bool,
    min_contrast: f32,
) -> Result<SemanticSnapshot> {
    let (viewport, session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (
            [s.width.max(1), s.height.max(1)],
            s.session_id.clone(),
            s.sim_step,
            s.world_rev,
        )
    };
    let vw = viewport[0] as f32;
    let vh = viewport[1] as f32;

    let world = ctx.world();
    let layout = solve_ui_layout(world, viewport);

    // Build nested UI tree.
    let ui_entities: HashSet<Entity> = layout.by_entity.keys().copied().collect();
    let mut roots: Vec<Entity> = layout
        .draw_order
        .iter()
        .copied()
        .filter(|e| layout.by_entity[e].parent.is_none())
        .collect();
    roots.sort_by_key(|e| layout.by_entity[e].z_order);

    #[allow(clippy::too_many_arguments)]
    fn build_ui_tree(
        world: &World,
        entity: Entity,
        layout: &SolvedUiLayout,
        ui_entities: &HashSet<Entity>,
        vw: f32,
        vh: f32,
        include_hidden: bool,
    ) -> Option<UiSemanticNode> {
        let bx = layout.by_entity.get(&entity)?;
        if !include_hidden && !bx.effective_visible {
            return None;
        }
        let sem = world.get::<PureSemantic>(entity);
        let role = infer_ui_role(world, entity);
        let key = world.get::<PureEntityKey>(entity).map(|k| k.0.clone());
        let text = infer_ui_text(world, entity);
        let label = sem
            .and_then(|s| (!s.label.is_empty()).then(|| s.label.clone()))
            .or_else(|| text.clone())
            .or_else(|| world.get::<Name>(entity).map(|n| n.as_str().to_string()))
            .or_else(|| key.clone());
        let state = sem.and_then(|s| (!s.state.is_empty()).then(|| s.state.clone()));
        let tags = sem.map(|s| s.tags.clone()).unwrap_or_default();
        let disabled = is_entity_disabled(world, entity);
        let offscreen = bx.rect[0] + bx.rect[2] <= 0.0
            || bx.rect[1] + bx.rect[3] <= 0.0
            || bx.rect[0] >= vw
            || bx.rect[1] >= vh;
        let clipped = !offscreen
            && (bx.rect[0] < 0.0
                || bx.rect[1] < 0.0
                || bx.rect[0] + bx.rect[2] > vw
                || bx.rect[1] + bx.rect[3] > vh);
        let cx = bx.rect[0] + bx.rect[2] * 0.5;
        let cy = bx.rect[1] + bx.rect[3] * 0.5;
        let occluded_by = if bx.effective_visible && !offscreen {
            find_ui_occluder(world, layout, entity, cx, cy).map(|occ| entity_label_id(world, occ))
        } else {
            None
        };
        let is_button = world.get::<Button>(entity).is_some() || role == "button";
        let interactable =
            is_button && bx.effective_visible && !offscreen && !disabled && occluded_by.is_none();
        let progress_value = infer_progress_value(world, entity);

        let mut child_nodes = Vec::new();
        if let Some(children) = world.get::<Children>(entity) {
            let mut kids: Vec<Entity> = children
                .iter()
                .copied()
                .filter(|c| ui_entities.contains(c))
                .collect();
            kids.sort_by_key(|c| layout.by_entity.get(c).map(|b| b.z_order));
            for c in kids {
                if let Some(node) =
                    build_ui_tree(world, c, layout, ui_entities, vw, vh, include_hidden)
                {
                    child_nodes.push(node);
                }
            }
        }

        Some(UiSemanticNode {
            entity: entity_id::encode(entity),
            key,
            role,
            label,
            text,
            state,
            tags,
            rect: bx.rect,
            z_order: [bx.z_order.0, bx.z_order.1, bx.z_order.2 as i32],
            visible: bx.effective_visible,
            offscreen,
            clipped,
            disabled,
            interactable,
            occluded_by,
            progress_value,
            children: child_nodes,
        })
    }

    let ui_tree: Vec<UiSemanticNode> = roots
        .into_iter()
        .filter_map(|r| build_ui_tree(world, r, &layout, &ui_entities, vw, vh, include_hidden))
        .collect();

    // Build spatial world entities if a camera exists.
    let cam = resolve_camera(world, viewport, camera_ref).ok();
    let mut world_entities = Vec::new();
    let mut cam_summary = None;

    if let Some(cam) = cam {
        cam_summary = Some(CameraSummary {
            entity: entity_id::encode(cam.entity),
            key: cam.key.clone(),
            projection: cam.projection_kind.clone(),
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
        });

        let targets = agent_entities(world);
        // Pre-collect 3D occluders & 2D rects for occlusion checks.
        let mut raw_rows: Vec<(Entity, WorldSemanticRow, f32)> = Vec::new();
        for e in targets {
            if e == cam.entity || world.get::<Node>(e).is_some() {
                continue;
            }
            let has_sprite = world.get::<Sprite>(e).is_some();
            let has_mesh2d = world.get::<Mesh2d>(e).is_some();
            let has_mesh3d = world.get::<Mesh3d>(e).is_some();
            let col2d = world.get::<PureCollider2d>(e).cloned();
            let sem = world.get::<PureSemantic>(e).cloned();
            if !has_sprite && !has_mesh2d && !has_mesh3d && col2d.is_none() && sem.is_none() {
                continue;
            }
            let visible = world
                .get::<Visibility>(e)
                .is_none_or(|v| *v != Visibility::Hidden);
            if !include_hidden && !visible {
                continue;
            }
            let kind = if has_sprite {
                "sprite"
            } else if has_mesh3d {
                "mesh3d"
            } else if has_mesh2d {
                "mesh2d"
            } else if col2d.is_some() {
                "collider2d"
            } else {
                "semantic"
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
            } else if let Some(c) = &col2d {
                (
                    Vec3::new(c.offset[0], c.offset[1], 0.0),
                    Vec3::new(c.size[0] * 0.5, c.size[1] * 0.5, 0.0),
                )
            } else if let Some(m3) = world.get::<Mesh3d>(e) {
                mesh_local_bounds(world, &m3.0).unwrap_or((Vec3::ZERO, Vec3::splat(0.5)))
            } else if let Some(m2) = world.get::<Mesh2d>(e) {
                mesh_local_bounds(world, &m2.0).unwrap_or((Vec3::ZERO, Vec3::new(16.0, 16.0, 0.0)))
            } else {
                (Vec3::ZERO, Vec3::ZERO)
            };

            let (sp, _ndc, rect, vis, coverage) = project_box(&cam, mat, center_local, half);
            let dist = (world_pos - cam.translation).length();
            let visibility_str = if !visible { "hidden" } else { vis };
            let bearing = relative_bearing(sp, viewport, vis == "behind_camera");
            let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
            let name = world.get::<Name>(e).map(|n| n.as_str().to_string());
            let role = infer_world_role(world, e, kind);
            let label = sem
                .as_ref()
                .and_then(|s| (!s.label.is_empty()).then(|| s.label.clone()));
            let state = sem
                .as_ref()
                .and_then(|s| (!s.state.is_empty()).then(|| s.state.clone()));
            let tags = sem.map(|s| s.tags).unwrap_or_default();

            raw_rows.push((
                e,
                WorldSemanticRow {
                    entity: entity_id::encode(e),
                    key,
                    name,
                    role,
                    label,
                    state,
                    tags,
                    kind: kind.to_string(),
                    visible,
                    world_pos: [
                        round3(world_pos.x),
                        round3(world_pos.y),
                        round3(world_pos.z),
                    ],
                    screen_pos: [round2(sp.x), round2(sp.y)],
                    screen_rect: rect,
                    visibility: visibility_str.to_string(),
                    coverage,
                    distance_from_camera: round3(dist),
                    bearing,
                    occluded_by: None,
                },
                world_pos.z,
            ));
        }

        // Occlusion pass: 2D sprite cover & 3D line-of-sight ray check.
        let is_3d = cam.projection_kind == "perspective";
        let len = raw_rows.len();
        for i in 0..len {
            let (ea, _, za) = &raw_rows[i];
            let vis_a = raw_rows[i].1.visibility.as_str();
            if !matches!(vis_a, "in_view" | "partial") {
                continue;
            }
            let mut occluder: Option<String> = None;
            if is_3d {
                let target_pos = Vec3::from_array(raw_rows[i].1.world_pos);
                let delta = target_pos - cam.translation;
                let dist = delta.length();
                if dist > 0.25 {
                    let dir = delta / dist;
                    let max_t = (dist - 0.15).max(0.0);
                    let mut best_t = max_t;
                    for (j, (eb, row_b, _)) in raw_rows.iter().enumerate() {
                        if i == j || !row_b.visible {
                            continue;
                        }
                        let hit_t = if let Some(col) = world.get::<PureCollider3d>(*eb) {
                            let bpos =
                                Vec3::from_array(row_b.world_pos) + Vec3::from_array(col.offset);
                            match col.shape.as_str() {
                                "capsule" => ray_capsule_3d(
                                    cam.translation,
                                    dir,
                                    bpos,
                                    col.radius.max(0.01),
                                    col.height.max(0.01),
                                    best_t,
                                )
                                .map(|(t, _)| t),
                                _ => {
                                    let half = Vec3::from_array(col.size) * 0.5;
                                    ray_aabb_3d(
                                        cam.translation,
                                        dir,
                                        bpos - half,
                                        bpos + half,
                                        best_t,
                                    )
                                    .map(|(t, _)| t)
                                }
                            }
                        } else {
                            None
                        };
                        if let Some(t) = hit_t
                            && t > 0.05
                            && t < best_t
                        {
                            best_t = t;
                            occluder = Some(
                                row_b
                                    .key
                                    .clone()
                                    .or_else(|| row_b.name.clone())
                                    .unwrap_or_else(|| row_b.entity.clone()),
                            );
                        }
                    }
                }
            } else {
                // 2D orthographic: higher Z sprite covering >= 75% of screen_rect occludes lower Z.
                let rect_a = raw_rows[i].1.screen_rect;
                let za = *za;
                let _ = ea;
                for (j, (_, row_b, zb)) in raw_rows.iter().enumerate() {
                    if i == j || !row_b.visible || *zb <= za + 1e-4 {
                        continue;
                    }
                    if rect_overlap_ratio(rect_a, row_b.screen_rect) >= 0.75 {
                        occluder = Some(
                            row_b
                                .key
                                .clone()
                                .or_else(|| row_b.name.clone())
                                .unwrap_or_else(|| row_b.entity.clone()),
                        );
                        break;
                    }
                }
            }
            raw_rows[i].1.occluded_by = occluder;
        }
        world_entities = raw_rows.into_iter().map(|(_, r, _)| r).collect();
    }

    let visual_lint = if include_lint {
        run_visual_lint(world, &layout, viewport, min_contrast)
    } else {
        Vec::new()
    };

    Ok(SemanticSnapshot {
        camera: cam_summary,
        viewport,
        ui_tree,
        world_entities,
        visual_lint,
        session_id,
        sim_step,
        world_rev,
    })
}

/// Format a `SemanticSnapshot` as Playwright-style compact indented YAML for ultra-low-token blind consumption.
pub fn format_semantic_yaml(snap: &SemanticSnapshot) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "viewport: {}x{} (step={}, world_rev={})",
        snap.viewport[0], snap.viewport[1], snap.sim_step, snap.world_rev
    );
    if let Some(cam) = &snap.camera {
        let _ = writeln!(
            out,
            "camera: {} [{}] pos={:?} fwd={:?}",
            cam.key.as_deref().unwrap_or(&cam.entity),
            cam.projection,
            cam.translation,
            cam.forward
        );
    }

    fn write_ui(out: &mut String, node: &UiSemanticNode, depth: usize) {
        let indent = "  ".repeat(depth);
        let id_tag = node.key.as_deref().unwrap_or(&node.entity);
        let mut attrs = Vec::new();
        if let Some(p) = node.progress_value {
            attrs.push(format!("value={:.0}%", p * 100.0));
        }
        if let Some(st) = &node.state {
            attrs.push(format!("state={st}"));
        }
        if node.disabled {
            attrs.push("disabled".into());
        }
        if !node.visible {
            attrs.push("hidden".into());
        } else if node.offscreen {
            attrs.push("offscreen".into());
        } else if node.clipped {
            attrs.push("clipped".into());
        }
        if let Some(occ) = &node.occluded_by {
            attrs.push(format!("occluded_by={occ}"));
        }
        if node.interactable {
            attrs.push("clickable".into());
        }
        let label_part = node
            .text
            .as_deref()
            .or(node.label.as_deref())
            .map(|s| format!(" \"{}\"", s.replace('"', "'")))
            .unwrap_or_default();
        let attr_part = if attrs.is_empty() {
            String::new()
        } else {
            format!(" [{}]", attrs.join(", "))
        };
        let _ = writeln!(
            out,
            "{indent}- {} {id_tag}{label_part}{attr_part} @[{:.0},{:.0},{:.0}x{:.0}]",
            node.role, node.rect[0], node.rect[1], node.rect[2], node.rect[3]
        );
        for c in &node.children {
            write_ui(out, c, depth + 1);
        }
    }

    if !snap.ui_tree.is_empty() {
        let _ = writeln!(out, "ui:");
        for u in &snap.ui_tree {
            write_ui(&mut out, u, 1);
        }
    }
    if !snap.world_entities.is_empty() {
        let _ = writeln!(out, "world:");
        for e in &snap.world_entities {
            let id_tag = e.key.as_deref().or(e.name.as_deref()).unwrap_or(&e.entity);
            let occ = e
                .occluded_by
                .as_deref()
                .map(|o| format!(", occluded_by={o}"))
                .unwrap_or_default();
            let st = e
                .state
                .as_deref()
                .map(|s| format!(", state={s}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {} {id_tag} [{}, {}, d={:.1}{st}{occ}] pos=[{:.1},{:.1},{:.1}]",
                e.role,
                e.visibility,
                e.bearing,
                e.distance_from_camera,
                e.world_pos[0],
                e.world_pos[1],
                e.world_pos[2]
            );
        }
    }
    if !snap.visual_lint.is_empty() {
        let _ = writeln!(out, "visual_lint ({}):", snap.visual_lint.len());
        for issue in &snap.visual_lint {
            let _ = writeln!(
                out,
                "  - [{}] {}: {}",
                issue.severity, issue.kind, issue.detail
            );
        }
    } else {
        let _ = writeln!(out, "visual_lint: ok (0 issues)");
    }
    out
}

// ------------------------------------------------------------------ Semantic Frame Diff (Action Delta)

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EntityMoveDelta {
    pub id: String,
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub distance: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UiTextDelta {
    pub id: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UiVisibilityDelta {
    pub id: String,
    pub from_visible: bool,
    pub to_visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SemanticDiff {
    pub from_step: u64,
    pub to_step: u64,
    pub from_world_rev: u64,
    pub to_world_rev: u64,
    pub changed: bool,
    pub spawned: Vec<String>,
    pub despawned: Vec<String>,
    pub moved: Vec<EntityMoveDelta>,
    pub ui_added: Vec<String>,
    pub ui_removed: Vec<String>,
    pub ui_text_changed: Vec<UiTextDelta>,
    pub ui_visibility_changed: Vec<UiVisibilityDelta>,
    pub new_lint_issues: Vec<VisualLintIssue>,
    pub resolved_lint_issues: Vec<VisualLintIssue>,
    pub events: Vec<Value>,
    pub audio_events: Vec<AudioHistoryEvent>,
    pub summary: String,
}

fn flatten_ui<'a>(nodes: &'a [UiSemanticNode], out: &mut BTreeMap<String, &'a UiSemanticNode>) {
    for n in nodes {
        let id = n.key.clone().unwrap_or_else(|| n.entity.clone());
        out.insert(id, n);
        flatten_ui(&n.children, out);
    }
}

pub fn diff_semantic_snapshots(
    before: &SemanticSnapshot,
    after: &SemanticSnapshot,
    move_threshold: f32,
    events: Vec<Value>,
    audio_events: Vec<AudioHistoryEvent>,
) -> SemanticDiff {
    let mut before_ent: HashMap<String, &WorldSemanticRow> = HashMap::new();
    for e in &before.world_entities {
        let id = e
            .key
            .clone()
            .or_else(|| e.name.clone())
            .unwrap_or_else(|| e.entity.clone());
        before_ent.insert(id, e);
    }
    let mut after_ent: HashMap<String, &WorldSemanticRow> = HashMap::new();
    for e in &after.world_entities {
        let id = e
            .key
            .clone()
            .or_else(|| e.name.clone())
            .unwrap_or_else(|| e.entity.clone());
        after_ent.insert(id, e);
    }

    let mut spawned = Vec::new();
    let mut despawned = Vec::new();
    let mut moved = Vec::new();
    for (id, a) in &after_ent {
        match before_ent.get(id) {
            None => spawned.push(id.clone()),
            Some(b) => {
                let d = (Vec3::from_array(a.world_pos) - Vec3::from_array(b.world_pos)).length();
                if d > move_threshold {
                    moved.push(EntityMoveDelta {
                        id: id.clone(),
                        from: b.world_pos,
                        to: a.world_pos,
                        distance: round3(d),
                    });
                }
            }
        }
    }
    for id in before_ent.keys() {
        if !after_ent.contains_key(id) {
            despawned.push(id.clone());
        }
    }
    spawned.sort();
    despawned.sort();
    moved.sort_by(|a, b| a.id.cmp(&b.id));

    let mut before_ui = BTreeMap::new();
    let mut after_ui = BTreeMap::new();
    flatten_ui(&before.ui_tree, &mut before_ui);
    flatten_ui(&after.ui_tree, &mut after_ui);

    let mut ui_added = Vec::new();
    let mut ui_removed = Vec::new();
    let mut ui_text_changed = Vec::new();
    let mut ui_visibility_changed = Vec::new();

    for (id, a) in &after_ui {
        match before_ui.get(id) {
            None => ui_added.push(id.clone()),
            Some(b) => {
                if a.text != b.text {
                    ui_text_changed.push(UiTextDelta {
                        id: id.clone(),
                        from: b.text.clone(),
                        to: a.text.clone(),
                    });
                }
                if a.visible != b.visible {
                    ui_visibility_changed.push(UiVisibilityDelta {
                        id: id.clone(),
                        from_visible: b.visible,
                        to_visible: a.visible,
                    });
                }
            }
        }
    }
    for id in before_ui.keys() {
        if !after_ui.contains_key(id) {
            ui_removed.push(id.clone());
        }
    }

    let new_lint_issues: Vec<VisualLintIssue> = after
        .visual_lint
        .iter()
        .filter(|i| !before.visual_lint.contains(i))
        .cloned()
        .collect();
    let resolved_lint_issues: Vec<VisualLintIssue> = before
        .visual_lint
        .iter()
        .filter(|i| !after.visual_lint.contains(i))
        .cloned()
        .collect();

    let changed = !spawned.is_empty()
        || !despawned.is_empty()
        || !moved.is_empty()
        || !ui_added.is_empty()
        || !ui_removed.is_empty()
        || !ui_text_changed.is_empty()
        || !ui_visibility_changed.is_empty()
        || !new_lint_issues.is_empty()
        || !resolved_lint_issues.is_empty()
        || !events.is_empty()
        || !audio_events.is_empty();

    let summary = if !changed {
        format!(
            "no observable semantic changes (step {} -> {})",
            before.sim_step, after.sim_step
        )
    } else {
        format!(
            "step {}->{}: +{} -{} entities, {} moved, UI(+{} -{} text:{} vis:{}), {} events, {} audio, lint(+{} -{})",
            before.sim_step,
            after.sim_step,
            spawned.len(),
            despawned.len(),
            moved.len(),
            ui_added.len(),
            ui_removed.len(),
            ui_text_changed.len(),
            ui_visibility_changed.len(),
            events.len(),
            audio_events.len(),
            new_lint_issues.len(),
            resolved_lint_issues.len()
        )
    };

    SemanticDiff {
        from_step: before.sim_step,
        to_step: after.sim_step,
        from_world_rev: before.world_rev,
        to_world_rev: after.world_rev,
        changed,
        spawned,
        despawned,
        moved,
        ui_added,
        ui_removed,
        ui_text_changed,
        ui_visibility_changed,
        new_lint_issues,
        resolved_lint_issues,
        events,
        audio_events,
        summary,
    }
}

/// Capture baseline snapshot & sequence cursors into `SemanticBaselineStore` for subsequent diffing.
pub fn record_semantic_baseline(ctx: &mut EngineCtx, slot: Option<&str>, snap: SemanticSnapshot) {
    let event_seq = ctx
        .world()
        .get_resource::<crate::events::EventHistory>()
        .map_or(0, |h| h.next_seq);
    let audio_seq = ctx
        .world()
        .get_resource::<VirtualAudioState>()
        .map_or(0, |a| a.next_seq);
    let mut store = ctx.world().resource_mut::<SemanticBaselineStore>();
    if let Some(name) = slot {
        store.named.insert(name.to_string(), snap.clone());
    }
    store.last_snapshot = Some(snap);
    store.last_event_seq = event_seq;
    store.last_audio_seq = audio_seq;
}
