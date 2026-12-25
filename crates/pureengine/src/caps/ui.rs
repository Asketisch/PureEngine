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
    camera: Option<EntityRef>,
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

fn label(ctx: &mut EngineCtx, params: LabelParams) -> Result<LabelResult> {
    validate(params.position, None, params.font_size)?;
    let color = color(&params.color, "color")?;
    let camera = camera(ctx, params.camera)?;
    let mut entity = ctx.world().spawn((
        Text::new(params.text),
        TextFont {
            font_size: FontSize::Px(params.font_size),
            ..default()
        },
        TextColor(color),
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(params.position[0]),
            top: Val::Px(params.position[1]),
            ..default()
        },
    ));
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
    let camera = camera(ctx, params.camera)?;
    let mut entity = ctx.world().spawn((
        Button,
        BackgroundColor(background),
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(params.position[0]),
            top: Val::Px(params.position[1]),
            width: Val::Px(params.size[0]),
            height: Val::Px(params.size[1]),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
    ));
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

fn click(ctx: &mut EngineCtx, params: ClickParams) -> Result<super::OkResult> {
    let entity = params.entity.resolve(ctx.world())?;
    if ctx.world().get::<Button>(entity).is_none() {
        return Err(EngineError::invalid_params("entity is not a UI button"));
    }
    ctx.world().flush();
    ctx.world().trigger(Activate { entity });
    Ok(super::ok())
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
        .capability::<ClickParams, super::OkResult>("ui.click", "Activate a UI button")
        .example("click", json!({"entity":"1v0"}))
        .permission(permission::INPUT_INJECT)
        .handler(click);
}
