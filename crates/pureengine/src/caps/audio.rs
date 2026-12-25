//! `audio.*` — playing sounds through Bevy's audio system.
//!
//! `play` hangs an `AudioPlayer<AudioSource>` (plus `PlaybackSettings`) on a fresh
//! entity; the audio plugin spawns an `AudioSink` once the clip is ready. `pause` /
//! `resume` / `set_volume` drive that sink through `AudioSinkPlayback`; `stop` removes
//! the player and any sink, which also ends playback.

use bevy::{
    audio::{
        AudioPlayer, AudioSink, AudioSinkPlayback, AudioSource, PlaybackMode, PlaybackSettings,
        Volume,
    },
    ecs::name::Name,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    caps::{EntityRef, Result, components, types},
    ctx::EngineCtx,
    entity_id,
    project::permission,
};

fn one() -> f64 {
    1.0
}

fn requires_audio(ctx: &mut EngineCtx) -> Result<()> {
    if !ctx.session().mode.renders() {
        return Err(EngineError::unsupported(
            "audio needs the renderer's asset system: run with `--headless` or a window",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayParams {
    /// Sound file relative to the assets folder (`.ogg`, `.wav`, `.mp3`, `.flac`, ...).
    pub path: String,
    /// Entity to attach the player to. Default: a fresh entity.
    #[serde(default)]
    pub entity: Option<EntityRef>,
    /// Loop the sound forever.
    #[serde(default)]
    pub r#loop: bool,
    /// Starting volume, linear (`1.0` is the clip's own level).
    #[serde(default = "one")]
    pub volume: f64,
    /// Playback speed.
    #[serde(default = "one")]
    pub speed: f64,
    /// Start paused (prepare now, hear it later with `audio.resume`).
    #[serde(default)]
    pub paused: bool,
    /// Name for the fresh entity when no `entity` is given.
    #[serde(default)]
    pub name: Option<String>,
}

fn play(ctx: &mut EngineCtx, params: PlayParams) -> Result<Value> {
    let handle: bevy::prelude::Handle<AudioSource> =
        if crate::runtime_assets::RuntimeAssets::looks_like_key(&params.path) {
            let (untyped, type_id) = ctx
                .world()
                .get_resource::<crate::runtime_assets::RuntimeAssets>()
                .and_then(|a| a.get(&params.path))
                .ok_or_else(|| EngineError::not_found("runtime asset", &params.path))?;
            if type_id != std::any::TypeId::of::<AudioSource>() {
                return Err(EngineError::param_error(
                    "path",
                    format!("runtime asset `{}` is not an AudioSource", params.path),
                    Some("create audio with `asset.create_sfx`".into()),
                ));
            }
            untyped.typed::<AudioSource>()
        } else {
            requires_audio(ctx)?;
            crate::caps::asset::check_path(ctx, &params.path)?;
            let types = types(ctx.world());
            let h: bevy::prelude::Handle<AudioSource> =
                components::build_typed(ctx.world(), &types, &json!(params.path), "path")?;
            let _ = types;
            h
        };
    let mut settings = PlaybackSettings::ONCE;
    settings.mode = if params.r#loop {
        PlaybackMode::Loop
    } else {
        PlaybackMode::Once
    };
    settings.volume = Volume::Linear(params.volume.clamp(0.0, 4.0) as f32);
    settings.speed = params.speed.clamp(0.1, 8.0) as f32;
    settings.paused = params.paused;
    let entity = match &params.entity {
        Some(reference) => {
            let entity = reference.resolve(ctx.world())?;
            ctx.world()
                .get_entity_mut(entity)
                .map_err(|_| {
                    EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
                })?
                .insert((AudioPlayer(handle), settings));
            entity
        }
        None => {
            let mut bundle = ctx.world().spawn((AudioPlayer(handle), settings));
            if let Some(name) = &params.name {
                bundle.insert(Name::new(name.clone()));
            }
            bundle.id()
        }
    };
    Ok(
        json!({ "entity": entity_id::encode(entity), "path": params.path, "playing": !params.paused }),
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntityParams {
    pub entity: EntityRef,
}

fn resolve(ctx: &mut EngineCtx, reference: &EntityRef) -> Result<bevy::ecs::entity::Entity> {
    reference.resolve(ctx.world())
}

fn stop(ctx: &mut EngineCtx, params: EntityParams) -> Result<Value> {
    requires_audio(ctx)?;
    let entity = resolve(ctx, &params.entity)?;
    let mut target = ctx.world().get_entity_mut(entity).map_err(|_| {
        EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
    })?;
    let had_player = target.get::<AudioPlayer<AudioSource>>().is_some();
    target.remove::<AudioSink>();
    target.remove::<AudioPlayer<AudioSource>>();
    Ok(json!({ "entity": entity_id::encode(entity), "stopped": had_player }))
}

fn sink_action(
    ctx: &mut EngineCtx,
    params: &EntityParams,
    mut action: impl FnMut(&mut AudioSink) -> std::result::Result<Option<f64>, EngineError>,
) -> Result<Value> {
    requires_audio(ctx)?;
    let entity = resolve(ctx, &params.entity)?;
    let mut target = ctx.world().get_entity_mut(entity).map_err(|_| {
        EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
    })?;
    let Some(mut sink) = target.get_mut::<AudioSink>() else {
        return Err(
            EngineError::invalid_state("this entity is not playing (no audio sink yet)")
                .with_hint("call `audio.list`, or wait a frame after `audio.play`"),
        );
    };
    let volume = action(&mut sink)?;
    Ok(json!({ "entity": entity_id::encode(entity), "volume": volume, "paused": sink.is_paused() }))
}

fn pause(ctx: &mut EngineCtx, params: EntityParams) -> Result<Value> {
    sink_action(ctx, &params, |sink| {
        AudioSinkPlayback::pause(sink);
        Ok(Some(sink.volume().to_linear() as f64))
    })
}

fn resume(ctx: &mut EngineCtx, params: EntityParams) -> Result<Value> {
    sink_action(ctx, &params, |sink| {
        AudioSinkPlayback::play(sink);
        Ok(Some(sink.volume().to_linear() as f64))
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetVolumeParams {
    pub entity: EntityRef,
    /// Linear volume (`1.0` is the clip's own level).
    pub volume: f64,
}

fn set_volume(ctx: &mut EngineCtx, params: SetVolumeParams) -> Result<Value> {
    let value = params.volume.clamp(0.0, 4.0);
    sink_action(
        ctx,
        &EntityParams {
            entity: params.entity,
        },
        move |sink| {
            AudioSinkPlayback::set_volume(sink, Volume::Linear(value as f32));
            Ok(Some(value))
        },
    )
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Playing {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `playing`, `paused` or `starting`.
    pub state: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResult {
    pub playing: Vec<Playing>,
    pub count: usize,
}

fn list(ctx: &mut EngineCtx, (): ()) -> Result<ListResult> {
    requires_audio(ctx)?;
    let rows: Vec<Playing> = ctx
        .world()
        .iter_entities()
        .filter_map(|reference| {
            let _ = reference.get::<AudioPlayer<AudioSource>>()?;
            let sink = reference.get::<AudioSink>();
            Some(Playing {
                entity: entity_id::encode(reference.id()),
                name: reference.get::<Name>().map(|n| n.as_str().to_string()),
                state: match sink {
                    Some(sink) if sink.is_paused() => "paused",
                    Some(_) => "playing",
                    None => "starting",
                },
                volume: sink.map(|s| s.volume().to_linear() as f64),
                speed: sink.map(|s| s.speed() as f64),
            })
        })
        .collect();
    let count = rows.len();
    Ok(ListResult {
        playing: rows,
        count,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<PlayParams, Value>("audio.play", "Play a sound file on an entity")
        .description("Starts on a fresh entity by default, or on the given one. The result names the entity; `audio.list` shows playback state.")
        .requires("audio")
        .permission(permission::AUDIO_WRITE)
        .handler(play);

    registry
        .capability::<EntityParams, Value>("audio.stop", "Stop a sound and remove its player")
        .requires("audio")
        .permission(permission::AUDIO_WRITE)
        .handler(stop);

    registry
        .capability::<EntityParams, Value>("audio.pause", "Pause a playing sound")
        .requires("audio")
        .permission(permission::AUDIO_WRITE)
        .handler(pause);

    registry
        .capability::<EntityParams, Value>("audio.resume", "Resume a paused sound")
        .requires("audio")
        .permission(permission::AUDIO_WRITE)
        .handler(resume);

    registry
        .capability::<SetVolumeParams, Value>(
            "audio.set_volume",
            "Set the volume of a playing sound",
        )
        .requires("audio")
        .permission(permission::AUDIO_WRITE)
        .handler(set_volume);

    registry
        .capability::<(), ListResult>("audio.list", "Sounds currently playing, paused or starting")
        .danger(Danger::ReadOnly)
        .requires("audio")
        .handler(list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::TestCtx;

    #[test]
    fn play_accepts_runtime_sfx_and_rejects_wrong_runtime_type() {
        let mut ctx = TestCtx::new();
        let sfx = ctx
            .call("asset.create_sfx", json!({ "preset": "jump" }))
            .expect("create_sfx");
        let sfx_ref = sfx["ref"].as_str().unwrap().to_string();
        let tex = ctx
            .call(
                "asset.create_texture",
                json!({ "color": "#ff0000", "width": 4, "height": 4 }),
            )
            .expect("create_texture");
        let tex_ref = tex["ref"].as_str().unwrap().to_string();

        ctx.with(|c, _| {
            let ok = play(
                c,
                PlayParams {
                    path: sfx_ref.clone(),
                    entity: None,
                    r#loop: false,
                    volume: 1.0,
                    speed: 1.0,
                    paused: false,
                    name: None,
                },
            )
            .expect("runtime sfx play");
            assert_eq!(ok["playing"], true);
            assert_eq!(ok["path"], sfx_ref);

            let err = play(
                c,
                PlayParams {
                    path: tex_ref,
                    entity: None,
                    r#loop: false,
                    volume: 1.0,
                    speed: 1.0,
                    paused: false,
                    name: None,
                },
            )
            .expect_err("texture rejected by audio.play");
            assert_eq!(err.code, pure_spec::ErrorCode::InvalidParams);
        });
    }
}
