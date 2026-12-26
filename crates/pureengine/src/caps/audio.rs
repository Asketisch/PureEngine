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
    headless::virtual_audio::{
        AudioHistoryEvent, VirtualAudioState, VirtualTrack, wav_duration_secs,
    },
    project::permission,
};

fn one() -> f64 {
    1.0
}

fn validate_disk_audio_path(path: &str) -> Result<()> {
    if path.trim().is_empty() {
        return Err(EngineError::param_error(
            "path",
            "the audio path is empty",
            None,
        ));
    }
    if std::path::Path::new(path).is_absolute() || path.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(EngineError::param_error(
            "path",
            "audio paths are relative to the project's `assets` folder",
            None,
        ));
    }
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "wav" | "ogg" | "mp3" | "flac") {
        return Err(EngineError::param_error(
            "path",
            format!("`{path}` is not a supported audio format (unknown extension `.{ext}`)"),
            Some("supported: wav, ogg, mp3, flac, or a `runtime:sfx/*` key".into()),
        ));
    }
    Ok(())
}

fn estimate_duration_secs(
    ctx: &mut EngineCtx,
    path: &str,
    handle: Option<&bevy::prelude::Handle<AudioSource>>,
) -> f64 {
    if let Some(h) = handle
        && let Some(sources) = ctx
            .world()
            .get_resource::<bevy::prelude::Assets<AudioSource>>()
        && let Some(src) = sources.get(h)
    {
        return wav_duration_secs(&src.bytes);
    }
    if !crate::runtime_assets::RuntimeAssets::looks_like_key(path) {
        let full = ctx.session().asset_root.join(path);
        if let Ok(bytes) = std::fs::read(&full) {
            return wav_duration_secs(&bytes);
        }
    }
    0.25
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayParams {
    /// Sound file relative to the assets folder (`.ogg`, `.wav`, `.mp3`, `.flac`, ...) or `runtime:sfx/*`.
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
    let renders = ctx.session().mode.renders();
    let handle: Option<bevy::prelude::Handle<AudioSource>> =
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
            Some(untyped.typed::<AudioSource>())
        } else if renders {
            crate::caps::asset::check_path(ctx, &params.path)?;
            let types = types(ctx.world());
            let h: bevy::prelude::Handle<AudioSource> =
                components::build_typed(ctx.world(), &types, &json!(params.path), "path")?;
            let _ = types;
            Some(h)
        } else {
            // In `no_render`, validate relative audio path and optionally load WAV bytes into `Assets<AudioSource>`.
            validate_disk_audio_path(&params.path)?;
            let full = ctx.session().asset_root.join(&params.path);
            if full.is_file()
                && let Ok(bytes) = std::fs::read(&full)
            {
                let h = ctx
                    .world()
                    .resource_mut::<bevy::prelude::Assets<AudioSource>>()
                    .add(AudioSource {
                        bytes: bytes.into(),
                    });
                Some(h)
            } else {
                None
            }
        };

    let duration_secs = estimate_duration_secs(ctx, &params.path, handle.as_ref());
    let vol = params.volume.clamp(0.0, 4.0);
    let speed = params.speed.clamp(0.1, 8.0);

    let mut settings = PlaybackSettings::ONCE;
    settings.mode = if params.r#loop {
        PlaybackMode::Loop
    } else {
        PlaybackMode::Once
    };
    settings.volume = Volume::Linear(vol as f32);
    settings.speed = speed as f32;
    settings.paused = params.paused;

    let entity = match &params.entity {
        Some(reference) => {
            let entity = reference.resolve(ctx.world())?;
            let mut target = ctx.world().get_entity_mut(entity).map_err(|_| {
                EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
            })?;
            if let Some(h) = handle {
                target.insert((AudioPlayer(h), settings));
            } else {
                target.insert(settings);
            }
            entity
        }
        None => {
            let mut bundle = if let Some(h) = handle {
                ctx.world().spawn((AudioPlayer(h), settings))
            } else {
                ctx.world().spawn(settings)
            };
            if let Some(name) = &params.name {
                bundle.insert(Name::new(name.clone()));
            }
            bundle.id()
        }
    };

    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    let resolved_name = params.name.clone().or_else(|| {
        ctx.world()
            .get::<Name>(entity)
            .map(|n| n.as_str().to_string())
    });
    ctx.world().init_resource::<VirtualAudioState>();
    {
        let mut va = ctx.world().resource_mut::<VirtualAudioState>();
        va.active.insert(
            entity,
            VirtualTrack {
                entity: entity_id::encode(entity),
                path: params.path.clone(),
                name: resolved_name.clone(),
                looping: params.r#loop,
                paused: params.paused,
                volume: vol,
                speed,
                duration_secs,
                elapsed_secs: 0.0,
                started_step: sim_step,
            },
        );
        va.record(
            if params.paused { "paused" } else { "started" },
            entity,
            &params.path,
            resolved_name.clone(),
            sim_step,
            frame,
            vol,
        );
    }
    crate::events::emit_custom(
        ctx,
        "audio_started".to_string(),
        json!({
            "entity": entity_id::encode(entity),
            "path": params.path,
            "name": resolved_name,
            "loop": params.r#loop,
            "paused": params.paused,
            "duration_secs": duration_secs,
        }),
    );

    Ok(json!({
        "entity": entity_id::encode(entity),
        "path": params.path,
        "playing": !params.paused,
        "duration_secs": duration_secs,
        "virtual": !renders,
    }))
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
    let entity = resolve(ctx, &params.entity)?;
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };
    let had_virtual = ctx
        .world()
        .get_resource_mut::<VirtualAudioState>()
        .and_then(|mut va| {
            let track = va.active.remove(&entity)?;
            va.record(
                "stopped",
                entity,
                &track.path,
                track.name.clone(),
                sim_step,
                frame,
                track.volume,
            );
            Some(track)
        });
    let mut target = ctx.world().get_entity_mut(entity).map_err(|_| {
        EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
    })?;
    let had_player = target.get::<AudioPlayer<AudioSource>>().is_some() || had_virtual.is_some();
    target.remove::<AudioSink>();
    target.remove::<AudioPlayer<AudioSource>>();
    Ok(json!({ "entity": entity_id::encode(entity), "stopped": had_player }))
}

fn sink_or_virtual_action(
    ctx: &mut EngineCtx,
    params: &EntityParams,
    action_name: &str,
    mut sink_fn: impl FnMut(&mut AudioSink) -> std::result::Result<Option<f64>, EngineError>,
    mut virtual_fn: impl FnMut(&mut VirtualTrack) -> (f64, bool),
) -> Result<Value> {
    let entity = resolve(ctx, &params.entity)?;
    let (sim_step, frame) = {
        let s = ctx.session();
        (s.sim_step, s.frame)
    };

    let mut sink_result: Option<(Option<f64>, bool)> = None;
    {
        let mut target = ctx.world().get_entity_mut(entity).map_err(|_| {
            EngineError::new(pure_spec::ErrorCode::StaleEntity, "entity no longer exists")
        })?;
        if let Some(mut sink) = target.get_mut::<AudioSink>() {
            let vol = sink_fn(&mut sink)?;
            sink_result = Some((vol, sink.is_paused()));
        }
    }

    let virtual_result = ctx
        .world()
        .get_resource_mut::<VirtualAudioState>()
        .and_then(|mut va| {
            let (path, name, vol, paused) = {
                let track = va.active.get_mut(&entity)?;
                let (vol, paused) = virtual_fn(track);
                (track.path.clone(), track.name.clone(), vol, paused)
            };
            va.record(action_name, entity, &path, name, sim_step, frame, vol);
            Some((Some(vol), paused))
        });

    let Some((volume, paused)) = sink_result.or(virtual_result) else {
        return Err(EngineError::invalid_state(
            "this entity is not playing (no audio sink or virtual track)",
        )
        .with_hint("call `audio.list`, or start playback with `audio.play`"));
    };
    Ok(json!({ "entity": entity_id::encode(entity), "volume": volume, "paused": paused }))
}

fn pause(ctx: &mut EngineCtx, params: EntityParams) -> Result<Value> {
    sink_or_virtual_action(
        ctx,
        &params,
        "paused",
        |sink| {
            AudioSinkPlayback::pause(sink);
            Ok(Some(sink.volume().to_linear() as f64))
        },
        |track| {
            track.paused = true;
            (track.volume, true)
        },
    )
}

fn resume(ctx: &mut EngineCtx, params: EntityParams) -> Result<Value> {
    sink_or_virtual_action(
        ctx,
        &params,
        "resumed",
        |sink| {
            AudioSinkPlayback::play(sink);
            Ok(Some(sink.volume().to_linear() as f64))
        },
        |track| {
            track.paused = false;
            (track.volume, false)
        },
    )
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
    sink_or_virtual_action(
        ctx,
        &EntityParams {
            entity: params.entity,
        },
        "volume_changed",
        move |sink| {
            AudioSinkPlayback::set_volume(sink, Volume::Linear(value as f32));
            Ok(Some(value))
        },
        move |track| {
            track.volume = value;
            (value, track.paused)
        },
    )
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Playing {
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `playing`, `paused` or `starting`.
    pub state: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListResult {
    pub playing: Vec<Playing>,
    pub count: usize,
}

fn list(ctx: &mut EngineCtx, (): ()) -> Result<ListResult> {
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<Playing> = Vec::new();
    let world = ctx.world();
    let va_tracks: std::collections::HashMap<bevy::ecs::entity::Entity, VirtualTrack> = world
        .get_resource::<VirtualAudioState>()
        .map(|va| va.active.iter().map(|(&e, t)| (e, t.clone())).collect())
        .unwrap_or_default();

    for reference in world.iter_entities() {
        let e = reference.id();
        let has_player = reference.get::<AudioPlayer<AudioSource>>().is_some();
        let vt = va_tracks.get(&e);
        if !has_player && vt.is_none() {
            continue;
        }
        seen.insert(e);
        let sink = reference.get::<AudioSink>();
        rows.push(Playing {
            entity: entity_id::encode(e),
            name: reference
                .get::<Name>()
                .map(|n| n.as_str().to_string())
                .or_else(|| vt.and_then(|t| t.name.clone())),
            path: vt.map(|t| t.path.clone()),
            state: match (sink, vt) {
                (Some(sink), _) if sink.is_paused() => "paused",
                (Some(_), _) => "playing",
                (None, Some(t)) if t.paused => "paused",
                (None, Some(_)) => "playing",
                (None, None) => "starting",
            },
            volume: sink
                .map(|s| s.volume().to_linear() as f64)
                .or_else(|| vt.map(|t| t.volume)),
            speed: sink
                .map(|s| s.speed() as f64)
                .or_else(|| vt.map(|t| t.speed)),
            elapsed_secs: vt.map(|t| (t.elapsed_secs * 1000.0).round() / 1000.0),
            duration_secs: vt.map(|t| (t.duration_secs * 1000.0).round() / 1000.0),
        });
    }
    // Include any virtual tracks whose entity was spawned without AudioPlayer.
    for (e, t) in va_tracks {
        if !seen.contains(&e) {
            rows.push(Playing {
                entity: t.entity,
                name: t.name,
                path: Some(t.path),
                state: if t.paused { "paused" } else { "playing" },
                volume: Some(t.volume),
                speed: Some(t.speed),
                elapsed_secs: Some((t.elapsed_secs * 1000.0).round() / 1000.0),
                duration_secs: Some((t.duration_secs * 1000.0).round() / 1000.0),
            });
        }
    }
    let count = rows.len();
    Ok(ListResult {
        playing: rows,
        count,
    })
}

fn default_history_limit() -> usize {
    50
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryParams {
    /// Maximum number of recent audio events to return (1..=256, default 50).
    #[serde(default = "default_history_limit")]
    pub limit: usize,
    /// Return only events with `seq > since_seq`.
    #[serde(default)]
    pub since_seq: Option<u64>,
    /// Optional action filter: `started`, `paused`, `resumed`, `stopped`, `volume_changed`, or `finished`.
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HistoryResult {
    pub events: Vec<AudioHistoryEvent>,
    pub count: usize,
    pub latest_seq: u64,
}

fn history(ctx: &mut EngineCtx, params: HistoryParams) -> Result<HistoryResult> {
    let limit = params.limit.clamp(1, 256);
    let (latest_seq, matched) = match ctx.world().get_resource::<VirtualAudioState>() {
        Some(va) => {
            let since = params.since_seq.unwrap_or(0);
            let mut rows: Vec<AudioHistoryEvent> = va
                .history
                .iter()
                .filter(|ev| ev.seq > since)
                .filter(|ev| params.action.as_deref().is_none_or(|a| ev.action == a))
                .cloned()
                .collect();
            if rows.len() > limit {
                let start = rows.len() - limit;
                rows = rows.split_off(start);
            }
            (va.next_seq, rows)
        }
        None => (0, Vec::new()),
    };
    let count = matched.len();
    Ok(HistoryResult {
        events: matched,
        count,
        latest_seq,
    })
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<PlayParams, Value>("audio.play", "Play a sound file or runtime SFX on an entity")
        .description("Works in all modes including `no_render` (tracked via VirtualAudioState). Starts on a fresh entity by default; `audio.list` and `audio.history` show playback state.")
        .permission(permission::AUDIO_WRITE)
        .handler(play);

    registry
        .capability::<EntityParams, Value>("audio.stop", "Stop a sound and remove its player")
        .permission(permission::AUDIO_WRITE)
        .handler(stop);

    registry
        .capability::<EntityParams, Value>("audio.pause", "Pause a playing sound")
        .permission(permission::AUDIO_WRITE)
        .handler(pause);

    registry
        .capability::<EntityParams, Value>("audio.resume", "Resume a paused sound")
        .permission(permission::AUDIO_WRITE)
        .handler(resume);

    registry
        .capability::<SetVolumeParams, Value>(
            "audio.set_volume",
            "Set the volume of a playing sound",
        )
        .permission(permission::AUDIO_WRITE)
        .handler(set_volume);

    registry
        .capability::<(), ListResult>("audio.list", "Sounds currently playing, paused or starting")
        .danger(Danger::ReadOnly)
        .handler(list);

    registry
        .capability::<HistoryParams, HistoryResult>(
            "audio.history",
            "Inspect recent audio playback events (started/paused/resumed/stopped/finished)",
        )
        .description("Zero-GPU audio event timeline allowing blind agents and headless tests to verify SFX/BGM cues without an audio device.")
        .danger(Danger::ReadOnly)
        .example("recent audio cues", json!({ "limit": 20 }))
        .handler(history);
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
