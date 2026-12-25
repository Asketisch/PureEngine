//! Components through reflection — the machinery shared by `world.*`, `scene.*` and `asset.*`.
//!
//! A component name in JSON resolves to one of two things:
//!
//! * **Rust** — a registered component type (`Transform`, `Mesh3d`). It is built from JSON
//!   through [`Codec`]: default value + patch, entities and asset handles resolved.
//! * **Script** — any other identifier: plain JSON kept in [`ScriptComponents`].
//!
//! Names and values are always resolved *before* anything is written ([`classify_names`],
//! [`build`], [`prepare`]), so one bad name or value leaves the world untouched.

use std::collections::BTreeMap;

use bevy::{
    ecs::{entity::Entity, reflect::ReflectComponent, world::World},
    reflect::{Reflect, TypeRegistration},
};
use serde_json::{Value, json};

use pure_spec::{EngineError, ErrorCode};

use crate::{
    caps::{Types, registry::INTERNAL_COMPONENTS},
    reflect_json::Codec,
    script_components::{ScriptComponents, looks_like_typo, valid_name},
    type_index::{TypeEntry, TypeKind},
};

/// What a component name turned out to be.
#[derive(Debug, Clone, Copy)]
pub enum Class<'a> {
    /// A registered Rust component, live in this world.
    Rust(&'a TypeEntry),
    /// A script component: plain JSON on the entity.
    Script,
}

impl Class<'_> {
    pub fn is_script(&self) -> bool {
        matches!(self, Self::Script)
    }
}

/// Resolve one component name. `script:` prefix forces script channel;
/// explicit INTERNAL_COMPONENTS members fall back to script channel.
pub fn classify<'t>(types: &'t Types, world: &World, name: &str) -> Result<Class<'t>, EngineError> {
    if let Some(rest) = name.strip_prefix("script:") {
        if valid_name(rest) {
            return Ok(Class::Script);
        }
        return Err(EngineError::param_error(
            "components",
            format!("invalid script component name `{name}`"),
            None,
        ));
    }
    if crate::caps::registry::INTERNAL_COMPONENTS.contains(&name) {
        return Ok(Class::Script);
    }
    match types.index.resolve(name) {
        Ok(entry) => {
            if entry.kind == TypeKind::Resource {
                let hint = (world.components().get_id(entry.type_id).is_some()).then(|| {
                    format!(
                        "read it with `world.get_resource {{ \"name\": \"{}\" }}`",
                        entry.name
                    )
                });
                return Err(EngineError::param_error(
                    "components",
                    format!("`{}` is a resource, not a component", entry.name),
                    hint,
                ));
            }
            if entry.kind != TypeKind::Component {
                return Err(EngineError::param_error(
                    "components",
                    format!(
                        "`{}` is a {} and cannot be put on an entity",
                        entry.name,
                        kind_label(entry.kind)
                    ),
                    Some("list components with `registry.components`".into()),
                ));
            }
            if world.components().get_id(entry.type_id).is_none() {
                // On-demand: any ReflectComponent type may be used; registration
                // happens at write time via ReflectComponent (see write_all).
                // Only types without ReflectComponent data are truly unavailable.
                let has_reflect = types
                    .read()
                    .get(entry.type_id)
                    .and_then(|r| r.data::<bevy::ecs::reflect::ReflectComponent>())
                    .is_some();
                if !has_reflect {
                    return Err(EngineError::invalid_state(format!(
                        "component `{}` is not available in this build or mode",
                        entry.name
                    ))
                    .with_hint("it may need a renderer: run with `--headless` or a window"));
                }
            }
            Ok(Class::Rust(entry))
        }
        // Not a registered type: a script component, unless the name is unusable or a typo.
        Err(_) => {
            if !valid_name(name) {
                return Err(EngineError::param_error(
                    "components",
                    format!(
                        "`{name}` is not a known component; new (script) component names must be identifiers: letters, digits and `_`"
                    ),
                    Some("list the built-ins with `registry.components`".into()),
                ));
            }
            if looks_like_typo(types.index.similarity(name))
                && let Some(best) = types.index.suggest(name, 1).first()
            {
                return Err(EngineError::new(
                    ErrorCode::NotFound,
                    format!("`{name}` is not a component; did you mean `{best}`?"),
                )
                .with_hint(format!(
                    "use `{best}` for the built-in, or pick a less similar name to create a script component"
                ))
                .with_details(json!({ "kind": "component", "value": name, "suggestions": [best] })));
            }
            Ok(Class::Script)
        }
    }
}

/// Resolve several component names at once, in order.
pub fn classify_names<'a>(
    types: &'a Types,
    world: &World,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<(&'a str, Class<'a>)>, EngineError> {
    names
        .into_iter()
        .map(|name| Ok((name, classify(types, world, name)?)))
        .collect()
}

/// Resolve every name of a components map, in map order.
pub fn classify_map<'t, 'c>(
    types: &'t Types,
    world: &World,
    components: &'c BTreeMap<String, Value>,
) -> Result<Vec<(&'c str, Class<'t>)>, EngineError> {
    components
        .keys()
        .map(|name| Ok((name.as_str(), classify(types, world, name)?)))
        .collect()
}

fn kind_label(kind: TypeKind) -> &'static str {
    match kind {
        TypeKind::Component => "component",
        TypeKind::Resource => "resource",
        TypeKind::Message => "message",
        TypeKind::Type => "plain type",
    }
}

fn registration<'a>(
    guard: &'a bevy::reflect::TypeRegistry,
    entry: &TypeEntry,
) -> Result<&'a TypeRegistration, EngineError> {
    guard
        .get(entry.type_id)
        .ok_or_else(|| EngineError::internal(format!("`{}` is not registered", entry.name)))
}

fn reflect_component<'a>(
    guard: &'a bevy::reflect::TypeRegistry,
    entry: &TypeEntry,
) -> Result<&'a ReflectComponent, EngineError> {
    registration(guard, entry)?
        .data::<ReflectComponent>()
        .ok_or_else(|| {
            EngineError::internal(format!("`{}` cannot be used as a component", entry.name))
        })
}

fn stale(entity: Entity) -> EngineError {
    EngineError::new(
        ErrorCode::StaleEntity,
        format!(
            "entity {} no longer exists (it was despawned)",
            crate::entity_id::encode(entity)
        ),
    )
    .with_hint("re-run `world.entities` or `world.query` to refresh the id")
}

/// Build a fresh component value from JSON (defaults + patch).
pub fn build(
    world: &World,
    types: &Types,
    entry: &TypeEntry,
    json: &Value,
) -> Result<Box<dyn Reflect>, EngineError> {
    let guard = types.read();
    let info = registration(&guard, entry)?.type_info();
    Codec::new(&guard).new_value(world, info, json, &entry.name)
}

/// The value to write for `entity`: its current component patched with `json` (fields left
/// out keep their values), or a fresh one when the entity does not have it yet.
pub fn prepare(
    world: &World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
    json: &Value,
) -> Result<Box<dyn Reflect>, EngineError> {
    let Some(mut value) = current(world, types, entity, entry)? else {
        return build(world, types, entry, json);
    };
    let guard = types.read();
    let info = registration(&guard, entry)?.type_info();
    let codec = Codec::new(&guard);
    let mut handles = Vec::new();
    let resolved = codec.resolve_refs(world, info, json, &entry.name, &mut handles)?;
    codec.apply(
        value.as_partial_reflect_mut(),
        &resolved,
        &entry.name,
        &handles,
    )?;
    Ok(value)
}

/// Does the entity have this Rust component?
pub fn has(world: &World, entry: &TypeEntry, entity: Entity) -> bool {
    world
        .get_entity(entity)
        .is_ok_and(|entity_ref| entity_ref.contains_type_id(entry.type_id))
}

/// JSON of one Rust component of `entity`, or `None` when the entity does not have it.
pub fn read(
    world: &World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
) -> Result<Option<Value>, EngineError> {
    read_with_precision(world, types, entity, entry, false)
}

/// Lossless JSON of one Rust component (no 6-decimal float trimming) for checkpoints and hashing.
pub fn read_exact(
    world: &World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
) -> Result<Option<Value>, EngineError> {
    read_with_precision(world, types, entity, entry, true)
}

fn read_with_precision(
    world: &World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
    exact: bool,
) -> Result<Option<Value>, EngineError> {
    let Ok(entity_ref) = world.get_entity(entity) else {
        return Err(stale(entity));
    };
    let guard = types.read();
    let Some(value) = reflect_component(&guard, entry)?.reflect(entity_ref) else {
        return Ok(None);
    };
    let codec = if exact {
        Codec::new_exact(&guard)
    } else {
        Codec::new(&guard)
    };
    Ok(Some(codec.to_json(world, value, &entry.name)?))
}

/// A copy of the component's current value, when the entity has it.
pub fn current(
    world: &World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
) -> Result<Option<Box<dyn Reflect>>, EngineError> {
    let Ok(entity_ref) = world.get_entity(entity) else {
        return Err(stale(entity));
    };
    let guard = types.read();
    match reflect_component(&guard, entry)?.reflect(entity_ref) {
        Some(value) => value.reflect_clone().map(Some).map_err(|_| {
            EngineError::internal(format!(
                "`{}` cannot be cloned through reflection",
                entry.name
            ))
        }),
        None => Ok(None),
    }
}

/// Write prepared component values. Nothing here can fail except a despawn in between.
pub fn write_all(
    world: &mut World,
    types: &Types,
    entity: Entity,
    values: &[(&TypeEntry, Box<dyn Reflect>)],
) -> Result<(), EngineError> {
    if values.is_empty() {
        return Ok(());
    }
    let guard = types.read();
    // On-demand registration for cold ReflectComponent types.
    for (entry, _) in values {
        if world.components().get_id(entry.type_id).is_none() {
            let _ = reflect_component(&guard, entry)?.register_component(world);
        }
    }
    let mut target = world.get_entity_mut(entity).map_err(|_| stale(entity))?;
    for (entry, value) in values {
        reflect_component(&guard, entry)?.insert(&mut target, value.as_ref(), &guard);
    }
    Ok(())
}

/// Write one named component onto an entity (patch of the current value, or a fresh one).
pub fn set_one(
    world: &mut World,
    types: &Types,
    entity: Entity,
    name: &str,
    json: &Value,
) -> Result<(), EngineError> {
    match classify(types, world, name)? {
        Class::Rust(entry) => {
            let value = prepare(world, types, entity, entry, json)?;
            write_all(world, types, entity, &[(entry, value)])
        }
        Class::Script => write_scripts(world, entity, std::iter::once((name, json))),
    }
}

/// Build a typed value (a message, an asset) from JSON through the codec.
pub fn build_typed<T: Reflect + Clone>(
    world: &World,
    types: &Types,
    json: &Value,
    name: &str,
) -> Result<T, EngineError> {
    let type_id = std::any::TypeId::of::<T>();
    let guard = types.read();
    let registration = guard
        .get(type_id)
        .ok_or_else(|| EngineError::internal(format!("`{name}` is not registered")))?;
    let value = Codec::new(&guard).new_value(world, registration.type_info(), json, name)?;
    value
        .as_any()
        .downcast_ref::<T>()
        .cloned()
        .ok_or_else(|| EngineError::internal(format!("`{name}` did not build into its own type")))
}

/// Remove a Rust component. Returns whether the entity had it. A component another
/// component on the entity requires cannot be removed alone.
/// Pre-check a batch removal: fails if any target is required by a component
/// that is NOT itself in the removal set. Call before removing anything.
pub fn check_removable(
    world: &World,
    types: &Types,
    entity: Entity,
    targets: &[&TypeEntry],
) -> Result<(), EngineError> {
    let removing: Vec<std::any::TypeId> = targets.iter().map(|e| e.type_id).collect();
    let entity_ref = world.get_entity(entity).map_err(|_| stale(entity))?;
    for entry in targets {
        let Some(component_id) = world.components().get_id(entry.type_id) else {
            continue;
        };
        if !entity_ref.contains_id(component_id) {
            continue;
        }
        for &other_id in entity_ref.archetype().components() {
            if other_id == component_id {
                continue;
            }
            let Some(info) = world.components().get_info(other_id) else {
                continue;
            };
            let Some(other_tid) = info.type_id() else {
                continue;
            };
            if removing.contains(&other_tid) {
                continue;
            }
            if info
                .required_components()
                .iter_ids()
                .any(|id| id == component_id)
            {
                let other = type_name(types, world, other_id);
                return Err(EngineError::invalid_state(format!(
                    "`{}` is required by `{}` on this entity and cannot be removed alone",
                    entry.name, other
                ))
                .with_hint(format!("remove or despawn `{other}` instead")));
            }
        }
    }
    Ok(())
}

pub fn remove(
    world: &mut World,
    types: &Types,
    entity: Entity,
    entry: &TypeEntry,
) -> Result<bool, EngineError> {
    let guard = types.read();
    let component = reflect_component(&guard, entry)?;
    let Some(component_id) = world.components().get_id(entry.type_id) else {
        return Ok(false);
    };
    {
        let entity_ref = world.get_entity(entity).map_err(|_| stale(entity))?;
        if !entity_ref.contains_id(component_id) {
            return Ok(false);
        }
        for &other_id in entity_ref.archetype().components() {
            if other_id == component_id {
                continue;
            }
            let requires = world.components().get_info(other_id).is_some_and(|info| {
                info.required_components()
                    .iter_ids()
                    .any(|id| id == component_id)
            });
            if requires {
                let other = type_name(types, world, other_id);
                return Err(EngineError::invalid_state(format!(
                    "`{}` is required by `{}` on this entity and cannot be removed alone",
                    entry.name, other
                ))
                .with_hint(format!("remove or despawn `{other}` instead")));
            }
        }
    }
    let mut target = world.get_entity_mut(entity).map_err(|_| stale(entity))?;
    component.remove(&mut target);
    Ok(true)
}

fn type_name(types: &Types, world: &World, id: bevy::ecs::component::ComponentId) -> String {
    world
        .components()
        .get_info(id)
        .and_then(|info| info.type_id())
        .and_then(|type_id| types.index.entry(type_id))
        .map(|entry| entry.name.clone())
        .unwrap_or_else(|| "another component".to_string())
}

// ------------------------------------------------------------------ script components

/// JSON of one script component of `entity`, when it has it.
pub fn read_script(world: &World, entity: Entity, name: &str) -> Option<Value> {
    world
        .get_entity(entity)
        .ok()?
        .get::<ScriptComponents>()?
        .0
        .get(name)
        .cloned()
}

/// Store script components on an entity (objects merge, other values replace).
pub fn write_scripts<'a>(
    world: &mut World,
    entity: Entity,
    entries: impl Iterator<Item = (&'a str, &'a Value)>,
) -> Result<(), EngineError> {
    let entries: Vec<(&str, &Value)> = entries.collect();
    if entries.is_empty() {
        return Ok(());
    }
    let mut target = world.get_entity_mut(entity).map_err(|_| stale(entity))?;
    if let Some(mut existing) = target.get_mut::<ScriptComponents>() {
        for (name, value) in entries {
            existing.set(name, value.clone());
        }
    } else {
        let mut components = ScriptComponents::default();
        for (name, value) in entries {
            components.set(name, value.clone());
        }
        target.insert(components);
    }
    Ok(())
}

/// Remove script components from an entity. Returns the names that were there.
pub fn remove_scripts(
    world: &mut World,
    entity: Entity,
    names: &[&str],
) -> Result<Vec<String>, EngineError> {
    let mut removed = Vec::new();
    let mut target = world.get_entity_mut(entity).map_err(|_| stale(entity))?;
    if let Some(mut existing) = target.get_mut::<ScriptComponents>() {
        for name in names {
            if existing.remove(name).is_some() {
                removed.push((*name).to_string());
            }
        }
    }
    Ok(removed)
}

// ------------------------------------------------------------------ either kind

/// Does the entity have a component of either kind?
pub fn has_class(world: &World, entity: Entity, class: &Class<'_>, name: &str) -> bool {
    match class {
        Class::Rust(entry) => has(world, entry, entity),
        Class::Script => read_script(world, entity, name).is_some(),
    }
}

/// The canonical spelling to report for a component: the Rust type's name, or the script
/// component's own name.
pub fn canonical(class: &Class<'_>, name: &str) -> String {
    match class {
        Class::Rust(entry) => entry.name.clone(),
        Class::Script => name.to_string(),
    }
}

/// JSON of named components the entity has, keyed by canonical name. Names the entity
/// lacks are returned separately.
pub fn read_named(
    world: &World,
    types: &Types,
    entity: Entity,
    names: &[String],
) -> Result<(BTreeMap<String, Value>, Vec<String>), EngineError> {
    read_named_with_precision(world, types, entity, names, false)
}

/// Lossless JSON of named components (exact float precision) for checkpoints and snapshots.
pub fn read_named_exact(
    world: &World,
    types: &Types,
    entity: Entity,
    names: &[String],
) -> Result<(BTreeMap<String, Value>, Vec<String>), EngineError> {
    read_named_with_precision(world, types, entity, names, true)
}

fn read_named_with_precision(
    world: &World,
    types: &Types,
    entity: Entity,
    names: &[String],
    exact: bool,
) -> Result<(BTreeMap<String, Value>, Vec<String>), EngineError> {
    let mut found = BTreeMap::new();
    let mut missing = Vec::new();
    for name in names {
        let class = classify(types, world, name)?;
        let value = match class {
            Class::Rust(entry) => {
                if exact {
                    read_exact(world, types, entity, entry)?
                } else {
                    read(world, types, entity, entry)?
                }
            }
            Class::Script => read_script(world, entity, name),
        };
        match value {
            Some(value) => {
                found.insert(canonical(&class, name), value);
            }
            None => missing.push(canonical(&class, name)),
        }
    }
    Ok((found, missing))
}

/// Names of the components an agent can see on `entity`: Rust components plus script
/// components. Implementation detail ([`INTERNAL_COMPONENTS`]) is left out unless `all`.
pub fn names_of(world: &World, types: &Types, entity: Entity, all: bool) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entity_ref) = world.get_entity(entity) {
        for &id in entity_ref.archetype().components() {
            let Some(entry) = world
                .components()
                .get_info(id)
                .and_then(|info| info.type_id())
                .and_then(|t| types.index.entry(t))
            else {
                continue;
            };
            if entry.kind != TypeKind::Component {
                continue;
            }
            if !all && INTERNAL_COMPONENTS.contains(&entry.name.as_str()) {
                continue;
            }
            names.push(entry.name.clone());
        }
    }
    if let Some(scripts) = world
        .get_entity(entity)
        .ok()
        .and_then(|e| e.get::<ScriptComponents>())
    {
        names.extend(scripts.names().map(str::to_string));
    }
    names
}

/// Resolve an optional parent reference.
pub fn resolve_parent(
    world: &World,
    parent: Option<super::EntityRef>,
) -> Result<Option<Entity>, EngineError> {
    parent.map(|reference| reference.resolve(world)).transpose()
}
