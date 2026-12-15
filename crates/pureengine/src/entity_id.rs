//! Entity references on the wire: `"<index>v<generation>"`, e.g. `"4v0"`.
//!
//! The generation makes stale references detectable: despawning entity 4 and reusing its
//! index yields `4v1`, so an old `"4v0"` fails with `STALE_ENTITY` instead of silently
//! addressing the wrong entity.

use bevy::ecs::{entity::Entity, world::World};
use serde_json::Value;

use pure_spec::{EngineError, ErrorCode, json};

/// Wire form of an entity reference.
pub fn encode(entity: Entity) -> String {
    format!("{}v{}", entity.index_u32(), entity.generation().to_bits())
}

/// True if `text` has the canonical `"<index>v<generation>"` shape.
pub fn is_canonical(text: &str) -> bool {
    parse_parts(text).is_some()
}

fn parse_parts(text: &str) -> Option<(u32, u32)> {
    let (index, generation) = text.split_once('v')?;
    let index: u32 = index.parse().ok()?;
    let generation: u32 = generation.parse().ok()?;
    Some((index, generation))
}

/// Build the entity from its parts, or `None` if the index is out of range.
pub fn from_parts(index: u32, generation: u32) -> Option<Entity> {
    let index = bevy::ecs::entity::EntityIndex::from_raw_u32(index)?;
    let generation = bevy::ecs::entity::EntityGeneration::from_bits(generation);
    Some(Entity::from_index_and_generation(index, generation))
}

/// What a JSON value asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntitySpec {
    /// Exact generation: must match or the entity is stale.
    Exact { index: u32, generation: u32 },
    /// `"4"` or `4`: whatever entity currently lives at that index.
    Current { index: u32 },
}

/// Parse a JSON entity reference. Accepts `"4v0"`, `"4"` and `4`.
pub fn parse(value: &Value) -> Result<EntitySpec, EngineError> {
    let invalid = || {
        EngineError::param_error(
            "entity",
            "expected an entity id such as \"4v0\" (see `world.entities`)",
            None,
        )
    };
    match value {
        Value::String(text) => {
            if let Some((index, generation)) = parse_parts(text) {
                return Ok(EntitySpec::Exact { index, generation });
            }
            if let Ok(index) = text.parse::<u32>() {
                return Ok(EntitySpec::Current { index });
            }
            Err(invalid())
        }
        Value::Number(number) => number
            .as_u64()
            .and_then(|index| u32::try_from(index).ok())
            .map(|index| EntitySpec::Current { index })
            .ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

/// Resolve a JSON entity reference against the world.
pub fn resolve(world: &World, value: &Value) -> Result<Entity, EngineError> {
    match parse(value)? {
        EntitySpec::Exact { index, generation } => {
            let entity = from_parts(index, generation).ok_or_else(|| {
                EngineError::param_error(
                    "entity",
                    format!("entity index {index} is out of range"),
                    None,
                )
            })?;
            if world.get_entity(entity).is_ok() {
                Ok(entity)
            } else {
                Err(stale(index, generation, world))
            }
        }
        EntitySpec::Current { index } => {
            let index_id =
                bevy::ecs::entity::EntityIndex::from_raw_u32(index).ok_or_else(|| {
                    EngineError::param_error(
                        "entity",
                        format!("entity index {index} is out of range"),
                        None,
                    )
                })?;
            // Whatever generation currently lives at that index.
            if world.entities().is_index_spawned(index_id) {
                Ok(world.entities().resolve_from_index(index_id))
            } else {
                Err(stale(index, 0, world))
            }
        }
    }
}

fn stale(index: u32, generation: u32, world: &World) -> EngineError {
    let mut err = EngineError::new(
        ErrorCode::StaleEntity,
        format!("entity {index}v{generation} no longer exists (it was despawned)"),
    )
    .with_hint("entity indexes are reused with a new generation; re-run `world.entities` or `world.query` to refresh the id");
    if let Some(index_id) = bevy::ecs::entity::EntityIndex::from_raw_u32(index)
        && world.entities().is_index_spawned(index_id)
    {
        err = err.with_details(
            json!({ "current": encode(world.entities().resolve_from_index(index_id)) }),
        );
    }
    err
}

/// Resolve an optional entity reference (`null` / missing → `None`).
pub fn resolve_opt(world: &World, value: Option<&Value>) -> Result<Option<Entity>, EngineError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => resolve(world, value).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_index_and_generation() {
        let mut world = World::new();
        let entity = world.spawn(()).id();
        let text = encode(entity);
        assert!(text.contains('v'), "{text}");
        assert_eq!(
            text,
            format!("{}v{}", entity.index_u32(), entity.generation().to_bits())
        );
        assert_eq!(resolve(&world, &json!(text)).unwrap(), entity);
        assert_eq!(resolve(&world, &json!(entity.index_u32())).unwrap(), entity);
        let index = entity.index_u32().to_string();
        assert_eq!(resolve(&world, &json!(index)).unwrap(), entity);
    }

    #[test]
    fn despawned_entities_are_stale() {
        let mut world = World::new();
        let entity = world.spawn(()).id();
        let text = encode(entity);
        world.despawn(entity);
        let err = resolve(&world, &json!(text)).unwrap_err();
        assert_eq!(err.code, ErrorCode::StaleEntity);
    }

    #[test]
    fn rejects_malformed_references() {
        assert!(parse(&json!("nope")).is_err());
        assert_eq!(
            parse(&json!("4v0")).unwrap(),
            EntitySpec::Exact {
                index: 4,
                generation: 0
            }
        );
        assert!(parse(&json!(true)).is_err());
        assert!(parse(&json!("-1")).is_err());
        assert_eq!(
            parse(&json!("12v3")).unwrap(),
            EntitySpec::Exact {
                index: 12,
                generation: 3
            }
        );
    }
}
