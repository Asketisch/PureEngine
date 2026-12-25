//! `scene.*` — JSON snapshots of the world, and scene files (glTF, Bevy scenes).
//!
//! A *snapshot* is the agent-friendly save format: plain JSON, written by
//! `scene.snapshot` and read back by `scene.restore` / `scene.spawn`. Native scene files
//! (`.glb`, `.gltf`, `.scn.ron`) are loaded by Bevy's own loaders.

use std::{collections::BTreeMap, path::Path};

use bevy::{
    asset::AssetServer,
    ecs::{entity::Entity, hierarchy::ChildOf, name::Name, world::World},
    gltf::GltfAssetLabel,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::{EntityRef, Result, asset::check_path, components, components::Class, types},
    ctx::EngineCtx,
    entity_id,
    project::permission,
    rpc::Pending,
    type_index::TypeEntry,
};

use super::world::{agent_entities, descendants};

/// `format` field of every snapshot, so `restore` can recognise its own input.
pub const FORMAT: &str = "pureengine.snapshot";

// ------------------------------------------------------------------ snapshot

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotParams {
    /// Only this entity and everything under it. Default: the whole world.
    #[serde(default)]
    pub root: Option<EntityRef>,
    /// Only these components. Default: every component.
    #[serde(default)]
    pub components: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SnapshotRow {
    /// Entity id in the world the snapshot was taken from.
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Parent's id within the snapshot, for top-level entities under `root`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub components: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Snapshot {
    pub format: &'static str,
    pub version: u32,
    pub entities: Vec<SnapshotRow>,
}

fn snapshot(ctx: &mut EngineCtx, params: SnapshotParams) -> Result<Snapshot> {
    let root = components::resolve_parent(ctx.world(), params.root)?;
    let types = types(ctx.world());
    let world: &World = ctx.world();
    let selected = match root {
        Some(root) => descendants(world, root),
        None => agent_entities(world),
    };
    for name in &params.components {
        components::classify(&types, world, name)?;
    }
    let mut rows = Vec::new();
    for entity in selected {
        // Hierarchy travels in `parent`, not as components.
        let names: Vec<String> = if params.components.is_empty() {
            components::names_of(world, &types, entity, false)
                .into_iter()
                .filter(|name| name.as_str() != "ChildOf" && name.as_str() != "Children")
                .collect()
        } else {
            params
                .components
                .iter()
                .filter(|name| name.as_str() != "ChildOf" && name.as_str() != "Children")
                .cloned()
                .collect()
        };
        let (mut components, _) = components::read_named_exact(world, &types, entity, &names)?;
        components.remove("ChildOf");
        components.remove("Children");
        // Keep the row even with no visible components: hierarchy (parent)
        // must survive a snapshot/restore round-trip.
        let reference = world.get_entity(entity).ok();
        let parent = reference
            .and_then(|r| r.get::<ChildOf>())
            .map(|c| c.parent())
            .filter(|parent| *parent != root.unwrap_or(Entity::PLACEHOLDER));
        rows.push(SnapshotRow {
            entity: entity_id::encode(entity),
            name: reference
                .and_then(|r| r.get::<Name>())
                .map(|n| n.as_str().to_string()),
            parent: parent.map(entity_id::encode),
            components,
        });
    }
    Ok(Snapshot {
        format: FORMAT,
        version: 1,
        entities: rows,
    })
}

// ------------------------------------------------------------------ restore

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreParams {
    /// The object returned by `scene.snapshot` (or loaded from a file `scene.save` wrote).
    pub snapshot: Value,
    /// Parent for the restored top-level entities.
    #[serde(default)]
    pub parent: Option<EntityRef>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Restored {
    pub restored: usize,
    /// Old entity id → new entity id.
    pub entities: BTreeMap<String, String>,
}

/// Prefix an error with where in the params it happened.
fn at(mut err: EngineError, at: &str) -> EngineError {
    if let Some(path) = err.details.get("path").and_then(Value::as_str) {
        err.details["path"] = json!(format!("{at}.{path}"));
    }
    err.message = format!("{at}: {}", err.message);
    err
}

/// Everything is validated and built before the first entity is spawned, so a bad
/// snapshot restores nothing.
struct Planned<'a> {
    old: String,
    name: Option<String>,
    parent: Option<String>,
    rust: Vec<(&'a TypeEntry, Value)>,
    scripts: Vec<(String, Value)>,
}
pub(crate) fn remap_entities(
    registry: &bevy::reflect::TypeRegistry,
    info: &'static bevy::reflect::TypeInfo,
    value: &mut Value,
    map: &BTreeMap<String, String>,
) {
    use bevy::reflect::{NamedField, TypeInfo, UnnamedField, enums::VariantInfo};
    use std::any::TypeId;

    if info.type_id() == TypeId::of::<Entity>() {
        if let Value::String(s) = value
            && let Some(new_id) = map.get(s.as_str())
        {
            *s = new_id.clone();
        }
        return;
    }

    match (info, value) {
        (TypeInfo::Struct(si), Value::Object(obj)) => {
            for (key, field_val) in obj.iter_mut() {
                if let Some(field_info) = si.field(key).and_then(NamedField::type_info) {
                    remap_entities(registry, field_info, field_val, map);
                }
            }
        }
        (TypeInfo::TupleStruct(tsi), val) if tsi.field_len() == 1 => {
            if let Some(inner) = tsi.field_at(0).and_then(UnnamedField::type_info) {
                remap_entities(registry, inner, val, map);
            }
        }
        (TypeInfo::TupleStruct(tsi), Value::Array(items)) => {
            for (idx, item) in items.iter_mut().enumerate() {
                if let Some(field_info) = tsi.field_at(idx).and_then(UnnamedField::type_info) {
                    remap_entities(registry, field_info, item, map);
                }
            }
        }
        (TypeInfo::Tuple(ti), Value::Array(items)) => {
            for (idx, item) in items.iter_mut().enumerate() {
                if let Some(field_info) = ti.field_at(idx).and_then(UnnamedField::type_info) {
                    remap_entities(registry, field_info, item, map);
                }
            }
        }
        (TypeInfo::List(li), Value::Array(items)) => {
            if let Some(item_info) = li.item_info() {
                for item in items.iter_mut() {
                    remap_entities(registry, item_info, item, map);
                }
            }
        }
        (TypeInfo::Array(ai), Value::Array(items)) => {
            if let Some(item_info) = ai.item_info() {
                for item in items.iter_mut() {
                    remap_entities(registry, item_info, item, map);
                }
            }
        }
        (TypeInfo::Set(si), Value::Array(items)) => {
            if let Some(item_info) = registry.get_type_info(si.value_ty().id()) {
                for item in items.iter_mut() {
                    remap_entities(registry, item_info, item, map);
                }
            }
        }
        (TypeInfo::Map(mi), Value::Object(obj)) => {
            let remap_keys = mi
                .key_info()
                .is_some_and(|k| k.type_id() == TypeId::of::<Entity>());
            let val_info = mi.value_info();
            let entries: Vec<(String, Value)> = std::mem::take(obj).into_iter().collect();
            for (mut k, mut v) in entries {
                if remap_keys && let Some(new_k) = map.get(k.as_str()) {
                    k = new_k.clone();
                }
                if let Some(vi) = val_info {
                    remap_entities(registry, vi, &mut v, map);
                }
                obj.insert(k, v);
            }
        }
        (TypeInfo::Map(mi), Value::Array(pairs)) => {
            let key_info = mi.key_info();
            let val_info = mi.value_info();
            for pair in pairs.iter_mut() {
                if let Value::Array(kv) = pair
                    && kv.len() == 2
                {
                    if let Some(ki) = key_info {
                        remap_entities(registry, ki, &mut kv[0], map);
                    }
                    if let Some(vi) = val_info {
                        remap_entities(registry, vi, &mut kv[1], map);
                    }
                }
            }
        }
        (TypeInfo::Enum(ei), val) if ei.type_path().starts_with("core::option::Option<") => {
            if !val.is_null()
                && let Some(VariantInfo::Tuple(tv)) = ei.variant("Some")
                && let Some(inner) = tv.field_at(0).and_then(UnnamedField::type_info)
            {
                remap_entities(registry, inner, val, map);
            }
        }
        (TypeInfo::Enum(ei), Value::Object(obj)) if obj.len() == 1 => {
            let Some((name, payload)) = obj.iter_mut().next() else {
                return;
            };
            match (ei.variant(name), payload) {
                (Some(VariantInfo::Struct(sv)), Value::Object(fields)) => {
                    for (key, field_val) in fields.iter_mut() {
                        if let Some(field_info) = sv.field(key).and_then(NamedField::type_info) {
                            remap_entities(registry, field_info, field_val, map);
                        }
                    }
                }
                (Some(VariantInfo::Tuple(tv)), Value::Array(items)) => {
                    for (idx, item) in items.iter_mut().enumerate() {
                        if let Some(field_info) = tv.field_at(idx).and_then(UnnamedField::type_info)
                        {
                            remap_entities(registry, field_info, item, map);
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn restore(ctx: &mut EngineCtx, params: RestoreParams) -> Result<Restored> {
    let rows = params
        .snapshot
        .get("entities")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            EngineError::param_error(
                "snapshot",
                "expected the object returned by `scene.snapshot` (it has an `entities` array)",
                None,
            )
        })?;
    let fallback_parent = components::resolve_parent(ctx.world(), params.parent)?;
    let types = types(ctx.world());

    let mut plan: Vec<Planned<'_>> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let where_ = format!("snapshot.entities[{index}]");
        let old = row.get("entity").and_then(Value::as_str).ok_or_else(|| {
            EngineError::param_error(format!("{where_}.entity"), "missing entity id", None)
        })?;
        let components: BTreeMap<String, Value> = match row.get("components") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|e| {
                EngineError::param_error(
                    format!("{where_}.components"),
                    format!("not an object of component values: {e}"),
                    None,
                )
            })?,
            None => BTreeMap::new(),
        };
        let class = components::classify_map(&types, ctx.world(), &components)
            .map_err(|e| at(e, &where_))?;
        let mut rust = Vec::new();
        let mut scripts = Vec::new();
        for (name, class) in class {
            let name = name.to_string();
            match class {
                Class::Rust(entry) => rust.push((entry, components[&name].clone())),
                Class::Script => scripts.push((name.clone(), components[&name].clone())),
            }
        }
        plan.push(Planned {
            old: old.to_string(),
            name: row.get("name").and_then(Value::as_str).map(str::to_string),
            parent: row
                .get("parent")
                .and_then(Value::as_str)
                .map(str::to_string),
            rust,
            scripts,
        });
    }
    let known: Vec<&str> = plan.iter().map(|item| item.old.as_str()).collect();
    for item in &plan {
        if let Some(parent) = &item.parent
            && !known.contains(&parent.as_str())
        {
            return Err(EngineError::param_error(
                "snapshot",
                format!("entity `{}` lists parent `{parent}`, which is not part of the snapshot", item.old),
                Some("snapshots of one entity's subtree keep ids inside that subtree; take a snapshot without `root` for linked entities".into()),
            ));
        }
    }

    // Two-pass restore (D-06): spawn + write every row first, then attach parents.
    // Parent rows therefore no longer need to precede child rows in the snapshot;
    // a child's parent is resolved from the complete old->new mapping.
    let mut mapping: BTreeMap<String, String> = BTreeMap::new();
    let mut entities_by_old: BTreeMap<String, bevy::ecs::entity::Entity> = BTreeMap::new();
    let mut parents: Vec<(bevy::ecs::entity::Entity, Option<String>)> = Vec::new();
    // Spawn all first so Entity refs inside components can remap old->new.
    let mut spawned: Vec<(bevy::ecs::entity::Entity, Planned<'_>)> = Vec::new();
    for item in plan {
        let entity = ctx.world().spawn(()).id();
        entities_by_old.insert(item.old.clone(), entity);
        mapping.insert(item.old.clone(), entity_id::encode(entity));
        spawned.push((entity, item));
    }
    let type_registry = ctx
        .world()
        .resource::<bevy::ecs::reflect::AppTypeRegistry>()
        .clone();
    for (entity, item) in spawned {
        let mut built = Vec::new();
        for (entry, mut value) in item.rust {
            {
                let guard = type_registry.read();
                if let Some(info) = guard.get(entry.type_id).map(|reg| reg.type_info()) {
                    remap_entities(&guard, info, &mut value, &mapping);
                }
            }
            built.push((
                entry,
                components::build(ctx.world(), &types, entry, &value)?,
            ));
        }
        components::write_all(ctx.world(), &types, entity, &built)?;
        let scripts = item
            .scripts
            .iter()
            .map(|(name, value)| (name.as_str(), value));
        components::write_scripts(ctx.world(), entity, scripts)?;
        if let Some(name) = item.name.filter(|n| !n.is_empty()) {
            let mut target = ctx.world().get_entity_mut(entity).expect("just spawned");
            target.insert(Name::new(name));
        }
        parents.push((entity, item.parent.clone()));
    }
    for (entity, parent_old) in parents {
        let parent = parent_old
            .as_ref()
            .and_then(|old| entities_by_old.get(old.as_str()).copied())
            .or(fallback_parent);
        if let Some(parent) = parent {
            let mut target = ctx.world().get_entity_mut(entity).expect("just spawned");
            target.insert(ChildOf(parent));
        }
    }
    let restored = mapping.len();
    Ok(Restored {
        restored,
        entities: mapping,
    })
}

// ------------------------------------------------------------------ scene files

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnSceneParams {
    /// Scene file relative to the assets folder: `.glb` / `.gltf` (first scene) or a Bevy
    /// scene (`.scn.ron`).
    pub path: String,
    /// Patch for the scene root's `Transform`, e.g. `{ "translation": [0, 0, -5] }`.
    #[serde(default)]
    pub transform: Option<Value>,
    #[serde(default)]
    pub parent: Option<EntityRef>,
}

/// The response arrives once the scene is loaded; it names the entity the scene was
/// spawned under.
fn spawn_scene(ctx: &mut EngineCtx, params: SpawnSceneParams) -> Result<Value> {
    let kind = check_path(ctx, &params.path)?;
    if !matches!(kind, "Gltf" | "WorldAsset") {
        return Err(EngineError::param_error(
            "path",
            format!(
                "`{}` is a {kind}, not a scene: use glTF (`.glb`, `.gltf`) or a Bevy scene (`.scn.ron`)",
                params.path
            ),
            Some(format!(
                "to show a single {kind}, put its path into the matching component with `world.spawn`"
            )),
        ));
    }
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    let parent = components::resolve_parent(ctx.world(), params.parent)?;
    let id = ctx.session().current_request.clone();
    let handle = if kind == "Gltf" {
        ctx.world()
            .resource_mut::<AssetServer>()
            .load(GltfAssetLabel::Scene(0).from_asset(params.path.clone()))
    } else {
        ctx.world()
            .resource_mut::<AssetServer>()
            .load(params.path.clone())
    };
    let op_id = ctx.session().next_op_id();
    ctx.session().set_pending(Pending::Scene {
        id,
        op_id: op_id.clone(),
        path: params.path.clone(),
        handle,
        transform: params.transform,
        parent,
        started: std::time::Instant::now(),
    });
    Ok(
        json!({ "op_id": op_id, "capability": "scene.spawn", "status": "accepted", "path": params.path }),
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveParams {
    /// File to write. Relative paths are relative to the project directory.
    pub path: String,
    /// Only this entity and everything under it.
    #[serde(default)]
    pub root: Option<EntityRef>,
}

fn save(ctx: &mut EngineCtx, params: SaveParams) -> Result<Value> {
    let snapshot = snapshot(
        ctx,
        SnapshotParams {
            root: params.root,
            components: Vec::new(),
        },
    )?;
    let root = crate::path_guard::project_root(ctx);
    let raw = Path::new(&params.path);
    let rel = raw.strip_prefix(".pure/saves").unwrap_or(raw);
    let target = crate::path_guard::resolve_output(&root, rel, "saves")?;
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| EngineError::io(parent.display(), &err))?;
    }
    let text = serde_json::to_string_pretty(&snapshot)
        .map_err(|err| EngineError::internal(format!("encode snapshot: {err}")))?;
    std::fs::write(&target, text).map_err(|err| EngineError::io(target.display(), &err))?;
    Ok(json!({ "path": target.to_string_lossy(), "entities": snapshot.entities.len() }))
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<SnapshotParams, Snapshot>("scene.snapshot", "Save entities and their components as JSON")
        .description("Entity ids in the snapshot are only meaningful for `scene.restore`, which maps them to fresh entities. Hierarchy is kept through each row's `parent`.")
        .danger(Danger::ReadOnly)
        .handler(snapshot);

    registry
        .capability::<RestoreParams, Restored>("scene.restore", "Recreate entities from a snapshot")
        .example("the result of an earlier `scene.snapshot`", json!({ "snapshot": { "format": "pureengine.snapshot", "version": 1, "entities": [ { "entity": "1v0", "components": { "Sprite": { "color": "#00ff00" } } } ] } }))
        .permission(permission::WORLD_ADMIN)
        .handler(restore);

    registry
        .capability::<SpawnSceneParams, Value>("scene.spawn", "Load a glTF or Bevy scene file and add it to the world")
        .description("Returns `{ \"entity\", \"path\" }` once loaded; the scene's contents appear under that entity.")
        .example("a model", json!({ "path": "models/robot.glb", "transform": { "translation": [0, 0, -5] } }))
        .permission(permission::FS_READ)
        .requires("assets")
        .async_op(pure_spec::registry::accepted_envelope_schema())
        .handler(spawn_scene);

    registry
        .capability::<SaveParams, Value>("scene.save", "Write a snapshot to a JSON file")
        .permission(permission::FS_WRITE)
        .handler(save);
}
