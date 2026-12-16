//! Axis-aligned 2D overlap queries over explicitly declared colliders.

use crate::{
    caps::{EntityRef, Result, components, types, world::agent_entities},
    ctx::EngineCtx,
    entity_id,
};
use bevy::{ecs::reflect::ReflectComponent, reflect::std_traits::ReflectDefault};
use bevy::{
    ecs::{entity::Entity, hierarchy::ChildOf, world::World},
    math::{Mat4, Vec2, Vec3},
    prelude::{Aabb2d, Component, IntersectsVolume, Reflect},
};
use pure_spec::{EngineError, json, registry::Danger};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A local rectangle measured in world units before applying the entity's transform.
#[derive(Component, Reflect, Default, Clone, Debug)]
#[reflect(Component, Default, Clone)]
pub struct PureCollider2d {
    pub size: [f32; 2],
    pub offset: [f32; 2],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OverlapParams {
    entity: EntityRef,
    #[serde(default)]
    with: Vec<String>,
    #[serde(default)]
    without: Vec<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "limit")]
    limit: usize,
}

fn limit() -> usize {
    100
}

#[derive(Serialize, JsonSchema)]
struct OverlapResult {
    count: usize,
    entities: Vec<String>,
}

fn bounds(world: &mut World, entity: Entity) -> Result<Aabb2d> {
    let collider = world
        .get::<PureCollider2d>(entity)
        .cloned()
        .ok_or_else(|| EngineError::invalid_state("entity has no PureCollider2d"))?;
    if collider.size.iter().any(|v| !v.is_finite() || *v <= 0.0)
        || collider.offset.iter().any(|v| !v.is_finite())
    {
        return Err(EngineError::invalid_params(
            "PureCollider2d size must be positive and all values must be finite",
        ));
    }
    {
        let mut current = Some(entity);
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = current {
            if !seen.insert(id) {
                return Err(EngineError::invalid_state(
                    "entity hierarchy contains a cycle",
                ));
            }
            current = world.get::<ChildOf>(id).map(ChildOf::parent);
        }
    }
    let transform = {
        use bevy::ecs::system::SystemState;
        use bevy::transform::helper::TransformHelper;
        let mut state = SystemState::<TransformHelper>::new(world);
        let helper = match state.get_mut(world) {
            Ok(h) => h,
            Err(_) => {
                return Ok(Aabb2d {
                    min: Vec2::splat(f32::INFINITY),
                    max: Vec2::splat(f32::NEG_INFINITY),
                });
            }
        };
        match helper.compute_global_transform(entity) {
            Ok(gt) => gt.to_matrix(),
            Err(_) => world
                .get::<bevy::prelude::GlobalTransform>(entity)
                .map(|gt| gt.to_matrix())
                .unwrap_or(Mat4::IDENTITY),
        }
    };
    let half = Vec2::from_array(collider.size) * 0.5;
    let center = Vec2::from_array(collider.offset);
    let mut min = Vec2::splat(f32::INFINITY);
    let mut max = Vec2::splat(f32::NEG_INFINITY);
    for point in [
        Vec2::new(-half.x, -half.y),
        Vec2::new(-half.x, half.y),
        Vec2::new(half.x, -half.y),
        Vec2::new(half.x, half.y),
    ] {
        let p = transform
            .transform_point3(Vec3::new(center.x + point.x, center.y + point.y, 0.0))
            .truncate();
        min = min.min(p);
        max = max.max(p);
    }
    Ok(Aabb2d { min, max })
}

fn overlap(ctx: &mut EngineCtx, params: OverlapParams) -> Result<OverlapResult> {
    let entity = params.entity.resolve(ctx.world())?;
    let types = types(ctx.world());
    let world = ctx.world();
    let target = bounds(world, entity)?;
    let with = components::classify_names(&types, world, params.with.iter().map(String::as_str))?;
    let without =
        components::classify_names(&types, world, params.without.iter().map(String::as_str))?;
    let mut found = Vec::new();
    for other in agent_entities(world) {
        if other == entity || world.get::<PureCollider2d>(other).is_none() {
            continue;
        }
        if !with
            .iter()
            .all(|(n, c)| components::has_class(world, other, c, n))
            || without
                .iter()
                .any(|(n, c)| components::has_class(world, other, c, n))
        {
            continue;
        }
        if target.intersects(&bounds(world, other)?) {
            found.push(entity_id::encode(other));
        }
    }
    found.sort();
    let count = found.len();
    let entities = found
        .into_iter()
        .skip(params.offset)
        .take(params.limit)
        .collect();
    Ok(OverlapResult { count, entities })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<OverlapParams, OverlapResult>(
            "collision.overlap_2d",
            "Find overlapping 2D collider rectangles",
        )
        .danger(Danger::ReadOnly)
        .example("find overlaps", json!({"entity":"1v0"}))
        .handler(overlap);
}
