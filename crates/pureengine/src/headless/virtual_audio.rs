//! Headless virtual audio tracker for `Mode::NoRender` and GPU-less CI audio assertions (ADR-0013).
//!
//! Tracks active playback entities, advances deterministic playback time by `fixed_dt` in Phase 4,
//! emits `audio_started` / `audio_finished` events into `EventQueue`, and records a bounded history
//! ring so vision-less / headless tests can assert SFX and BGM lifecycle without an audio device.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};

use bevy::ecs::{entity::Entity, resource::Resource};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{ctx::EngineCtx, entity_id};

const MAX_HISTORY: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct VirtualTrack {
    pub entity: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub looping: bool,
    pub paused: bool,
    pub volume: f64,
    pub speed: f64,
    pub duration_secs: f64,
    pub elapsed_secs: f64,
    pub started_step: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AudioHistoryEvent {
    pub seq: u64,
    /// `started`, `paused`, `resumed`, `stopped`, `volume_changed`, or `finished`.
    pub action: String,
    pub entity: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub sim_step: u64,
    pub frame: u64,
    pub volume: f64,
}

#[derive(Resource, Default, Debug)]
pub struct VirtualAudioState {
    pub active: BTreeMap<Entity, VirtualTrack>,
    pub history: VecDeque<AudioHistoryEvent>,
    pub next_seq: u64,
}

impl VirtualAudioState {
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        action: &str,
        entity: Entity,
        path: &str,
        name: Option<String>,
        sim_step: u64,
        frame: u64,
        volume: f64,
    ) {
        self.next_seq += 1;
        if self.history.len() >= MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(AudioHistoryEvent {
            seq: self.next_seq,
            action: action.to_string(),
            entity: entity_id::encode(entity),
            path: path.to_string(),
            name,
            sim_step,
            frame,
            volume,
        });
    }

    pub fn since(&self, seq_exclusive: u64) -> Vec<AudioHistoryEvent> {
        self.history
            .iter()
            .filter(|ev| ev.seq > seq_exclusive)
            .cloned()
            .collect()
    }
}

/// Parsed RIFF/WAVE PCM header metadata.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
pub struct WavMetadata {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub byte_rate: u32,
    pub data_bytes: u32,
    pub duration_secs: f64,
}

/// Parse PCM WAV metadata from raw bytes (`RIFF..WAVE` header).
pub fn parse_wav_metadata(bytes: &[u8]) -> Option<WavMetadata> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut byte_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_bytes = None;
    let mut off = 12usize;
    while off + 8 <= bytes.len() {
        let id = &bytes[off..off + 4];
        let len = u32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        let body_start = off + 8;
        let body_end = body_start.saturating_add(len as usize);
        if id == b"fmt " && len >= 16 && body_start + 16 <= bytes.len() {
            channels = u16::from_le_bytes([bytes[body_start + 2], bytes[body_start + 3]]);
            sample_rate = u32::from_le_bytes([
                bytes[body_start + 4],
                bytes[body_start + 5],
                bytes[body_start + 6],
                bytes[body_start + 7],
            ]);
            byte_rate = u32::from_le_bytes([
                bytes[body_start + 8],
                bytes[body_start + 9],
                bytes[body_start + 10],
                bytes[body_start + 11],
            ]);
            bits_per_sample = u16::from_le_bytes([bytes[body_start + 14], bytes[body_start + 15]]);
        } else if id == b"data" {
            data_bytes = Some(len);
        }
        if len == 0 {
            break;
        }
        let padded = body_end.saturating_add((len as usize) & 1);
        if padded <= off {
            break;
        }
        off = padded;
    }
    if sample_rate == 0 || byte_rate == 0 {
        return None;
    }
    let data_len = data_bytes.unwrap_or(0);
    let duration_secs =
        ((data_len as f64 / byte_rate as f64).max(0.01) * 10_000.0).round() / 10_000.0;
    Some(WavMetadata {
        channels,
        sample_rate,
        bits_per_sample,
        byte_rate,
        data_bytes: data_len,
        duration_secs,
    })
}

/// Parse PCM WAV duration from raw bytes (`RIFF..WAVE` header); falls back to `0.25s`.
pub fn wav_duration_secs(bytes: &[u8]) -> f64 {
    parse_wav_metadata(bytes)
        .map(|m| m.duration_secs)
        .unwrap_or(0.25)
}

/// Phase-4 deterministic tick for virtual audio tracks in headless/`no_render` sessions.
pub(crate) fn tick_virtual_audio(ctx: &mut EngineCtx, dt: f64) {
    if !dt.is_finite() || dt <= 0.0 {
        return;
    }
    let (sim_step, frame, virtual_mode) = {
        let s = ctx.session();
        (s.sim_step, s.frame, !s.mode.renders())
    };
    let mut finished: Vec<(Entity, VirtualTrack)> = Vec::new();
    {
        let Some(mut va) = ctx.world().get_resource_mut::<VirtualAudioState>() else {
            return;
        };
        let mut stale = Vec::new();
        for (&ent, track) in va.active.iter_mut() {
            if track.paused {
                continue;
            }
            track.elapsed_secs += dt * track.speed.max(0.1);
            if track.duration_secs > 0.0 && track.elapsed_secs >= track.duration_secs {
                if track.looping {
                    track.elapsed_secs %= track.duration_secs;
                } else {
                    stale.push(ent);
                }
            }
        }
        for ent in stale {
            if let Some(track) = va.active.remove(&ent) {
                va.record(
                    "finished",
                    ent,
                    &track.path,
                    track.name.clone(),
                    sim_step,
                    frame,
                    track.volume,
                );
                finished.push((ent, track));
            }
        }
    }
    for (ent, track) in finished {
        if virtual_mode && let Ok(mut entity_mut) = ctx.world().get_entity_mut(ent) {
            entity_mut.remove::<bevy::audio::AudioPlayer<bevy::audio::AudioSource>>();
        }
        crate::events::emit_custom(
            ctx,
            "audio_finished".to_string(),
            json!({
                "entity": entity_id::encode(ent),
                "path": track.path,
                "name": track.name,
            }),
        );
    }
}
