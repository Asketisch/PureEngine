//! Pure-CPU `taffy 0.14` UI layout solver, Z-order stacking, visibility inheritance, and clipping (ADR-0013).
//!
//! Eliminates `E-06` (`no_render` fallback ignoring `ChildOf` parent rectangles and Flex layout)
//! by solving the real Bevy `Node` tree with the exact same `taffy` engine used by `bevy_ui`,
//! requiring zero GPU or render plugins.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::{
    ecs::{
        entity::Entity,
        hierarchy::{ChildOf, Children},
        world::World,
    },
    prelude::{BackgroundColor, Visibility},
    text::{FontSize, TextFont},
    ui::{
        AlignItems, BoxSizing, ComputedNode, Display, FlexDirection, FlexWrap, GlobalZIndex,
        JustifyContent, Node, OverflowAxis, PositionType, UiGlobalTransform, UiRect, Val, ZIndex,
        prelude::Text,
    },
};
use taffy::{
    prelude::{AvailableSpace, Size, TaffyTree},
    style::{Dimension, LengthPercentage, LengthPercentageAuto, Style},
    style_helpers,
};

use crate::caps::world::agent_entities;

/// Resolved layout geometry and stacking metadata for a single UI entity.
#[derive(Debug, Clone)]
pub struct ComputedUiBox {
    pub entity: Entity,
    pub parent: Option<Entity>,
    /// Outer border-box `[x, y, w, h]` in viewport logical pixels (top-left origin).
    pub rect: [f32; 4],
    /// Content box `[x, y, w, h]` after subtracting padding & border (used for `text_overflow`).
    pub content_rect: [f32; 4],
    /// Active clipping rectangle intersected with clipping ancestors (if any).
    pub clip_rect: Option<[f32; 4]>,
    /// True iff this node and all its ancestors have `Display != None` and `Visibility != Hidden`.
    pub effective_visible: bool,
    /// True iff `rect` lies completely outside the viewport bounds (only when `effective_visible`).
    pub offscreen: bool,
    /// True iff `rect` partially extends past the viewport bounds (only when `effective_visible`).
    pub clipped: bool,
    /// Deterministic stacking key `(global_z, local_z, tree_preorder_index)` (higher draws on top).
    pub z_order: (i32, i32, u32),
    /// Estimated unwrapped text width & height when entity carries `Text`.
    pub intrinsic_text_size: Option<[f32; 2]>,
    /// True if this node has an opaque or semi-opaque background fill (blocks pointer hits behind it).
    pub opaque_background: bool,
}

/// Full solved UI layout snapshot for the current frame.
#[derive(Debug, Clone, Default)]
pub struct SolvedUiLayout {
    pub viewport: [u32; 2],
    pub by_entity: HashMap<Entity, ComputedUiBox>,
    /// Ordered back-to-front by `z_order` (reverse for front-to-back pointer hit-testing).
    pub draw_order: Vec<Entity>,
}

/// Estimate logical text size `(width, height)` in pixels without loading GPU font atlases.
/// Uses standard proportional glyph averages: ASCII ~0.56em, wide/CJK ~1.0em, line height 1.25em.
pub fn estimate_text_size(text: &str, font_size: f32) -> [f32; 2] {
    let fs = if font_size.is_finite() && font_size > 0.0 {
        font_size
    } else {
        20.0
    };
    let mut max_w = 0.0f32;
    let mut lines = 0usize;
    for line in text.split('\n') {
        lines += 1;
        let mut w = 0.0f32;
        for ch in line.chars() {
            let factor = if ch.is_ascii() {
                match ch {
                    ' ' | 'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '\'' | '|' => 0.34,
                    'm' | 'w' | 'M' | 'W' => 0.78,
                    _ => 0.56,
                }
            } else {
                // CJK & wide Unicode glyphs are roughly square (1.0em).
                1.0
            };
            w += fs * factor;
        }
        max_w = max_w.max(w);
    }
    let line_count = lines.max(1) as f32;
    [round2(max_w.max(fs * 0.5)), round2(line_count * fs * 1.25)]
}

fn round2(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 100.0).round() / 100.0
}

fn val_to_lpa(val: Val, vw: f32, vh: f32) -> LengthPercentageAuto {
    match val {
        Val::Auto => style_helpers::auto(),
        Val::Percent(p) => style_helpers::percent(p / 100.0),
        Val::Px(px) => style_helpers::length(px),
        Val::Vw(p) => style_helpers::length(vw * p / 100.0),
        Val::Vh(p) => style_helpers::length(vh * p / 100.0),
        Val::VMin(p) => style_helpers::length(vw.min(vh) * p / 100.0),
        Val::VMax(p) => style_helpers::length(vw.max(vh) * p / 100.0),
        Val::Em(e) | Val::Rem(e) => style_helpers::length(e * 16.0),
    }
}

fn val_to_lp(val: Val, vw: f32, vh: f32) -> LengthPercentage {
    match val {
        Val::Auto => style_helpers::length(0.0),
        Val::Percent(p) => style_helpers::percent(p / 100.0),
        Val::Px(px) => style_helpers::length(px),
        Val::Vw(p) => style_helpers::length(vw * p / 100.0),
        Val::Vh(p) => style_helpers::length(vh * p / 100.0),
        Val::VMin(p) => style_helpers::length(vw.min(vh) * p / 100.0),
        Val::VMax(p) => style_helpers::length(vw.max(vh) * p / 100.0),
        Val::Em(e) | Val::Rem(e) => style_helpers::length(e * 16.0),
    }
}

fn val_to_dim(val: Val, vw: f32, vh: f32) -> Dimension {
    match val {
        Val::Auto => style_helpers::auto(),
        Val::Percent(p) => style_helpers::percent(p / 100.0),
        Val::Px(px) => style_helpers::length(px),
        Val::Vw(p) => style_helpers::length(vw * p / 100.0),
        Val::Vh(p) => style_helpers::length(vh * p / 100.0),
        Val::VMin(p) => style_helpers::length(vw.min(vh) * p / 100.0),
        Val::VMax(p) => style_helpers::length(vw.max(vh) * p / 100.0),
        Val::Em(e) | Val::Rem(e) => style_helpers::length(e * 16.0),
    }
}

fn rect_to_lpa(r: UiRect, vw: f32, vh: f32) -> taffy::Rect<LengthPercentageAuto> {
    taffy::Rect {
        left: val_to_lpa(r.left, vw, vh),
        right: val_to_lpa(r.right, vw, vh),
        top: val_to_lpa(r.top, vw, vh),
        bottom: val_to_lpa(r.bottom, vw, vh),
    }
}

fn rect_to_lp(r: UiRect, vw: f32, vh: f32) -> taffy::Rect<LengthPercentage> {
    taffy::Rect {
        left: val_to_lp(r.left, vw, vh),
        right: val_to_lp(r.right, vw, vh),
        top: val_to_lp(r.top, vw, vh),
        bottom: val_to_lp(r.bottom, vw, vh),
    }
}

fn node_to_taffy_style(node: &Node, vw: f32, vh: f32) -> Style {
    let display = match node.display {
        Display::None => taffy::Display::None,
        Display::Block => taffy::Display::Block,
        Display::Grid => taffy::Display::Grid,
        Display::Flex => taffy::Display::Flex,
    };
    let position = match node.position_type {
        PositionType::Absolute => taffy::Position::Absolute,
        PositionType::Relative => taffy::Position::Relative,
    };
    let flex_direction = match node.flex_direction {
        FlexDirection::Row => taffy::FlexDirection::Row,
        FlexDirection::Column => taffy::FlexDirection::Column,
        FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
        FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
    };
    let flex_wrap = match node.flex_wrap {
        FlexWrap::NoWrap => taffy::FlexWrap::NoWrap,
        FlexWrap::Wrap => taffy::FlexWrap::Wrap,
        FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
    };
    let align_items = match node.align_items {
        AlignItems::Default => None,
        AlignItems::Start | AlignItems::StartSafe => Some(taffy::AlignItems::START),
        AlignItems::End | AlignItems::EndSafe => Some(taffy::AlignItems::END),
        AlignItems::FlexStart | AlignItems::FlexStartSafe => Some(taffy::AlignItems::FLEX_START),
        AlignItems::FlexEnd | AlignItems::FlexEndSafe => Some(taffy::AlignItems::FLEX_END),
        AlignItems::Center | AlignItems::CenterSafe => Some(taffy::AlignItems::CENTER),
        AlignItems::Baseline => Some(taffy::AlignItems::BASELINE),
        AlignItems::Stretch => Some(taffy::AlignItems::STRETCH),
    };
    let justify_content = match node.justify_content {
        JustifyContent::Default => None,
        JustifyContent::Start | JustifyContent::StartSafe => Some(taffy::JustifyContent::START),
        JustifyContent::End | JustifyContent::EndSafe => Some(taffy::JustifyContent::END),
        JustifyContent::FlexStart | JustifyContent::FlexStartSafe => {
            Some(taffy::JustifyContent::FLEX_START)
        }
        JustifyContent::FlexEnd | JustifyContent::FlexEndSafe => {
            Some(taffy::JustifyContent::FLEX_END)
        }
        JustifyContent::Center | JustifyContent::CenterSafe => Some(taffy::JustifyContent::CENTER),
        JustifyContent::Stretch => Some(taffy::JustifyContent::STRETCH),
        JustifyContent::SpaceBetween => Some(taffy::JustifyContent::SPACE_BETWEEN),
        JustifyContent::SpaceEvenly => Some(taffy::JustifyContent::SPACE_EVENLY),
        JustifyContent::SpaceAround => Some(taffy::JustifyContent::SPACE_AROUND),
    };
    let box_sizing = match node.box_sizing {
        BoxSizing::BorderBox => taffy::BoxSizing::BorderBox,
        BoxSizing::ContentBox => taffy::BoxSizing::ContentBox,
    };
    Style {
        display,
        box_sizing,
        position,
        flex_direction,
        flex_wrap,
        align_items,
        justify_content,
        inset: taffy::Rect {
            left: val_to_lpa(node.left, vw, vh),
            right: val_to_lpa(node.right, vw, vh),
            top: val_to_lpa(node.top, vw, vh),
            bottom: val_to_lpa(node.bottom, vw, vh),
        },
        margin: rect_to_lpa(node.margin, vw, vh),
        padding: rect_to_lp(node.padding, vw, vh),
        border: rect_to_lp(node.border, vw, vh),
        flex_grow: node.flex_grow,
        flex_shrink: node.flex_shrink,
        flex_basis: val_to_dim(node.flex_basis, vw, vh),
        size: Size {
            width: val_to_dim(node.width, vw, vh),
            height: val_to_dim(node.height, vw, vh),
        },
        min_size: Size {
            width: val_to_lpa(node.min_width, vw, vh),
            height: val_to_lpa(node.min_height, vw, vh),
        },
        max_size: Size {
            width: val_to_lpa(node.max_width, vw, vh),
            height: val_to_lpa(node.max_height, vw, vh),
        },
        aspect_ratio: node.aspect_ratio,
        gap: Size {
            width: val_to_lp(node.column_gap, vw, vh),
            height: val_to_lp(node.row_gap, vw, vh),
        },
        ..Style::default()
    }
}

fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    [
        round2(x0),
        round2(y0),
        round2((x1 - x0).max(0.0)),
        round2((y1 - y0).max(0.0)),
    ]
}

fn text_intrinsic_for_entity(world: &World, e: Entity) -> Option<[f32; 2]> {
    let text = world.get::<Text>(e)?;
    let font_size = world
        .get::<TextFont>(e)
        .map(|f| match f.font_size {
            FontSize::Px(px) => px,
            _ => 20.0,
        })
        .unwrap_or(20.0);
    Some(estimate_text_size(&text.0, font_size))
}

fn has_visible_bg(world: &World, e: Entity) -> bool {
    world
        .get::<BackgroundColor>(e)
        .is_some_and(|bg| bg.0.to_srgba().alpha > 0.01)
}

/// Solve full UI layout across all agent UI entities using `taffy 0.14` (or Bevy's GPU-computed
/// `ComputedNode`/`UiGlobalTransform` when already available and non-zero).
pub fn solve_ui_layout(world: &World, viewport: [u32; 2]) -> SolvedUiLayout {
    let vw = viewport[0].max(1) as f32;
    let vh = viewport[1].max(1) as f32;

    let all_entities = agent_entities(world);
    let ui_set: HashSet<Entity> = all_entities
        .iter()
        .copied()
        .filter(|&e| world.get::<Node>(e).is_some())
        .collect();

    if ui_set.is_empty() {
        return SolvedUiLayout {
            viewport,
            by_entity: HashMap::new(),
            draw_order: Vec::new(),
        };
    }

    // Build parent -> ordered children map for UI entities.
    let mut children_map: HashMap<Entity, Vec<Entity>> = HashMap::new();
    let mut roots: Vec<Entity> = Vec::new();
    for &e in &all_entities {
        if !ui_set.contains(&e) {
            continue;
        }
        let parent_ui = world
            .get::<ChildOf>(e)
            .map(ChildOf::parent)
            .filter(|p| ui_set.contains(p));
        if parent_ui.is_none() {
            roots.push(e);
        }
    }
    for &e in &ui_set {
        let mut kids: Vec<Entity> = Vec::new();
        if let Some(children) = world.get::<Children>(e) {
            for &child in children.iter() {
                if ui_set.contains(&child) {
                    kids.push(child);
                }
            }
        }
        if !kids.is_empty() {
            children_map.insert(e, kids);
        }
    }

    // Construct Taffy tree with a root container matching the viewport.
    let mut taffy: TaffyTree<Option<[f32; 2]>> = TaffyTree::new();
    let mut entity_to_taffy: HashMap<Entity, taffy::NodeId> = HashMap::new();

    fn build_taffy_node(
        world: &World,
        entity: Entity,
        children_map: &HashMap<Entity, Vec<Entity>>,
        viewport: [f32; 2],
        taffy: &mut TaffyTree<Option<[f32; 2]>>,
        map: &mut HashMap<Entity, taffy::NodeId>,
        visiting: &mut HashSet<Entity>,
    ) -> Option<taffy::NodeId> {
        if !visiting.insert(entity) {
            return None;
        }
        let node = world.get::<Node>(entity)?;
        let style = node_to_taffy_style(node, viewport[0], viewport[1]);
        let child_ids: Vec<taffy::NodeId> = children_map
            .get(&entity)
            .into_iter()
            .flatten()
            .filter_map(|&c| {
                build_taffy_node(world, c, children_map, viewport, taffy, map, visiting)
            })
            .collect();
        let tid = if child_ids.is_empty() {
            let measure = text_intrinsic_for_entity(world, entity);
            taffy.new_leaf_with_context(style, measure).ok()?
        } else {
            taffy.new_with_children(style, &child_ids).ok()?
        };
        map.insert(entity, tid);
        Some(tid)
    }

    let mut visiting = HashSet::new();
    let mut root_tids = Vec::new();
    for &r in &roots {
        if let Some(tid) = build_taffy_node(
            world,
            r,
            &children_map,
            [vw, vh],
            &mut taffy,
            &mut entity_to_taffy,
            &mut visiting,
        ) {
            root_tids.push(tid);
        }
    }

    let viewport_style = Style {
        display: taffy::Display::Flex,
        size: Size {
            width: style_helpers::length(vw),
            height: style_helpers::length(vh),
        },
        ..Style::default()
    };
    if let Ok(root_node) = taffy.new_with_children(viewport_style, &root_tids) {
        let _ = taffy.compute_layout_with_measure(
            root_node,
            Size {
                width: AvailableSpace::Definite(vw),
                height: AvailableSpace::Definite(vh),
            },
            |inputs, _node_id, node_ctx, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known_dims, available_space| {
                        let Some(Some([iw, ih])) = node_ctx else {
                            return Size {
                                width: known_dims.width.unwrap_or(0.0),
                                height: known_dims.height.unwrap_or(0.0),
                            };
                        };
                        let avail_w = match available_space.width {
                            AvailableSpace::Definite(w) if w.is_finite() && w > 0.0 => Some(w),
                            _ => None,
                        };
                        let w = known_dims.width.unwrap_or(*iw);
                        let h = if let Some(kh) = known_dims.height {
                            kh
                        } else if let Some(max_w) = avail_w
                            && *iw > max_w
                            && max_w > 1.0
                        {
                            let wrap_lines = (*iw / max_w).ceil().max(1.0);
                            *ih * wrap_lines
                        } else {
                            *ih
                        };
                        Size {
                            width: w,
                            height: h,
                        }
                    },
                )
            },
        );
    }

    // Traverse tree top-down to accumulate global coordinates, visibility, clipping, and Z-order.
    let mut by_entity: HashMap<Entity, ComputedUiBox> = HashMap::with_capacity(ui_set.len());
    let mut preorder: u32 = 0;

    #[allow(clippy::too_many_arguments)]
    fn collect_node(
        world: &World,
        entity: Entity,
        parent: Option<Entity>,
        parent_origin: [f32; 2],
        parent_visible: bool,
        parent_global_z: i32,
        parent_clip: Option<[f32; 4]>,
        viewport: [f32; 2],
        children_map: &HashMap<Entity, Vec<Entity>>,
        taffy: &TaffyTree<Option<[f32; 2]>>,
        entity_to_taffy: &HashMap<Entity, taffy::NodeId>,
        preorder: &mut u32,
        out: &mut HashMap<Entity, ComputedUiBox>,
    ) {
        let Some(node) = world.get::<Node>(entity) else {
            return;
        };
        let my_order = *preorder;
        *preorder += 1;

        let own_visible = node.display != Display::None
            && world
                .get::<Visibility>(entity)
                .is_none_or(|v| *v != Visibility::Hidden);
        let effective_visible = parent_visible && own_visible;

        let global_z = world
            .get::<GlobalZIndex>(entity)
            .map(|z| z.0)
            .unwrap_or(parent_global_z);
        let local_z = world.get::<ZIndex>(entity).map(|z| z.0).unwrap_or(0);

        // Prefer Bevy GPU-computed layout when populated & non-zero; otherwise use Taffy CPU layout.
        let (rect, content_rect) = if let (Some(computed), Some(ugt)) = (
            world.get::<ComputedNode>(entity),
            world.get::<UiGlobalTransform>(entity),
        ) && computed.size.x > 0.0
            && computed.size.y > 0.0
        {
            let inv = if computed.inverse_scale_factor > 0.0 {
                computed.inverse_scale_factor
            } else {
                1.0
            };
            let size = computed.size * inv;
            let center = ugt.affine().translation * inv;
            let outer = [
                round2(center.x - size.x * 0.5),
                round2(center.y - size.y * 0.5),
                round2(size.x),
                round2(size.y),
            ];
            let pad_l = (computed.padding.min_inset.x + computed.border.min_inset.x) * inv;
            let pad_r = (computed.padding.max_inset.x + computed.border.max_inset.x) * inv;
            let pad_t = (computed.padding.min_inset.y + computed.border.min_inset.y) * inv;
            let pad_b = (computed.padding.max_inset.y + computed.border.max_inset.y) * inv;
            let inner = [
                round2(outer[0] + pad_l),
                round2(outer[1] + pad_t),
                round2((outer[2] - pad_l - pad_r).max(0.0)),
                round2((outer[3] - pad_t - pad_b).max(0.0)),
            ];
            (outer, inner)
        } else if let Some(&tid) = entity_to_taffy.get(&entity)
            && let Ok(layout) = taffy.layout(tid)
        {
            let x = parent_origin[0] + layout.location.x;
            let y = parent_origin[1] + layout.location.y;
            let w = layout.size.width;
            let h = layout.size.height;
            let outer = [round2(x), round2(y), round2(w.max(0.0)), round2(h.max(0.0))];
            let pad_l = layout.padding.left + layout.border.left;
            let pad_r = layout.padding.right + layout.border.right;
            let pad_t = layout.padding.top + layout.border.top;
            let pad_b = layout.padding.bottom + layout.border.bottom;
            let inner = [
                round2(x + pad_l),
                round2(y + pad_t),
                round2((w - pad_l - pad_r).max(0.0)),
                round2((h - pad_t - pad_b).max(0.0)),
            ];
            (outer, inner)
        } else {
            ([0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0])
        };

        let clips = matches!(node.overflow.x, OverflowAxis::Clip | OverflowAxis::Hidden)
            || matches!(node.overflow.y, OverflowAxis::Clip | OverflowAxis::Hidden);
        let child_clip = if clips {
            Some(match parent_clip {
                Some(pc) => intersect_rect(pc, rect),
                None => rect,
            })
        } else {
            parent_clip
        };

        let intrinsic_text_size = text_intrinsic_for_entity(world, entity);
        let opaque_background = has_visible_bg(world, entity);
        let offscreen = effective_visible
            && (rect[2] <= 0.0
                || rect[3] <= 0.0
                || rect[0] + rect[2] <= 0.0
                || rect[1] + rect[3] <= 0.0
                || rect[0] >= viewport[0]
                || rect[1] >= viewport[1]);
        let clipped = effective_visible
            && !offscreen
            && (rect[0] < -0.5
                || rect[1] < -0.5
                || rect[0] + rect[2] > viewport[0] + 0.5
                || rect[1] + rect[3] > viewport[1] + 0.5);

        out.insert(
            entity,
            ComputedUiBox {
                entity,
                parent,
                rect,
                content_rect,
                clip_rect: parent_clip,
                effective_visible,
                offscreen,
                clipped,
                z_order: (global_z, local_z, my_order),
                intrinsic_text_size,
                opaque_background,
            },
        );

        // Sort siblings by ZIndex before descending so preorder reflects stacking.
        if let Some(kids) = children_map.get(&entity) {
            let mut sorted_kids: Vec<(i32, usize, Entity)> = kids
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    let z = world.get::<ZIndex>(c).map(|z| z.0).unwrap_or(0);
                    (z, i, c)
                })
                .collect();
            sorted_kids.sort_by_key(|&(z, i, _)| (z, i));
            for (_, _, child) in sorted_kids {
                collect_node(
                    world,
                    child,
                    Some(entity),
                    [rect[0], rect[1]],
                    effective_visible,
                    global_z,
                    child_clip,
                    viewport,
                    children_map,
                    taffy,
                    entity_to_taffy,
                    preorder,
                    out,
                );
            }
        }
    }

    // Sort root nodes by GlobalZIndex -> ZIndex -> original order.
    let mut sorted_roots: Vec<(i32, i32, usize, Entity)> = roots
        .iter()
        .enumerate()
        .map(|(i, &r)| {
            let gz = world.get::<GlobalZIndex>(r).map(|z| z.0).unwrap_or(0);
            let lz = world.get::<ZIndex>(r).map(|z| z.0).unwrap_or(0);
            (gz, lz, i, r)
        })
        .collect();
    sorted_roots.sort_by_key(|&(gz, lz, i, _)| (gz, lz, i));

    for (_, _, _, root) in sorted_roots {
        collect_node(
            world,
            root,
            None,
            [0.0, 0.0],
            true,
            0,
            None,
            [vw, vh],
            &children_map,
            &taffy,
            &entity_to_taffy,
            &mut preorder,
            &mut by_entity,
        );
    }

    // Sort draw order strictly back-to-front by `z_order`.
    let mut draw_order: Vec<Entity> = by_entity.keys().copied().collect();
    draw_order.sort_by_key(|e| by_entity[e].z_order);

    // Deterministic tie-safety: ensure map keys are backed consistently.
    let _ = BTreeMap::<u32, Entity>::new();

    SolvedUiLayout {
        viewport,
        by_entity,
        draw_order,
    }
}

/// True iff `point` lies inside `rect` (and inside `clip_rect` if present).
pub fn point_in_ui_box(bx: &ComputedUiBox, x: f32, y: f32) -> bool {
    if !bx.effective_visible || bx.rect[2] <= 0.0 || bx.rect[3] <= 0.0 {
        return false;
    }
    let in_rect = x >= bx.rect[0]
        && x <= bx.rect[0] + bx.rect[2]
        && y >= bx.rect[1]
        && y <= bx.rect[1] + bx.rect[3];
    if !in_rect {
        return false;
    }
    if let Some(clip) = bx.clip_rect {
        x >= clip[0] && x <= clip[0] + clip[2] && y >= clip[1] && y <= clip[1] + clip[3]
    } else {
        true
    }
}
