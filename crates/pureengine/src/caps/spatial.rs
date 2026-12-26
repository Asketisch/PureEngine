//! `spatial.*` — deterministic 2D/3D raycasts, circle/sphere overlaps, nearest search, and A* pathfinding (ADR-0011).

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet},
};

use bevy::{
    ecs::entity::Entity,
    math::{Vec2, Vec3},
    prelude::Transform,
};
use pure_spec::{EngineError, json, registry::Danger};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    caps::{
        EntityRef, Result, collision::PureCollider2d, components, types, world::agent_entities,
    },
    ctx::EngineCtx,
    engine::PureEntityKey,
    entity_id,
    gameplay::{PureCollider3d, PureHeightmap3d, PureTilemap2d},
};

fn default_dist() -> f32 {
    10_000.0
}

fn default_limit() -> usize {
    64
}

fn default_max_nodes() -> usize {
    4_096
}

fn ray_aabb_2d(origin: Vec2, dir: Vec2, min: Vec2, max: Vec2, max_t: f32) -> Option<(f32, Vec2)> {
    let mut tmin = 0.0f32;
    let mut tmax = max_t;
    let mut normal = Vec2::ZERO;

    if dir.x.abs() < 1e-8 {
        if origin.x < min.x || origin.x > max.x {
            return None;
        }
    } else {
        let inv = 1.0 / dir.x;
        let mut t1 = (min.x - origin.x) * inv;
        let mut t2 = (max.x - origin.x) * inv;
        let mut n = Vec2::new(-1.0, 0.0);
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            n = Vec2::new(1.0, 0.0);
        }
        if t1 > tmin {
            tmin = t1;
            normal = n;
        }
        tmax = tmax.min(t2);
        if tmin > tmax {
            return None;
        }
    }

    if dir.y.abs() < 1e-8 {
        if origin.y < min.y || origin.y > max.y {
            return None;
        }
    } else {
        let inv = 1.0 / dir.y;
        let mut t1 = (min.y - origin.y) * inv;
        let mut t2 = (max.y - origin.y) * inv;
        let mut n = Vec2::new(0.0, -1.0);
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            n = Vec2::new(0.0, 1.0);
        }
        if t1 > tmin {
            tmin = t1;
            normal = n;
        }
        tmax = tmax.min(t2);
        if tmin > tmax {
            return None;
        }
    }

    if tmin <= max_t && tmax >= 0.0 {
        Some((tmin, normal))
    } else {
        None
    }
}

fn ray_aabb_3d(origin: Vec3, dir: Vec3, min: Vec3, max: Vec3, max_t: f32) -> Option<(f32, Vec3)> {
    let mut tmin = 0.0f32;
    let mut tmax = max_t;
    let mut normal = Vec3::ZERO;
    for axis in 0..3 {
        let (o, d, mn, mx) = match axis {
            0 => (origin.x, dir.x, min.x, max.x),
            1 => (origin.y, dir.y, min.y, max.y),
            _ => (origin.z, dir.z, min.z, max.z),
        };
        let mut n_lo = Vec3::ZERO;
        let mut n_hi = Vec3::ZERO;
        match axis {
            0 => {
                n_lo.x = -1.0;
                n_hi.x = 1.0;
            }
            1 => {
                n_lo.y = -1.0;
                n_hi.y = 1.0;
            }
            _ => {
                n_lo.z = -1.0;
                n_hi.z = 1.0;
            }
        }
        if d.abs() < 1e-8 {
            if o < mn || o > mx {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (mn - o) * inv;
            let mut t2 = (mx - o) * inv;
            let mut n = n_lo;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
                n = n_hi;
            }
            if t1 > tmin {
                tmin = t1;
                normal = n;
            }
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    if tmin <= max_t && tmax >= 0.0 {
        Some((tmin, normal))
    } else {
        None
    }
}

fn ray_sphere_3d(
    origin: Vec3,
    dir: Vec3,
    center: Vec3,
    radius: f32,
    max_t: f32,
) -> Option<(f32, Vec3)> {
    let oc = origin - center;
    let b = oc.dot(dir);
    let c = oc.dot(oc) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let root = disc.sqrt();
    let mut t = -b - root;
    if t < 0.0 {
        t = -b + root;
    }
    if t >= 0.0 && t <= max_t {
        let hit = origin + dir * t;
        let n = (hit - center).normalize_or_zero();
        Some((t, n))
    } else {
        None
    }
}

fn ray_capsule_3d(
    origin: Vec3,
    dir: Vec3,
    center: Vec3,
    radius: f32,
    height: f32,
    max_t: f32,
) -> Option<(f32, Vec3)> {
    let half_h = ((height - 2.0 * radius).max(0.0)) * 0.5;
    if half_h <= 1e-6 {
        return ray_sphere_3d(origin, dir, center, radius, max_t);
    }
    let bot = center - Vec3::Y * half_h;
    let top = center + Vec3::Y * half_h;
    let mut best: Option<(f32, Vec3)> = None;
    let mut consider = |hit: (f32, Vec3)| {
        if best.as_ref().is_none_or(|b| hit.0 < b.0) {
            best = Some(hit);
        }
    };

    let ox = origin.x - center.x;
    let oz = origin.z - center.z;
    let a = dir.x * dir.x + dir.z * dir.z;
    if a > 1e-8 {
        let b = ox * dir.x + oz * dir.z;
        let c = ox * ox + oz * oz - radius * radius;
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let root = disc.sqrt();
            for t in [(-b - root) / a, (-b + root) / a] {
                if t >= 0.0 && t <= max_t {
                    let y = origin.y + dir.y * t;
                    if y >= bot.y && y <= top.y {
                        let p = origin + dir * t;
                        let n = Vec3::new(p.x - center.x, 0.0, p.z - center.z).normalize_or_zero();
                        consider((t, n));
                    }
                }
            }
        }
    }

    if let Some(hit) = ray_sphere_3d(origin, dir, bot, radius, max_t) {
        consider(hit);
    }
    if let Some(hit) = ray_sphere_3d(origin, dir, top, radius, max_t) {
        consider(hit);
    }
    best
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Raycast2dParams {
    pub origin: [f32; 2],
    pub direction: [f32; 2],
    #[serde(default = "default_dist")]
    pub max_distance: f32,
    #[serde(default)]
    pub ignore: Vec<EntityRef>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Raycast2dResult {
    pub hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile: Option<[i32; 2]>,
}

fn raycast_2d(ctx: &mut EngineCtx, params: Raycast2dParams) -> Result<Raycast2dResult> {
    let dir = Vec2::from_array(params.direction);
    if dir.length_squared() <= 1e-8 || !params.max_distance.is_finite() || params.max_distance < 0.0
    {
        return Err(EngineError::invalid_params(
            "direction must be non-zero and max_distance non-negative",
        ));
    }
    let dir = dir.normalize();
    let origin = Vec2::from_array(params.origin);
    let world = ctx.world();
    let mut ignored = HashSet::new();
    for r in &params.ignore {
        ignored.insert(r.resolve(world)?);
    }

    let mut best: Option<(f32, Entity, Vec2, Option<[i32; 2]>)> = None;
    for e in agent_entities(world) {
        if ignored.contains(&e) {
            continue;
        }
        if let Some(col) = world.get::<PureCollider2d>(e) {
            let pos = world
                .get::<Transform>(e)
                .map(|t| t.translation.truncate())
                .unwrap_or(Vec2::ZERO);
            let center = pos + Vec2::from_array(col.offset);
            let half = Vec2::from_array(col.size) * 0.5;
            if let Some((t, n)) = ray_aabb_2d(
                origin,
                dir,
                center - half,
                center + half,
                params.max_distance,
            ) && best.as_ref().is_none_or(|b| t < b.0)
            {
                best = Some((t, e, n, None));
            }
        }
        if let Some(map) = world.get::<PureTilemap2d>(e) {
            for gy in 0..map.height() {
                for gx in 0..map.width() {
                    if !map.is_solid(gx, gy) {
                        continue;
                    }
                    let (mn, mx) = map.tile_aabb(gx, gy);
                    if let Some((t, n)) = ray_aabb_2d(origin, dir, mn, mx, params.max_distance)
                        && best.as_ref().is_none_or(|b| t < b.0)
                    {
                        best = Some((t, e, n, Some([gx, gy])));
                    }
                }
            }
        }
    }

    if let Some((t, e, n, tile)) = best {
        let p = origin + dir * t;
        let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
        Ok(Raycast2dResult {
            hit: true,
            entity: Some(entity_id::encode(e)),
            key,
            distance: Some(t),
            point: Some([p.x, p.y]),
            normal: Some([n.x, n.y]),
            tile,
        })
    } else {
        Ok(Raycast2dResult {
            hit: false,
            entity: None,
            key: None,
            distance: None,
            point: None,
            normal: None,
            tile: None,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Raycast3dParams {
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    #[serde(default = "default_dist")]
    pub max_distance: f32,
    #[serde(default)]
    pub ignore: Vec<EntityRef>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Raycast3dResult {
    pub hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f32; 3]>,
}

fn ray_heightmap_3d(
    origin: Vec3,
    dir: Vec3,
    hm: &PureHeightmap3d,
    max_t: f32,
) -> Option<(f32, Vec3)> {
    let step = (hm.cell_size.max(0.1) * 0.5).max(0.25);
    let mut prev_t: Option<f32> = None;
    let mut prev_above = false;
    let mut t = 0.0f32;
    let actual_step = step.max(max_t / 4096.0);
    while t <= max_t {
        let p = origin + dir * t;
        if let Some(hy) = hm.sample_height(p.x, p.z) {
            let above = p.y >= hy;
            if let Some(pt) = prev_t
                && prev_above
                && !above
            {
                let mut lo = pt;
                let mut hi = t;
                for _ in 0..10 {
                    let mid = (lo + hi) * 0.5;
                    let mp = origin + dir * mid;
                    if hm.sample_height(mp.x, mp.z).is_some_and(|my| mp.y >= my) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                let hit_t = (lo + hi) * 0.5;
                let hp = origin + dir * hit_t;
                let eps = (hm.cell_size * 0.25).max(0.05);
                let hx0 = hm.sample_height(hp.x - eps, hp.z).unwrap_or(hp.y);
                let hx1 = hm.sample_height(hp.x + eps, hp.z).unwrap_or(hp.y);
                let hz0 = hm.sample_height(hp.x, hp.z - eps).unwrap_or(hp.y);
                let hz1 = hm.sample_height(hp.x, hp.z + eps).unwrap_or(hp.y);
                let n = Vec3::new(hx0 - hx1, 2.0 * eps, hz0 - hz1).normalize_or_zero();
                return Some((hit_t, if n.length_squared() > 0.0 { n } else { Vec3::Y }));
            }
            prev_t = Some(t);
            prev_above = above;
        } else {
            prev_t = None;
        }
        t += actual_step;
    }
    None
}

fn raycast_3d(ctx: &mut EngineCtx, params: Raycast3dParams) -> Result<Raycast3dResult> {
    let dir = Vec3::from_array(params.direction);
    if dir.length_squared() <= 1e-8 || !params.max_distance.is_finite() || params.max_distance < 0.0
    {
        return Err(EngineError::invalid_params(
            "direction must be non-zero and max_distance non-negative",
        ));
    }
    let dir = dir.normalize();
    let origin = Vec3::from_array(params.origin);
    let world = ctx.world();
    let mut ignored = HashSet::new();
    for r in &params.ignore {
        ignored.insert(r.resolve(world)?);
    }

    let mut best: Option<(f32, Entity, Vec3)> = None;
    for e in agent_entities(world) {
        if ignored.contains(&e) {
            continue;
        }
        if let Some(col) = world.get::<PureCollider3d>(e) {
            let pos = world
                .get::<Transform>(e)
                .map(|t| t.translation)
                .unwrap_or(Vec3::ZERO);
            let center = pos + Vec3::from_array(col.offset);
            let res = match col.shape.as_str() {
                "sphere" => ray_sphere_3d(
                    origin,
                    dir,
                    center,
                    col.radius.max(0.01),
                    params.max_distance,
                ),
                "capsule" => ray_capsule_3d(
                    origin,
                    dir,
                    center,
                    col.radius.max(0.01),
                    col.height.max(0.0),
                    params.max_distance,
                ),
                _ => {
                    let half = Vec3::from_array(col.size) * 0.5;
                    ray_aabb_3d(
                        origin,
                        dir,
                        center - half,
                        center + half,
                        params.max_distance,
                    )
                }
            };
            if let Some((t, n)) = res
                && best.as_ref().is_none_or(|b| t < b.0)
            {
                best = Some((t, e, n));
            }
        }
        if let Some(hm) = world.get::<PureHeightmap3d>(e)
            && let Some((t, n)) = ray_heightmap_3d(origin, dir, hm, params.max_distance)
            && best.as_ref().is_none_or(|b| t < b.0)
        {
            best = Some((t, e, n));
        }
    }

    if let Some((t, e, n)) = best {
        let p = origin + dir * t;
        let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
        Ok(Raycast3dResult {
            hit: true,
            entity: Some(entity_id::encode(e)),
            key,
            distance: Some(t),
            point: Some([p.x, p.y, p.z]),
            normal: Some([n.x, n.y, n.z]),
        })
    } else {
        Ok(Raycast3dResult {
            hit: false,
            entity: None,
            key: None,
            distance: None,
            point: None,
            normal: None,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlapCircleParams {
    pub center: [f32; 2],
    pub radius: f32,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct OverlapResult {
    pub count: usize,
    pub entities: Vec<String>,
}

fn overlap_circle(ctx: &mut EngineCtx, params: OverlapCircleParams) -> Result<OverlapResult> {
    if !params.radius.is_finite() || params.radius < 0.0 {
        return Err(EngineError::invalid_params(
            "radius must be non-negative and finite",
        ));
    }
    let c = Vec2::from_array(params.center);
    let r2 = params.radius * params.radius;
    let world = ctx.world();
    let mut hits = Vec::new();
    for e in agent_entities(world) {
        let Some(col) = world.get::<PureCollider2d>(e) else {
            continue;
        };
        let pos = world
            .get::<Transform>(e)
            .map(|t| t.translation.truncate())
            .unwrap_or(Vec2::ZERO);
        let center = pos + Vec2::from_array(col.offset);
        let half = Vec2::from_array(col.size) * 0.5;
        let closest = c.clamp(center - half, center + half);
        if (c - closest).length_squared() <= r2 {
            hits.push(entity_id::encode(e));
        }
    }
    Ok(OverlapResult {
        count: hits.len(),
        entities: hits,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlapSphereParams {
    pub center: [f32; 3],
    pub radius: f32,
}

fn overlap_sphere(ctx: &mut EngineCtx, params: OverlapSphereParams) -> Result<OverlapResult> {
    if !params.radius.is_finite() || params.radius < 0.0 {
        return Err(EngineError::invalid_params(
            "radius must be non-negative and finite",
        ));
    }
    let c = Vec3::from_array(params.center);
    let world = ctx.world();
    let mut hits = Vec::new();
    for e in agent_entities(world) {
        let Some(col) = world.get::<PureCollider3d>(e) else {
            continue;
        };
        let pos = world
            .get::<Transform>(e)
            .map(|t| t.translation)
            .unwrap_or(Vec3::ZERO);
        let center = pos + Vec3::from_array(col.offset);
        let hit = match col.shape.as_str() {
            "sphere" => {
                let sum = params.radius + col.radius.max(0.0);
                (c - center).length_squared() <= sum * sum
            }
            "capsule" => {
                let r = col.radius.max(0.0);
                let half_h = ((col.height - 2.0 * r).max(0.0)) * 0.5;
                let closest = Vec3::new(
                    center.x,
                    c.y.clamp(center.y - half_h, center.y + half_h),
                    center.z,
                );
                let sum = params.radius + r;
                (c - closest).length_squared() <= sum * sum
            }
            _ => {
                let half = Vec3::from_array(col.size) * 0.5;
                let closest = c.clamp(center - half, center + half);
                (c - closest).length_squared() <= params.radius * params.radius
            }
        };
        if hit {
            hits.push(entity_id::encode(e));
        }
    }
    Ok(OverlapResult {
        count: hits.len(),
        entities: hits,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NearestParams {
    pub origin: [f32; 3],
    #[serde(default)]
    pub max_distance: Option<f32>,
    #[serde(default)]
    pub with: Vec<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NearestRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub distance: f32,
    pub position: [f32; 3],
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NearestResult {
    pub count: usize,
    pub entities: Vec<NearestRow>,
}

fn nearest(ctx: &mut EngineCtx, params: NearestParams) -> Result<NearestResult> {
    let origin = Vec3::from_array(params.origin);
    let max_d = params.max_distance.unwrap_or(f32::INFINITY);
    let types = types(ctx.world());
    let world = ctx.world();
    let filter = components::classify_names(&types, world, params.with.iter().map(String::as_str))?;
    let mut rows: Vec<(f32, NearestRow)> = Vec::new();
    for e in agent_entities(world) {
        let Some(t) = world.get::<Transform>(e) else {
            continue;
        };
        if !filter.is_empty()
            && !filter
                .iter()
                .all(|(name, class)| components::has_class(world, e, class, name))
        {
            continue;
        }
        let d = (t.translation - origin).length();
        if d <= max_d {
            let key = world.get::<PureEntityKey>(e).map(|k| k.0.clone());
            rows.push((
                d,
                NearestRow {
                    entity: entity_id::encode(e),
                    key,
                    distance: d,
                    position: [t.translation.x, t.translation.y, t.translation.z],
                },
            ));
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.truncate(params.limit.max(1));
    let out: Vec<NearestRow> = rows.into_iter().map(|(_, v)| v).collect();
    Ok(NearestResult {
        count: out.len(),
        entities: out,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindPath2dParams {
    pub tilemap: EntityRef,
    pub start: [i32; 2],
    pub goal: [i32; 2],
    #[serde(default)]
    pub allow_diagonal: bool,
    #[serde(default = "default_max_nodes")]
    pub max_nodes: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FindPath2dResult {
    pub found: bool,
    pub path: Vec<[i32; 2]>,
    pub cost: i32,
    pub expanded: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Eq, PartialEq)]
struct OpenNode {
    f: i32,
    g: i32,
    pos: [i32; 2],
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f
            .cmp(&self.f)
            .then_with(|| other.g.cmp(&self.g))
            .then_with(|| other.pos.cmp(&self.pos))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn heuristic(a: [i32; 2], b: [i32; 2], diag: bool) -> i32 {
    let dx = (a[0] - b[0]).abs();
    let dy = (a[1] - b[1]).abs();
    if diag {
        let dmin = dx.min(dy);
        let dmax = dx.max(dy);
        dmin * 14 + (dmax - dmin) * 10
    } else {
        (dx + dy) * 10
    }
}

fn find_path_2d(ctx: &mut EngineCtx, params: FindPath2dParams) -> Result<FindPath2dResult> {
    let ent = params.tilemap.resolve(ctx.world())?;
    let map = ctx
        .world()
        .get::<PureTilemap2d>(ent)
        .cloned()
        .ok_or_else(|| EngineError::invalid_state("entity has no PureTilemap2d component"))?;
    let w = map.width();
    let h = map.height();
    let in_bounds = |p: [i32; 2]| p[0] >= 0 && p[1] >= 0 && p[0] < w && p[1] < h;
    if !in_bounds(params.start) || !in_bounds(params.goal) {
        return Ok(FindPath2dResult {
            found: false,
            path: vec![],
            cost: 0,
            expanded: 0,
            reason: Some("start or goal out of bounds".into()),
        });
    }
    if map.is_solid(params.start[0], params.start[1])
        || map.is_solid(params.goal[0], params.goal[1])
    {
        return Ok(FindPath2dResult {
            found: false,
            path: vec![],
            cost: 0,
            expanded: 0,
            reason: Some("start or goal is solid".into()),
        });
    }

    let dirs: &[(i32, i32, i32)] = if params.allow_diagonal {
        &[
            (1, 0, 10),
            (-1, 0, 10),
            (0, 1, 10),
            (0, -1, 10),
            (1, 1, 14),
            (-1, 1, 14),
            (1, -1, 14),
            (-1, -1, 14),
        ]
    } else {
        &[(1, 0, 10), (-1, 0, 10), (0, 1, 10), (0, -1, 10)]
    };

    let mut open = BinaryHeap::new();
    let mut g_score: HashMap<[i32; 2], i32> = HashMap::new();
    let mut came_from: HashMap<[i32; 2], [i32; 2]> = HashMap::new();
    let mut expanded = 0usize;

    g_score.insert(params.start, 0);
    open.push(OpenNode {
        f: heuristic(params.start, params.goal, params.allow_diagonal),
        g: 0,
        pos: params.start,
    });

    while let Some(cur) = open.pop() {
        if cur.pos == params.goal {
            let mut path = vec![cur.pos];
            let mut p = cur.pos;
            while let Some(&prev) = came_from.get(&p) {
                path.push(prev);
                p = prev;
            }
            path.reverse();
            return Ok(FindPath2dResult {
                found: true,
                path,
                cost: cur.g,
                expanded,
                reason: None,
            });
        }
        if expanded >= params.max_nodes {
            break;
        }
        if g_score.get(&cur.pos).is_some_and(|&best| cur.g > best) {
            continue;
        }
        expanded += 1;
        for &(dx, dy, step_cost) in dirs {
            let next = [cur.pos[0] + dx, cur.pos[1] + dy];
            if !in_bounds(next) || map.is_solid(next[0], next[1]) {
                continue;
            }
            let tentative = cur.g + step_cost;
            if g_score.get(&next).is_none_or(|&old| tentative < old) {
                came_from.insert(next, cur.pos);
                g_score.insert(next, tentative);
                open.push(OpenNode {
                    f: tentative + heuristic(next, params.goal, params.allow_diagonal),
                    g: tentative,
                    pos: next,
                });
            }
        }
    }

    Ok(FindPath2dResult {
        found: false,
        path: vec![],
        cost: 0,
        expanded,
        reason: None,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleHeightParams {
    #[serde(default)]
    pub heightmap: Option<EntityRef>,
    pub x: f32,
    pub z: f32,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SampleHeightResult {
    pub hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
}

fn sample_height(ctx: &mut EngineCtx, params: SampleHeightParams) -> Result<SampleHeightResult> {
    if !params.x.is_finite() || !params.z.is_finite() {
        return Err(EngineError::invalid_params("x and z must be finite"));
    }
    let world = ctx.world();
    let targets: Vec<Entity> = match &params.heightmap {
        Some(r) => vec![r.resolve(world)?],
        None => agent_entities(world),
    };
    for e in targets {
        if let Some(hm) = world.get::<PureHeightmap3d>(e)
            && let Some(h) = hm.sample_height(params.x, params.z)
        {
            return Ok(SampleHeightResult {
                hit: true,
                entity: Some(entity_id::encode(e)),
                key: world.get::<PureEntityKey>(e).map(|k| k.0.clone()),
                height: Some(h),
            });
        }
    }
    Ok(SampleHeightResult {
        hit: false,
        entity: None,
        key: None,
        height: None,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindPath3dParams {
    pub heightmap: EntityRef,
    pub start: [i32; 2],
    pub goal: [i32; 2],
    #[serde(default)]
    pub max_slope: Option<f32>,
    #[serde(default = "default_true")]
    pub allow_diagonal: bool,
    #[serde(default = "default_max_nodes")]
    pub max_nodes: usize,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FindPath3dResult {
    pub found: bool,
    pub path: Vec<[f32; 3]>,
    pub cells: Vec<[i32; 2]>,
    pub cost: i32,
    pub expanded: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn find_path_3d(ctx: &mut EngineCtx, params: FindPath3dParams) -> Result<FindPath3dResult> {
    let ent = params.heightmap.resolve(ctx.world())?;
    let hm = ctx
        .world()
        .get::<PureHeightmap3d>(ent)
        .cloned()
        .ok_or_else(|| EngineError::invalid_state("entity has no PureHeightmap3d component"))?;
    let w = hm.cols() as i32;
    let h = hm.rows() as i32;
    let in_bounds = |p: [i32; 2]| p[0] >= 0 && p[1] >= 0 && p[0] < w && p[1] < h;
    if !in_bounds(params.start) || !in_bounds(params.goal) {
        return Ok(FindPath3dResult {
            found: false,
            path: vec![],
            cells: vec![],
            cost: 0,
            expanded: 0,
            reason: Some("start or goal out of bounds".into()),
        });
    }
    let max_slope = params.max_slope.unwrap_or(f32::INFINITY).max(0.0);
    let dirs: &[(i32, i32, i32)] = if params.allow_diagonal {
        &[
            (1, 0, 10),
            (-1, 0, 10),
            (0, 1, 10),
            (0, -1, 10),
            (1, 1, 14),
            (-1, 1, 14),
            (1, -1, 14),
            (-1, -1, 14),
        ]
    } else {
        &[(1, 0, 10), (-1, 0, 10), (0, 1, 10), (0, -1, 10)]
    };

    let mut open = BinaryHeap::new();
    let mut g_score: HashMap<[i32; 2], i32> = HashMap::new();
    let mut came_from: HashMap<[i32; 2], [i32; 2]> = HashMap::new();
    let mut expanded = 0usize;
    g_score.insert(params.start, 0);
    open.push(OpenNode {
        f: heuristic(params.start, params.goal, params.allow_diagonal),
        g: 0,
        pos: params.start,
    });

    while let Some(cur) = open.pop() {
        if cur.pos == params.goal {
            let mut cells = vec![cur.pos];
            let mut p = cur.pos;
            while let Some(&prev) = came_from.get(&p) {
                cells.push(prev);
                p = prev;
            }
            cells.reverse();
            let path = cells
                .iter()
                .filter_map(|&[gx, gz]| hm.cell_world_pos(gx, gz))
                .collect();
            return Ok(FindPath3dResult {
                found: true,
                path,
                cells,
                cost: cur.g,
                expanded,
                reason: None,
            });
        }
        if expanded >= params.max_nodes {
            break;
        }
        if g_score.get(&cur.pos).is_some_and(|&best| cur.g > best) {
            continue;
        }
        expanded += 1;
        let Some(cur_pos) = hm.cell_world_pos(cur.pos[0], cur.pos[1]) else {
            continue;
        };
        for &(dx, dy, step_cost) in dirs {
            let next = [cur.pos[0] + dx, cur.pos[1] + dy];
            if !in_bounds(next) {
                continue;
            }
            let Some(next_pos) = hm.cell_world_pos(next[0], next[1]) else {
                continue;
            };
            let elev_diff = (next_pos[1] - cur_pos[1]).abs();
            if elev_diff > max_slope {
                continue;
            }
            let slope_penalty = (elev_diff * 5.0).round() as i32;
            let tentative = cur.g + step_cost + slope_penalty;
            if g_score.get(&next).is_none_or(|&old| tentative < old) {
                came_from.insert(next, cur.pos);
                g_score.insert(next, tentative);
                open.push(OpenNode {
                    f: tentative + heuristic(next, params.goal, params.allow_diagonal),
                    g: tentative,
                    pos: next,
                });
            }
        }
    }

    Ok(FindPath3dResult {
        found: false,
        path: vec![],
        cells: vec![],
        cost: 0,
        expanded,
        reason: None,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<Raycast2dParams, Raycast2dResult>(
            "spatial.raycast_2d",
            "Cast a 2D ray against PureCollider2d and PureTilemap2d solid tiles",
        )
        .danger(Danger::ReadOnly)
        .example(
            "rightward ray",
            json!({ "origin": [0, 0], "direction": [1, 0], "max_distance": 500 }),
        )
        .handler(raycast_2d);
    registry
        .capability::<Raycast3dParams, Raycast3dResult>(
            "spatial.raycast_3d",
            "Cast a 3D ray against PureCollider3d and PureHeightmap3d volumes",
        )
        .danger(Danger::ReadOnly)
        .example(
            "forward ray",
            json!({ "origin": [0, 0, 5], "direction": [0, 0, -1], "max_distance": 100 }),
        )
        .handler(raycast_3d);
    registry
        .capability::<OverlapCircleParams, OverlapResult>(
            "spatial.overlap_circle",
            "Find PureCollider2d entities overlapping a 2D circle",
        )
        .danger(Danger::ReadOnly)
        .example("circle query", json!({ "center": [0, 0], "radius": 32 }))
        .handler(overlap_circle);
    registry
        .capability::<OverlapSphereParams, OverlapResult>(
            "spatial.overlap_sphere",
            "Find PureCollider3d entities overlapping a 3D sphere",
        )
        .danger(Danger::ReadOnly)
        .example("sphere query", json!({ "center": [0, 0, 0], "radius": 2 }))
        .handler(overlap_sphere);
    registry
        .capability::<NearestParams, NearestResult>(
            "spatial.nearest",
            "Find closest entities to a world point sorted by distance",
        )
        .danger(Danger::ReadOnly)
        .example("nearest entity", json!({ "origin": [0, 0, 0], "limit": 5 }))
        .handler(nearest);
    registry
        .capability::<FindPath2dParams, FindPath2dResult>(
            "spatial.find_path_2d",
            "Deterministic A* grid pathfinding over a PureTilemap2d entity",
        )
        .danger(Danger::ReadOnly)
        .example(
            "grid path",
            json!({ "tilemap": "1v0", "start": [0, 0], "goal": [3, 2] }),
        )
        .handler(find_path_2d);
    registry
        .capability::<SampleHeightParams, SampleHeightResult>(
            "spatial.sample_height",
            "Bilinearly sample terrain height from a PureHeightmap3d entity",
        )
        .danger(Danger::ReadOnly)
        .example("sample origin", json!({ "x": 0.0, "z": 0.0 }))
        .handler(sample_height);
    registry
        .capability::<FindPath3dParams, FindPath3dResult>(
            "spatial.find_path_3d",
            "Deterministic A* terrain pathfinding over a PureHeightmap3d entity",
        )
        .danger(Danger::ReadOnly)
        .example(
            "terrain path",
            json!({ "heightmap": "1v0", "start": [0, 0], "goal": [2, 2], "max_slope": 2.0 }),
        )
        .handler(find_path_3d);
}
