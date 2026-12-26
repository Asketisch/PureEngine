//! Screen-space labels and buttons using Bevy UI.

use crate::{
    caps::{EntityRef, Result},
    ctx::EngineCtx,
    entity_id,
    events::EventQueue,
    project::permission,
    reflect_json::color_from_json,
};
use bevy::{
    ecs::{hierarchy::ChildOf, observer::On, system::ResMut},
    prelude::*,
    text::FontSize,
    ui::UiTargetCamera,
    ui_widgets::{Activate, Button},
};
use pure_spec::{EngineError, Value, json};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn white() -> Value {
    json!("#ffffff")
}
fn background() -> Value {
    json!("#375e93")
}
fn font_size() -> f32 {
    20.0
}

fn default_direction() -> String {
    "column".to_string()
}
fn bar_background() -> Value {
    json!("#1e293b")
}
fn bar_fill() -> Value {
    json!("#22c55e")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LabelParams {
    text: String,
    position: [f32; 2],
    #[serde(default = "font_size")]
    font_size: f32,
    #[serde(default = "white")]
    color: Value,
    #[serde(default)]
    parent: Option<EntityRef>,
    #[serde(default)]
    camera: Option<EntityRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ButtonParams {
    text: String,
    position: [f32; 2],
    size: [f32; 2],
    #[serde(default = "font_size")]
    font_size: f32,
    #[serde(default = "white")]
    color: Value,
    #[serde(default = "background")]
    background: Value,
    #[serde(default)]
    parent: Option<EntityRef>,
    #[serde(default)]
    camera: Option<EntityRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelParams {
    #[serde(default = "default_direction")]
    direction: String,
    #[serde(default)]
    position: Option<[f32; 2]>,
    #[serde(default)]
    size: Option<[f32; 2]>,
    #[serde(default)]
    gap: f32,
    #[serde(default)]
    padding: f32,
    #[serde(default)]
    align_items: Option<String>,
    #[serde(default)]
    justify_content: Option<String>,
    #[serde(default)]
    background: Option<Value>,
    #[serde(default)]
    parent: Option<EntityRef>,
    #[serde(default)]
    camera: Option<EntityRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProgressBarParams {
    #[serde(default)]
    position: Option<[f32; 2]>,
    size: [f32; 2],
    /// Normalized fill fraction clamped to `0.0..=1.0`.
    value: f32,
    #[serde(default = "bar_background")]
    background: Value,
    #[serde(default = "bar_fill")]
    fill_color: Value,
    #[serde(default)]
    parent: Option<EntityRef>,
    #[serde(default)]
    camera: Option<EntityRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTextParams {
    entity: EntityRef,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClickParams {
    entity: EntityRef,
}

#[derive(Serialize, JsonSchema)]
struct LabelResult {
    entity: String,
}
#[derive(Serialize, JsonSchema)]
struct ButtonResult {
    entity: String,
    text_entity: String,
}
#[derive(Serialize, JsonSchema)]
struct ProgressBarResult {
    entity: String,
    fill_entity: String,
}
#[derive(Serialize, JsonSchema)]
struct SetTextResult {
    entity: String,
    text_entity: String,
    text: String,
}

fn color(value: &Value, path: &str) -> Result<Color> {
    let (r, g, b, a) = color_from_json(value, path)?;
    Ok(Color::srgba(r, g, b, a))
}

fn validate(position: [f32; 2], size: Option<[f32; 2]>, font: f32) -> Result<()> {
    if position.iter().any(|v| !v.is_finite())
        || !font.is_finite()
        || font <= 0.0
        || size.is_some_and(|s| s.iter().any(|v| !v.is_finite() || *v <= 0.0))
    {
        return Err(EngineError::invalid_params(
            "position must be finite, size and font_size must be positive and finite",
        ));
    }
    Ok(())
}

fn parse_align(value: Option<&str>) -> Result<AlignItems> {
    match value {
        None | Some("start") | Some("flex_start") => Ok(AlignItems::FlexStart),
        Some("center") => Ok(AlignItems::Center),
        Some("end") | Some("flex_end") => Ok(AlignItems::FlexEnd),
        Some("stretch") => Ok(AlignItems::Stretch),
        Some(other) => Err(EngineError::param_error(
            "align_items",
            format!("unknown align_items `{other}`"),
            Some("use start, center, end, or stretch".into()),
        )),
    }
}

fn parse_justify(value: Option<&str>) -> Result<JustifyContent> {
    match value {
        None | Some("start") | Some("flex_start") => Ok(JustifyContent::FlexStart),
        Some("center") => Ok(JustifyContent::Center),
        Some("end") | Some("flex_end") => Ok(JustifyContent::FlexEnd),
        Some("space_between") => Ok(JustifyContent::SpaceBetween),
        Some("space_around") => Ok(JustifyContent::SpaceAround),
        Some(other) => Err(EngineError::param_error(
            "justify_content",
            format!("unknown justify_content `{other}`"),
            Some("use start, center, end, space_between, or space_around".into()),
        )),
    }
}

fn camera(ctx: &mut EngineCtx, reference: Option<EntityRef>) -> Result<Option<Entity>> {
    let Some(reference) = reference else {
        if ctx.session().mode == crate::engine::Mode::Headless {
            let cameras: Vec<_> = ctx
                .world()
                .iter_entities()
                .filter(|e| e.contains::<Camera>())
                .map(|e| e.id())
                .collect();
            return match cameras.as_slice() {
                [entity] => Ok(Some(*entity)),
                [] => Err(EngineError::invalid_state(
                    "headless UI needs a camera; create one first or supply camera",
                )),
                _ => Err(EngineError::invalid_state(
                    "multiple cameras exist; specify the UI camera",
                )),
            };
        }
        return Ok(None);
    };
    let entity = reference.resolve(ctx.world())?;
    if ctx.world().get::<Camera>(entity).is_none() {
        return Err(EngineError::invalid_params(
            "camera must refer to an entity with Camera",
        ));
    }
    Ok(Some(entity))
}

fn resolve_parent_and_camera(
    ctx: &mut EngineCtx,
    parent: Option<EntityRef>,
    camera_ref: Option<EntityRef>,
) -> Result<(Option<Entity>, Option<Entity>)> {
    if let Some(p) = parent {
        let pe = p.resolve(ctx.world())?;
        Ok((Some(pe), None))
    } else {
        Ok((None, camera(ctx, camera_ref)?))
    }
}

fn label(ctx: &mut EngineCtx, params: LabelParams) -> Result<LabelResult> {
    validate(params.position, None, params.font_size)?;
    let color = color(&params.color, "color")?;
    let (parent, camera) = resolve_parent_and_camera(ctx, params.parent, params.camera)?;
    let node = if parent.is_some() {
        Node::default()
    } else {
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(params.position[0]),
            top: Val::Px(params.position[1]),
            ..default()
        }
    };
    let mut entity = ctx.world().spawn((
        Text::new(params.text),
        TextFont {
            font_size: FontSize::Px(params.font_size),
            ..default()
        },
        TextColor(color),
        node,
    ));
    if let Some(parent) = parent {
        entity.insert(ChildOf(parent));
    }
    if let Some(camera) = camera {
        entity.insert(UiTargetCamera(camera));
    }
    let id = entity.id();
    crate::script::mark_owner(ctx, id);
    Ok(LabelResult {
        entity: entity_id::encode(id),
    })
}

/// Global observer for all `Button` activations (ADR-0009).
///
/// Using an engine-level observer instead of per-entity closures guarantees that UI buttons
/// restored from checkpoints or `scene.restore` continue firing `ui_click` automatically.
pub(crate) fn on_button_activate(
    event: On<Activate>,
    buttons: Query<(), With<Button>>,
    mut queue: ResMut<EventQueue>,
) {
    if buttons.get(event.entity).is_ok() {
        queue.0.push((
            "ui_click".to_string(),
            json!({"entity": entity_id::encode(event.entity)}),
        ));
    }
}

fn button(ctx: &mut EngineCtx, params: ButtonParams) -> Result<ButtonResult> {
    validate(params.position, Some(params.size), params.font_size)?;
    let foreground = color(&params.color, "color")?;
    let background = color(&params.background, "background")?;
    let (parent, camera) = resolve_parent_and_camera(ctx, params.parent, params.camera)?;
    let node = if parent.is_some() {
        Node {
            width: Val::Px(params.size[0]),
            height: Val::Px(params.size[1]),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        }
    } else {
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(params.position[0]),
            top: Val::Px(params.position[1]),
            width: Val::Px(params.size[0]),
            height: Val::Px(params.size[1]),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        }
    };
    let mut entity = ctx
        .world()
        .spawn((Button, BackgroundColor(background), node));
    if let Some(parent) = parent {
        entity.insert(ChildOf(parent));
    }
    if let Some(camera) = camera {
        entity.insert(UiTargetCamera(camera));
    }
    let id = entity.id();
    crate::script::mark_owner(ctx, id);
    let text = ctx
        .world()
        .spawn((
            Text::new(params.text),
            TextFont {
                font_size: FontSize::Px(params.font_size),
                ..default()
            },
            TextColor(foreground),
            ChildOf(id),
        ))
        .id();
    crate::script::mark_owner(ctx, text);
    Ok(ButtonResult {
        entity: entity_id::encode(id),
        text_entity: entity_id::encode(text),
    })
}

fn panel(ctx: &mut EngineCtx, params: PanelParams) -> Result<LabelResult> {
    let pos = params.position.unwrap_or([0.0, 0.0]);
    validate(pos, params.size, 1.0)?;
    if !params.gap.is_finite()
        || params.gap < 0.0
        || !params.padding.is_finite()
        || params.padding < 0.0
    {
        return Err(EngineError::invalid_params(
            "gap and padding must be finite and non-negative",
        ));
    }
    let flex_direction = match params.direction.as_str() {
        "row" => FlexDirection::Row,
        "column" => FlexDirection::Column,
        other => {
            return Err(EngineError::param_error(
                "direction",
                format!("unknown flex direction `{other}`"),
                Some("use `row` or `column`".into()),
            ));
        }
    };
    let align_items = parse_align(params.align_items.as_deref())?;
    let justify_content = parse_justify(params.justify_content.as_deref())?;
    let bg = params
        .background
        .as_ref()
        .map(|v| color(v, "background"))
        .transpose()?;
    let (parent, camera) = resolve_parent_and_camera(ctx, params.parent, params.camera)?;

    let mut node = Node {
        display: Display::Flex,
        flex_direction,
        align_items,
        justify_content,
        row_gap: Val::Px(params.gap),
        column_gap: Val::Px(params.gap),
        padding: UiRect::all(Val::Px(params.padding)),
        ..default()
    };
    if let Some(size) = params.size {
        node.width = Val::Px(size[0]);
        node.height = Val::Px(size[1]);
    }
    if let Some(p) = params.position {
        node.position_type = PositionType::Absolute;
        node.left = Val::Px(p[0]);
        node.top = Val::Px(p[1]);
    }
    let mut entity = ctx.world().spawn(node);
    if let Some(bg) = bg {
        entity.insert(BackgroundColor(bg));
    }
    if let Some(parent) = parent {
        entity.insert(ChildOf(parent));
    }
    if let Some(camera) = camera {
        entity.insert(UiTargetCamera(camera));
    }
    let id = entity.id();
    crate::script::mark_owner(ctx, id);
    Ok(LabelResult {
        entity: entity_id::encode(id),
    })
}

fn progress_bar(ctx: &mut EngineCtx, params: ProgressBarParams) -> Result<ProgressBarResult> {
    let pos = params.position.unwrap_or([0.0, 0.0]);
    validate(pos, Some(params.size), 1.0)?;
    if !params.value.is_finite() {
        return Err(EngineError::invalid_params("value must be finite"));
    }
    let clamped = params.value.clamp(0.0, 1.0);
    let bg = color(&params.background, "background")?;
    let fill = color(&params.fill_color, "fill_color")?;
    let (parent, camera) = resolve_parent_and_camera(ctx, params.parent, params.camera)?;

    let mut node = Node {
        width: Val::Px(params.size[0]),
        height: Val::Px(params.size[1]),
        ..default()
    };
    if let Some(p) = params.position {
        node.position_type = PositionType::Absolute;
        node.left = Val::Px(p[0]);
        node.top = Val::Px(p[1]);
    }
    let mut entity = ctx.world().spawn((node, BackgroundColor(bg)));
    if let Some(parent) = parent {
        entity.insert(ChildOf(parent));
    }
    if let Some(camera) = camera {
        entity.insert(UiTargetCamera(camera));
    }
    let id = entity.id();
    crate::script::mark_owner(ctx, id);
    let fill_id = ctx
        .world()
        .spawn((
            Node {
                width: Val::Percent(clamped * 100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            BackgroundColor(fill),
            ChildOf(id),
        ))
        .id();
    crate::script::mark_owner(ctx, fill_id);
    Ok(ProgressBarResult {
        entity: entity_id::encode(id),
        fill_entity: entity_id::encode(fill_id),
    })
}

fn set_text(ctx: &mut EngineCtx, params: SetTextParams) -> Result<SetTextResult> {
    let world = ctx.world();
    let entity = params.entity.resolve(world)?;
    let target = if world.get::<Text>(entity).is_some() {
        entity
    } else if let Some(children) = world.get::<Children>(entity) {
        children
            .iter()
            .find(|&child| world.get::<Text>(child).is_some())
            .ok_or_else(|| {
                EngineError::invalid_params("entity has no Text component or Text child")
            })?
    } else {
        return Err(EngineError::invalid_params(
            "entity has no Text component or Text child",
        ));
    };
    if let Some(mut t) = world.get_mut::<Text>(target) {
        t.0 = params.text.clone();
    }
    Ok(SetTextResult {
        entity: entity_id::encode(entity),
        text_entity: entity_id::encode(target),
        text: params.text,
    })
}

fn click(ctx: &mut EngineCtx, params: ClickParams) -> Result<super::OkResult> {
    let entity = params.entity.resolve(ctx.world())?;
    if ctx.world().get::<Button>(entity).is_none() {
        return Err(EngineError::invalid_params("entity is not a UI button"));
    }
    ctx.world().flush();
    ctx.world().trigger(Activate { entity });
    Ok(super::ok())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetProgressParams {
    /// Progress bar root entity or its `fill_entity`.
    entity: EntityRef,
    /// Normalized fill fraction clamped to `0.0..=1.0`.
    value: f32,
}

#[derive(Serialize, JsonSchema)]
struct SetProgressResult {
    entity: String,
    fill_entity: String,
    value: f32,
}

fn set_progress(ctx: &mut EngineCtx, params: SetProgressParams) -> Result<SetProgressResult> {
    if !params.value.is_finite() {
        return Err(EngineError::invalid_params("value must be finite"));
    }
    let clamped = params.value.clamp(0.0, 1.0);
    let world = ctx.world();
    let entity = params.entity.resolve(world)?;
    let target = if let Some(children) = world.get::<Children>(entity) {
        children
            .iter()
            .find(|&child| {
                world.get::<Node>(child).is_some()
                    && world.get::<BackgroundColor>(child).is_some()
                    && world.get::<Text>(child).is_none()
            })
            .ok_or_else(|| {
                EngineError::invalid_params("entity has no progress bar fill child node")
            })?
    } else if world.get::<Node>(entity).is_some() && world.get::<Text>(entity).is_none() {
        entity
    } else {
        return Err(EngineError::invalid_params(
            "entity is not a progress bar or fill node",
        ));
    };
    if let Some(mut node) = world.get_mut::<Node>(target) {
        node.width = Val::Percent(clamped * 100.0);
    }
    Ok(SetProgressResult {
        entity: entity_id::encode(entity),
        fill_entity: entity_id::encode(target),
        value: clamped,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<LabelParams, LabelResult>("ui.label", "Create a screen-space text label")
        .example("label", json!({"text":"Score 0","position":[10,10]}))
        .handler(label);
    registry
        .capability::<ButtonParams, ButtonResult>(
            "ui.button",
            "Create a clickable screen-space button",
        )
        .example(
            "button",
            json!({"text":"Reset","position":[10,40],"size":[100,40]}),
        )
        .handler(button);
    registry
        .capability::<PanelParams, LabelResult>(
            "ui.panel",
            "Create a flex layout UI panel container",
        )
        .example(
            "panel",
            json!({"direction":"column","position":[12,12],"gap":8,"padding":12,"background":"#0f172acc"}),
        )
        .handler(panel);
    registry
        .capability::<ProgressBarParams, ProgressBarResult>(
            "ui.progress_bar",
            "Create a UI progress bar with background and inner fill node",
        )
        .example(
            "hp bar",
            json!({"position":[12,12],"size":[200,20],"value":0.75}),
        )
        .handler(progress_bar);
    registry
        .capability::<SetProgressParams, SetProgressResult>(
            "ui.set_progress",
            "Update fill ratio of a UI progress bar or fill node",
        )
        .example("set hp", json!({"entity":"1v0","value":0.5}))
        .handler(set_progress);
    registry
        .capability::<SetTextParams, SetTextResult>(
            "ui.set_text",
            "Update text of a UI label or button child text entity",
        )
        .example("rename", json!({"entity":"1v0","text":"Score 10"}))
        .handler(set_text);
    registry
        .capability::<ClickParams, super::OkResult>("ui.click", "Activate a UI button")
        .example("click", json!({"entity":"1v0"}))
        .permission(permission::INPUT_INJECT)
        .handler(click);
}
