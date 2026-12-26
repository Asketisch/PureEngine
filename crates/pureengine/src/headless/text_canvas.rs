//! Pure-CPU symbolic ASCII/Unicode spatial canvas (`render.text_view`) for vision-less models (ADR-0013).
//!
//! Renders viewport projection (`viewport`), 3D/2D bird's-eye map (`top_down`), or side view
//! (`side_xy`) into a compact character grid with an entity/UI legend — zero GPU required.

#![deny(unsafe_code)]

use bevy::prelude::Transform;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    caps::{EntityRef, Result, world::agent_entities},
    ctx::EngineCtx,
    gameplay::PureTilemap2d,
    headless::semantic::{UiSemanticNode, collect_semantic_snapshot},
};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CanvasLegendRow {
    pub symbol: String,
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub pos: [f32; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TextViewResult {
    pub mode: String,
    pub width: usize,
    pub height: usize,
    pub viewport: [u32; 2],
    pub canvas: String,
    pub legend: Vec<CanvasLegendRow>,
    pub sim_step: u64,
    pub world_rev: u64,
}

fn pick_symbol(role: &str, key: Option<&str>, used: &mut Vec<char>) -> char {
    let hint = key
        .and_then(|k| k.split(':').next())
        .unwrap_or(role)
        .to_ascii_lowercase();
    let preferred = match hint.as_str() {
        "player" | "hero" => 'P',
        "boss" => 'B',
        "enemy" | "mob" | "monster" => 'E',
        "npc" => 'N',
        "item" | "loot" | "coin" | "chest" => '$',
        "gate" | "door" | "portal" => 'G',
        "camera" => 'C',
        "tower" | "shrine" => 'T',
        "wall" | "obstacle" => '#',
        _ => role
            .chars()
            .find(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or('O'),
    };
    if !used.contains(&preferred) {
        used.push(preferred);
        return preferred;
    }
    for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789*+@%&".chars() {
        if !used.contains(&ch) {
            used.push(ch);
            return ch;
        }
    }
    '?'
}

fn draw_box(
    grid: &mut [Vec<char>],
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    border: char,
    label: Option<&str>,
) {
    let h = grid.len() as i32;
    let w = grid.first().map_or(0, Vec::len) as i32;
    if w == 0 || h == 0 {
        return;
    }
    let rx0 = x0.clamp(0, w - 1);
    let rx1 = x1.clamp(0, w - 1);
    let ry0 = y0.clamp(0, h - 1);
    let ry1 = y1.clamp(0, h - 1);
    if rx1 < rx0 || ry1 < ry0 {
        return;
    }
    for x in rx0..=rx1 {
        grid[ry0 as usize][x as usize] = border;
        grid[ry1 as usize][x as usize] = border;
    }
    for y in ry0..=ry1 {
        grid[y as usize][rx0 as usize] = '|';
        grid[y as usize][rx1 as usize] = '|';
    }
    grid[ry0 as usize][rx0 as usize] = '+';
    grid[ry0 as usize][rx1 as usize] = '+';
    grid[ry1 as usize][rx0 as usize] = '+';
    grid[ry1 as usize][rx1 as usize] = '+';
    if let Some(txt) = label {
        let mid_y = ((ry0 + ry1) / 2) as usize;
        let max_chars = (rx1 - rx0 - 1).max(0) as usize;
        if max_chars > 0 {
            for (i, ch) in txt.chars().take(max_chars).enumerate() {
                let cx = (rx0 + 1) as usize + i;
                if cx < w as usize {
                    grid[mid_y][cx] = if ch.is_ascii_graphic() || ch == ' ' {
                        ch
                    } else {
                        '?'
                    };
                }
            }
        }
    }
}

fn flatten_visible_ui<'a>(nodes: &'a [UiSemanticNode], out: &mut Vec<&'a UiSemanticNode>) {
    for n in nodes {
        if n.visible && !n.offscreen {
            out.push(n);
            flatten_visible_ui(&n.children, out);
        }
    }
}

/// Render a symbolic CPU text canvas (`viewport`, `top_down`, or `side_xy`) with entity legend.
pub fn render_text_view(
    ctx: &mut EngineCtx,
    camera_ref: Option<&EntityRef>,
    mode: &str,
    width: usize,
    height: usize,
    layers: &[String],
) -> Result<TextViewResult> {
    let w = width.clamp(24, 140);
    let h = height.clamp(10, 60);
    let snap = collect_semantic_snapshot(ctx, camera_ref, false, false, 3.0)?;
    let want_all = layers.is_empty();
    let has_layer = |name: &str| want_all || layers.iter().any(|l| l == name);

    let mut grid = vec![vec!['.'; w]; h];
    let mut legend = Vec::new();
    let mut used_syms = Vec::new();

    match mode {
        "top_down" | "side_xy" => {
            // Compute world bounding box over all visible spatial entities + tilemaps.
            let mut min_a = f32::INFINITY;
            let mut max_a = f32::NEG_INFINITY;
            let mut min_b = f32::INFINITY;
            let mut max_b = f32::NEG_INFINITY;
            let project_world = |p: [f32; 3]| -> (f32, f32) {
                if mode == "top_down" {
                    (p[0], p[2])
                } else {
                    (p[0], -p[1])
                }
            };
            for e in &snap.world_entities {
                let (a, b) = project_world(e.world_pos);
                min_a = min_a.min(a);
                max_a = max_a.max(a);
                min_b = min_b.min(b);
                max_b = max_b.max(b);
            }
            if !min_a.is_finite() {
                min_a = -10.0;
                max_a = 10.0;
                min_b = -10.0;
                max_b = 10.0;
            }
            let span_a = (max_a - min_a).max(2.0);
            let span_b = (max_b - min_b).max(2.0);
            let pad_a = span_a * 0.1;
            let pad_b = span_b * 0.1;
            min_a -= pad_a;
            max_a += pad_a;
            min_b -= pad_b;
            max_b += pad_b;

            if has_layer("tilemap") {
                let world = ctx.world();
                for e in agent_entities(world) {
                    if let Some(map) = world.get::<PureTilemap2d>(e) {
                        for gy in 0..map.height() {
                            for gx in 0..map.width() {
                                if !map.is_solid(gx, gy) {
                                    continue;
                                }
                                let (mn, mx) = map.tile_aabb(gx, gy);
                                let cx = (mn.x + mx.x) * 0.5;
                                let cy = (mn.y + mx.y) * 0.5;
                                let (a, b) = project_world([cx, cy, 0.0]);
                                let px = (((a - min_a) / (max_a - min_a)) * (w - 1) as f32).round()
                                    as usize;
                                let py = (((b - min_b) / (max_b - min_b)) * (h - 1) as f32).round()
                                    as usize;
                                if px < w && py < h {
                                    grid[py][px] = '#';
                                }
                            }
                        }
                    }
                }
            }

            if has_layer("entities") {
                for e in &snap.world_entities {
                    let (a, b) = project_world(e.world_pos);
                    let px = (((a - min_a) / (max_a - min_a)) * (w - 1) as f32)
                        .round()
                        .clamp(0.0, (w - 1) as f32) as usize;
                    let py = (((b - min_b) / (max_b - min_b)) * (h - 1) as f32)
                        .round()
                        .clamp(0.0, (h - 1) as f32) as usize;
                    let sym = pick_symbol(&e.role, e.key.as_deref(), &mut used_syms);
                    grid[py][px] = sym;
                    legend.push(CanvasLegendRow {
                        symbol: sym.to_string(),
                        entity: e.entity.clone(),
                        key: e.key.clone(),
                        role: e.role.clone(),
                        label: e.label.clone().or_else(|| e.name.clone()),
                        pos: e.world_pos,
                    });
                }
            }
        }
        _ => {
            // Default: `"viewport"` screen-space projection of world entities + UI boxes.
            let vw = snap.viewport[0].max(1) as f32;
            let vh = snap.viewport[1].max(1) as f32;
            let sx = |x: f32| ((x / vw) * (w - 1) as f32).round() as i32;
            let sy = |y: f32| ((y / vh) * (h - 1) as f32).round() as i32;

            if has_layer("tilemap") {
                let world = ctx.world();
                let mut tiles_drawn = 0usize;
                for e in agent_entities(world) {
                    if let (Some(map), Some(_t)) =
                        (world.get::<PureTilemap2d>(e), world.get::<Transform>(e))
                    {
                        for gy in 0..map.height() {
                            for gx in 0..map.width() {
                                if !map.is_solid(gx, gy) || tiles_drawn > 2000 {
                                    continue;
                                }
                                let (mn, mx) = map.tile_aabb(gx, gy);
                                // Approximate screen placement around viewport center for 2D tilemaps.
                                let px = sx(vw * 0.5 + (mn.x + mx.x) * 0.5);
                                let py = sy(vh * 0.5 - (mn.y + mx.y) * 0.5);
                                if px >= 0 && px < w as i32 && py >= 0 && py < h as i32 {
                                    grid[py as usize][px as usize] = '#';
                                    tiles_drawn += 1;
                                }
                            }
                        }
                    }
                }
            }

            if has_layer("entities") {
                for e in &snap.world_entities {
                    if !matches!(e.visibility.as_str(), "in_view" | "partial") {
                        continue;
                    }
                    let sym = pick_symbol(&e.role, e.key.as_deref(), &mut used_syms);
                    let x0 = sx(e.screen_rect[0]);
                    let y0 = sy(e.screen_rect[1]);
                    let x1 = sx(e.screen_rect[0] + e.screen_rect[2]);
                    let y1 = sy(e.screen_rect[1] + e.screen_rect[3]);
                    if x1 - x0 >= 3 && y1 - y0 >= 2 {
                        draw_box(&mut grid, x0, y0, x1, y1, '-', None);
                    }
                    let cx = sx(e.screen_pos[0]).clamp(0, (w - 1) as i32) as usize;
                    let cy = sy(e.screen_pos[1]).clamp(0, (h - 1) as i32) as usize;
                    grid[cy][cx] = sym;
                    legend.push(CanvasLegendRow {
                        symbol: sym.to_string(),
                        entity: e.entity.clone(),
                        key: e.key.clone(),
                        role: e.role.clone(),
                        label: e.label.clone().or_else(|| e.name.clone()),
                        pos: e.world_pos,
                    });
                }
            }

            if has_layer("ui") {
                let mut ui_flat = Vec::new();
                flatten_visible_ui(&snap.ui_tree, &mut ui_flat);
                for u in ui_flat {
                    let x0 = sx(u.rect[0]);
                    let y0 = sy(u.rect[1]);
                    let x1 = sx(u.rect[0] + u.rect[2]);
                    let y1 = sy(u.rect[1] + u.rect[3]);
                    let txt = u.text.as_deref().or(u.label.as_deref());
                    if u.role == "button"
                        || u.role == "panel"
                        || u.role == "dialog"
                        || u.role == "modal"
                    {
                        let border = if u.role == "button" { '=' } else { '-' };
                        draw_box(
                            &mut grid,
                            x0,
                            y0,
                            x1.max(x0 + 2),
                            y1.max(y0 + 1),
                            border,
                            txt,
                        );
                    } else if let Some(t) = txt
                        && y0 >= 0
                        && y0 < h as i32
                    {
                        let start = x0.clamp(0, (w - 1) as i32) as usize;
                        for (i, ch) in t.chars().take(w.saturating_sub(start)).enumerate() {
                            if ch.is_ascii_graphic() {
                                grid[y0 as usize][start + i] = ch;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut canvas = String::with_capacity((w + 3) * (h + 2));
    canvas.push('+');
    for _ in 0..w {
        canvas.push('-');
    }
    canvas.push_str("+\n");
    for row in &grid {
        canvas.push('|');
        for &ch in row {
            canvas.push(ch);
        }
        canvas.push_str("|\n");
    }
    canvas.push('+');
    for _ in 0..w {
        canvas.push('-');
    }
    canvas.push('+');

    Ok(TextViewResult {
        mode: mode.to_string(),
        width: w,
        height: h,
        viewport: snap.viewport,
        canvas,
        legend,
        sim_step: snap.sim_step,
        world_rev: snap.world_rev,
    })
}
