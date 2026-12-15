//! JSON ⇄ Bevy reflection codec.
//!
//! This is what lets an agent (or a script) address *any* registered component in plain
//! JSON — `{"Transform": {"translation": [0, 0, 0]}}` — without hand-written bindings per
//! type. It walks Bevy's `TypeRegistry` and uses conventions that are convenient for
//! people and models rather than mirroring Rust memory layouts exactly:
//!
//! * `Entity` → `"4v0"` (see [`crate::entity_id`]).
//! * asset handles → asset path or `runtime:` key (see [`crate::runtime_assets`]).
//! * `Vec3` → `[x, y, z]`; `Quat` → `{x, y, z, w}` and also accepts `{"euler_deg": [x, y, z]}`.
//! * `Color` → `[r, g, b, a]` and also accepts `"#ff0000"`, `"red"`, `[r, g, b]`.
//! * single-field tuple structs (newtypes) → their inner value: `Text2d` is a string.
//! * `Option` → `null` or the value.
//! * enums → `"Variant"` or `{"Variant": payload}`.
//! * missing struct fields keep their defaults (every write is a patch of a default).
//!
//! Writing happens in two phases so that world access never overlaps a mutable component
//! borrow: [`Codec::resolve_refs`] validates entity references and loads asset handles
//! (needs `&World`), then [`Codec::apply`] fills the value (needs nothing else).

use std::any::TypeId;

use bevy::{
    asset::{AssetPath, AssetServer, LoadFromPath, ReflectHandle, UntypedHandle},
    color::{Color, LinearRgba, Srgba},
    ecs::{entity::Entity, name::Name, world::World},
    math::{
        DVec2, DVec3, DVec4, EulerRot, IVec2, IVec3, IVec4, Quat, UVec2, UVec3, UVec4, Vec2, Vec3,
        Vec4,
    },
    reflect::{
        ApplyError, NamedField, PartialReflect, Reflect, ReflectDeserialize, ReflectFromReflect,
        ReflectMut, ReflectRef, ReflectSerialize, TypeInfo, TypeRegistry, UnnamedField,
        enums::{DynamicEnum, DynamicVariant, EnumInfo, VariantInfo, VariantType},
        std_traits::ReflectDefault,
        structs::DynamicStruct,
        tuple::DynamicTuple,
        tuple_struct::DynamicTupleStruct,
    },
};
use serde_json::{Map as JsonMap, Value, json};

use pure_spec::{EngineError, ErrorCode};

use crate::{
    entity_id,
    runtime_assets::RuntimeAssets,
    type_index::{best_match, short_name},
};

/// Marker written by phase A for a resolved entity: `{"$entity": <bits>}`.
pub const ENTITY_KEY: &str = "$entity";
/// Marker written by phase A for a loaded handle: `{"$handle": <index>}`.
pub const HANDLE_KEY: &str = "$handle";

const OPTION_PREFIX: &str = "core::option::Option<";

macro_rules! for_leaves {
    ($m:ident) => {
        $m!(
            bool, u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64, String, char
        );
    };
}

/// The codec, bound to a type registry.
pub struct Codec<'a> {
    pub registry: &'a TypeRegistry,
}

impl<'a> Codec<'a> {
    pub fn new(registry: &'a TypeRegistry) -> Self {
        Self { registry }
    }

    // ---------------------------------------------------------------- phase A

    /// Validate entity references and load asset handles inside `json`, replacing them with
    /// markers. `info` is the declared type of the value the JSON will be applied to.
    pub fn resolve_refs(
        &self,
        world: &World,
        info: &'static TypeInfo,
        json: &Value,
        path: &str,
        handles: &mut Vec<UntypedHandle>,
    ) -> Result<Value, EngineError> {
        let type_id = info.type_id();
        if type_id == TypeId::of::<Entity>() {
            let entity = entity_id::resolve(world, json).map_err(|err| at(path, err))?;
            return Ok(json!({ ENTITY_KEY: entity.to_bits() }));
        }
        if self.is_handle(type_id) {
            if json.is_null() || (json.is_object() && json.get("$asset").is_some()) {
                // `null` keeps/defaults to the empty handle; `$asset` is the read-back
                // marker for unnameable weak handles and must not fail restore.
                return Ok(Value::Null);
            }
            let Value::String(text) = json else {
                return Err(EngineError::param_error(
                    path,
                    "expected an asset path string",
                    None,
                ));
            };
            handles.push(self.load_handle(world, type_id, text, path)?);
            return Ok(json!({ HANDLE_KEY: handles.len() - 1 }));
        }
        let child = |name: &str| format!("{path}.{name}");
        match (info, json) {
            (TypeInfo::Struct(si), Value::Object(map)) => {
                let mut out = map.clone();
                for (key, value) in map {
                    if let Some(field_info) = si.field(key).and_then(NamedField::type_info) {
                        out.insert(
                            key.clone(),
                            self.resolve_refs(world, field_info, value, &child(key), handles)?,
                        );
                    }
                }
                Ok(Value::Object(out))
            }
            (TypeInfo::TupleStruct(tsi), _) if tsi.field_len() == 1 => {
                match tsi.field_at(0).and_then(UnnamedField::type_info) {
                    Some(inner) => self.resolve_refs(world, inner, json, path, handles),
                    None => Ok(json.clone()),
                }
            }
            (TypeInfo::TupleStruct(tsi), Value::Array(items)) => self.resolve_seq(
                world,
                tsi.field_len(),
                |i| tsi.field_at(i).and_then(UnnamedField::type_info),
                items,
                path,
                handles,
            ),
            (TypeInfo::Tuple(ti), Value::Array(items)) => self.resolve_seq(
                world,
                ti.field_len(),
                |i| ti.field_at(i).and_then(UnnamedField::type_info),
                items,
                path,
                handles,
            ),
            (TypeInfo::List(li), Value::Array(items)) => {
                self.resolve_seq(world, items.len(), |_| li.item_info(), items, path, handles)
            }
            (TypeInfo::Array(ai), Value::Array(items)) => {
                self.resolve_seq(world, items.len(), |_| ai.item_info(), items, path, handles)
            }
            (TypeInfo::Map(mi), Value::Object(map)) => {
                let mut out = map.clone();
                if let Some(value_info) = mi.value_info() {
                    for (key, value) in map {
                        out.insert(
                            key.clone(),
                            self.resolve_refs(world, value_info, value, &child(key), handles)?,
                        );
                    }
                }
                Ok(Value::Object(out))
            }
            (TypeInfo::Enum(ei), _) if is_option(ei) => match (json.is_null(), option_inner(ei)) {
                (true, _) => Ok(Value::Null),
                (false, Some(inner)) => self.resolve_refs(world, inner, json, path, handles),
                (false, None) => Ok(json.clone()),
            },
            (TypeInfo::Enum(ei), Value::Object(map)) if map.len() == 1 => {
                let (name, payload) = map.iter().next().expect("len == 1");
                match ei.variant(name) {
                    Some(VariantInfo::Struct(sv)) => {
                        let Value::Object(fields) = payload else {
                            return Ok(json.clone());
                        };
                        let mut out = fields.clone();
                        for (key, value) in fields {
                            if let Some(field_info) = sv.field(key).and_then(NamedField::type_info)
                            {
                                out.insert(
                                    key.clone(),
                                    self.resolve_refs(
                                        world,
                                        field_info,
                                        value,
                                        &child(key),
                                        handles,
                                    )?,
                                );
                            }
                        }
                        Ok(json!({ name: Value::Object(out) }))
                    }
                    Some(VariantInfo::Tuple(tv)) => {
                        let Value::Array(items) = payload else {
                            return Ok(json.clone());
                        };
                        let resolved = self.resolve_seq(
                            world,
                            tv.field_len(),
                            |i| tv.field_at(i).and_then(UnnamedField::type_info),
                            items,
                            path,
                            handles,
                        )?;
                        Ok(json!({ name: resolved }))
                    }
                    _ => Ok(json.clone()),
                }
            }
            _ => Ok(json.clone()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_seq(
        &self,
        world: &World,
        len: usize,
        info_at: impl Fn(usize) -> Option<&'static TypeInfo>,
        items: &[Value],
        path: &str,
        handles: &mut Vec<UntypedHandle>,
    ) -> Result<Value, EngineError> {
        let mut out = items.to_vec();
        for (index, item) in items.iter().enumerate() {
            if index >= len {
                break;
            }
            if let Some(info) = info_at(index) {
                out[index] =
                    self.resolve_refs(world, info, item, &format!("{path}[{index}]"), handles)?;
            }
        }
        Ok(Value::Array(out))
    }

    fn is_handle(&self, type_id: TypeId) -> bool {
        self.registry
            .get(type_id)
            .is_some_and(|reg| reg.data::<ReflectHandle>().is_some())
    }

    fn load_handle(
        &self,
        world: &World,
        handle_type: TypeId,
        text: &str,
        path: &str,
    ) -> Result<UntypedHandle, EngineError> {
        let Some(asset_type) = self
            .registry
            .get(handle_type)
            .and_then(|reg| reg.data::<ReflectHandle>())
            .map(ReflectHandle::asset_type_id)
        else {
            return Err(EngineError::internal(format!(
                "no ReflectHandle registered for type {handle_type:?}"
            )));
        };
        let want = self
            .type_name(asset_type)
            .unwrap_or_else(|| "asset".to_string());
        if RuntimeAssets::looks_like_key(text) {
            return match world.get_resource::<RuntimeAssets>().and_then(|assets| assets.get(text)) {
                Some((handle, kind)) if kind == asset_type => Ok(handle),
                Some(_) => Err(EngineError::param_error(
                    path,
                    format!("asset `{text}` exists but is not a {want}"),
                    Some(format!("use a capability that creates a {want}, e.g. `asset.create_mesh`")),
                )),
                None => Err(EngineError::not_found("runtime asset", text).with_hint(
                    "runtime assets are created by capabilities such as `asset.create_mesh` and only live for this run",
                )),
            };
        }
        let asset_path = AssetPath::from(text.to_string());
        let ext = asset_path
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if let Some(owner) = crate::assets::owner_by_extension(&ext)
            && *owner != asset_type
        {
            let other = self
                .type_name(*owner)
                .unwrap_or_else(|| "another asset type".to_string());
            return Err(EngineError::param_error(
                path,
                format!("`{text}` is a {other} file but this field needs a {want}"),
                None,
            ));
        }
        let Some(server) = world.get_resource::<AssetServer>() else {
            return Err(EngineError::invalid_state(
                "the asset server is not available",
            ));
        };
        let mut server = server;
        Ok(LoadFromPath::load_from_path_erased(
            &mut server,
            asset_type,
            asset_path,
        ))
    }

    fn type_name(&self, type_id: TypeId) -> Option<String> {
        self.registry
            .get(type_id)
            .map(|reg| short_name(reg.type_info().type_path()))
    }

    // ---------------------------------------------------------------- defaults

    /// A default value of `type_id`: `ReflectDefault` when registered, otherwise assembled
    /// structurally from field defaults.
    pub fn default_value(
        &self,
        type_id: TypeId,
        path: &str,
    ) -> Result<Box<dyn Reflect>, EngineError> {
        let Some(reg) = self.registry.get(type_id) else {
            return Err(EngineError::not_found("type", format!("{type_id:?}")));
        };
        if let Some(default) = reg.data::<ReflectDefault>() {
            return Ok(default.default());
        }
        let info = reg.type_info();
        let name = short_name(info.type_path());
        let built: Box<dyn PartialReflect> = match info {
            TypeInfo::Struct(si) => {
                let mut ds = DynamicStruct::default();
                ds.set_represented_type(Some(info));
                for field in si.iter() {
                    ds.insert_boxed(
                        field.name(),
                        self.field_default(field.type_info(), field.name(), path)?
                            .into_partial_reflect(),
                    );
                }
                Box::new(ds)
            }
            TypeInfo::TupleStruct(tsi) => {
                let mut dt = DynamicTupleStruct::default();
                dt.set_represented_type(Some(info));
                for index in 0..tsi.field_len() {
                    let field = tsi.field_at(index).expect("index in range");
                    dt.insert_boxed(
                        self.field_default(field.type_info(), &index.to_string(), path)?
                            .into_partial_reflect(),
                    );
                }
                Box::new(dt)
            }
            TypeInfo::Enum(ei) => {
                Box::new(self.variant_value(ei, default_variant(ei), None, path)?)
            }
            _ => {
                return Err(EngineError::new(
                    ErrorCode::InvalidState,
                    format!("cannot construct a default `{name}`: it has no `#[reflect(Default)]`"),
                )
                .with_hint("provide a value for it explicitly"));
            }
        };
        reg.data::<ReflectFromReflect>()
            .ok_or_else(|| EngineError::internal(format!("`{name}` has no FromReflect")))?
            .from_reflect(built.as_partial_reflect())
            .ok_or_else(|| {
                EngineError::internal(format!("`{name}` could not be assembled from defaults"))
                    .with_details(json!({ "path": path }))
            })
    }

    fn field_default(
        &self,
        info: Option<&'static TypeInfo>,
        label: &str,
        path: &str,
    ) -> Result<Box<dyn Reflect>, EngineError> {
        match info {
            Some(info) => self.default_value(info.type_id(), &format!("{path}.{label}")),
            None => Err(EngineError::param_error(
                format!("{path}.{label}"),
                "this field's type is not reflectable, so it has no default",
                Some("provide the field explicitly".into()),
            )),
        }
    }

    /// Build a value of type `info` from JSON (default + patch). Entity and asset
    /// references are resolved against `world`.
    pub fn new_value(
        &self,
        world: &World,
        info: &'static TypeInfo,
        json: &Value,
        path: &str,
    ) -> Result<Box<dyn Reflect>, EngineError> {
        let mut value = self.default_value(info.type_id(), path)?;
        let mut handles = Vec::new();
        let resolved = self.resolve_refs(world, info, json, path, &mut handles)?;
        self.apply(value.as_partial_reflect_mut(), &resolved, path, &handles)?;
        Ok(value)
    }

    /// [`Self::new_value`] for values that cannot contain entities or asset handles
    /// (list elements, map entries, enum variant fields).
    fn new_inline_value(
        &self,
        info: &'static TypeInfo,
        json: &Value,
        path: &str,
    ) -> Result<Box<dyn Reflect>, EngineError> {
        let mut value = self.default_value(info.type_id(), path)?;
        self.apply(value.as_partial_reflect_mut(), json, path, &[])?;
        Ok(value)
    }

    // ---------------------------------------------------------------- phase B

    /// Patch `target` with `json`. Pass the output of [`Self::resolve_refs`] whenever the
    /// JSON may contain entity or asset references.
    pub fn apply(
        &self,
        target: &mut dyn PartialReflect,
        json: &Value,
        path: &str,
        handles: &[UntypedHandle],
    ) -> Result<(), EngineError> {
        let type_name = short_name(target.reflect_type_path());
        if json.is_null()
            && !target.reflect_type_path().starts_with(OPTION_PREFIX)
            && !self.is_handle(
                target
                    .get_represented_type_info()
                    .map(|i| i.type_id())
                    .unwrap_or(std::any::TypeId::of::<()>()),
            )
        {
            return Err(EngineError::param_error(
                path,
                format!(
                    "`null` is not allowed for `{type_name}` (omit the field to keep its default)"
                ),
                None,
            ));
        }
        let info = target.get_represented_type_info();
        if let Some(info) = info {
            if self.apply_special(target, info, json, path, handles)? {
                return Ok(());
            }
            if let TypeInfo::Enum(ei) = info {
                return self.apply_enum(target, info, ei, json, path, handles);
            }
        }
        let mut reflected = target.reflect_mut();
        match (json, &mut reflected) {
            (Value::Object(map), ReflectMut::Struct(s)) => {
                let names: Vec<String> = (0..s.field_len())
                    .filter_map(|i| s.name_at(i).map(str::to_string))
                    .collect();
                for (key, value) in map {
                    let Some(field) = s.field_mut(key) else {
                        let suggestion = best_match(key, &names);
                        let err = EngineError::param_error(
                            path,
                            format!("unknown field `{key}` for `{type_name}`"),
                            suggestion.as_ref().map(|s| format!("did you mean `{s}`?")),
                        );
                        return Err(err.with_details(json!({ "path": path, "fields": names })));
                    };
                    self.apply(field, value, &format!("{path}.{key}"), handles)?;
                }
            }
            (_, ReflectMut::TupleStruct(ts)) if ts.field_len() == 1 => {
                let field = ts.field_mut(0).expect("one field");
                return self.apply(field, json, path, handles);
            }
            (Value::Array(items), ReflectMut::TupleStruct(ts)) => {
                if items.len() != ts.field_len() {
                    return Err(EngineError::param_error(
                        path,
                        format!(
                            "`{type_name}` takes {} values, got {}",
                            ts.field_len(),
                            items.len()
                        ),
                        None,
                    ));
                }
                for (index, item) in items.iter().enumerate() {
                    let field = ts.field_mut(index).expect("index in range");
                    self.apply(field, item, &format!("{path}[{index}]"), handles)?;
                }
            }
            (Value::Array(items), ReflectMut::Tuple(t)) => {
                if items.len() != t.field_len() {
                    return Err(EngineError::param_error(
                        path,
                        format!("tuple takes {} values, got {}", t.field_len(), items.len()),
                        None,
                    ));
                }
                for (index, item) in items.iter().enumerate() {
                    let field = t.field_mut(index).expect("index in range");
                    self.apply(field, item, &format!("{path}[{index}]"), handles)?;
                }
            }
            (Value::Array(items), ReflectMut::List(list)) => {
                while list.len() > items.len() {
                    list.pop();
                }
                let element_info = match info {
                    Some(TypeInfo::List(li)) => li.item_info(),
                    _ => None,
                };
                for (index, item) in items.iter().enumerate() {
                    let item_path = format!("{path}[{index}]");
                    if index < list.len() {
                        let existing = list.get_mut(index).expect("index in range");
                        self.apply(existing, item, &item_path, handles)?;
                    } else {
                        let element_info = element_info.ok_or_else(|| {
                            EngineError::param_error(
                                &item_path,
                                format!("cannot append to `{type_name}`: element type is unknown"),
                                None,
                            )
                        })?;
                        list.push(
                            self.new_inline_value(element_info, item, &item_path)?
                                .into_partial_reflect(),
                        );
                    }
                }
            }
            (Value::Array(items), ReflectMut::Array(array)) => {
                if items.len() > array.len() {
                    return Err(EngineError::param_error(
                        path,
                        format!(
                            "`{type_name}` has {} elements, got {}",
                            array.len(),
                            items.len()
                        ),
                        None,
                    ));
                }
                for (index, item) in items.iter().enumerate() {
                    let existing = array.get_mut(index).expect("index in range");
                    self.apply(existing, item, &format!("{path}[{index}]"), handles)?;
                }
            }
            (Value::Object(map), ReflectMut::Map(map_reflect)) => {
                let (key_info, value_info) = match info {
                    Some(TypeInfo::Map(mi)) => (mi.key_info(), mi.value_info()),
                    _ => (None, None),
                };
                for (key, value) in map {
                    let entry_path = format!("{path}[{key}]");
                    let key_info = key_info.ok_or_else(|| {
                        EngineError::param_error(&entry_path, "map key type is unknown", None)
                    })?;
                    let key_value =
                        self.new_inline_value(key_info, &Value::String(key.clone()), &entry_path)?;
                    match map_reflect.get_mut(key_value.as_partial_reflect()) {
                        Some(existing) => self.apply(existing, value, &entry_path, handles)?,
                        None => {
                            let value_info = value_info.ok_or_else(|| {
                                EngineError::param_error(
                                    &entry_path,
                                    "map value type is unknown",
                                    None,
                                )
                            })?;
                            let entry = self.new_inline_value(value_info, value, &entry_path)?;
                            map_reflect.insert_boxed(
                                key_value.into_partial_reflect(),
                                entry.into_partial_reflect(),
                            );
                        }
                    }
                }
            }
            (Value::Array(items), ReflectMut::Set(set)) => {
                let element_info = match info {
                    Some(TypeInfo::Set(si)) => self.registry.get_type_info(si.value_ty().id()),
                    _ => None,
                };
                for (index, item) in items.iter().enumerate() {
                    let entry_path = format!("{path}[{index}]");
                    let element_info = element_info.ok_or_else(|| {
                        EngineError::param_error(&entry_path, "set element type is unknown", None)
                    })?;
                    set.insert_boxed(
                        self.new_inline_value(element_info, item, &entry_path)?
                            .into_partial_reflect(),
                    );
                }
            }
            (_, ReflectMut::Opaque(_)) => {
                return self.apply_leaf(target, json, path);
            }
            (json, reflected) => {
                let expected = match reflected {
                    ReflectMut::Struct(_) | ReflectMut::Map(_) => "an object",
                    ReflectMut::Enum(_) => "a variant name",
                    ReflectMut::List(_) | ReflectMut::Array(_) | ReflectMut::Set(_) => "an array",
                    ReflectMut::TupleStruct(_) | ReflectMut::Tuple(_) => "an array",
                    ReflectMut::Opaque(_) => "a value",
                };
                return Err(EngineError::param_error(
                    path,
                    format!(
                        "expected {expected} for `{type_name}`, got {}",
                        describe_json(json)
                    ),
                    None,
                ));
            }
        }
        Ok(())
    }

    /// Types with a hand-written JSON form. Returns `Ok(true)` when handled.
    fn apply_special(
        &self,
        target: &mut dyn PartialReflect,
        info: &'static TypeInfo,
        json: &Value,
        path: &str,
        handles: &[UntypedHandle],
    ) -> Result<bool, EngineError> {
        let type_id = info.type_id();
        if let Some(n) = vector_len(type_id) {
            let mut current = [0.0f64; 4];
            read_vector(target, type_id, &mut current)?;
            let values = vector_from_json(json, n, path, &current)?;
            write_vector(target, type_id, &values)?;
            return Ok(true);
        }
        if type_id == TypeId::of::<Quat>() {
            let quat = downcast_mut::<Quat>(target, "Quat")?;
            *quat = quat_from_json(json, *quat, path)?;
            return Ok(true);
        }
        if type_id == TypeId::of::<Entity>() {
            let entity = match json.get(ENTITY_KEY).and_then(Value::as_u64) {
                Some(bits) => Entity::from_bits(bits),
                None => {
                    return Err(EngineError::param_error(
                        path,
                        "expected an entity id such as \"4v0\"",
                        None,
                    ));
                }
            };
            *downcast_mut::<Entity>(target, "Entity")? = entity;
            return Ok(true);
        }
        if type_id == TypeId::of::<Color>() {
            let (red, green, blue, alpha) = color_from_json(json, path)?;
            *downcast_mut::<Color>(target, "Color")? = Color::srgba(red, green, blue, alpha);
            return Ok(true);
        }
        if type_id == TypeId::of::<LinearRgba>() {
            let (red, green, blue, alpha) = color_from_json(json, path)?;
            *downcast_mut::<LinearRgba>(target, "LinearRgba")? =
                Color::srgba(red, green, blue, alpha).to_linear();
            return Ok(true);
        }
        if type_id == TypeId::of::<Name>() {
            let Value::String(text) = json else {
                return Err(EngineError::param_error(path, "expected a string", None));
            };
            downcast_mut::<Name>(target, "Name")?.set(text.clone());
            return Ok(true);
        }
        if self.is_handle(type_id) {
            if json.is_null() {
                // Phase A leaves null (empty handle): keep the target's current/default value.
                return Ok(true);
            }
            let index = json
                .get(HANDLE_KEY)
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    EngineError::param_error(path, "expected an asset path string", None)
                })?;
            let handle = handles
                .get(index as usize)
                .ok_or_else(|| EngineError::internal("handle index out of range"))?
                .clone();
            let typed = self
                .registry
                .get(type_id)
                .and_then(|reg| reg.data::<ReflectHandle>())
                .ok_or_else(|| EngineError::internal("missing ReflectHandle"))?
                .typed(handle);
            target
                .try_apply(typed.as_partial_reflect())
                .map_err(|err| apply_error(path, err))?;
            return Ok(true);
        }
        if info.type_path().starts_with(OPTION_PREFIX) {
            let TypeInfo::Enum(ei) = info else {
                return Ok(false);
            };
            let is_some = {
                let ReflectRef::Enum(e) = target.reflect_ref() else {
                    return Ok(false);
                };
                e.variant_name() == "Some"
            };
            if json.is_null() {
                if is_some {
                    target
                        .try_apply(&DynamicEnum::new("None", DynamicVariant::Unit))
                        .map_err(|err| apply_error(path, err))?;
                }
                return Ok(true);
            }
            if is_some {
                let ReflectMut::Enum(e) = target.reflect_mut() else {
                    return Ok(false);
                };
                let inner = e.field_at_mut(0).expect("Some payload");
                return self.apply(inner, json, path, handles).map(|_| true);
            }
            let inner_info = option_inner(ei)
                .ok_or_else(|| EngineError::internal("Option without Some payload"))?;
            let inner = self.new_inline_value(inner_info, json, path)?;
            let mut tuple = DynamicTuple::default();
            tuple.insert_boxed(inner.into_partial_reflect());
            let mut variant = DynamicEnum::new("Some", DynamicVariant::Tuple(tuple));
            variant.set_represented_type(Some(info));
            target
                .try_apply(&variant)
                .map_err(|err| apply_error(path, err))?;
            return Ok(true);
        }
        Ok(false)
    }

    fn apply_enum(
        &self,
        target: &mut dyn PartialReflect,
        info: &'static TypeInfo,
        ei: &'static EnumInfo,
        json: &Value,
        path: &str,
        handles: &[UntypedHandle],
    ) -> Result<(), EngineError> {
        let type_name = short_name(info.type_path());
        let (variant_name, payload): (String, Option<Value>) = match json {
            Value::String(name) => (name.clone(), None),
            Value::Object(map) if map.len() == 1 => {
                let (name, value) = map.iter().next().expect("one key");
                (name.clone(), Some(value.clone()))
            }
            _ => {
                return Err(EngineError::param_error(
                    path,
                    format!("expected a variant name or `{{\"Variant\": ...}}` for `{type_name}`"),
                    Some(format!("variants: {}", ei.variant_names().join(", "))),
                ));
            }
        };
        let Some(variant) = ei.variant(&variant_name) else {
            let names: Vec<String> = ei.variant_names().iter().map(|s| s.to_string()).collect();
            let suggestion = best_match(&variant_name, &names);
            let err = EngineError::param_error(
                path,
                format!("unknown variant `{variant_name}` for `{type_name}`"),
                suggestion.as_ref().map(|s| format!("did you mean `{s}`?")),
            );
            return Err(err.with_details(json!({ "path": path, "variants": names })));
        };
        let current = {
            let ReflectRef::Enum(e) = target.reflect_ref() else {
                return Err(EngineError::internal("enum type mismatch"));
            };
            e.variant_name().to_string()
        };
        let needs = |what: &str| {
            EngineError::param_error(
                path,
                format!("variant `{variant_name}` of `{type_name}` needs {what}"),
                None,
            )
        };
        if current == variant_name {
            let ReflectMut::Enum(e) = target.reflect_mut() else {
                return Err(EngineError::internal("enum type mismatch"));
            };
            match (variant, payload.as_ref()) {
                (VariantInfo::Unit(_), _) => {}
                (VariantInfo::Tuple(tv), Some(value)) => {
                    if tv.field_len() == 1 {
                        let field = e.field_at_mut(0).expect("field 0");
                        self.apply(field, value, path, handles)?;
                    } else {
                        let Value::Array(items) = value else {
                            return Err(needs("an array of values"));
                        };
                        for (index, item) in items.iter().enumerate() {
                            let Some(field) = e.field_at_mut(index) else {
                                break;
                            };
                            self.apply(field, item, &format!("{path}[{index}]"), handles)?;
                        }
                    }
                }
                (VariantInfo::Struct(sv), Some(Value::Object(fields))) => {
                    for (key, value) in fields {
                        let Some(field) = e.field_mut(key) else {
                            let names: Vec<String> =
                                sv.iter().map(|f| f.name().to_string()).collect();
                            let suggestion = best_match(key, &names);
                            return Err(EngineError::param_error(
                                format!("{path}.{key}"),
                                format!("unknown field `{key}` for variant `{variant_name}`"),
                                suggestion.as_ref().map(|s| format!("did you mean `{s}`?")),
                            ));
                        };
                        self.apply(field, value, &format!("{path}.{key}"), handles)?;
                    }
                }
                (VariantInfo::Struct(_), _) => return Err(needs("an object of fields")),
                (VariantInfo::Tuple(_), _) => return Err(needs("a value")),
            }
            return Ok(());
        }
        // Switching variant: build the whole variant, defaulting fields the JSON omits.
        let mut dynamic = self.variant_value(ei, variant, payload.as_ref(), path)?;
        dynamic.set_represented_type(Some(info));
        target
            .try_apply(&dynamic)
            .map_err(|err| apply_error(path, err))
    }

    fn variant_value(
        &self,
        _ei: &'static EnumInfo,
        variant: &'static VariantInfo,
        payload: Option<&Value>,
        path: &str,
    ) -> Result<DynamicEnum, EngineError> {
        let name = variant.name().to_string();
        match variant {
            VariantInfo::Unit(_) => Ok(DynamicEnum::new(name, DynamicVariant::Unit)),
            VariantInfo::Tuple(tv) => {
                let mut tuple = DynamicTuple::default();
                let items: Vec<Value> = match payload {
                    None => Vec::new(),
                    Some(Value::Array(items)) => items.clone(),
                    Some(other) if tv.field_len() == 1 => vec![other.clone()],
                    Some(_) => {
                        return Err(EngineError::param_error(
                            path,
                            format!(
                                "variant `{name}` needs an array of {} values",
                                tv.field_len()
                            ),
                            None,
                        ));
                    }
                };
                for index in 0..tv.field_len() {
                    tuple.insert_boxed(
                        self.variant_field(
                            tv.field_at(index),
                            items.get(index),
                            &format!("{name}.{index}"),
                            path,
                        )?
                        .into_partial_reflect(),
                    );
                }
                Ok(DynamicEnum::new(name, DynamicVariant::Tuple(tuple)))
            }
            VariantInfo::Struct(sv) => {
                let mut object = DynamicStruct::default();
                let fields: JsonMap<String, Value> = match payload {
                    None => JsonMap::new(),
                    Some(Value::Object(fields)) => fields.clone(),
                    Some(_) => {
                        return Err(EngineError::param_error(
                            path,
                            format!("variant `{name}` needs an object of fields"),
                            None,
                        ));
                    }
                };
                for field in sv.iter() {
                    object.insert_boxed(
                        field.name(),
                        self.variant_field(
                            Some(field),
                            fields.get(field.name()),
                            &format!("{name}.{}", field.name()),
                            path,
                        )?
                        .into_partial_reflect(),
                    );
                }
                Ok(DynamicEnum::new(name, DynamicVariant::Struct(object)))
            }
        }
    }

    fn variant_field(
        &self,
        field: Option<&'static (impl FieldInfo + 'static)>,
        provided: Option<&Value>,
        label: &str,
        path: &str,
    ) -> Result<Box<dyn Reflect>, EngineError> {
        let info = field.and_then(FieldInfo::type_info).ok_or_else(|| {
            EngineError::param_error(
                path,
                format!("field `{label}` has a type that cannot be reflected"),
                None,
            )
        })?;
        let field_path = format!("{path}.{label}");
        match provided {
            Some(value) => self.new_inline_value(info, value, &field_path),
            None => self.default_value(info.type_id(), &field_path),
        }
    }

    fn apply_leaf(
        &self,
        target: &mut dyn PartialReflect,
        json: &Value,
        path: &str,
    ) -> Result<(), EngineError> {
        let type_name = short_name(target.reflect_type_path());
        let normalized = normalize_number(json);
        macro_rules! try_leaf {
            ($($ty:ty),* $(,)?) => {
                $(if let Some(slot) = target.try_as_reflect_mut().filter(|r| r.type_id() == TypeId::of::<$ty>()).and_then(|r| r.downcast_mut::<$ty>()) {
                    let value: $ty = serde_json::from_value(normalized.clone())
                        .map_err(|err| EngineError::param_error(path, format!("expected {}", plain_type_name::<$ty>()), Some(err.to_string())))?;
                    *slot = value;
                    return Ok(());
                })*
            };
        }
        for_leaves!(try_leaf);
        let Some(reflect) = target.try_as_reflect_mut() else {
            return Err(EngineError::param_error(
                path,
                format!("`{type_name}` cannot be set through reflection"),
                None,
            ));
        };
        if let Some(deserializer) = self
            .registry
            .get(reflect.type_id())
            .and_then(|reg| reg.data::<ReflectDeserialize>())
        {
            let text = normalized.to_string();
            let mut de = serde_json::Deserializer::from_str(&text);
            return match deserializer.deserialize(&mut de) {
                Ok(value) => target
                    .try_apply(value.as_partial_reflect())
                    .map_err(|err| apply_error(path, err)),
                Err(err) => Err(EngineError::param_error(
                    path,
                    format!("invalid value for `{type_name}`"),
                    Some(err.to_string()),
                )),
            };
        }
        Err(EngineError::param_error(
            path,
            format!("`{type_name}` cannot be set from JSON"),
            None,
        ))
    }

    // ---------------------------------------------------------------- reading

    /// Convert a reflected value to the agent-facing JSON form.
    pub fn to_json(
        &self,
        world: &World,
        value: &dyn PartialReflect,
        path: &str,
    ) -> Result<Value, EngineError> {
        if let Some(info) = value.get_represented_type_info()
            && let Some(special) = self.special_to_json(world, value, info)?
        {
            return Ok(special);
        }
        match value.reflect_ref() {
            ReflectRef::Struct(s) => {
                let mut out = JsonMap::new();
                for (name, field) in s.iter_fields() {
                    out.insert(
                        name.to_string(),
                        self.to_json(world, field, &format!("{path}.{name}"))?,
                    );
                }
                Ok(Value::Object(out))
            }
            ReflectRef::TupleStruct(ts) if ts.field_len() == 1 => {
                self.to_json(world, ts.field(0).expect("one field"), path)
            }
            ReflectRef::TupleStruct(ts) => self.seq_to_json(
                world,
                (0..ts.field_len()).map(|i| ts.field(i).expect("index in range")),
                path,
            ),
            ReflectRef::Tuple(t) => self.seq_to_json(
                world,
                (0..t.field_len()).map(|i| t.field(i).expect("index in range")),
                path,
            ),
            ReflectRef::List(l) => self.seq_to_json(world, l.iter(), path),
            ReflectRef::Array(a) => self.seq_to_json(world, a.iter(), path),
            ReflectRef::Map(m) => {
                let mut object = JsonMap::new();
                let mut pairs = Vec::new();
                let mut all_string_keys = true;
                for (key, item) in m.iter() {
                    let key_json = self.to_json(world, key, path)?;
                    let value_json = self.to_json(world, item, path)?;
                    match key_json {
                        Value::String(text) if all_string_keys => {
                            object.insert(text, value_json);
                        }
                        other => {
                            all_string_keys = false;
                            pairs.push(Value::Array(vec![other, value_json]));
                        }
                    }
                }
                Ok(if all_string_keys {
                    Value::Object(object)
                } else {
                    Value::Array(pairs)
                })
            }
            ReflectRef::Set(s) => self.seq_to_json(world, s.iter(), path),
            ReflectRef::Enum(e) => {
                let variant_name = e.variant_name().to_string();
                if value.reflect_type_path().starts_with(OPTION_PREFIX) {
                    return if variant_name == "None" {
                        Ok(Value::Null)
                    } else {
                        self.to_json(world, e.field_at(0).expect("Some payload"), path)
                    };
                }
                match e.variant_type() {
                    VariantType::Unit => Ok(Value::String(variant_name)),
                    VariantType::Tuple if e.field_len() == 1 => Ok(
                        json!({ variant_name: self.to_json(world, e.field_at(0).expect("field 0"), path)? }),
                    ),
                    VariantType::Tuple => {
                        let items = self.seq_to_json(
                            world,
                            (0..e.field_len()).map(|i| e.field_at(i).expect("index in range")),
                            path,
                        )?;
                        Ok(json!({ variant_name: items }))
                    }
                    VariantType::Struct => {
                        let mut out = JsonMap::new();
                        for field in e.iter_fields() {
                            out.insert(
                                field.name().expect("named field").to_string(),
                                self.to_json(world, field.value(), path)?,
                            );
                        }
                        Ok(json!({ variant_name: Value::Object(out) }))
                    }
                }
            }
            ReflectRef::Opaque(_) => self.leaf_to_json(value),
        }
    }

    fn seq_to_json<'v>(
        &self,
        world: &World,
        items: impl Iterator<Item = &'v dyn PartialReflect>,
        path: &str,
    ) -> Result<Value, EngineError> {
        let mut out = Vec::new();
        for (index, item) in items.enumerate() {
            out.push(self.to_json(world, item, &format!("{path}[{index}]"))?);
        }
        Ok(Value::Array(out))
    }

    fn special_to_json(
        &self,
        world: &World,
        value: &dyn PartialReflect,
        info: &'static TypeInfo,
    ) -> Result<Option<Value>, EngineError> {
        let type_id = info.type_id();
        if let Some(n) = vector_len(type_id) {
            let mut buffer = [0.0f64; 4];
            read_vector(value, type_id, &mut buffer)?;
            return Ok(Some(Value::Array(
                buffer[..n].iter().map(|v| number_json(*v)).collect(),
            )));
        }
        if type_id == TypeId::of::<Quat>() {
            let quat = downcast_ref::<Quat>(value, "Quat")?;
            return Ok(Some(json!({
                "x": trim(quat.x as f64), "y": trim(quat.y as f64), "z": trim(quat.z as f64), "w": trim(quat.w as f64),
            })));
        }
        if type_id == TypeId::of::<Entity>() {
            return Ok(Some(Value::String(entity_id::encode(*downcast_ref::<
                Entity,
            >(
                value, "Entity"
            )?))));
        }
        if type_id == TypeId::of::<Color>() {
            return Ok(Some(color_to_json(
                downcast_ref::<Color>(value, "Color")?.to_srgba(),
            )));
        }
        if type_id == TypeId::of::<LinearRgba>() {
            return Ok(Some(color_to_json(
                Color::LinearRgba(*downcast_ref::<LinearRgba>(value, "LinearRgba")?).to_srgba(),
            )));
        }
        if type_id == TypeId::of::<Name>() {
            return Ok(Some(Value::String(
                downcast_ref::<Name>(value, "Name")?.as_str().to_string(),
            )));
        }
        if self.is_handle(type_id) {
            let reflect = value
                .try_as_reflect()
                .ok_or_else(|| EngineError::internal("handle is not Reflect"))?;
            let handle = self
                .registry
                .get(type_id)
                .and_then(|reg| reg.data::<ReflectHandle>())
                .and_then(|rh| rh.downcast_handle_untyped(reflect.as_any()))
                .ok_or_else(|| EngineError::internal("handle type mismatch"))?;
            return Ok(Some(handle_to_json(world, &handle)));
        }
        Ok(None)
    }

    fn leaf_to_json(&self, value: &dyn PartialReflect) -> Result<Value, EngineError> {
        macro_rules! read_leaf {
            ($($ty:ty),* $(,)?) => {
                $(if let Some(slot) = value.try_as_reflect().filter(|r| r.type_id() == TypeId::of::<$ty>()).and_then(|r| r.downcast_ref::<$ty>()) {
                    return Ok(LeafJson::to_json(slot));
                })*
            };
        }
        for_leaves!(read_leaf);
        if let Some(reflect) = value.try_as_reflect()
            && let Some(serializer) = self
                .registry
                .get(reflect.type_id())
                .and_then(|reg| reg.data::<ReflectSerialize>())
            && let Ok(out) = serializer.serialize(reflect, serde_json::value::Serializer)
        {
            return Ok(out);
        }
        Ok(json!({ "$debug": format!("{value:?}") }))
    }

    // ---------------------------------------------------------------- docs

    /// Agent-facing description of a registered type: fields, docs, accepted forms and the
    /// default value in JSON form.
    pub fn describe(&self, info: &'static TypeInfo) -> Result<Value, EngineError> {
        let type_name = short_name(info.type_path());
        let default = match self.default_value(info.type_id(), &type_name) {
            Ok(mut value) => self
                .to_json(&World::new(), value.as_partial_reflect_mut(), &type_name)
                .unwrap_or(Value::Null),
            Err(err) => json!({ "$unavailable": err.message }),
        };
        let mut out = json!({
            "name": type_name,
            "type_path": info.type_path(),
            "description": info.docs().unwrap_or(""),
            "accepts": accepts(info),
            "default": default,
        });
        out["fields"] = Value::Array(
            fields(info)
                .iter()
                .map(|(name, docs, field_info)| self.field_doc(name, *docs, *field_info))
                .collect(),
        );
        if let TypeInfo::Enum(ei) = info {
            out["variants"] = json!(ei.variant_names());
            out["variant_details"] = Value::Object(
                ei.iter()
                    .map(|variant| {
                        let detail = match variant {
                            VariantInfo::Unit(_) => json!("unit"),
                            other => json!({ "fields": other_fields(other).iter().map(|(name, docs, info)| self.field_doc(name, *docs, *info)).collect::<Vec<_>>() }),
                        };
                        (variant.name().to_string(), detail)
                    })
                    .collect(),
            );
        }
        Ok(out)
    }

    fn field_doc(
        &self,
        name: &str,
        docs: Option<&'static str>,
        info: Option<&'static TypeInfo>,
    ) -> Value {
        let Some(info) = info else {
            return json!({ "name": name, "type": "?", "description": docs.unwrap_or("") });
        };
        json!({
            "name": name,
            "type": short_name(info.type_path()),
            "description": docs.unwrap_or(""),
            "accepts": accepts(info),
        })
    }
}

/// Uniform access to `NamedField` / `UnnamedField`.
trait FieldInfo {
    fn type_info(&self) -> Option<&'static TypeInfo>;
}

impl FieldInfo for NamedField {
    fn type_info(&self) -> Option<&'static TypeInfo> {
        NamedField::type_info(self)
    }
}

impl FieldInfo for UnnamedField {
    fn type_info(&self) -> Option<&'static TypeInfo> {
        UnnamedField::type_info(self)
    }
}

// -------------------------------------------------------------------- helpers

fn at(path: &str, err: EngineError) -> EngineError {
    if err.code == ErrorCode::InvalidParams && err.details.get("path").is_none() {
        return err.with_details(json!({ "path": path }));
    }
    err
}

fn apply_error(path: &str, err: ApplyError) -> EngineError {
    EngineError::param_error(path, format!("could not apply the value: {err}"), None)
}

fn downcast_mut<'t, T: 'static>(
    target: &'t mut dyn PartialReflect,
    what: &str,
) -> Result<&'t mut T, EngineError> {
    target
        .try_as_reflect_mut()
        .and_then(|r| r.downcast_mut::<T>())
        .ok_or_else(|| EngineError::internal(format!("{what} type mismatch")))
}

fn downcast_ref<'t, T: 'static>(
    target: &'t dyn PartialReflect,
    what: &str,
) -> Result<&'t T, EngineError> {
    target
        .try_as_reflect()
        .and_then(|r| r.downcast_ref::<T>())
        .ok_or_else(|| EngineError::internal(format!("{what} type mismatch")))
}

fn plain_type_name<T>() -> &'static str {
    match std::any::type_name::<T>().rsplit("::").next() {
        Some("f32") => "a number",
        Some("f64") => "a number",
        Some("bool") => "a boolean",
        Some(
            t @ ("u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize"),
        ) => {
            // Leak-free: the suffix of a type name is still `'static`.
            let start = std::any::type_name::<T>().len() - t.len();
            &std::any::type_name::<T>()[start..]
        }
        Some("String") => "a string",
        Some("char") => "a single character",
        _ => std::any::type_name::<T>(),
    }
}

/// Remove float noise from `f32 → f64` conversions (`0.1f32` prints as `0.1`).
pub fn trim(value: f64) -> f64 {
    if value.is_finite() {
        (value * 1e6).round() / 1e6
    } else {
        value
    }
}

fn number_json(value: f64) -> Value {
    serde_json::Number::from_f64(trim(value))
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

trait LeafJson {
    fn to_json(&self) -> Value;
}

impl LeafJson for bool {
    fn to_json(&self) -> Value {
        json!(self)
    }
}
macro_rules! impl_leaf_int {
    ($($ty:ty),*) => {$(
        impl LeafJson for $ty {
            fn to_json(&self) -> Value {
                json!(self)
            }
        }
    )*};
}
impl_leaf_int!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);
impl LeafJson for f32 {
    fn to_json(&self) -> Value {
        number_json(*self as f64)
    }
}
impl LeafJson for f64 {
    fn to_json(&self) -> Value {
        number_json(*self)
    }
}
impl LeafJson for char {
    fn to_json(&self) -> Value {
        json!(self.to_string())
    }
}

impl LeafJson for String {
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
}

fn describe_json(json: &Value) -> String {
    match json {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("a boolean ({b})"),
        Value::Number(n) => format!("a number ({n})"),
        Value::String(s) => format!("a string (\"{s}\")"),
        Value::Array(items) => format!("an array of {} items", items.len()),
        Value::Object(map) => {
            format!(
                "an object with keys [{}]",
                map.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        }
    }
}

/// `1.0` is fine for an integer field; `1.5` is not.
fn normalize_number(json: &Value) -> Value {
    match json.as_f64() {
        Some(float)
            if json.is_number()
                && float.fract() == 0.0
                && json.as_i64().is_none()
                && float.abs() <= i64::MAX as f64 =>
        {
            json!(float as i64)
        }
        _ => json.clone(),
    }
}

/// Accept `[x, y(, z(, w))]` (all components) or `{x, y, z, w}` (only the given ones;
/// the rest keep their current value).
fn vector_from_json(
    json: &Value,
    n: usize,
    path: &str,
    current: &[f64; 4],
) -> Result<[f64; 4], EngineError> {
    let labels = ["x", "y", "z", "w"];
    let mut out = [0.0f64; 4];
    match json {
        Value::Array(items) => {
            if items.len() != n {
                return Err(EngineError::param_error(
                    path,
                    format!("expected {n} numbers, got {}", items.len()),
                    None,
                ));
            }
            for (slot, item) in out.iter_mut().zip(items) {
                *slot = as_number(item, path)?;
            }
        }
        Value::Object(map) => {
            out.copy_from_slice(current);
            for (key, item) in map {
                let Some(index) = labels[..n].iter().position(|label| label == key) else {
                    return Err(EngineError::param_error(
                        format!("{path}.{key}"),
                        format!("unknown component `{key}`"),
                        Some(format!("use one of: {}", labels[..n].join(", "))),
                    ));
                };
                out[index] = as_number(item, path)?;
            }
        }
        _ => {
            return Err(EngineError::param_error(
                path,
                format!(
                    "expected {n} numbers as [x, y, ...] or {{x, y, ...}}; got {}",
                    describe_json(json)
                ),
                None,
            ));
        }
    }
    Ok(out)
}

fn as_number(json: &Value, path: &str) -> Result<f64, EngineError> {
    json.as_f64().ok_or_else(|| {
        EngineError::param_error(
            path,
            format!("expected a number, got {}", describe_json(json)),
            None,
        )
    })
}

fn quat_from_json(json: &Value, current: Quat, path: &str) -> Result<Quat, EngineError> {
    match json {
        Value::String(text) if text == "identity" => Ok(Quat::IDENTITY),
        Value::Array(_) => {
            let values = vector_from_json(json, 4, path, &[0.0; 4])?;
            Ok(Quat::from_xyzw(
                values[0] as f32,
                values[1] as f32,
                values[2] as f32,
                values[3] as f32,
            ))
        }
        Value::Object(map) => {
            if let Some(euler) = map.get("euler_deg").or_else(|| map.get("euler_degrees")) {
                let [x, y, z] = angles(euler, false, &format!("{path}.euler_deg"))?;
                return Ok(Quat::from_euler(EulerRot::XYZ, x, y, z));
            }
            if let Some(euler) = map.get("euler") {
                let [x, y, z] = angles(euler, true, &format!("{path}.euler"))?;
                return Ok(Quat::from_euler(EulerRot::XYZ, x, y, z));
            }
            if let Some(axis_angle) = map.get("axis_angle") {
                let values =
                    vector_from_json(axis_angle, 4, &format!("{path}.axis_angle"), &[0.0; 4])?;
                let axis = Vec3::new(values[0] as f32, values[1] as f32, values[2] as f32);
                if axis.length_squared() == 0.0 {
                    return Err(EngineError::param_error(
                        path,
                        "`axis_angle` axis must not be zero",
                        None,
                    ));
                }
                return Ok(Quat::from_axis_angle(
                    axis.normalize(),
                    values[3] as f32 * std::f32::consts::PI / 180.0,
                ));
            }
            let mut out = current;
            for (key, item) in map {
                let slot = match key.as_str() {
                    "x" => &mut out.x,
                    "y" => &mut out.y,
                    "z" => &mut out.z,
                    "w" => &mut out.w,
                    _ => {
                        return Err(EngineError::param_error(
                            format!("{path}.{key}"),
                            format!("unknown component `{key}`"),
                            Some("use x, y, z, w — or {\"euler_deg\": [x, y, z]} or {\"axis_angle\": [ax, ay, az, deg]}".to_string()),
                        ))
                    }
                };
                *slot = as_number(item, path)? as f32;
            }
            Ok(out)
        }
        _ => Err(EngineError::param_error(
            path,
            "expected {x, y, z, w}, [x, y, z, w], {\"euler_deg\": [x, y, z]} or {\"axis_angle\": [ax, ay, az, deg]}",
            None,
        )),
    }
}

fn angles(json: &Value, radians: bool, path: &str) -> Result<[f32; 3], EngineError> {
    let values = vector_from_json(json, 3, path, &[0.0; 4])?;
    let mut out = [0.0f32; 3];
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = if radians {
            value as f32
        } else {
            (value * std::f64::consts::PI / 180.0) as f32
        };
    }
    Ok(out)
}

/// sRGB components in 0..1 (inputs may also use the 0..255 scale).
pub(crate) fn color_from_json(
    json: &Value,
    path: &str,
) -> Result<(f32, f32, f32, f32), EngineError> {
    let bad = || {
        EngineError::param_error(
            path,
            "expected \"#rrggbb[aa]\", a CSS color name, [r, g, b] or [r, g, b, a]",
            None,
        )
    };
    let channel = |value: &Value, scale: f64| {
        as_number(value, path).map(|v| (v * scale).clamp(0.0, 1.0) as f32)
    };
    match json {
        Value::String(text) => csscolorparser::parse(text)
            .map(|color| (color.r, color.g, color.b, color.a))
            .map_err(|_| bad()),
        Value::Array(items) if items.len() == 3 || items.len() == 4 => {
            let scale = if items
                .iter()
                .any(|item| item.as_f64().is_some_and(|v| v > 1.0))
            {
                1.0 / 255.0
            } else {
                1.0
            };
            Ok((
                channel(&items[0], scale)?,
                channel(&items[1], scale)?,
                channel(&items[2], scale)?,
                items
                    .get(3)
                    .map(|v| channel(v, scale))
                    .transpose()?
                    .unwrap_or(1.0),
            ))
        }
        Value::Object(map) => {
            let get = |keys: [&str; 2], scale: f64, fallback: f32| -> Result<f32, EngineError> {
                match map.get(keys[0]).or_else(|| map.get(keys[1])) {
                    Some(value) => channel(value, scale),
                    None => Ok(fallback),
                }
            };
            let scale = if map
                .values()
                .any(|item| item.as_f64().is_some_and(|v| v > 1.0))
            {
                1.0 / 255.0
            } else {
                1.0
            };
            Ok((
                get(["red", "r"], scale, 0.0)?,
                get(["green", "g"], scale, 0.0)?,
                get(["blue", "b"], scale, 0.0)?,
                get(["alpha", "a"], scale, 1.0)?,
            ))
        }
        _ => Err(bad()),
    }
}

fn color_to_json(srgba: Srgba) -> Value {
    json!([
        trim(srgba.red as f64),
        trim(srgba.green as f64),
        trim(srgba.blue as f64),
        trim(srgba.alpha as f64)
    ])
}

fn handle_to_json(world: &World, handle: &UntypedHandle) -> Value {
    if let Some(key) = world
        .get_resource::<RuntimeAssets>()
        .and_then(|assets| assets.key_of(handle.id()))
    {
        return Value::String(key.to_string());
    }
    match handle.path() {
        Some(path) => Value::String(path.to_string()),
        None => json!({ "$asset": format!("{:?}", handle.id()) }),
    }
}

fn accepts(info: &TypeInfo) -> String {
    let type_id = info.type_id();
    if type_id == TypeId::of::<Entity>() {
        return "entity id \"4v0\" (index v generation)".to_string();
    }
    if type_id == TypeId::of::<Quat>() {
        return "{x, y, z, w} | [x, y, z, w] | {\"euler_deg\": [x, y, z]} | {\"axis_angle\": [ax, ay, az, deg]}".to_string();
    }
    if type_id == TypeId::of::<Color>() || type_id == TypeId::of::<LinearRgba>() {
        return "\"#ff0000\" | \"red\" | [r, g, b] | [r, g, b, a] (0-1 or 0-255)".to_string();
    }
    if vector_len(type_id).is_some() {
        return "[x, y, ...] | {x, y, ...}".to_string();
    }
    match info {
        TypeInfo::Struct(_) | TypeInfo::TupleStruct(_) => {
            "{ field: value, ... } (missing fields keep their defaults)".to_string()
        }
        TypeInfo::Tuple(_) | TypeInfo::List(_) | TypeInfo::Array(_) | TypeInfo::Set(_) => {
            "[...]".to_string()
        }
        TypeInfo::Map(_) => "{ key: value, ... }".to_string(),
        TypeInfo::Enum(ei) if info.type_path().starts_with(OPTION_PREFIX) => {
            "value or null".to_string()
        }
        TypeInfo::Enum(ei) => format!(
            "\"Variant\" | {{\"Variant\": ...}} — one of: {}",
            ei.variant_names().join(", ")
        ),
        TypeInfo::Opaque(_) => "value".to_string(),
    }
}

/// `(name, docs, type info)` for every field of a struct-like type.
fn fields(info: &TypeInfo) -> Vec<(String, Option<&'static str>, Option<&'static TypeInfo>)> {
    match info {
        TypeInfo::Struct(si) => si
            .iter()
            .map(|f| (f.name().to_string(), f.docs(), f.type_info()))
            .collect(),
        TypeInfo::TupleStruct(tsi) => (0..tsi.field_len())
            .map(|i| tsi.field_at(i).expect("index in range"))
            .map(|f| (f.index().to_string(), f.docs(), f.type_info()))
            .collect(),
        TypeInfo::Tuple(ti) => (0..ti.field_len())
            .map(|i| ti.field_at(i).expect("index in range"))
            .map(|f| (f.index().to_string(), f.docs(), f.type_info()))
            .collect(),
        _ => Vec::new(),
    }
}

fn other_fields(
    variant: &VariantInfo,
) -> Vec<(String, Option<&'static str>, Option<&'static TypeInfo>)> {
    match variant {
        VariantInfo::Struct(sv) => sv
            .iter()
            .map(|f| (f.name().to_string(), f.docs(), f.type_info()))
            .collect(),
        VariantInfo::Tuple(tv) => (0..tv.field_len())
            .map(|i| tv.field_at(i).expect("index in range"))
            .map(|f| (f.index().to_string(), f.docs(), f.type_info()))
            .collect(),
        VariantInfo::Unit(_) => Vec::new(),
    }
}

fn is_option(info: &EnumInfo) -> bool {
    info.type_path().starts_with(OPTION_PREFIX)
}

fn option_inner(info: &EnumInfo) -> Option<&'static TypeInfo> {
    match info.variant("Some")? {
        VariantInfo::Tuple(tv) => tv.field_at(0).and_then(UnnamedField::type_info),
        _ => None,
    }
}

/// The variant to use as a stand-in default when none is registered.
fn default_variant(info: &EnumInfo) -> &VariantInfo {
    for name in [
        "Default",
        "Auto",
        "None",
        "Off",
        "Opaque",
        "Inherited",
        "Unmodified",
    ] {
        if let Some(variant) = info.variant(name) {
            return variant;
        }
    }
    info.variant_at(0)
        .expect("an enum has at least one variant")
}

// -------------------------------------------------------------------- vectors

macro_rules! for_vectors {
    ($m:ident) => {
        $m!(Vec2 => 2, Vec3 => 3, Vec4 => 4, IVec2 => 2, IVec3 => 3, IVec4 => 4, UVec2 => 2, UVec3 => 3, UVec4 => 4, DVec2 => 2, DVec3 => 3, DVec4 => 4);
    };
}

fn vector_len(type_id: TypeId) -> Option<usize> {
    macro_rules! len {
        ($($ty:ty => $n:expr),* $(,)?) => {
            $(if type_id == TypeId::of::<$ty>() { return Some($n); })*
        };
    }
    for_vectors!(len);
    None
}

/// Read a glam vector into `out`; components the value does not have stay untouched.
fn read_vector(
    value: &dyn PartialReflect,
    type_id: TypeId,
    out: &mut [f64; 4],
) -> Result<(), EngineError> {
    macro_rules! read {
        ($($ty:ty => $n:expr),* $(,)?) => {
            $(if type_id == TypeId::of::<$ty>() {
                let array = downcast_ref::<$ty>(value, "vector")?.to_array();
                for (slot, item) in out[..$n].iter_mut().zip(array) {
                    *slot = item as f64;
                }
                return Ok(());
            })*
        };
    }
    for_vectors!(read);
    Err(EngineError::internal("unknown vector type"))
}

fn write_vector(
    target: &mut dyn PartialReflect,
    type_id: TypeId,
    values: &[f64; 4],
) -> Result<(), EngineError> {
    macro_rules! write {
        ($($ty:ty => $n:expr),* $(,)?) => {
            $(if type_id == TypeId::of::<$ty>() {
                *downcast_mut::<$ty>(target, "vector")? = <$ty>::from(std::array::from_fn::<_, $n, _>(|i| values[i] as _));
                return Ok(());
            })*
        };
    }
    for_vectors!(write);
    Err(EngineError::internal("unknown vector type"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::reflect::Typed;

    #[derive(Debug, Clone, bevy::reflect::Reflect, PartialEq)]
    #[reflect(Default)]
    struct Pose {
        translation: Vec3,
        rotation: Quat,
        scale: Vec3,
        tint: Color,
        label: String,
        speed: f32,
        count: u32,
    }

    impl Default for Pose {
        fn default() -> Self {
            Self {
                translation: Vec3::ZERO,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                tint: Color::BLACK,
                label: String::new(),
                speed: 0.0,
                count: 0,
            }
        }
    }

    fn registry() -> TypeRegistry {
        let mut registry = TypeRegistry::new();
        registry.register::<Pose>();
        registry
    }

    fn apply(registry: &TypeRegistry, json: &Value) -> Result<Pose, EngineError> {
        let codec = Codec::new(registry);
        let mut value = Pose::default();
        codec.apply(&mut value, json, "Pose", &[])?;
        Ok(value)
    }

    #[test]
    fn partial_objects_keep_defaults_and_accept_shorthands() {
        let registry = registry();
        let pose = apply(
            &registry,
            &json!({
                "translation": [1, 2, 3],
                "scale": { "y": 2.0 },
                "rotation": { "euler_deg": [90, 0, 0] },
                "tint": "#ff8000",
                "speed": 1,
                "count": 7.0,
            }),
        )
        .unwrap();
        assert_eq!(pose.translation, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(pose.scale, Vec3::new(1.0, 2.0, 1.0));
        assert_eq!(pose.tint, Color::srgb(1.0, 128.0 / 255.0, 0.0));
        assert!(
            (pose.rotation.w - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5,
            "{:?}",
            pose.rotation
        );
        assert_eq!(pose.speed, 1.0);
        assert_eq!(pose.count, 7);
        assert_eq!(pose.label, "");
    }

    #[test]
    fn round_trips_through_the_json_form() {
        let registry = registry();
        let pose = Pose {
            translation: Vec3::new(0.1, 0.2, 0.3),
            speed: 0.1,
            tint: Color::srgb(1.0, 0.0, 0.0),
            ..Pose::default()
        };
        let codec = Codec::new(&registry);
        let out = codec.to_json(&World::new(), &pose, "Pose").unwrap();
        assert_eq!(out["translation"], json!([0.1, 0.2, 0.3]));
        assert_eq!(out["speed"], json!(0.1));
        assert_eq!(
            out["rotation"],
            json!({ "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 })
        );
        assert_eq!(out["tint"], json!([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(out["scale"], json!([1.0, 1.0, 1.0]));
        let restored = apply(&registry, &out).unwrap();
        assert_eq!(restored, pose);
    }

    #[test]
    fn typos_come_back_with_suggestions() {
        let registry = registry();
        let err = apply(&registry, &json!({ "transation": [0, 0, 0] })).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(err.hint.unwrap().contains("translation"));
        assert_eq!(err.details["fields"][0], "translation");
    }

    #[test]
    fn type_errors_point_at_the_field() {
        let registry = registry();
        let err = apply(&registry, &json!({ "translation": [1, "x", 3] })).unwrap_err();
        assert!(err.message.contains("number"), "{err}");
        let err = apply(&registry, &json!({ "count": 1.5 })).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        let err = apply(&registry, &json!({ "speed": null })).unwrap_err();
        assert!(err.message.contains("null"), "{err}");
    }

    #[derive(Debug, Clone, PartialEq, bevy::reflect::Reflect)]
    struct NoRegisteredDefault {
        position: Vec2,
        tag: String,
    }

    #[test]
    fn types_without_reflect_default_are_assembled_from_field_defaults() {
        let mut registry = TypeRegistry::new();
        registry.register::<NoRegisteredDefault>();
        let codec = Codec::new(&registry);
        let info = <NoRegisteredDefault as Typed>::type_info();
        let value = codec
            .new_value(
                &World::new(),
                info,
                &json!({ "tag": "hero" }),
                "NoRegisteredDefault",
            )
            .unwrap();
        let value = value.take::<NoRegisteredDefault>().unwrap();
        assert_eq!(
            value,
            NoRegisteredDefault {
                position: Vec2::ZERO,
                tag: "hero".to_string()
            }
        );
    }

    #[test]
    fn describe_shows_defaults_and_accepts() {
        let registry = registry();
        let doc = Codec::new(&registry)
            .describe(<Pose as Typed>::type_info())
            .unwrap();
        assert_eq!(doc["name"], "Pose");
        assert_eq!(doc["default"]["scale"], json!([1.0, 1.0, 1.0]));
        let fields = doc["fields"].as_array().unwrap();
        let rotation = fields.iter().find(|f| f["name"] == "rotation").unwrap();
        assert!(rotation["accepts"].as_str().unwrap().contains("euler_deg"));
    }
}
