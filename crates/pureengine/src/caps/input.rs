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

fn state(ctx: &mut EngineCtx, (): ()) -> Result<InputState> {
    let world = ctx.world();
    let (keys, just_pressed_keys, just_released_keys) = world
        .get_resource::<ButtonInput<bevy::input::keyboard::KeyCode>>()
        .map(|b| {
            (
                b.get_pressed().map(|k| format!("{k:?}")).collect(),
                b.get_just_pressed().map(|k| format!("{k:?}")).collect(),
                b.get_just_released().map(|k| format!("{k:?}")).collect(),
            )
        })
        .unwrap_or_default();
    let (mouse_buttons, just_pressed_mouse, just_released_mouse) = world
        .get_resource::<ButtonInput<bevy::input::mouse::MouseButton>>()
        .map(|b| {
            (
                b.get_pressed().map(|b| format!("{b:?}")).collect(),
                b.get_just_pressed().map(|b| format!("{b:?}")).collect(),
                b.get_just_released().map(|b| format!("{b:?}")).collect(),
            )
        })
        .unwrap_or_default();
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

/// A frame-scheduled input action flushed at Phase 1 (fixes `E-07` and drives `input.tap`/`type_text`/`sequence`).
#[derive(Debug, Clone)]
pub enum ScheduledAction {
    Key {
        key: String,
        down: bool,
        text: Option<String>,
    },
    MouseMove {
        x: f64,
        y: f64,
        delta: Option<[f64; 2]>,
    },
    MouseButton {
        button: String,
        down: bool,
    },
    MouseWheel {
        x: f64,
        y: f64,
        unit: String,
    },
    ReleaseAll,
}

#[derive(Debug, Clone)]
pub struct ScheduledInput {
    /// Number of simulation steps to wait before firing (`0` fires at the next Phase 1).
    pub delay_frames: u32,
    pub action: ScheduledAction,
}

/// Apply all scheduled input actions whose `delay_frames == 0` at Phase 1, and decrement remaining delays.
pub(crate) fn flush_scheduled_inputs(ctx: &mut EngineCtx) {
    if ctx.session().scheduled_inputs.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut ctx.session().scheduled_inputs);
    let mut ready = Vec::new();
    let mut later = Vec::new();
    for mut item in pending {
        if item.delay_frames == 0 {
            ready.push(item.action);
        } else {
            item.delay_frames -= 1;
            later.push(item);
        }
    }
    ctx.session().scheduled_inputs = later;
    for action in ready {
        match action {
            ScheduledAction::Key { key, down, text } => {
                let _ = apply_key_now(ctx, &key, down, text);
            }
            ScheduledAction::MouseMove { x, y, delta } => {
                let _ = apply_mouse_move_now(ctx, x, y, delta);
            }
            ScheduledAction::MouseButton { button, down } => {
                let _ = apply_mouse_button_now(ctx, &button, down);
            }
            ScheduledAction::MouseWheel { x, y, unit } => {
                let _ = apply_mouse_wheel_now(ctx, x, y, &unit);
            }
            ScheduledAction::ReleaseAll => {
                apply_release_all_now(ctx);
            }
        }
    }
}

fn apply_key_now(
    ctx: &mut EngineCtx,
    key: &str,
    down: bool,
    text_override: Option<String>,
) -> Result<()> {
    let types = types(ctx.world());
    let world: &World = ctx.world();
    let key_code: bevy::input::keyboard::KeyCode =
        components::build_typed(world, &types, &json!(key), "key")?;
    let text = text_override.or_else(|| character_for(key));
    let logical: Key = match &text {
        Some(text) => {
            components::build_typed(world, &types, &json!({ "Character": text }), "text")?
        }
        None => Key::Unidentified(NativeKey::Unidentified),
    };
    let message = KeyboardInput {
        key_code,
        logical_key: logical,
        state: if down {
            bevy::input::ButtonState::Pressed
        } else {
            bevy::input::ButtonState::Released
        },
        text: text.map(|t| t.into()),
        repeat: false,
        window: primary_window(world),
    };
    ctx.world().write_message(message);
    let mut buttons = ctx
        .world()
        .resource_mut::<ButtonInput<bevy::input::keyboard::KeyCode>>();
    if down {
        buttons.press(key_code);
    } else {
        buttons.release(key_code);
    }
    Ok(())
}

fn key(ctx: &mut EngineCtx, params: KeyParams) -> Result<Value> {
    // Validate key code up-front even when deferred so invalid key names fail immediately.
    {
        let types = types(ctx.world());
        let world: &World = ctx.world();
        let _: bevy::input::keyboard::KeyCode =
            components::build_typed(world, &types, &json!(params.key), "key")?;
    }
    if ctx.session().in_phase4_update {
        // Double-buffer Phase 4 script-injected edge transitions into next-frame Phase 1 so
        // Bevy's PreUpdate `keyboard_input_system` cannot clear `just_pressed` before other
        // scripts observe it (`E-07`).
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::Key {
                key: params.key.clone(),
                down: params.down,
                text: params.text.clone(),
            },
        });
    } else {
        apply_key_now(ctx, &params.key, params.down, params.text)?;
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

pub(crate) fn apply_mouse_move_now(
    ctx: &mut EngineCtx,
    x: f64,
    y: f64,
    delta: Option<[f64; 2]>,
) -> Result<()> {
    let [dx, dy] = delta.unwrap_or([x, y]);
    let window = primary_window(ctx.world());
    ctx.world().write_message(CursorMoved {
        window,
        position: bevy::math::Vec2::new(x as f32, y as f32),
        delta: Some(bevy::math::Vec2::new(dx as f32, dy as f32)),
    });
    if let Some(mut motion) = ctx.world().get_resource_mut::<AccumulatedMouseMotion>() {
        motion.delta += bevy::math::Vec2::new(dx as f32, dy as f32);
    }
    Ok(())
}

fn mouse_move(ctx: &mut EngineCtx, params: MouseMoveParams) -> Result<Value> {
    apply_mouse_move_now(ctx, params.x, params.y, params.delta)?;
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

pub(crate) fn apply_mouse_button_now(
    ctx: &mut EngineCtx,
    button_name: &str,
    down: bool,
) -> Result<()> {
    let types = types(ctx.world());
    let world: &World = ctx.world();
    let button: bevy::input::mouse::MouseButton =
        components::build_typed(world, &types, &json!(button_name), "button")?;
    let state = if down {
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
    if down {
        buttons.press(button);
    } else {
        buttons.release(button);
    }
    Ok(())
}

fn mouse_button(ctx: &mut EngineCtx, params: MouseButtonParams) -> Result<Value> {
    {
        let types = types(ctx.world());
        let world: &World = ctx.world();
        let _: bevy::input::mouse::MouseButton =
            components::build_typed(world, &types, &json!(params.button), "button")?;
    }
    if ctx.session().in_phase4_update {
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::MouseButton {
                button: params.button.clone(),
                down: params.down,
            },
        });
    } else {
        apply_mouse_button_now(ctx, &params.button, params.down)?;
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

fn apply_mouse_wheel_now(ctx: &mut EngineCtx, x: f64, y: f64, unit_str: &str) -> Result<()> {
    let unit = match unit_str {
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
        x: x as f32,
        y: y as f32,
        window: primary_window(ctx.world()),
        phase: bevy::input::touch::TouchPhase::Moved,
    };
    ctx.world().write_message(message);
    if let Some(mut scroll) = ctx.world().get_resource_mut::<AccumulatedMouseScroll>() {
        scroll.delta += bevy::math::Vec2::new(x as f32, y as f32);
    }
    Ok(())
}

fn mouse_wheel(ctx: &mut EngineCtx, params: MouseWheelParams) -> Result<Value> {
    apply_mouse_wheel_now(ctx, params.x, params.y, &params.unit)?;
    Ok(json!({ "x": params.x, "y": params.y, "unit": params.unit }))
}

fn apply_release_all_now(ctx: &mut EngineCtx) {
    let _ = Window::default();
    ctx.world()
        .resource_mut::<ButtonInput<bevy::input::keyboard::KeyCode>>()
        .reset_all();
    ctx.world()
        .resource_mut::<ButtonInput<bevy::input::mouse::MouseButton>>()
        .reset_all();
}

fn release_all(ctx: &mut EngineCtx, (): ()) -> Result<super::OkResult> {
    if ctx.session().in_phase4_update {
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::ReleaseAll,
        });
    } else {
        apply_release_all_now(ctx);
    }
    Ok(ok())
}

fn one_frame() -> u32 {
    1
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapParams {
    /// Key code to press and automatically release (e.g. `Space`, `KeyE`).
    pub key: String,
    /// Number of frames to keep the key held before auto-releasing (default `1`).
    #[serde(default = "one_frame")]
    pub hold_frames: u32,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TapResult {
    pub key: String,
    pub hold_frames: u32,
    pub scheduled_release: bool,
}

fn tap(ctx: &mut EngineCtx, params: TapParams) -> Result<TapResult> {
    {
        let types = types(ctx.world());
        let world: &World = ctx.world();
        let _: bevy::input::keyboard::KeyCode =
            components::build_typed(world, &types, &json!(params.key), "key")?;
    }
    let hold = params.hold_frames.clamp(1, 600);
    if ctx.session().in_phase4_update {
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: 0,
            action: ScheduledAction::Key {
                key: params.key.clone(),
                down: true,
                text: params.text.clone(),
            },
        });
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: hold,
            action: ScheduledAction::Key {
                key: params.key.clone(),
                down: false,
                text: None,
            },
        });
    } else {
        apply_key_now(ctx, &params.key, true, params.text)?;
        ctx.session().scheduled_inputs.push(ScheduledInput {
            delay_frames: hold.saturating_sub(1),
            action: ScheduledAction::Key {
                key: params.key.clone(),
                down: false,
                text: None,
            },
        });
    }
    Ok(TapResult {
        key: params.key,
        hold_frames: hold,
        scheduled_release: true,
    })
}

fn key_code_for_char(ch: char) -> Option<String> {
    if ch.is_ascii_alphabetic() {
        return Some(format!("Key{}", ch.to_ascii_uppercase()));
    }
    if ch.is_ascii_digit() {
        return Some(format!("Digit{ch}"));
    }
    match ch {
        ' ' => Some("Space".into()),
        '\n' | '\r' => Some("Enter".into()),
        '\t' => Some("Tab".into()),
        '-' => Some("Minus".into()),
        '=' => Some("Equal".into()),
        '.' => Some("Period".into()),
        ',' => Some("Comma".into()),
        '/' => Some("Slash".into()),
        _ => None,
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypeTextParams {
    /// Text string to type character by character across frames.
    pub text: String,
    /// Frames between consecutive key taps (default `1`).
    #[serde(default = "one_frame")]
    pub interval_frames: u32,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TypeTextResult {
    pub chars_scheduled: usize,
    pub total_frames: u32,
}

fn type_text(ctx: &mut EngineCtx, params: TypeTextParams) -> Result<TypeTextResult> {
    if params.text.chars().count() > 256 {
        return Err(EngineError::param_error(
            "text",
            "text exceeds 256 characters",
            None,
        ));
    }
    let interval = params.interval_frames.clamp(1, 30);
    let mut offset = 0u32;
    let mut count = 0usize;
    let in_p4 = ctx.session().in_phase4_update;
    for ch in params.text.chars() {
        let code = key_code_for_char(ch).unwrap_or_else(|| "Unidentified".to_string());
        if code == "Unidentified" {
            continue;
        }
        let text = Some(ch.to_string());
        if offset == 0 && !in_p4 {
            let _ = apply_key_now(ctx, &code, true, text);
            ctx.session().scheduled_inputs.push(ScheduledInput {
                delay_frames: 0,
                action: ScheduledAction::Key {
                    key: code,
                    down: false,
                    text: None,
                },
            });
        } else {
            let press_delay = if in_p4 {
                offset
            } else {
                offset.saturating_sub(1)
            };
            ctx.session().scheduled_inputs.push(ScheduledInput {
                delay_frames: press_delay,
                action: ScheduledAction::Key {
                    key: code.clone(),
                    down: true,
                    text,
                },
            });
            ctx.session().scheduled_inputs.push(ScheduledInput {
                delay_frames: press_delay.saturating_add(1),
                action: ScheduledAction::Key {
                    key: code,
                    down: false,
                    text: None,
                },
            });
        }
        count += 1;
        offset = offset.saturating_add(interval);
    }
    Ok(TypeTextResult {
        chars_scheduled: count,
        total_frames: offset.saturating_add(1),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequenceStep {
    /// Relative frame offset from now (`0` = current frame).
    pub at_frame: u32,
    #[serde(default)]
    pub key: Option<String>,
    /// Press (`true`) or release (`false`). Ignored when `tap` is set.
    #[serde(default)]
    pub down: Option<bool>,
    /// Convenience tap duration in frames (press at `at_frame`, auto-release at `at_frame + tap`).
    #[serde(default)]
    pub tap: Option<u32>,
    #[serde(default)]
    pub mouse_move: Option<[f64; 2]>,
    #[serde(default)]
    pub mouse_button: Option<String>,
    #[serde(default)]
    pub release_all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequenceParams {
    pub steps: Vec<SequenceStep>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SequenceResult {
    pub scheduled: usize,
    pub max_frame: u32,
}

fn sequence(ctx: &mut EngineCtx, params: SequenceParams) -> Result<SequenceResult> {
    if params.steps.len() > 256 {
        return Err(EngineError::param_error(
            "steps",
            "sequence exceeds 256 steps",
            None,
        ));
    }
    // Validate key/button names up-front.
    {
        let types = types(ctx.world());
        let world: &World = ctx.world();
        for (i, st) in params.steps.iter().enumerate() {
            if let Some(k) = &st.key {
                let _: bevy::input::keyboard::KeyCode =
                    components::build_typed(world, &types, &json!(k), &format!("steps[{i}].key"))?;
            }
            if let Some(b) = &st.mouse_button {
                let _: bevy::input::mouse::MouseButton = components::build_typed(
                    world,
                    &types,
                    &json!(b),
                    &format!("steps[{i}].mouse_button"),
                )?;
            }
        }
    }
    let in_p4 = ctx.session().in_phase4_update;
    let mut scheduled = 0usize;
    let mut max_frame = 0u32;
    for st in params.steps {
        let frame = st.at_frame.min(10_000);
        max_frame = max_frame.max(frame);
        let fire_now = frame == 0 && !in_p4;
        let delay = if in_p4 {
            frame
        } else {
            frame.saturating_sub(1)
        };
        if st.release_all {
            if fire_now {
                apply_release_all_now(ctx);
            } else {
                ctx.session().scheduled_inputs.push(ScheduledInput {
                    delay_frames: delay,
                    action: ScheduledAction::ReleaseAll,
                });
            }
            scheduled += 1;
        }
        if let Some([x, y]) = st.mouse_move {
            if fire_now {
                let _ = apply_mouse_move_now(ctx, x, y, None);
            } else {
                ctx.session().scheduled_inputs.push(ScheduledInput {
                    delay_frames: delay,
                    action: ScheduledAction::MouseMove { x, y, delta: None },
                });
            }
            scheduled += 1;
        }
        if let Some(btn) = st.mouse_button {
            let down = st.down.unwrap_or(true);
            if fire_now {
                let _ = apply_mouse_button_now(ctx, &btn, down);
            } else {
                ctx.session().scheduled_inputs.push(ScheduledInput {
                    delay_frames: delay,
                    action: ScheduledAction::MouseButton { button: btn, down },
                });
            }
            scheduled += 1;
        }
        if let Some(k) = st.key {
            if let Some(dur) = st.tap {
                let hold = dur.clamp(1, 600);
                max_frame = max_frame.max(frame.saturating_add(hold));
                if fire_now {
                    let _ = apply_key_now(ctx, &k, true, None);
                    ctx.session().scheduled_inputs.push(ScheduledInput {
                        delay_frames: hold.saturating_sub(1),
                        action: ScheduledAction::Key {
                            key: k,
                            down: false,
                            text: None,
                        },
                    });
                } else {
                    ctx.session().scheduled_inputs.push(ScheduledInput {
                        delay_frames: delay,
                        action: ScheduledAction::Key {
                            key: k.clone(),
                            down: true,
                            text: None,
                        },
                    });
                    ctx.session().scheduled_inputs.push(ScheduledInput {
                        delay_frames: delay.saturating_add(hold),
                        action: ScheduledAction::Key {
                            key: k,
                            down: false,
                            text: None,
                        },
                    });
                }
                scheduled += 2;
            } else {
                let down = st.down.unwrap_or(true);
                if fire_now {
                    let _ = apply_key_now(ctx, &k, down, None);
                } else {
                    ctx.session().scheduled_inputs.push(ScheduledInput {
                        delay_frames: delay,
                        action: ScheduledAction::Key {
                            key: k,
                            down,
                            text: None,
                        },
                    });
                }
                scheduled += 1;
            }
        }
    }
    Ok(SequenceResult {
        scheduled,
        max_frame,
    })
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
        .capability::<TapParams, TapResult>(
            "input.tap",
            "Press a key and automatically release it after `hold_frames` frames",
        )
        .example("tap jump", json!({ "key": "Space", "hold_frames": 2 }))
        .permission(permission::INPUT_INJECT)
        .handler(tap);

    registry
        .capability::<TypeTextParams, TypeTextResult>(
            "input.type_text",
            "Type a text string character by character across deterministic frames",
        )
        .example("type name", json!({ "text": "hero" }))
        .permission(permission::INPUT_INJECT)
        .handler(type_text);

    registry
        .capability::<SequenceParams, SequenceResult>(
            "input.sequence",
            "Schedule a deterministic multi-frame input macro (keys, taps, pointer moves, releases)",
        )
        .example(
            "run and jump",
            json!({ "steps": [{ "at_frame": 0, "key": "KeyD", "down": true }, { "at_frame": 10, "key": "Space", "tap": 2 }, { "at_frame": 20, "key": "KeyD", "down": false }] }),
        )
        .permission(permission::INPUT_INJECT)
        .handler(sequence);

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
