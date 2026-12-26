//! Message taps: Bevy input and asset messages, delivered to script handlers.
//!
//! A *tap* is a tiny system per message type that copies each message into an
//! [`EventQueue`] as JSON. Once per frame the queue is dispatched to every script that
//! subscribed with `engine.on("<MessageName>", handler)`. A few convenience events are
//! derived on top (`key_down`, `key_up`, `mouse_move`, `mouse_down`, `mouse_up`, `wheel`)
//! so scripts do not have to decode Bevy's input structs.

use bevy::{
    ecs::{
        message::{Message, MessageReader},
        reflect::AppTypeRegistry,
        resource::Resource,
        schedule::SystemSet,
        system::Local,
    },
    prelude::*,
    reflect::Reflect,
};
use serde_json::{Value, json};

use crate::{ctx::EngineCtx, reflect_json::Codec, type_index::short_name};

/// Runs early in `First`, before `engine_stage`.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventTaps;

/// Messages captured this frame, drained by `engine_stage`.
#[derive(Resource, Default)]
pub struct EventQueue(pub Vec<(String, Value)>);

/// The message types that can be subscribed to, with their event names.
macro_rules! tapped {
    ($m:ident) => {
        $m!(
            (bevy::input::keyboard::KeyboardInput, "KeyboardInput"),
            (
                bevy::input::keyboard::KeyboardFocusLost,
                "KeyboardFocusLost"
            ),
            (bevy::input::mouse::MouseButtonInput, "MouseButtonInput"),
            (bevy::input::mouse::MouseWheel, "MouseWheel"),
            (bevy::input::mouse::MouseMotion, "MouseMotion"),
            (bevy::input::touch::TouchInput, "TouchInput"),
            (bevy::window::CursorMoved, "CursorMoved"),
            (bevy::window::WindowEvent, "WindowEvent"),
            (bevy::input::gamepad::GamepadEvent, "GamepadEvent"),
        );
    };
}

/// Convenience events derived from the raw messages: `(event, example payload)`.
pub const SUGAR_EVENTS: &[(&str, &str)] = &[
    ("ui_click", "{\"entity\": \"1v0\"}"),
    (
        "key_down",
        "{\"key\": \"KeyW\", \"logical\": \"w\", \"text\": \"w\", \"repeat\": false}",
    ),
    ("key_up", "{\"key\": \"KeyW\"}"),
    (
        "mouse_move",
        "{\"x\": 120.0, \"y\": 80.0, \"dx\": 1.5, \"dy\": -0.5}",
    ),
    ("mouse_down", "{\"button\": \"Left\"}"),
    ("mouse_up", "{\"button\": \"Left\"}"),
    ("wheel", "{\"x\": 0.0, \"y\": 0.5, \"unit\": \"Pixel\"}"),
];

/// Events the engine itself posts: `(event, example payload)`.
pub const FRAME_EVENTS: &[(&str, &str)] = &[
    ("init", "{\"late\": false}"),
    (
        "update",
        "{\"dt\": 0.0166, \"elapsed\": 1.2, \"frame\": 72}",
    ),
    (
        "screenshot",
        "{\"path\": \"shot.png\", \"width\": 1280, \"height\": 720, \"ascii\": \"...\", \"colors\": []}",
    ),
];

/// Events actively subscribed by at least one loaded script (updated after init/load/reload).
#[derive(Resource, Default, Debug)]
pub struct SubscribedEvents {
    hooks: std::collections::HashSet<String>,
    capture_inputs: bool,
}

impl SubscribedEvents {
    pub fn update_from_hooks(&mut self, hooks: impl IntoIterator<Item = String>) {
        self.hooks.clear();
        self.hooks.extend(hooks);
    }

    /// Force tapping raw input messages even when scripts poll `input.state` instead of
    /// subscribing to event hooks, so windowed replay recording never misses real input.
    pub fn set_capture_inputs(&mut self, capture: bool) {
        self.capture_inputs = capture;
    }

    pub fn wants(&self, message_name: &str) -> bool {
        if self.capture_inputs
            && matches!(
                message_name,
                "KeyboardInput" | "MouseButtonInput" | "CursorMoved" | "MouseWheel"
            )
        {
            return true;
        }
        if self.hooks.contains(message_name) {
            return true;
        }
        match message_name {
            "KeyboardInput" => self.hooks.contains("key_down") || self.hooks.contains("key_up"),
            "MouseButtonInput" => {
                self.hooks.contains("mouse_down") || self.hooks.contains("mouse_up")
            }
            "CursorMoved" => self.hooks.contains("mouse_move"),
            "MouseWheel" => self.hooks.contains("wheel"),
            _ => false,
        }
    }
}

pub fn register(app: &mut App) {
    app.init_resource::<SubscribedEvents>();
    app.init_resource::<EventHistory>();
    macro_rules! add {
        ($(($ty:ty, $name:literal)),* $(,)?) => {
            $(app.add_systems(First, tap::<$ty>.in_set(EventTaps));)*
        };
    }
    tapped!(add);
}

fn tap<E: Message + Reflect + bevy::reflect::TypePath>(
    mut reader: MessageReader<E>,
    registry: Res<AppTypeRegistry>,
    mut queue: ResMut<EventQueue>,
    subscribed: Option<Res<SubscribedEvents>>,
    scratch: Local<World>,
) {
    let name = short_name(<E as bevy::reflect::TypePath>::type_path());
    if let Some(sub) = subscribed
        && !sub.wants(&name)
    {
        // Drain unsubscribed messages so they do not pile up for a later subscriber.
        for _ in reader.read() {}
        return;
    }
    let mut converted = Vec::new();
    {
        let registry = registry.read();
        let codec = Codec::new(&registry);
        // Messages never carry asset handles; the scratch world satisfies the codec's lookups.
        for event in reader.read() {
            match codec.to_json(&scratch, event, &name) {
                Ok(value) => converted.push((name.clone(), value)),
                Err(err) => bevy::log::warn!("event `{name}` could not be converted: {err}"),
            }
        }
    }
    queue.0.append(&mut converted);
}

use std::collections::VecDeque;

const MAX_EVENT_HISTORY: usize = 256;

/// One recorded event in the session's bounded history ring (`event.recent` / `render.semantic_diff`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct EventRecord {
    pub seq: u64,
    pub sim_step: u64,
    pub frame: u64,
    pub name: String,
    pub payload: Value,
}

/// Bounded ring buffer of recently dispatched engine, input, UI, audio, and custom gameplay events.
#[derive(Resource, Default, Debug)]
pub struct EventHistory {
    pub entries: VecDeque<EventRecord>,
    pub next_seq: u64,
}

impl EventHistory {
    pub fn push(&mut self, sim_step: u64, frame: u64, name: String, payload: Value) {
        self.next_seq += 1;
        if self.entries.len() >= MAX_EVENT_HISTORY {
            self.entries.pop_front();
        }
        self.entries.push_back(EventRecord {
            seq: self.next_seq,
            sim_step,
            frame,
            name,
            payload,
        });
    }

    pub fn since(&self, seq_exclusive: u64) -> Vec<EventRecord> {
        self.entries
            .iter()
            .filter(|e| e.seq > seq_exclusive)
            .cloned()
            .collect()
    }
}

/// Events already recorded in `EventHistory` & `verifier` (via `emit_custom`), awaiting Phase-3 script dispatch.
#[derive(Resource, Default)]
pub struct ScriptDeliveryQueue(pub Vec<(String, Value)>);

/// Record a domain/audio event immediately into `EventHistory` and `verifier` (so same-frame
/// `event.recent` and Phase-6 `app.step_until` observe it right away) and enqueue script delivery
/// for Phase 3 without double-recording.
pub fn emit_custom(ctx: &mut EngineCtx, name: String, payload: Value) -> u64 {
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    ctx.session()
        .verifier
        .record_events_with_payload(std::iter::once((name.clone(), payload.clone())));
    ctx.world().init_resource::<EventHistory>();
    let seq = {
        let mut hist = ctx.world().resource_mut::<EventHistory>();
        hist.push(sim_step, frame, name.clone(), payload.clone());
        hist.next_seq
    };
    ctx.world().init_resource::<ScriptDeliveryQueue>();
    ctx.world()
        .resource_mut::<ScriptDeliveryQueue>()
        .0
        .push((name, payload));
    seq
}

/// Deliver everything captured since the last frame to the scripts.
pub fn dispatch(ctx: &mut EngineCtx) {
    let custom = ctx
        .world()
        .get_resource_mut::<ScriptDeliveryQueue>()
        .map(|mut q| std::mem::take(&mut q.0))
        .unwrap_or_default();
    for (kind, payload) in custom {
        let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, &kind, payload));
    }
    let events = match ctx.world().get_resource_mut::<EventQueue>() {
        Some(mut queue) => std::mem::take(&mut queue.0),
        None => return,
    };
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    crate::replay::observe_events(ctx, &events);
    for (kind, payload) in events {
        let derived = derive(&kind, &payload);
        ctx.session().verifier.record_events_with_payload(
            std::iter::once((kind.clone(), payload.clone()))
                .chain(derived.iter().map(|(n, d)| ((*n).to_string(), d.clone()))),
        );
        if let Some(mut hist) = ctx.world().get_resource_mut::<EventHistory>() {
            hist.push(sim_step, frame, kind.clone(), payload.clone());
            for (name, data) in &derived {
                hist.push(sim_step, frame, (*name).to_string(), data.clone());
            }
        }
        let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, &kind, payload.clone()));
        for (name, data) in derived {
            let _ = ctx.in_vm(|ctx, hub| hub.emit(ctx, name, data));
        }
    }
}

/// The convenience events implied by one raw message.
fn derive(kind: &str, payload: &Value) -> Vec<(&'static str, Value)> {
    let get = |key: &str| payload.get(key).cloned().unwrap_or(Value::Null);
    match kind {
        "KeyboardInput" => {
            let pressed = get("state") == json!("Pressed");
            let mut data = json!({ "key": get("key_code"), "logical": logical_of(&get("logical_key")), "repeat": get("repeat") });
            if let Some(text) = payload.get("text").filter(|t| !t.is_null()) {
                data["text"] = text.clone();
            }
            vec![(if pressed { "key_down" } else { "key_up" }, data)]
        }
        "MouseButtonInput" => vec![(
            if get("state") == json!("Pressed") {
                "mouse_down"
            } else {
                "mouse_up"
            },
            json!({ "button": get("button") }),
        )],
        "CursorMoved" => {
            let position = get("position");
            let delta = get("delta");
            vec![(
                "mouse_move",
                json!({
                    "x": position.get("x").cloned().unwrap_or(json!(0.0)),
                    "y": position.get("y").cloned().unwrap_or(json!(0.0)),
                    "dx": delta.get("x").cloned().unwrap_or(json!(0.0)),
                    "dy": delta.get("y").cloned().unwrap_or(json!(0.0)),
                }),
            )]
        }
        "MouseWheel" => vec![(
            "wheel",
            json!({ "x": get("x"), "y": get("y"), "unit": get("unit") }),
        )],
        _ => Vec::new(),
    }
}

/// `Key::Character("w")` serialises as `{"Character": "w"}`; scripts want the string.
fn logical_of(key: &Value) -> Value {
    match key.get("Character") {
        Some(text) => text.clone(),
        None => key.clone(),
    }
}

/// Everything a script can subscribe to: `(event, example payload, description)`.
pub fn catalog(registry: &bevy::reflect::TypeRegistry) -> Vec<Value> {
    let codec = Codec::new(registry);
    let mut out: Vec<Value> = FRAME_EVENTS
        .iter()
        .map(|(name, example)| json!({ "event": name, "example": serde_json::from_str::<Value>(example).ok() }))
        .collect();
    out.extend(SUGAR_EVENTS.iter().map(|(name, example)| {
        json!({ "event": name, "derived": true, "example": serde_json::from_str::<Value>(example).ok() })
    }));
    let mut messages = Vec::new();
    macro_rules! describe {
        ($(($ty:ty, $name:literal)),* $(,)?) => {
            $(if let Some(info) = registry.get_type_info(std::any::TypeId::of::<$ty>()) {
                let mut doc = codec.describe(info).unwrap_or(Value::Null);
                doc["event"] = json!($name);
                doc["message"] = json!(true);
                messages.push(doc);
            })*
        };
    }
    tapped!(describe);
    out.extend(messages);
    out
}
