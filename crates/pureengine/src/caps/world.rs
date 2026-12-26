//! `world.*` — spawning, inspecting and editing entities.
//!
//! These capabilities are generic: they work for every registered component (through
//! reflection) and for script components (plain JSON). See [`super::components`] for how a
//! component name and value are resolved.

use std::collections::{BTreeMap, HashSet};

use bevy::{
    ecs::{entity::Entity, hierarchy::ChildOf, name::Name, world::World},
    prelude::Children,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, ErrorCode, registry::Danger};

use crate::{
    caps::{EntityRef, Result, Types, components, components::Class, types},
    ctx::EngineCtx,
    engine::EngineOwned,
    entity_id,
    project::permission,
    type_index::{TypeEntry, TypeKind},
};

fn default_limit() -> usize {
    200
}

fn default_query_limit() -> usize {
    100
}

fn default_true() -> bool {
    true
}

fn name_of(world: &World, entity: Entity) -> Option<String> {
    world
        .get_entity(entity)
        .ok()?
        .get::<Name>()
        .map(|name| name.as_str().to_string())
}

fn entity_row(world: &World, types: &Types, entity: Entity) -> EntityRow {
    let reference = world.get_entity(entity).ok();
    EntityRow {
        entity: entity_id::encode(entity),
        name: reference
            .and_then(|r| r.get::<Name>())
            .map(|n| n.as_str().to_string()),
        parent: reference
            .and_then(|r| r.get::<ChildOf>())
            .map(|c| entity_id::encode(c.parent())),
        children: reference
            .and_then(|r| r.get::<Children>())
            .map(|c| c.iter().copied().map(entity_id::encode).collect())
            .unwrap_or_default(),
        components: components::names_of(world, types, entity, false),
    }
}

fn missing(reference: &EntityRef) -> EngineError {
    EngineError::new(
        ErrorCode::StaleEntity,
        format!(
            "entity `{}` no longer exists (it was despawned)",
            reference.to_value()
        ),
    )
    .with_hint("re-run `world.entities` or `world.query` to refresh the id")
}

// ------------------------------------------------------------------ spawn / structure

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntityRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    /// Components on the entity, including the ones Bevy added automatically.
    pub components: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnParams {
    /// Components by type name. Unknown names become script components (plain JSON).
    /// Missing fields take their defaults, so every value is a patch.
    pub components: BTreeMap<String, Value>,
    /// Attach the new entity to this parent.
    #[serde(default)]
    pub parent: Option<EntityRef>,
    /// Shorthand for the `Name` component.
    #[serde(default)]
    pub name: Option<String>,
}

fn spawn(ctx: &mut EngineCtx, params: SpawnParams) -> Result<EntityRow> {
    {
        let limit = ctx.session().limits.max_entities;
        let used = ctx.world().entity_count() as u64;
        if used >= limit {
            return Err(EngineError::quota_exceeded(limit, used, 1, "entities"));
        }
    }
    let parent = components::resolve_parent(ctx.world(), params.parent)?;
    let types = types(ctx.world());
    let plan = components::classify_map(&types, ctx.world(), &params.components)?;
    // Prepare every Rust component before touching the world: a bad value leaves no entity.
    let mut prepared = Vec::new();
    for (name, class) in &plan {
        if let Class::Rust(entry) = class {
            let value = components::build(ctx.world(), &types, entry, &params.components[*name])?;
            prepared.push((*entry, value));
        }
    }
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    for (raw, class) in &plan {
        let canonical = components::canonical(class, raw);
        ctx.session()
            .experiments
            .check_component_write(&origin, &canonical)?;
    }
    let entity = ctx.world().spawn(()).id();
    components::write_all(ctx.world(), &types, entity, &prepared)?;
    let scripts = plan
        .iter()
        .filter(|&(_name, class)| class.is_script())
        .map(|(name, _class)| (*name, &params.components[*name]));
    components::write_scripts(ctx.world(), entity, scripts)?;
    crate::script::mark_owner(ctx, entity);
    if let Some(exp_id) = scope_exp.as_deref() {
        for (raw, class) in &plan {
            let canonical = components::canonical(class, raw);
            ctx.session().experiments.record_trace(
                &session_id,
                sim_step,
                world_rev,
                exp_id,
                pure_spec::flow_graph::TraceAction::ComponentWrite,
                &canonical,
            );
        }
    }
    {
        let mut target = ctx.world().get_entity_mut(entity).expect("just spawned");
        if let Some(name) = params.name.filter(|n| !n.is_empty()) {
            target.insert(Name::new(name));
        }
        if let Some(parent) = parent {
            target.insert(ChildOf(parent));
        }
    }
    Ok(entity_row(ctx.world(), &types, entity))
}

/// The entity and, depth-first, everything under it.
pub(super) fn descendants(world: &World, root: Entity) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(entity) = stack.pop() {
        out.push(entity);
        if let Some(children) = world
            .get_entity(entity)
            .ok()
            .and_then(|e| e.get::<Children>())
        {
            stack.extend(children.iter());
        }
    }
    out
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DespawnParams {
    pub entity: EntityRef,
    /// Also despawn the entity's descendants (default `true`).
    #[serde(default = "default_true")]
    pub recursive: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Despawned {
    pub despawned: u32,
}

fn despawn(ctx: &mut EngineCtx, params: DespawnParams) -> Result<Despawned> {
    let root = params.entity.resolve(ctx.world())?;
    let entities = if params.recursive {
        descendants(ctx.world(), root)
    } else {
        vec![root]
    };
    // Children first, so nothing is left pointing at a despawned parent.
    let mut count = 0;
    for entity in entities.into_iter().rev() {
        if ctx.world().despawn(entity) {
            count += 1;
        }
    }
    Ok(Despawned { despawned: count })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReparentParams {
    pub entity: EntityRef,
    /// New parent; `null` detaches the entity (makes it a root).
    #[serde(default)]
    pub parent: Option<EntityRef>,
}

fn reparent(ctx: &mut EngineCtx, params: ReparentParams) -> Result<EntityRow> {
    let entity = params.entity.resolve(ctx.world())?;
    let parent = components::resolve_parent(ctx.world(), params.parent)?;
    let types = types(ctx.world());
    {
        let mut target = ctx
            .world()
            .get_entity_mut(entity)
            .map_err(|_| missing(&params.entity))?;
        match parent {
            Some(parent) => {
                target.insert(ChildOf(parent));
            }
            None => {
                target.remove::<ChildOf>();
            }
        }
    }
    Ok(entity_row(ctx.world(), &types, entity))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClearParams {
    /// Entities to keep.
    #[serde(default)]
    pub except: Vec<EntityRef>,
}

/// Despawn every entity the agent created. Entities the engine itself owns and resources
/// are left alone.
fn clear(ctx: &mut EngineCtx, params: ClearParams) -> Result<Despawned> {
    let keep: HashSet<Entity> = params
        .except
        .iter()
        .map(|r| r.resolve(ctx.world()))
        .collect::<Result<_>>()?;
    let victims: Vec<Entity> = agent_entities(ctx.world())
        .into_iter()
        .filter(|e| !keep.contains(e))
        .collect();
    let mut count = 0;
    for entity in victims {
        if ctx.world().despawn(entity) {
            count += 1;
        }
    }
    Ok(Despawned { despawned: count })
}

// ------------------------------------------------------------------ filters

/// A compiled `with` / `without` filter.
struct Filter<'a> {
    with: Vec<(&'a str, Class<'a>)>,
    without: Vec<(&'a str, Class<'a>)>,
}

impl Filter<'_> {
    fn matches(&self, world: &World, entity: Entity) -> bool {
        self.with
            .iter()
            .all(|(name, class)| components::has_class(world, entity, class, name))
            && self
                .without
                .iter()
                .all(|(name, class)| !components::has_class(world, entity, class, name))
    }
}

fn compile<'a>(
    types: &'a Types,
    world: &World,
    with: &'a [String],
    without: &'a [String],
) -> Result<Filter<'a>> {
    Ok(Filter {
        with: components::classify_names(types, world, with.iter().map(String::as_str))?,
        without: components::classify_names(types, world, without.iter().map(String::as_str))?,
    })
}

/// Entities an agent should see: not engine-owned, not observers, not the entities backing resources.
pub(crate) fn agent_entities(world: &World) -> Vec<Entity> {
    let resources: HashSet<Entity> = world
        .resource_entities()
        .iter()
        .map(|(_, entity)| entity)
        .collect();
    world
        .iter_entities()
        .filter(|reference| {
            !reference.contains::<EngineOwned>()
                && !reference.contains::<bevy::ecs::observer::Observer>()
                && !resources.contains(&reference.id())
        })
        .map(|reference| reference.id())
        .collect()
}

fn matching(ctx: &mut EngineCtx, _types: &Types, filter: &Filter<'_>) -> Result<Vec<Entity>> {
    let world: &World = ctx.world();
    Ok(agent_entities(world)
        .into_iter()
        .filter(|entity| filter.matches(world, *entity))
        .collect())
}

fn page<T>(rows: Vec<T>, offset: usize, limit: usize) -> (usize, Vec<T>) {
    let count = rows.len();
    let mut rows = rows;
    if offset > 0 {
        rows.drain(..offset.min(count));
    }
    rows.truncate(limit);
    (count, rows)
}

// ------------------------------------------------------------------ listing / reading

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntitiesParams {
    /// Only entities whose `Name` contains this text (case-insensitive).
    #[serde(default)]
    pub name: Option<String>,
    /// Only entities that have this component.
    #[serde(default)]
    pub component: Option<String>,
    /// Only direct children of this entity.
    #[serde(default)]
    pub parent: Option<EntityRef>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntitiesResult {
    /// Matches before `limit`/`offset`.
    pub count: usize,
    pub entities: Vec<EntityRow>,
}

fn entities(ctx: &mut EngineCtx, params: EntitiesParams) -> Result<EntitiesResult> {
    let types = types(ctx.world());
    let needle = params.name.as_deref().map(str::to_ascii_lowercase);
    let component = params
        .component
        .as_deref()
        .map(|name| components::classify(&types, ctx.world(), name))
        .transpose()?;
    let parent = components::resolve_parent(ctx.world(), params.parent)?;
    let world: &World = ctx.world();
    let rows: Vec<EntityRow> = agent_entities(world)
        .into_iter()
        .filter(|entity| {
            needle.as_ref().is_none_or(|n| {
                name_of(world, *entity).is_some_and(|name| name.to_ascii_lowercase().contains(n))
            })
        })
        .filter(|entity| {
            parent.is_none_or(|parent| {
                world
                    .get_entity(*entity)
                    .is_ok_and(|e| e.get::<ChildOf>().is_some_and(|c| c.parent() == parent))
            })
        })
        .filter(|entity| {
            component.as_ref().is_none_or(|class| {
                components::has_class(
                    world,
                    *entity,
                    class,
                    params.component.as_deref().unwrap_or_default(),
                )
            })
        })
        .map(|entity| entity_row(world, &types, entity))
        .collect();
    let (count, entities) = page(rows, params.offset, params.limit);
    Ok(EntitiesResult { count, entities })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetParams {
    pub entity: EntityRef,
    /// Components to read. Default: every component on the entity.
    #[serde(default)]
    pub components: Vec<String>,
    /// Include implementation-detail components too.
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntityData {
    pub entity: String,
    /// Component values keyed by canonical name.
    pub components: BTreeMap<String, Value>,
    /// Requested components the entity does not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

fn get(ctx: &mut EngineCtx, params: GetParams) -> Result<EntityData> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    let entity = params.entity.resolve(ctx.world())?;
    let types = types(ctx.world());
    let names = {
        let world: &World = ctx.world();
        if params.components.is_empty() {
            components::names_of(world, &types, entity, params.all)
        } else {
            params.components
        }
    };
    for name in &names {
        ctx.session()
            .experiments
            .check_component_read(&origin, name)?;
    }
    let (components, missing) = {
        let world: &World = ctx.world();
        components::read_named(world, &types, entity, &names)?
    };
    if let Some(exp_id) = scope_exp.as_deref() {
        for name in &names {
            ctx.session().experiments.record_trace(
                &session_id,
                sim_step,
                world_rev,
                exp_id,
                pure_spec::flow_graph::TraceAction::ComponentRead,
                name,
            );
        }
    }
    Ok(EntityData {
        entity: entity_id::encode(entity),
        components,
        missing,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParams {
    pub entity: EntityRef,
    /// Components to write. Missing fields keep their current values.
    pub components: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Changed {
    pub entity: String,
    /// Components that were written, by canonical name.
    pub changed: Vec<String>,
}

fn set(ctx: &mut EngineCtx, params: SetParams) -> Result<Changed> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    let entity = params.entity.resolve(ctx.world())?;
    let types = types(ctx.world());
    let plan = components::classify_map(&types, ctx.world(), &params.components)?;
    for (raw, class) in &plan {
        let canonical = components::canonical(class, raw);
        ctx.session()
            .experiments
            .check_component_write(&origin, &canonical)?;
    }
    // Prepare everything first: a bad value changes nothing.
    let mut prepared = Vec::new();
    for (name, class) in &plan {
        if let Class::Rust(entry) = class {
            let value = components::prepare(
                ctx.world(),
                &types,
                entity,
                entry,
                &params.components[*name],
            )?;
            prepared.push((*entry, value));
        }
    }
    components::write_all(ctx.world(), &types, entity, &prepared)?;
    let scripts = plan
        .iter()
        .filter(|&(_name, class)| class.is_script())
        .map(|(name, _class)| (*name, &params.components[*name]));
    components::write_scripts(ctx.world(), entity, scripts)?;
    let changed: Vec<String> = plan
        .iter()
        .map(|(name, class)| components::canonical(class, name))
        .collect();
    if let Some(exp_id) = scope_exp.as_deref() {
        for name in &changed {
            ctx.session().experiments.record_trace(
                &session_id,
                sim_step,
                world_rev,
                exp_id,
                pure_spec::flow_graph::TraceAction::ComponentWrite,
                name,
            );
        }
    }
    Ok(Changed {
        entity: entity_id::encode(entity),
        changed,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveParams {
    pub entity: EntityRef,
    pub components: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Removed {
    pub entity: String,
    pub removed: Vec<String>,
    /// Components the entity did not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

fn remove(ctx: &mut EngineCtx, params: RemoveParams) -> Result<Removed> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    let entity = params.entity.resolve(ctx.world())?;
    let types = types(ctx.world());
    let plan = components::classify_names(
        &types,
        ctx.world(),
        params.components.iter().map(String::as_str),
    )?;
    for (raw, class) in &plan {
        let canonical = components::canonical(class, raw);
        ctx.session()
            .experiments
            .check_component_write(&origin, &canonical)?;
    }
    // Atomic batch: check every required-by constraint before removing anything.
    let rust_entries: Vec<&TypeEntry> = plan
        .iter()
        .filter_map(|(_, c)| {
            if let Class::Rust(e) = c {
                Some(*e)
            } else {
                None
            }
        })
        .collect();
    components::check_removable(ctx.world(), &types, entity, &rust_entries)?;
    let mut removed = Vec::new();
    let mut missing = Vec::new();
    for (name, class) in &plan {
        match class {
            Class::Rust(entry) => {
                if components::remove(ctx.world(), &types, entity, entry)? {
                    removed.push(entry.name.clone());
                } else {
                    missing.push(entry.name.clone());
                }
            }
            Class::Script => {
                let gone = components::remove_scripts(ctx.world(), entity, &[name])?;
                if gone.is_empty() {
                    missing.push((*name).to_string());
                } else {
                    removed.push((*name).to_string());
                }
            }
        }
    }
    if let Some(exp_id) = scope_exp.as_deref() {
        for name in &removed {
            ctx.session().experiments.record_trace(
                &session_id,
                sim_step,
                world_rev,
                exp_id,
                pure_spec::flow_graph::TraceAction::ComponentWrite,
                name,
            );
        }
    }
    Ok(Removed {
        entity: entity_id::encode(entity),
        removed,
        missing,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryParams {
    /// Components every match must have.
    #[serde(default)]
    pub with: Vec<String>,
    /// Components no match may have.
    #[serde(default)]
    pub without: Vec<String>,
    /// Components to return for each match. Default: the `with` components.
    #[serde(default)]
    pub components: Vec<String>,
    /// Only entities whose `Name` contains this text (case-insensitive).
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_query_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct QueryRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub components: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct QueryResult {
    /// Matches before `limit`/`offset`.
    pub count: usize,
    pub matches: Vec<QueryRow>,
}

fn query(ctx: &mut EngineCtx, params: QueryParams) -> Result<QueryResult> {
    let types = types(ctx.world());
    let filter = compile(&types, ctx.world(), &params.with, &params.without)?;
    let names: Vec<String> = if params.components.is_empty() {
        params.with.clone()
    } else {
        params.components
    };
    components::classify_names(&types, ctx.world(), names.iter().map(String::as_str))?;
    let needle = params.name.as_deref().map(str::to_ascii_lowercase);
    let candidates = matching(ctx, &types, &filter)?;
    let world: &World = ctx.world();
    let rows: Vec<QueryRow> = candidates
        .into_iter()
        .filter(|entity| {
            needle.as_ref().is_none_or(|n| {
                name_of(world, *entity).is_some_and(|name| name.to_ascii_lowercase().contains(n))
            })
        })
        .map(|entity| {
            let (components, _) = components::read_named(world, &types, entity, &names)?;
            Ok(QueryRow {
                entity: entity_id::encode(entity),
                name: name_of(world, entity),
                components,
            })
        })
        .collect::<Result<_>>()?;
    let (count, matches) = page(rows, params.offset, params.limit);
    Ok(QueryResult { count, matches })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountParams {
    #[serde(default)]
    pub with: Vec<String>,
    #[serde(default)]
    pub without: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Counted {
    pub count: usize,
}

fn count(ctx: &mut EngineCtx, params: CountParams) -> Result<Counted> {
    let types = types(ctx.world());
    let filter = compile(&types, ctx.world(), &params.with, &params.without)?;
    Ok(Counted {
        count: matching(ctx, &types, &filter)?.len(),
    })
}

// ------------------------------------------------------------------ resources

fn resource_entity(world: &World, entry: &TypeEntry) -> Result<Entity> {
    let absent = || {
        EngineError::invalid_state(format!("resource `{}` is not present in this world", entry.name))
            .with_hint("list what exists with `registry.resources`; resources appear once something needs them")
    };
    let component_id = world
        .components()
        .get_id(entry.type_id)
        .ok_or_else(absent)?;
    world
        .resource_entities()
        .get(component_id)
        .ok_or_else(absent)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceParams {
    /// Resource type name, e.g. `ClearColor` or `Time`.
    pub name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ResourceData {
    pub name: String,
    pub value: Value,
}

fn get_resource(ctx: &mut EngineCtx, params: ResourceParams) -> Result<ResourceData> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    let types = types(ctx.world());
    let entry = types.index.resolve_kind(&params.name, TypeKind::Resource)?;
    ctx.session()
        .experiments
        .check_resource_access(&origin, &entry.name, false)?;
    let value = {
        let world: &World = ctx.world();
        let entity = resource_entity(world, entry)?;
        components::read(world, &types, entity, entry)?
            .ok_or_else(|| EngineError::internal("resource vanished"))?
    };
    if let Some(exp_id) = scope_exp.as_deref() {
        ctx.session().experiments.record_trace(
            &session_id,
            sim_step,
            world_rev,
            exp_id,
            pure_spec::flow_graph::TraceAction::ResourceRead,
            &entry.name,
        );
    }
    Ok(ResourceData {
        name: entry.name.clone(),
        value,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetResourceParams {
    pub name: String,
    /// Fields to change. Missing fields keep their current values.
    pub value: Value,
}

fn set_resource(ctx: &mut EngineCtx, params: SetResourceParams) -> Result<ResourceData> {
    let origin = ctx.session().origin.clone();
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    let scope_exp = ctx.session().experiments.exp_id_for_origin(&origin);
    let types = types(ctx.world());
    let entry = types.index.resolve_kind(&params.name, TypeKind::Resource)?;
    ctx.session()
        .experiments
        .check_resource_access(&origin, &entry.name, true)?;
    let entity = resource_entity(ctx.world(), entry)?;
    let value = components::prepare(ctx.world(), &types, entity, entry, &params.value)?;
    components::write_all(ctx.world(), &types, entity, &[(entry, value)])?;
    // Echo the full post-write value (read back), not the input patch (D-04).
    let readback = components::read(ctx.world(), &types, entity, entry)?
        .ok_or_else(|| EngineError::internal("resource vanished after write"))?;
    if let Some(exp_id) = scope_exp.as_deref() {
        ctx.session().experiments.record_trace(
            &session_id,
            sim_step,
            world_rev,
            exp_id,
            pure_spec::flow_graph::TraceAction::ResourceWrite,
            &entry.name,
        );
    }
    Ok(ResourceData {
        name: entry.name.clone(),
        value: readback,
    })
}

// ------------------------------------------------------------------ batch / observe

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchParams {
    pub ops: Vec<Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BatchResult {
    pub results: Vec<Value>,
    pub count: usize,
    pub world_rev: u64,
}

fn is_placeholder(r: &EntityRef) -> bool {
    matches!(r, EntityRef::Id(s) if s.starts_with('$'))
}
fn substitute_placeholders(v: &mut Value, created: &[String]) {
    match v {
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix('$')
                && let Ok(i) = rest.parse::<usize>()
                && let Some(id) = created.get(i)
            {
                *s = id.clone();
            }
        }
        Value::Array(a) => {
            for x in a {
                substitute_placeholders(x, created);
            }
        }
        Value::Object(o) => {
            for (_, x) in o {
                substitute_placeholders(x, created);
            }
        }
        _ => {}
    }
}

fn batch_error(index: usize, path: &str, err: EngineError) -> EngineError {
    err.with_details(json!({"path": format!("ops[{index}].{path}"), "op_index": index}))
}

fn batch(ctx: &mut EngineCtx, params: BatchParams) -> Result<Value> {
    // Payload cap (16 MiB wire approx via serialized length of ops).
    let payload = serde_json::to_vec(&params.ops)
        .map(|v| v.len())
        .unwrap_or(0);
    if payload > 16 * 1024 * 1024 {
        return Err(EngineError::quota_exceeded(
            16 * 1024 * 1024,
            payload as u64,
            1,
            "payload",
        ));
    }
    if ctx.session().pending.is_some() {
        return Err(EngineError::invalid_state(
            "a pending operation is in flight; batch cannot run concurrently",
        ));
    }
    // Permission: despawn inside a batch needs world.admin for scripts.
    let origin = ctx.session().origin.clone();
    if origin.is_script() {
        let sid = match &origin {
            crate::ctx::Origin::Script { script, .. } => script.clone(),
            _ => String::new(),
        };
        let needs_admin = params
            .ops
            .iter()
            .any(|op| op.get("op").and_then(Value::as_str) == Some("despawn"));
        if needs_admin
            && !ctx
                .session()
                .permissions
                .grants_for(&sid, permission::WORLD_ADMIN)
        {
            return Err(EngineError::permission_denied(
                permission::WORLD_ADMIN,
                "world.batch despawn requires permission `world.admin`",
            ));
        }
    }
    if params.ops.len() > 1000 {
        return Err(EngineError::quota_exceeded(
            1000,
            params.ops.len() as u64,
            1,
            "ops",
        ));
    }
    // Phase A: validate every op's shape (deserialize with `op` stripped).
    // Value-level validation (component JSON, entity existence) happens per-op
    // in Phase B before that op writes; cross-op atomicity is therefore
    // "stop at first failure with ops[i] path", not full rollback (documented).
    for (i, op_raw) in params.ops.iter().enumerate() {
        let mut op_owned = op_raw.clone();
        if let Value::Object(m) = &mut op_owned {
            m.remove("op");
        }
        let op = &op_owned;
        let kind = op_raw.get("op").and_then(Value::as_str).unwrap_or("");
        let bad = |e: serde_json::Error| {
            batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
        };
        match kind {
            "spawn" => {
                let p: SpawnParams = serde_json::from_value(op.clone()).map_err(bad)?;
                let types = types(ctx.world());
                let plan = components::classify_map(&types, ctx.world(), &p.components)
                    .map_err(|e| batch_error(i, "components", e))?;
                for (name, class) in &plan {
                    if let Class::Rust(entry) = class {
                        components::build(ctx.world(), &types, entry, &p.components[*name])
                            .map_err(|e| batch_error(i, &format!("components.{name}"), e))?;
                    }
                }
            }
            "set" => {
                let p: SetParams = serde_json::from_value(op.clone()).map_err(bad)?;
                if !is_placeholder(&p.entity) {
                    let ent = p
                        .entity
                        .resolve(ctx.world())
                        .map_err(|e| batch_error(i, "entity", e))?;
                    let types = types(ctx.world());
                    let plan = components::classify_map(&types, ctx.world(), &p.components)
                        .map_err(|e| batch_error(i, "components", e))?;
                    for (name, class) in &plan {
                        if let Class::Rust(entry) = class {
                            components::build(ctx.world(), &types, entry, &p.components[*name])
                                .map_err(|e| batch_error(i, &format!("components.{name}"), e))?;
                        }
                    }
                    let _ = ent;
                }
            }
            // Remove precheck (required-by) for resolvable entities.
            "remove" => {
                let p: RemoveParams = serde_json::from_value(op.clone()).map_err(bad)?;
                if !is_placeholder(&p.entity) {
                    let ent = p
                        .entity
                        .resolve(ctx.world())
                        .map_err(|e| batch_error(i, "entity", e))?;
                    let types = types(ctx.world());
                    let plan = components::classify_names(
                        &types,
                        ctx.world(),
                        p.components.iter().map(String::as_str),
                    )
                    .map_err(|e| batch_error(i, "components", e))?;
                    let rust: Vec<&TypeEntry> = plan
                        .iter()
                        .filter_map(|(_, c)| {
                            if let Class::Rust(e) = c {
                                Some(*e)
                            } else {
                                None
                            }
                        })
                        .collect();
                    components::check_removable(ctx.world(), &types, ent, &rust)
                        .map_err(|e| batch_error(i, "components", e))?;
                }
            }
            "despawn" => {
                let _: DespawnParams = serde_json::from_value(op.clone()).map_err(bad)?;
            }
            "reparent" => {
                let _: ReparentParams = serde_json::from_value(op.clone()).map_err(bad)?;
            }
            other => {
                return Err(batch_error(
                    i,
                    "op",
                    EngineError::param_error(
                        "op",
                        format!("unknown batch op `{other}`"),
                        Some("spawn|set|remove|despawn|reparent".into()),
                    ),
                ));
            }
        }
    }
    // Phase B: apply sequentially; first failure returns with ops[i] details.
    // (Rust-component values are built before any write per-op by the underlying fns;
    // cross-op atomicity: a failure mid-batch reports index and stops — earlier ops
    // already applied are listed in the error details for the caller to compensate.)
    let mut created: Vec<String> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    for (i, raw_op) in params.ops.iter().enumerate() {
        let mut op = raw_op.clone();
        substitute_placeholders(&mut op, &created);
        if let Value::Object(m) = &mut op {
            m.remove("op");
        }
        let kind = raw_op.get("op").and_then(Value::as_str).unwrap_or("");
        let r: Result<Value> = match kind {
            "spawn" => {
                let p: SpawnParams = serde_json::from_value(op).map_err(|e| {
                    batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
                })?;
                spawn(ctx, p).map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            }
            "set" => {
                let p: SetParams = serde_json::from_value(op).map_err(|e| {
                    batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
                })?;
                set(ctx, p).map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            }
            "remove" => {
                let p: RemoveParams = serde_json::from_value(op).map_err(|e| {
                    batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
                })?;
                remove(ctx, p).map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            }
            "despawn" => {
                let p: DespawnParams = serde_json::from_value(op).map_err(|e| {
                    batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
                })?;
                despawn(ctx, p).map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            }
            _ => {
                let p: ReparentParams = serde_json::from_value(op).map_err(|e| {
                    batch_error(i, "", EngineError::param_error("ops", e.to_string(), None))
                })?;
                reparent(ctx, p).map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            }
        };
        match r {
            Ok(v) => {
                if kind == "spawn" {
                    created.push(
                        v.get("entity")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    );
                } else {
                    // Keep placeholder indexing aligned with op index.
                    while created.len() <= i {
                        created.push(String::new());
                    }
                }
                results.push(v);
            }
            Err(e) => return Err(batch_error(i, "", e)),
        }
    }
    Ok(json!({"results": results, "count": results.len(), "world_rev": ctx.session().world_rev}))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObserveParams {
    #[serde(default)]
    pub entities: Vec<EntityRef>,
    /// Optional `PureEntityKey` logical keys to resolve directly without querying ephemeral ids.
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub expected_world_rev: Option<u64>,
    #[serde(default)]
    pub expected_session_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ObserveEntityRow {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub components: BTreeMap<String, Value>,
    pub missing: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ObserveResult {
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
    pub entities: Vec<ObserveEntityRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_keys: Vec<String>,
}

fn observe(ctx: &mut EngineCtx, params: ObserveParams) -> Result<ObserveResult> {
    {
        let s = ctx.session();
        if let Some(want) = params.expected_world_rev
            && want != s.world_rev
        {
            return Err(EngineError::invalid_state(format!(
                "world_rev mismatch: expected {want}, current {}",
                s.world_rev
            )));
        }
        if let Some(want) = &params.expected_session_id
            && want != &s.session_id
        {
            return Err(EngineError::invalid_state(format!(
                "session_id mismatch: expected {want}, current {}",
                s.session_id
            )));
        }
    }
    let mut missing_keys: Vec<String> = Vec::new();
    let list: Vec<Entity> = if params.entities.is_empty() && params.keys.is_empty() {
        agent_entities(ctx.world())
    } else {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for r in &params.entities {
            let e = r.resolve(ctx.world())?;
            if seen.insert(e) {
                out.push(e);
            }
        }
        if !params.keys.is_empty() {
            let mut key_map: BTreeMap<String, Entity> = BTreeMap::new();
            for er in ctx.world().iter_entities() {
                if let Some(k) = er.get::<crate::engine::PureEntityKey>() {
                    key_map.insert(k.0.clone(), er.id());
                }
            }
            for k in &params.keys {
                match key_map.get(k).copied() {
                    Some(e) => {
                        if seen.insert(e) {
                            out.push(e);
                        }
                    }
                    None => missing_keys.push(k.clone()),
                }
            }
        }
        out
    };
    let types = types(ctx.world());
    let names: Vec<String> = if params.components.is_empty() {
        list.iter()
            .flat_map(|e| components::names_of(ctx.world(), &types, *e, false))
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect()
    } else {
        params.components.clone()
    };
    let mut rows = Vec::new();
    for e in &list {
        let (found, missing) = components::read_named(ctx.world(), &types, *e, &names)?;
        let key = ctx
            .world()
            .get::<crate::engine::PureEntityKey>(*e)
            .map(|k| k.0.clone());
        rows.push(ObserveEntityRow {
            entity: entity_id::encode(*e),
            key,
            components: found,
            missing,
        });
    }
    Ok(ObserveResult {
        session_id: ctx.session().session_id.clone(),
        sim_step: ctx.session().sim_step,
        world_rev: ctx.session().world_rev,
        entities: rows,
        missing_keys,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LookAtParams {
    pub entity: EntityRef,
    pub target: [f32; 3],
    #[serde(default = "default_up")]
    pub up: [f32; 3],
}

fn default_up() -> [f32; 3] {
    [0.0, 1.0, 0.0]
}

fn look_at(ctx: &mut EngineCtx, params: LookAtParams) -> Result<Value> {
    if params.target.iter().any(|v| !v.is_finite()) || params.up.iter().any(|v| !v.is_finite()) {
        return Err(EngineError::param_error(
            "target",
            "target and up coordinates must be finite",
            None,
        ));
    }
    let entity = params.entity.resolve(ctx.world())?;
    let mut transform = ctx
        .world()
        .get::<bevy::prelude::Transform>(entity)
        .copied()
        .ok_or_else(|| {
            EngineError::invalid_state("entity has no Transform component")
                .with_hint("add a Transform component first")
        })?;
    let target = bevy::math::Vec3::from_array(params.target);
    let up = bevy::math::Vec3::from_array(params.up);
    let delta = target - transform.translation;
    if delta.length_squared() <= 1e-8 {
        return Err(EngineError::param_error(
            "target",
            "target equals the entity's current translation",
            None,
        ));
    }
    if up.length_squared() <= 1e-8
        || delta.normalize().cross(up.normalize()).length_squared() <= 1e-8
    {
        return Err(EngineError::param_error(
            "up",
            "up vector must be non-zero and not parallel to the look direction",
            Some("pass a different up vector, e.g. [0, 0, 1] when looking straight down".into()),
        ));
    }
    transform.look_at(target, up);
    if let Ok(mut ent) = ctx.world().get_entity_mut(entity) {
        ent.insert(transform);
    }
    let q = transform.rotation;
    let (session_id, sim_step, world_rev) = {
        let s = ctx.session();
        (s.session_id.clone(), s.sim_step, s.world_rev)
    };
    Ok(json!({
        "entity": entity_id::encode(entity),
        "rotation": [q.x, q.y, q.z, q.w],
        "session_id": session_id,
        "sim_step": sim_step,
        "world_rev": world_rev,
    }))
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<SpawnParams, EntityRow>("world.spawn", "Create an entity with components")
        .description(
            "Components are named by Rust type (`Transform`, `Sprite`); unknown names become script components (plain JSON). \
             Missing fields take their defaults. Bevy adds required components on its own — the result lists everything on the entity.",
        )
        .example(
            "a red 64x64 square with a script component",
            json!({ "components": { "Transform": { "translation": [0, 0, 0] }, "Sprite": { "color": "#ff0000", "custom_size": [64, 64] }, "Velocity": { "x": 120, "y": 0 } } }),
        )
        .example("a 2D camera", json!({ "components": { "Camera2d": {} } }))
        .handler(spawn);

    registry
        .capability::<GetParams, EntityData>("world.get", "Read components of one entity as JSON")
        .description("Without `components`, returns every component on the entity (implementation detail omitted unless `all`).")
        .danger(Danger::ReadOnly)
        .example("everything", json!({ "entity": "4v0" }))
        .example("two components", json!({ "entity": "4v0", "components": ["Transform", "Velocity"] }))
        .handler(get);

    registry
        .capability::<SetParams, Changed>(
            "world.set",
            "Write components onto an existing entity (patch semantics)",
        )
        .description(
            "Fields left out keep their current values. Unknown names become script components.",
        )
        .example(
            "move",
            json!({ "entity": "4v0", "components": { "Transform": { "translation": [1, 2, 0] } } }),
        )
        .handler(set);

    registry
        .capability::<RemoveParams, Removed>("world.remove", "Remove components from an entity")
        .description("A component that another component on the entity requires cannot be removed alone; the error names it.")
        .handler(remove);

    registry
        .capability::<QueryParams, QueryResult>("world.query", "Find entities by the components they have")
        .description("Returns the requested components for each match. Batch-oriented: one call reads many entities.")
        .danger(Danger::ReadOnly)
        .example("everything with a Velocity", json!({ "with": ["Velocity"] }))
        .example("sprites that do not move", json!({ "with": ["Sprite"], "without": ["Velocity"], "components": ["Transform"] }))
        .handler(query);

    registry
        .capability::<CountParams, Counted>(
            "world.count",
            "Count entities matching a component filter",
        )
        .danger(Danger::ReadOnly)
        .example("sprites", json!({ "with": ["Sprite"] }))
        .handler(count);

    registry
        .capability::<EntitiesParams, EntitiesResult>(
            "world.entities",
            "List entities with name, parent, children and component names",
        )
        .danger(Danger::ReadOnly)
        .handler(entities);

    registry
        .capability::<DespawnParams, Despawned>(
            "world.despawn",
            "Delete an entity, optionally with all its descendants",
        )
        .danger(Danger::Destructive)
        .permission(permission::WORLD_ADMIN)
        .handler(despawn);

    registry
        .capability::<ReparentParams, EntityRow>(
            "world.reparent",
            "Attach an entity to another parent, or detach it",
        )
        .handler(reparent);

    registry
        .capability::<ClearParams, Despawned>("world.clear", "Delete every entity the agent created")
        .description("Entities listed in `except` are kept, as are the entities the engine owns and resources.")
        .danger(Danger::Destructive)
        .permission(permission::WORLD_ADMIN)
        .handler(clear);

    registry
        .capability::<ResourceParams, ResourceData>(
            "world.get_resource",
            "Read a global resource as JSON",
        )
        .danger(Danger::ReadOnly)
        .example("the clear color", json!({ "name": "ClearColor" }))
        .handler(get_resource);

    registry
        .capability::<SetResourceParams, ResourceData>(
            "world.set_resource",
            "Change fields of a global resource",
        )
        .example(
            "dark blue background",
            json!({ "name": "ClearColor", "value": "#001133" }),
        )
        .permission(permission::WORLD_ADMIN)
        .handler(set_resource);
    registry
        .capability::<BatchParams, Value>("world.batch", "Apply spawn/set/remove/despawn/reparent ops as one batch ($i placeholders refer to earlier spawns)")
        .example("spawn+move", json!({"ops":[{"op":"spawn","components":{"Transform":{}}},{"op":"set","entity":"$0","components":{"Transform":{"translation":[1,0,0]}}}]}))
        .handler(batch);
    registry
        .capability::<ObserveParams, ObserveResult>("world.observe", "Read entities+components at the current world revision (supports PureEntityKey `keys` and expected_world_rev/session_id checks)")
        .danger(Danger::ReadOnly)
        .handler(observe);
    registry
        .capability::<LookAtParams, Value>(
            "world.look_at",
            "Rotate an entity's Transform to face a world target point",
        )
        .example(
            "face origin",
            json!({ "entity": "4v0", "target": [0.0, 0.0, 0.0] }),
        )
        .handler(look_at);
}
