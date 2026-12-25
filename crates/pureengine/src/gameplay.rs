//! Declarative, checkpoint-safe gameplay components driven deterministically in Phase 4 (ADR-0011).

#![deny(unsafe_code)]

use bevy::{
    ecs::reflect::ReflectComponent,
    math::{Quat, Vec2, Vec3},
    prelude::{Component, Entity, Reflect, Transform},
    reflect::std_traits::ReflectDefault,
};
use serde_json::json;

use crate::{ctx::EngineCtx, engine::PureEntityKey, entity_id, events::EventQueue};

/// Local 3D collision volume (`box`, `sphere`, or `capsule`).
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureCollider3d {
    /// `box`, `sphere`, or `capsule`.
    pub shape: String,
    pub size: [f32; 3],
    pub radius: f32,
    pub height: f32,
    pub offset: [f32; 3],
}

impl Default for PureCollider3d {
    fn default() -> Self {
        Self {
            shape: "box".to_string(),
            size: [1.0, 1.0, 1.0],
            radius: 0.5,
            height: 1.0,
            offset: [0.0, 0.0, 0.0],
        }
    }
}

/// Compact 2D character-grid tilemap supporting solid collision and A* pathfinding.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureTilemap2d {
    pub tile_size: f32,
    pub origin: [f32; 2],
    pub rows: Vec<String>,
    pub solid_chars: String,
}

impl Default for PureTilemap2d {
    fn default() -> Self {
        Self {
            tile_size: 32.0,
            origin: [0.0, 0.0],
            rows: Vec::new(),
            solid_chars: "#".to_string(),
        }
    }
}

impl PureTilemap2d {
    pub fn height(&self) -> i32 {
        self.rows.len() as i32
    }

    pub fn width(&self) -> i32 {
        self.rows
            .iter()
            .map(|r| r.chars().count())
            .max()
            .unwrap_or(0) as i32
    }

    pub fn cell_char(&self, gx: i32, gy: i32) -> Option<char> {
        if gx < 0 || gy < 0 {
            return None;
        }
        self.rows
            .get(gy as usize)
            .and_then(|r| r.chars().nth(gx as usize))
    }

    pub fn is_solid(&self, gx: i32, gy: i32) -> bool {
        self.cell_char(gx, gy)
            .is_some_and(|ch| self.solid_chars.contains(ch))
    }

    /// World-space AABB `(min, max)` of cell `(gx, gy)` (top row `gy=0` sits at `origin.y`).
    pub fn tile_aabb(&self, gx: i32, gy: i32) -> (Vec2, Vec2) {
        let s = self.tile_size.max(1.0);
        let min_x = self.origin[0] + gx as f32 * s;
        let max_y = self.origin[1] - gy as f32 * s;
        (Vec2::new(min_x, max_y - s), Vec2::new(min_x + s, max_y))
    }
}

/// Lightweight deterministic 2D kinematic body integrated in Phase 4 with tilemap sliding resolution.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureBody2d {
    pub velocity: [f32; 2],
    pub gravity_scale: f32,
    pub solid: bool,
    pub half_size: [f32; 2],
}

impl Default for PureBody2d {
    fn default() -> Self {
        Self {
            velocity: [0.0, 0.0],
            gravity_scale: 0.0,
            solid: true,
            half_size: [16.0, 16.0],
        }
    }
}

/// Deterministic property tween (`translation`, `scale`, or `rotation_z_deg`).
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureTween {
    /// `translation`, `scale`, or `rotation_z_deg`.
    pub property: String,
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub duration: f32,
    pub elapsed: f32,
    /// `linear`, `ease_in`, `ease_out`, or `ease_in_out`.
    pub easing: String,
    pub looping: bool,
    pub ping_pong: bool,
    pub active: bool,
}

impl Default for PureTween {
    fn default() -> Self {
        Self {
            property: "translation".to_string(),
            from: [0.0, 0.0, 0.0],
            to: [0.0, 0.0, 0.0],
            duration: 1.0,
            elapsed: 0.0,
            easing: "linear".to_string(),
            looping: false,
            ping_pong: false,
            active: true,
        }
    }
}

/// Deterministic countdown timer that emits `timer_fired` events into `EventQueue`.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureTimer {
    pub name: String,
    pub duration: f32,
    pub elapsed: f32,
    pub repeating: bool,
    pub active: bool,
}

impl Default for PureTimer {
    fn default() -> Self {
        Self {
            name: "timer".to_string(),
            duration: 1.0,
            elapsed: 0.0,
            repeating: false,
            active: true,
        }
    }
}

/// Deterministic sprite-sheet frame animation counter.
#[derive(Component, Reflect, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureSpriteAnim {
    pub frames: u32,
    pub fps: f32,
    pub elapsed: f32,
    pub current_frame: u32,
    pub looping: bool,
    pub active: bool,
}

impl Default for PureSpriteAnim {
    fn default() -> Self {
        Self {
            frames: 1,
            fps: 8.0,
            elapsed: 0.0,
            current_frame: 0,
            looping: true,
            active: true,
        }
    }
}

fn ease(t: f32, kind: &str) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match kind {
        "ease_in" => t * t,
        "ease_out" => 1.0 - (1.0 - t) * (1.0 - t),
        "ease_in_out" => {
            if t < 0.5 {
                2.0 * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
            }
        }
        _ => t,
    }
}

fn collides_any_tilemap(pos: Vec2, half: Vec2, maps: &[PureTilemap2d]) -> bool {
    let bmin = pos - half;
    let bmax = pos + half;
    for map in maps {
        let s = map.tile_size.max(1.0);
        let h = map.height();
        let w = map.width();
        let min_gx = ((bmin.x - map.origin[0]) / s).floor() as i32 - 1;
        let max_gx = ((bmax.x - map.origin[0]) / s).ceil() as i32 + 1;
        let min_gy = ((map.origin[1] - bmax.y) / s).floor() as i32 - 1;
        let max_gy = ((map.origin[1] - bmin.y) / s).ceil() as i32 + 1;
        for gy in min_gy.max(0)..=max_gy.min(h - 1) {
            for gx in min_gx.max(0)..=max_gx.min(w - 1) {
                if !map.is_solid(gx, gy) {
                    continue;
                }
                let (tmin, tmax) = map.tile_aabb(gx, gy);
                if bmin.x < tmax.x && bmax.x > tmin.x && bmin.y < tmax.y && bmax.y > tmin.y {
                    return true;
                }
            }
        }
    }
    false
}

/// Advance all declarative gameplay components by fixed `dt` (called inside Phase 4 while unpaused).
pub fn tick_gameplay(ctx: &mut EngineCtx, dt: f32) {
    if !dt.is_finite() || dt <= 0.0 {
        return;
    }
    let world = ctx.world();
    let entities: Vec<Entity> = world.iter_entities().map(|e| e.id()).collect();
    let maps: Vec<PureTilemap2d> = entities
        .iter()
        .filter_map(|&e| world.get::<PureTilemap2d>(e).cloned())
        .collect();

    let mut fired_events: Vec<(String, serde_json::Value)> = Vec::new();
    const GRAVITY: f32 = -980.0;

    for e in entities {
        // 1. PureBody2d deterministic kinematics + axis-separated tilemap collision.
        if let Some(mut body) = world.get::<PureBody2d>(e).cloned()
            && let Some(mut t) = world.get::<Transform>(e).copied()
        {
            body.velocity[1] += GRAVITY * body.gravity_scale * dt;
            let half = Vec2::from_array(body.half_size).max(Vec2::splat(0.5));
            let next_x = Vec2::new(t.translation.x + body.velocity[0] * dt, t.translation.y);
            if body.solid && !maps.is_empty() && collides_any_tilemap(next_x, half, &maps) {
                body.velocity[0] = 0.0;
            } else {
                t.translation.x = next_x.x;
            }
            let next_y = Vec2::new(t.translation.x, t.translation.y + body.velocity[1] * dt);
            if body.solid && !maps.is_empty() && collides_any_tilemap(next_y, half, &maps) {
                body.velocity[1] = 0.0;
            } else {
                t.translation.y = next_y.y;
            }
            if let Ok(mut ent) = world.get_entity_mut(e) {
                ent.insert((body, t));
            }
        }

        // 2. PureTween deterministic interpolation.
        if let Some(mut tw) = world.get::<PureTween>(e).cloned()
            && tw.active
            && tw.duration > 0.0
        {
            tw.elapsed += dt;
            let mut completed = false;
            let raw_t = if tw.looping {
                let cycle = tw.elapsed / tw.duration;
                if tw.ping_pong {
                    let m = cycle % 2.0;
                    if m <= 1.0 { m } else { 2.0 - m }
                } else {
                    cycle.fract()
                }
            } else if tw.elapsed >= tw.duration {
                tw.elapsed = tw.duration;
                tw.active = false;
                completed = true;
                1.0
            } else {
                tw.elapsed / tw.duration
            };
            let k = ease(raw_t, &tw.easing);
            let from = Vec3::from_array(tw.from);
            let to = Vec3::from_array(tw.to);
            let val = from.lerp(to, k);
            if let Some(mut t) = world.get::<Transform>(e).copied() {
                match tw.property.as_str() {
                    "scale" => t.scale = val,
                    "rotation_z_deg" => t.rotation = Quat::from_rotation_z(val.x.to_radians()),
                    _ => t.translation = val,
                }
                if let Ok(mut ent) = world.get_entity_mut(e) {
                    ent.insert(t);
                }
            }
            if completed {
                let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
                fired_events.push((
                    "tween_completed".to_string(),
                    json!({
                        "entity": entity_id::encode(e),
                        "key": key,
                        "property": tw.property,
                    }),
                ));
            }
            if let Ok(mut ent) = world.get_entity_mut(e) {
                ent.insert(tw);
            }
        }

        // 3. PureTimer deterministic event emission.
        if let Some(mut timer) = world.get::<PureTimer>(e).cloned()
            && timer.active
            && timer.duration > 0.0
        {
            timer.elapsed += dt;
            if timer.elapsed + 1e-6 >= timer.duration {
                let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
                fired_events.push((
                    "timer_fired".to_string(),
                    json!({
                        "entity": entity_id::encode(e),
                        "key": key,
                        "name": timer.name,
                    }),
                ));
                if timer.repeating {
                    timer.elapsed = (timer.elapsed - timer.duration).max(0.0);
                } else {
                    timer.elapsed = timer.duration;
                    timer.active = false;
                }
            }
            if let Ok(mut ent) = world.get_entity_mut(e) {
                ent.insert(timer);
            }
        }

        // 4. PureSpriteAnim deterministic frame stepping.
        if let Some(mut anim) = world.get::<PureSpriteAnim>(e).cloned()
            && anim.active
            && anim.frames > 0
            && anim.fps > 0.0
        {
            anim.elapsed += dt;
            let idx = (anim.elapsed * anim.fps).floor() as u32;
            if anim.looping {
                anim.current_frame = idx % anim.frames;
            } else if idx >= anim.frames - 1 {
                anim.current_frame = anim.frames - 1;
                anim.active = false;
            } else {
                anim.current_frame = idx;
            }
            if let Ok(mut ent) = world.get_entity_mut(e) {
                ent.insert(anim);
            }
        }
    }

    if !fired_events.is_empty()
        && let Some(mut q) = world.get_resource_mut::<EventQueue>()
    {
        q.0.extend(fired_events);
    }
}
