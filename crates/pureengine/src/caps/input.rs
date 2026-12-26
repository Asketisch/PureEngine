//! `input.*` — see and inject input.
//!
//! Injection writes the same Bevy messages a window would produce, so scripts receive
//! their usual `key_down` / `mouse_down` / ... events and the `ButtonInput` resources
//! reflect the state — without a window. This is how an agent plays the game in a
//! headless run.

use bevy::{
    ecs::{entity::Entity, world::World},
    input::{
        ButtonInput,
        keyboard::{Key, KeyboardInput, NativeKey},
        mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseButtonInput, MouseWheel},
    },
    prelude::Window,
    reflect::TypeInfo,
    window::{CursorMoved, PrimaryWindow},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::{Result, components, types},
    ctx::EngineCtx,
    project::permission,
};

use super::ok;

fn yes() -> bool {
    true
}

fn default_unit() -> String {
    "Pixel".to_string()
}

/// The primary window entity, or a placeholder when there is no window.
fn primary_window(world: &World) -> Entity {
    world
        .iter_entities()
        .find(|reference| reference.contains::<PrimaryWindow>())
        .map(|reference| reference.id())
        .unwrap_or(Entity::PLACEHOLDER)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InputState {
    /// Key codes currently held, e.g. `["KeyW", "ShiftLeft"]`.
    pub keys: Vec<String>,
    /// Key codes pressed this frame (edge-triggered).
    pub just_pressed_keys: Vec<String>,
    /// Key codes released this frame (edge-triggered).
    pub just_released_keys: Vec<String>,
    /// Mouse buttons currently held.
    pub mouse_buttons: Vec<String>,
    /// Mouse buttons pressed this frame (edge-triggered).
    pub just_pressed_mouse: Vec<String>,
    /// Mouse buttons released this frame (edge-triggered).
    pub just_released_mouse: Vec<String>,
    /// Mouse motion accumulated this frame, `[dx, dy]`.
    pub mouse_motion: [f64; 2],
    /// Scroll accumulated this frame, `[x, y]`.
    pub mouse_scroll: [f64; 2],
}

/// Tracks input edges injected during Phase 4 (`script_update`) so scripts that already ran
/// earlier in the same frame still observe those `just_pressed`/`just_released` edges next frame.
#[derive(bevy::prelude::Resource, Default, Debug)]
pub struct PendingInputEdges {
    pub in_script_update: bool,
    pub current_keys_pressed: Vec<String>,
    pub current_keys_released: Vec<String>,
    pub deferred_keys_pressed: Vec<String>,
    pub deferred_keys_released: Vec<String>,
    pub current_mouse_pressed: Vec<String>,
    pub current_mouse_released: Vec<String>,
    pub deferred_mouse_pressed: Vec<String>,
    pub deferred_mouse_released: Vec<String>,
}

impl PendingInputEdges {
    pub fn advance_frame(&mut self) {
        self.current_keys_pressed = std::mem::take(&mut self.deferred_keys_pressed);
        self.current_keys_released = std::mem::take(&mut self.deferred_keys_released);
        self.current_mouse_pressed = std::mem::take(&mut self.deferred_mouse_pressed);
        self.current_mouse_released = std::mem::take(&mut self.deferred_mouse_released);
    }

    pub fn clear_all(&mut self) {
        *self = Self::default();
    }

    fn record_key(&mut self, code: &str, down: bool) {
        if !self.in_script_update {
            return;
        }
        let target = if down {
            &mut self.deferred_keys_pressed
        } else {
            &mut self.deferred_keys_released
        };
        if !target.iter().any(|k| k == code) {
            target.push(code.to_string());
        }
    }

    fn record_mouse(&mut self, button: &str, down: bool) {
        if !self.in_script_update {
            return;
        }
        let target = if down {
            &mut self.deferred_mouse_pressed
        } else {
            &mut self.deferred_mouse_released
        };
        if !target.iter().any(|b| b == button) {
            target.push(button.to_string());
        }
    }
}

fn merge_unique(base: &mut Vec<String>, extra: &[String]) {
    for item in extra {
        if !base.iter().any(|existing| existing == item) {
            base.push(item.clone());
        }
    }
}

fn state(ctx: &mut EngineCtx, (): ()) -> Result<InputState> {
    let world = ctx.world();
    let (keys, mut just_pressed_keys, mut just_released_keys) = world
        .get_resource::<ButtonInput<bevy::input::keyboard::KeyCode>>()
        .map(|b| {
            (
                b.get_pressed().map(|k| format!("{k:?}")).collect(),
                b.get_just_pressed().map(|k| format!("{k:?}")).collect(),
                b.get_just_released().map(|k| format!("{k:?}")).collect(),
            )
        })
        .unwrap_or_default();
    let (mouse_buttons, mut just_pressed_mouse, mut just_released_mouse) = world
        .get_resource::<ButtonInput<bevy::input::mouse::MouseButton>>()
        .map(|b| {
            (
                b.get_pressed().map(|b| format!("{b:?}")).collect(),
                b.get_just_pressed().map(|b| format!("{b:?}")).collect(),
                b.get_just_released().map(|b| format!("{b:?}")).collect(),
            )
        })
        .unwrap_or_default();
    if let Some(edges) = world.get_resource::<PendingInputEdges>() {
        merge_unique(&mut just_pressed_keys, &edges.current_keys_pressed);
        merge_unique(&mut just_released_keys, &edges.current_keys_released);
        merge_unique(&mut just_pressed_mouse, &edges.current_mouse_pressed);
        merge_unique(&mut just_released_mouse, &edges.current_mouse_released);
    }
    let mouse_motion = world
        .get_resource::<AccumulatedMouseMotion>()
        .map(|m| [m.delta.x as f64, m.delta.y as f64])
        .unwrap_or([0.0; 2]);
    let mouse_scroll = world
        .get_resource::<AccumulatedMouseScroll>()
        .map(|s| [s.delta.x as f64, s.delta.y as f64])
        .unwrap_or([0.0; 2]);
    Ok(InputState {
        keys,
        just_pressed_keys,
        just_released_keys,
        mouse_buttons,
        just_pressed_mouse,
        just_released_mouse,
        mouse_motion,
        mouse_scroll,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyParams {
    /// Key code such as `KeyW`, `Space`, `ShiftLeft`, `Escape`. `input.key_codes` lists them.
    pub key: String,
    /// `true` to press (default), `false` to release.
    #[serde(default = "yes")]
    pub down: bool,
    /// Text the key produces; derived from the key code for letters, digits and a few
    /// punctuation keys when left out.
    #[serde(default)]
    pub text: Option<String>,
}

/// The character a key code types, when that is unambiguous.
fn character_for(code: &str) -> Option<String> {
    if let Some(letter) = code.strip_prefix("Key")
        && letter.len() == 1
    {
        return Some(letter.to_ascii_lowercase());
    }
    if let Some(digit) = code.strip_prefix("Digit")
        && digit.len() == 1
    {
        return Some(digit.to_string());
    }
    match code {
        "Space" => Some(" ".into()),
        "Enter" => Some("\n".into()),
        "Tab" => Some("\t".into()),
        "Minus" => Some("-".into()),
        "Equal" => Some("=".into()),
        _ => None,
    }
}

fn key_codes(ctx: &mut EngineCtx, (): ()) -> Result<Value> {
    let types = types(ctx.world());
    let guard = types.read();
    let Some(TypeInfo::Enum(info)) =
        guard.get_type_info(std::any::TypeId::of::<bevy::input::keyboard::KeyCode>())
    else {
        return Err(EngineError::unsupported(
            "`KeyCode` is not registered in this build",
        ));
    };
    let keys: Vec<&str> = info.iter().map(|variant| variant.name()).collect();
    Ok(json!({ "count": keys.len(), "keys": keys }))
}

fn key(ctx: &mut EngineCtx, params: KeyParams) -> Result<Value> {
    let types = types(ctx.world());
    let world: &World = ctx.world();
    let key_code: bevy::input::keyboard::KeyCode =
        components::build_typed(world, &types, &json!(params.key), "key")?;
    let text = params.text.clone().or_else(|| character_for(&params.key));
    // `Key` is an enum with payload; build just the variant through the codec.
    let logical: Key = match &text {
        Some(text) => {
            components::build_typed(world, &types, &json!({ "Character": text }), "text")?
        }
        None => Key::Unidentified(NativeKey::Unidentified),
    };
    // Build the message directly: the codec cannot default-construct `Entity` (window).
    let message = KeyboardInput {
        key_code,
        logical_key: logical,
        state: if params.down {
            bevy::input::ButtonState::Pressed
        } else {
            bevy::input::ButtonState::Released
        },
        text: text.clone().map(|t| t.into()),
        repeat: false,
        window: primary_window(world),
    };
    ctx.world().write_message(message);
    let mut buttons = ctx
        .world()
        .resource_mut::<ButtonInput<bevy::input::keyboard::KeyCode>>();
    if params.down {
        buttons.press(key_code);
    } else {
        buttons.release(key_code);
    }
    if let Some(mut edges) = ctx.world().get_resource_mut::<PendingInputEdges>() {
        edges.record_key(&format!("{key_code:?}"), params.down);
    }
    Ok(json!({ "key": params.key, "down": params.down }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MouseMoveParams {
    /// Cursor position in logical pixels, origin at the top-left.
    pub x: f64,
    pub y: f64,
    /// Motion since the last position; defaults to the distance to `[0, 0]`.
    #[serde(default)]
    pub delta: Option<[f64; 2]>,
}

fn mouse_move(ctx: &mut EngineCtx, params: MouseMoveParams) -> Result<Value> {
    let [dx, dy] = params.delta.unwrap_or([params.x, params.y]);
    let (x, y) = (params.x as f32, params.y as f32);
    let window = primary_window(ctx.world());
    ctx.world().write_message(CursorMoved {
        window,
        position: bevy::math::Vec2::new(x, y),
        delta: Some(bevy::math::Vec2::new(dx as f32, dy as f32)),
    });
    if let Some(mut motion) = ctx.world().get_resource_mut::<AccumulatedMouseMotion>() {
        motion.delta += bevy::math::Vec2::new(dx as f32, dy as f32);
    }
    Ok(json!({ "x": params.x, "y": params.y }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MouseButtonParams {
    /// `Left`, `Right`, `Middle`, `Back`, `Forward` or `Other(u8)`-style codes.
    pub button: String,
    #[serde(default = "yes")]
    pub down: bool,
}

fn mouse_button(ctx: &mut EngineCtx, params: MouseButtonParams) -> Result<Value> {
    let types = types(ctx.world());
    let world: &World = ctx.world();
    let button: bevy::input::mouse::MouseButton =
        components::build_typed(world, &types, &json!(params.button), "button")?;
    let state = if params.down {
        bevy::input::ButtonState::Pressed
    } else {
        bevy::input::ButtonState::Released
    };
    let window = primary_window(world);
    ctx.world().write_message(MouseButtonInput {
        button,
        state,
        window,
    });
    let mut buttons = ctx
        .world()
        .resource_mut::<ButtonInput<bevy::input::mouse::MouseButton>>();
    if params.down {
        buttons.press(button);
    } else {
        buttons.release(button);
    }
    if let Some(mut edges) = ctx.world().get_resource_mut::<PendingInputEdges>() {
        edges.record_mouse(&format!("{button:?}"), params.down);
    }
    Ok(json!({ "button": params.button, "down": params.down }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MouseWheelParams {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    /// `Pixel` or `Line`.
    #[serde(default = "default_unit")]
    pub unit: String,
}

fn mouse_wheel(ctx: &mut EngineCtx, params: MouseWheelParams) -> Result<Value> {
    // D-10: construct directly (like KeyboardInput above). The old scratch-entity
    // round-trip spawned+despawned a real entity per wheel tick — visible side
    // effects and a race if the codec ever retained it.
    let unit = match params.unit.as_str() {
        "Pixel" => bevy::input::mouse::MouseScrollUnit::Pixel,
        "Line" => bevy::input::mouse::MouseScrollUnit::Line,
        other => {
            return Err(pure_spec::EngineError::param_error(
                "unit",
                format!("unknown scroll unit `{other}`"),
                Some("use `Pixel` or `Line`".into()),
            ));
        }
    };
    let message = MouseWheel {
        unit,
        x: params.x as f32,
        y: params.y as f32,
        window: primary_window(ctx.world()),
        phase: bevy::input::touch::TouchPhase::Moved,
    };
    ctx.world().write_message(message);
    if let Some(mut scroll) = ctx.world().get_resource_mut::<AccumulatedMouseScroll>() {
        scroll.delta += bevy::math::Vec2::new(params.x as f32, params.y as f32);
    }
    Ok(json!({ "x": params.x, "y": params.y, "unit": params.unit }))
}

fn release_all(ctx: &mut EngineCtx, (): ()) -> Result<super::OkResult> {
    let _ = Window::default();
    ctx.world()
        .resource_mut::<ButtonInput<bevy::input::keyboard::KeyCode>>()
        .reset_all();
    ctx.world()
        .resource_mut::<ButtonInput<bevy::input::mouse::MouseButton>>()
        .reset_all();
    if let Some(mut edges) = ctx.world().get_resource_mut::<PendingInputEdges>() {
        edges.clear_all();
    }
    Ok(ok())
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), InputState>("input.state", "Keys and mouse buttons currently held")
        .danger(Danger::ReadOnly)
        .handler(state);

    registry
        .capability::<(), Value>("input.key_codes", "List the key codes `input.key` accepts")
        .danger(Danger::ReadOnly)
        .handler(key_codes);

    registry
        .capability::<KeyParams, Value>("input.key", "Press or release a key")
        .description("Scripts get `key_down` / `key_up` as if a player typed it.")
        .example("jump", json!({ "key": "Space" }))
        .permission(permission::INPUT_INJECT)
        .handler(key);

    registry
        .capability::<MouseMoveParams, Value>("input.mouse_move", "Move the cursor")
        .permission(permission::INPUT_INJECT)
        .handler(mouse_move);

    registry
        .capability::<MouseButtonParams, Value>(
            "input.mouse_button",
            "Press or release a mouse button",
        )
        .example("click", json!({ "button": "Left" }))
        .permission(permission::INPUT_INJECT)
        .handler(mouse_button);

    registry
        .capability::<MouseWheelParams, Value>("input.mouse_wheel", "Scroll the mouse wheel")
        .permission(permission::INPUT_INJECT)
        .handler(mouse_wheel);

    registry
        .capability::<(), super::OkResult>(
            "input.release_all",
            "Release every key and mouse button",
        )
        .permission(permission::INPUT_INJECT)
        .handler(release_all);
}
