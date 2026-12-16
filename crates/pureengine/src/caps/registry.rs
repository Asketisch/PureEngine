//! `registry.*` — what types exist and what JSON they accept.
//!
//! Bevy registers every reflectable type with its doc comments. These capabilities turn
//! that registry into something an agent can read: a short list of the components worth
//! knowing, and a per-type card with fields, accepted forms and the default value in JSON.

use bevy::reflect::{TypeInfo, TypeRegistry};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use pure_spec::{EngineError, ErrorCode, json, registry::Danger};

use crate::{
    ctx::EngineCtx,
    reflect_json::Codec,
    type_index::{TypeEntry, TypeKind},
};

use super::{Result, first_sentence, types};

/// Which kinds of types to list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KindFilter {
    #[default]
    Component,
    Resource,
    Message,
    Everything,
}

impl KindFilter {
    fn accepts(self, kind: TypeKind) -> bool {
        match self {
            Self::Everything => true,
            Self::Component => kind == TypeKind::Component,
            Self::Resource => kind == TypeKind::Resource,
            Self::Message => kind == TypeKind::Message,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Everything => "type",
            Self::Component => "component",
            Self::Resource => "resource",
            Self::Message => "message",
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComponentsParams {
    /// Only types whose name, path or doc comment contains this text.
    #[serde(default)]
    pub search: Option<String>,
    /// `true`: only the hand-picked types games use most (the recommended starting point).
    #[serde(default)]
    pub featured: bool,
    /// `component` (default), `resource`, `message` or `everything`.
    #[serde(default)]
    pub kind: KindFilter,
    #[serde(default = "default_limit")]
    pub limit: u32,
    #[serde(default)]
    pub offset: u32,
}

fn default_limit() -> u32 {
    120
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TypeSummary {
    /// Name to use in `components` maps, e.g. `Transform` or `MeshMaterial3d<StandardMaterial>`.
    pub name: String,
    pub type_path: String,
    /// `component`, `resource`, `message` or `type`.
    pub kind: &'static str,
    /// Rough area: `2d`, `3d`, `camera`, `light`, `ui`, `text`, `audio`, `transform`, ...
    pub category: &'static str,
    /// First sentence of the type's doc comment, or the curated summary.
    pub summary: String,
    pub featured: bool,
    /// Top-level field names.
    pub fields: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ComponentsResult {
    /// Matches before `limit`/`offset`.
    pub total: usize,
    pub types: Vec<TypeSummary>,
    /// Hint when nothing matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Curated short list: (name, category, summary).
pub const FEATURED: &[(&str, &str, &str)] = &[
    (
        "Transform",
        "transform",
        "Position `translation`, rotation `rotation` (quaternion; accepts `{\"euler_deg\": [x, y, z]}`) and `scale`. Required by anything visible.",
    ),
    (
        "GlobalTransform",
        "transform",
        "World-space transform computed from `Transform` and parents. Written by the engine; read it for positions.",
    ),
    (
        "Visibility",
        "transform",
        "`Inherited` (default), `Hidden` or `Visible`.",
    ),
    (
        "Name",
        "hierarchy",
        "Entity name, shown by `world.entities` and searchable.",
    ),
    (
        "ChildOf",
        "hierarchy",
        "Parent entity (relationship). Prefer the `parent` param of `world.spawn` or `world.reparent`.",
    ),
    (
        "Children",
        "hierarchy",
        "Child entities. Maintained automatically from `ChildOf`.",
    ),
    (
        "Camera",
        "camera",
        "Camera settings: render order, `clear_color`, `viewport`, `is_active`. Required by `Camera2d` / `Camera3d`.",
    ),
    (
        "Camera2d",
        "camera",
        "Makes the entity a 2D (orthographic) camera. One is enough.",
    ),
    (
        "Camera3d",
        "camera",
        "Makes the entity a 3D (perspective) camera; place it with `Transform`.",
    ),
    (
        "Sprite",
        "2d",
        "2D textured or colored quad. `color` + `custom_size` draws a rectangle; `image` draws a texture from `assets/`.",
    ),
    (
        "Anchor",
        "2d",
        "Anchor of a sprite or text as normalized offsets (default centered).",
    ),
    (
        "Mesh2d",
        "2d",
        "2D mesh handle: an `asset.create_mesh` key.",
    ),
    (
        "MeshMaterial2d<ColorMaterial>",
        "2d",
        "Material of a 2D mesh: an `asset.create_material_2d` key.",
    ),
    (
        "Text2d",
        "2d",
        "World-space text (the value is the string itself). Size and color come from `TextFont` / `TextColor`.",
    ),
    (
        "TextFont",
        "text",
        "Font and `font_size` for `Text2d` and UI `Text`.",
    ),
    ("TextColor", "text", "Text color."),
    (
        "TextLayout",
        "text",
        "Alignment (`justify`) and line breaking.",
    ),
    (
        "Mesh3d",
        "3d",
        "3D mesh handle: an `asset.create_mesh` key or a glTF mesh.",
    ),
    (
        "MeshMaterial3d<StandardMaterial>",
        "3d",
        "PBR material of a 3D mesh: an `asset.create_material_3d` key.",
    ),
    (
        "PointLight",
        "light",
        "Omni-directional light; `intensity` in lumens, `shadow_maps_enabled` for shadows.",
    ),
    (
        "DirectionalLight",
        "light",
        "Sun; `illuminance` in lux. Aim it by rotating the entity.",
    ),
    (
        "SpotLight",
        "light",
        "Cone of light; `intensity` in lumens.",
    ),
    (
        "Msaa",
        "render",
        "Per-camera anti-aliasing: `Off`, `Sample2`, `Sample4` or `Sample8`.",
    ),
    (
        "Tonemapping",
        "render",
        "Color transform of a 3D camera. `None` keeps colors literal.",
    ),
    ("Exposure", "render", "Camera exposure in EV100."),
    (
        "AudioPlayer<AudioSource>",
        "audio",
        "Plays an audio file on an entity. Prefer `audio.play`.",
    ),
    (
        "PlaybackSettings",
        "audio",
        "Loop mode, volume and speed of an `AudioPlayer`.",
    ),
    (
        "Node",
        "ui",
        "UI layout node (flexbox-like: `width`, `height`, `padding`, `flex_direction`, ...).",
    ),
    ("BackgroundColor", "ui", "UI node background color."),
    (
        "Text",
        "ui",
        "UI text label (the value is the string); child of a `Node`.",
    ),
];

fn featured(name: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    FEATURED.iter().find(|(n, _, _)| *n == name)
}

/// Rough area of a type, from its module path.
pub fn category(type_path: &str) -> &'static str {
    let (module, _) = type_path.rsplit_once("::").unwrap_or((type_path, ""));
    let module = module.replace("::", "_");
    [
        ("bevy_sprite_render", "2d"),
        ("bevy_sprite", "2d"),
        ("bevy_mesh", "mesh"),
        ("bevy_light", "light"),
        ("bevy_pbr", "3d"),
        ("bevy_ui", "ui"),
        ("bevy_text", "text"),
        ("bevy_audio", "audio"),
        ("bevy_camera", "camera"),
        ("bevy_transform", "transform"),
        ("bevy_window", "window"),
        ("bevy_input", "input"),
        ("bevy_scene", "scene"),
        ("bevy_world_serialization", "scene"),
        ("bevy_gltf", "gltf"),
        ("bevy_animation", "animation"),
        ("bevy_a11y", "a11y"),
        ("bevy_picking", "picking"),
        ("bevy_gizmos", "gizmos"),
        ("bevy_asset", "asset"),
        ("bevy_state", "state"),
        ("bevy_core_pipeline", "render"),
        ("bevy_anti_alias", "render"),
        ("bevy_post_process", "render"),
        ("bevy_render", "render"),
        ("pureengine", "engine"),
    ]
    .iter()
    .find(|(prefix, _)| module.starts_with(prefix))
    .map(|(_, category)| *category)
    .unwrap_or(if module.starts_with("bevy_ecs") {
        "ecs"
    } else {
        "other"
    })
}

/// Types that are implementation detail: left out of listings and of `world.get` unless
/// `all: true` is passed.
pub const INTERNAL_COMPONENTS: &[&str] = &[
    "EngineOwned",
    "ScriptOwned",
    "VisibilityClass",
    "InheritedVisibility",
    "ViewVisibility",
    "GlobalTransformOk",
    "Frustum",
    "VisibleEntities",
    "RenderVisibleEntities",
    "CameraMainTextureUsages",
    "Aabb",
    "NoFrustumCulling",
    "SyncToRenderWire",
    "CachedFilterableRenderAsset",
    "FontSmoothing",
    "EmSize",
    "ScrollPosition",
    "ContentSize",
    "UiTargetCamera",
    "TextNodeFlags",
    "ProbeInfo",
    "ScreenWorldSources",
    "ScriptComponents",
];

pub fn is_hidden(name: &str) -> bool {
    INTERNAL_COMPONENTS.contains(&name)
}
pub use INTERNAL_COMPONENTS as HIDDEN;

fn summary_for(entry: &TypeEntry) -> String {
    featured(&entry.name)
        .map(|(_, _, summary)| (*summary).to_string())
        .unwrap_or_else(|| entry.docs.map(first_sentence).unwrap_or_default())
}

fn components(ctx: &mut EngineCtx, params: ComponentsParams) -> Result<ComponentsResult> {
    let types = types(ctx.world());
    let needle = params.search.as_deref().map(str::to_ascii_lowercase);
    let mut all: Vec<TypeSummary> = types
        .index
        .entries()
        .filter(|entry| params.kind.accepts(entry.kind))
        .filter(|entry| !params.featured || featured(&entry.name).is_some())
        // Implementation detail only shows up when it is searched for by name.
        .filter(|entry| needle.is_some() || !is_hidden(&entry.name))
        .filter(|entry| {
            needle.as_ref().is_none_or(|n| {
                entry.name.to_ascii_lowercase().contains(n)
                    || entry.type_path.to_ascii_lowercase().contains(n)
                    || entry
                        .docs
                        .is_some_and(|d| d.to_ascii_lowercase().contains(n))
            })
        })
        .map(|entry| TypeSummary {
            name: entry.name.clone(),
            type_path: entry.type_path.clone(),
            kind: kind_label(entry.kind),
            category: featured(&entry.name)
                .map(|(_, c, _)| *c)
                .unwrap_or_else(|| category(&entry.type_path)),
            summary: summary_for(entry),
            featured: featured(&entry.name).is_some(),
            fields: fields_of(&types.read(), entry),
        })
        .collect();
    // Featured first, then alphabetical.
    all.sort_by(|a, b| {
        b.featured
            .cmp(&a.featured)
            .then_with(|| a.name.cmp(&b.name))
    });
    let total = all.len();
    let list = all
        .into_iter()
        .skip(params.offset as usize)
        .take(params.limit as usize)
        .collect();
    let hint = (total == 0).then(|| {
        format!("no {} matches; try `registry.components {{ \"kind\": \"everything\" }}` or a shorter search", params.kind.label())
    });
    Ok(ComponentsResult {
        total,
        types: list,
        hint,
    })
}

fn kind_label(kind: TypeKind) -> &'static str {
    match kind {
        TypeKind::Component => "component",
        TypeKind::Resource => "resource",
        TypeKind::Message => "message",
        TypeKind::Type => "type",
    }
}

fn fields_of(registry: &TypeRegistry, entry: &TypeEntry) -> Vec<String> {
    let Some(info) = registry.get_type_info(entry.type_id) else {
        return Vec::new();
    };
    match info {
        TypeInfo::Struct(si) => si.iter().map(|field| field.name().to_string()).collect(),
        _ => Vec::new(),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DescribeTypeParams {
    /// Short name (`Sprite`), full type path, or generic form (`MeshMaterial3d<StandardMaterial>`).
    pub name: String,
}

fn describe_type(ctx: &mut EngineCtx, params: DescribeTypeParams) -> Result<Value> {
    let types = types(ctx.world());
    let entry = types.index.resolve(&params.name).map_err(|err| {
        let suggested = err
            .details
            .get("suggestions")
            .and_then(Value::as_array)
            .is_some_and(|s| !s.is_empty());
        let hint = if suggested {
            err.hint.clone()
        } else {
            Some(format!(
                "list candidates with `registry.components {{ \"search\": \"{}\" }}`",
                params.name
            ))
        };
        EngineError::new(ErrorCode::NotFound, err.message)
            .with_hint(hint.unwrap_or_default())
            .with_details(err.details)
    })?;
    let guard = types.read();
    let Some(registration) = guard.get(entry.type_id) else {
        return Err(EngineError::internal(format!(
            "type `{}` is not registered",
            entry.name
        )));
    };
    let mut doc = Codec::new(&guard).describe(registration.type_info())?;
    doc["kind"] = json!(kind_label(entry.kind));
    doc["category"] = json!(
        featured(&entry.name)
            .map(|(_, c, _)| *c)
            .unwrap_or_else(|| category(&entry.type_path))
    );
    if let Some((_, _, summary)) = featured(&entry.name) {
        doc["summary"] = json!(summary);
    }
    doc["asset"] = json!(registration.data::<bevy::asset::ReflectAsset>().is_some());
    // Required components, and whether the type is live in this world.
    if entry.kind == TypeKind::Component {
        let world = ctx.world();
        let live = world.components().get_id(entry.type_id);
        doc["available"] = json!(live.is_some());
        let mut required = Vec::new();
        if let Some(info) = live.and_then(|id| world.components().get_info(id)) {
            for id in info.required_components().iter_direct_ids() {
                if let Some(name) = world
                    .components()
                    .get_info(id)
                    .and_then(|info| info.type_id())
                    .and_then(|type_id| types.index.entry(type_id))
                {
                    required.push(name.name.clone());
                }
            }
        }
        doc["requires"] = json!(required);
    }
    doc["hidden"] = json!(is_hidden(&entry.name));
    Ok(doc)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ResourcesResult {
    pub resources: Vec<TypeSummary>,
}

fn resources(ctx: &mut EngineCtx, (): ()) -> Result<ResourcesResult> {
    components(
        ctx,
        ComponentsParams {
            search: None,
            featured: false,
            kind: KindFilter::Resource,
            limit: 500,
            offset: 0,
        },
    )
    .map(|result| ResourcesResult {
        resources: result.types,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<ComponentsParams, ComponentsResult>("registry.components", "List component/resource types with names, fields and summaries")
        .description("Components are named by Rust type. Pass `featured: true` for the ~30 types games use most; leave it out and search to find the rest.")
        .danger(Danger::ReadOnly)
        .example("the useful ones", json!({ "featured": true }))
        .example("search", json!({ "search": "light" }))
        .handler(components);

    registry
        .capability::<DescribeTypeParams, Value>("registry.describe", "Card for one type: fields, docs, accepted JSON forms and the default value")
        .description("The `default` shows the exact JSON shape the type accepts. `fields[].accepts` lists the shorthand forms (vectors as arrays, colors as strings, rotations in degrees).")
        .danger(Danger::ReadOnly)
        .positional("name")
        .example("sprite", json!({ "name": "Sprite" }))
        .handler(describe_type);

    registry
        .capability::<(), ResourcesResult>(
            "registry.resources",
            "List resource types readable with `world.get_resource`",
        )
        .danger(Danger::ReadOnly)
        .handler(resources);
}
