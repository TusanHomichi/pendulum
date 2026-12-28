//! Logical `audio_cues/*.json` resolution, bus/gain/pitch math, N-SPC shared
//! gain routing, and bounded regular-file audio reads.

use std::io::Read as _;
use std::path::Path;

use bevy::prelude::*;
use kit_ui::AudioBus;
use pendulum_audio::{AudioRouter, ChannelGains, ResolvedSfx, ResolvedTrack, SfxResolverCache};
use pendulum_core::{
    ContentStack, DEFAULT_AUDIO_CUE_EXTENSIONS, GameDatabase, MAX_PACK_ASSET_BYTES,
};
use pendulum_schema::{AudioSettings, AudioSource};

/// Per-entity cue gain multiplier and bus preserved across volume changes.
#[derive(Component, Debug, Clone, Copy)]
pub(crate) struct CuePlaybackGain {
    pub(crate) bus: AudioBus,
    pub(crate) scale: f32,
}

/// Resolved logical cue playback metadata attached to a track or SFX asset.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedCuePlayback<T> {
    pub(crate) asset: T,
    pub(crate) bus: AudioBus,
    pub(crate) volume_scale: f32,
    pub(crate) pitch_speed: f32,
    pub(crate) looping: bool,
    pub(crate) cue_key: Option<String>,
}

pub(crate) fn pitch_cents_to_speed(pitch_cents: i16) -> f32 {
    2.0_f32
        .powf(f32::from(pitch_cents) / 1200.0)
        .clamp(0.25, 4.0)
}

pub(crate) fn channel_gain_for_bus(gains: ChannelGains, bus: AudioBus) -> f32 {
    match bus {
        AudioBus::Music => gains.music,
        AudioBus::Ambient => gains.ambient,
        AudioBus::Sfx | AudioBus::Voice | AudioBus::Ui => gains.sfx,
    }
}

pub(crate) fn effective_cue_gain(gains: ChannelGains, bus: AudioBus, scale: f32) -> f32 {
    (channel_gain_for_bus(gains, bus) * scale).clamp(0.0, 2.0)
}

pub(crate) fn is_ambient_sfx_id(sfx_id: &str) -> bool {
    sfx_id.starts_with("ambient.")
}

/// Reads an audio file strictly bounded by [`MAX_PACK_ASSET_BYTES`] using
/// `ContentStack::read_bounded_regular_file` when a mounted stack is available
/// (single-FD `open_regular_under_root` + metadata length cap), or
/// `kit_io::open_regular_nonblocking` + `Read::take` for standalone paths.
pub(crate) fn read_bounded_audio_bytes(
    stack: Option<&ContentStack>,
    path: &Path,
) -> Result<Vec<u8>, std::io::Error> {
    if let Some(stack) = stack {
        return stack.read_bounded_regular_file(path, MAX_PACK_ASSET_BYTES);
    }
    let file = kit_io::open_regular_nonblocking(path)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let meta = file.metadata()?;
    if meta.len() > MAX_PACK_ASSET_BYTES as u64 {
        return Err(std::io::Error::other(format!(
            "audio file '{}' is {} bytes, exceeding maximum of {MAX_PACK_ASSET_BYTES} bytes",
            path.display(),
            meta.len()
        )));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_PACK_ASSET_BYTES));
    file.take(MAX_PACK_ASSET_BYTES as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_PACK_ASSET_BYTES {
        return Err(std::io::Error::other(format!(
            "audio file '{}' is {} bytes, exceeding maximum of {MAX_PACK_ASSET_BYTES} bytes",
            path.display(),
            buf.len()
        )));
    }
    Ok(buf)
}

fn resolve_cue_entry_for_track(
    stack: &ContentStack,
    db: &GameDatabase,
    keys: &[String],
    exts: &[&str],
) -> Option<ResolvedCuePlayback<ResolvedTrack>> {
    for key in keys {
        if let Some(resolved) =
            db.presentation
                .resolve_audio_cue_with_extensions(key, stack.content(), exts)
            && let Some(path) = stack.resolve_file(resolved.asset_path.as_str())
        {
            let asset = if resolved.asset_path.as_str().ends_with(".spc") {
                ResolvedTrack::Spc(path)
            } else {
                ResolvedTrack::External(path)
            };
            return Some(ResolvedCuePlayback {
                asset,
                bus: resolved.bus,
                volume_scale: f32::from(resolved.volume_pct) / 100.0,
                pitch_speed: pitch_cents_to_speed(resolved.pitch_cents),
                looping: resolved.looping,
                cue_key: Some(resolved.cue_id),
            });
        }
    }
    None
}

fn resolve_cue_entry_for_sfx(
    stack: &ContentStack,
    db: &GameDatabase,
    keys: &[String],
    exts: &[&str],
) -> Option<ResolvedCuePlayback<ResolvedSfx>> {
    for key in keys {
        if let Some(resolved) =
            db.presentation
                .resolve_audio_cue_with_extensions(key, stack.content(), exts)
            && let Some(path) = stack.resolve_file(resolved.asset_path.as_str())
        {
            let asset = if resolved.asset_path.as_str().ends_with(".spc") {
                ResolvedSfx::Spc(path)
            } else {
                ResolvedSfx::External(path)
            };
            return Some(ResolvedCuePlayback {
                asset,
                bus: resolved.bus,
                volume_scale: f32::from(resolved.volume_pct) / 100.0,
                pitch_speed: pitch_cents_to_speed(resolved.pitch_cents),
                looping: resolved.looping,
                cue_key: Some(resolved.cue_id),
            });
        }
    }
    None
}

/// Resolves a music track ID through pack `audio_cues/*.json` respecting
/// `audio.source` (`AudioSource::AuthenticSpc` keeps authentic SPC ahead of
/// external `.ogg`/`.wav` cue overrides; `AudioSource::ModOverride` prefers
/// logical cues first).
pub(crate) fn resolve_music_with_cues(
    stack: &ContentStack,
    db: &GameDatabase,
    track_id: &str,
    audio: &AudioSettings,
) -> Option<ResolvedCuePlayback<ResolvedTrack>> {
    let keys = [track_id.to_owned(), format!("bgm.{track_id}")];
    let wrap_router = |track: ResolvedTrack| ResolvedCuePlayback {
        asset: track,
        bus: AudioBus::Music,
        volume_scale: 1.0,
        pitch_speed: 1.0,
        looping: true,
        cue_key: None,
    };
    match audio.source {
        AudioSource::ModOverride => {
            resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                .or_else(|| AudioRouter::resolve_music(stack, track_id, audio).map(wrap_router))
        }
        AudioSource::AuthenticSpc => {
            if let Some(spc_cue) = resolve_cue_entry_for_track(stack, db, &keys, &["spc"]) {
                return Some(spc_cue);
            }
            if let Some(router_track) = AudioRouter::resolve_music(stack, track_id, audio) {
                if matches!(router_track, ResolvedTrack::Spc(_)) {
                    return Some(wrap_router(router_track));
                }
                return resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                    .or_else(|| Some(wrap_router(router_track)));
            }
            resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
        }
    }
}

/// Resolves an ambient track ID through pack `audio_cues/*.json` (`<id>` or
/// `ambient.<id>`) respecting `audio.source`.
pub(crate) fn resolve_ambient_with_cues(
    stack: &ContentStack,
    db: &GameDatabase,
    track_id: &str,
    audio: &AudioSettings,
) -> Option<ResolvedCuePlayback<ResolvedTrack>> {
    let keys = [track_id.to_owned(), format!("ambient.{track_id}")];
    let wrap_router = |track: ResolvedTrack| ResolvedCuePlayback {
        asset: track,
        bus: AudioBus::Ambient,
        volume_scale: 1.0,
        pitch_speed: 1.0,
        looping: true,
        cue_key: None,
    };
    match audio.source {
        AudioSource::ModOverride => {
            resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                .or_else(|| AudioRouter::resolve_ambient(stack, track_id, audio).map(wrap_router))
        }
        AudioSource::AuthenticSpc => {
            if let Some(spc_cue) = resolve_cue_entry_for_track(stack, db, &keys, &["spc"]) {
                return Some(spc_cue);
            }
            if let Some(router_track) = AudioRouter::resolve_ambient(stack, track_id, audio) {
                if matches!(router_track, ResolvedTrack::Spc(_)) {
                    return Some(wrap_router(router_track));
                }
                return resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                    .or_else(|| Some(wrap_router(router_track)));
            }
            resolve_cue_entry_for_track(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
        }
    }
}

/// Resolves an SFX ID through pack `audio_cues/*.json` (`<id>` or `sfx.<id>`)
/// respecting `audio.source`.
pub(crate) fn resolve_sfx_with_cues(
    stack: &ContentStack,
    db: &GameDatabase,
    sfx_id: &str,
    audio: &AudioSettings,
    cache: &mut SfxResolverCache,
) -> Option<ResolvedCuePlayback<ResolvedSfx>> {
    let keys = [sfx_id.to_owned(), format!("sfx.{sfx_id}")];
    let default_bus = if is_ambient_sfx_id(sfx_id) {
        AudioBus::Ambient
    } else {
        AudioBus::Sfx
    };
    let wrap_router = |sfx: ResolvedSfx| ResolvedCuePlayback {
        asset: sfx,
        bus: default_bus,
        volume_scale: 1.0,
        pitch_speed: 1.0,
        looping: false,
        cue_key: None,
    };
    match audio.source {
        AudioSource::ModOverride => {
            resolve_cue_entry_for_sfx(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                .or_else(|| cache.resolve(stack, sfx_id, audio).map(wrap_router))
        }
        AudioSource::AuthenticSpc => {
            if let Some(spc_cue) = resolve_cue_entry_for_sfx(stack, db, &keys, &["spc"]) {
                return Some(spc_cue);
            }
            if let Some(router_sfx) = cache.resolve(stack, sfx_id, audio) {
                if !matches!(router_sfx, ResolvedSfx::External(_)) {
                    return Some(wrap_router(router_sfx));
                }
                return resolve_cue_entry_for_sfx(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
                    .or_else(|| Some(wrap_router(router_sfx)));
            }
            resolve_cue_entry_for_sfx(stack, db, &keys, DEFAULT_AUDIO_CUE_EXTENSIONS)
        }
    }
}

/// Computes `(sink_gain, hw_vol)` when an N-SPC bank SFX can share the live APU without
/// distorting either channel's requested gain.
///
/// Returns `None` when music is actively playing at a lower gain than `target_gain` (or muted),
/// signaling the caller to route the SFX through the dedicated `PcmAudioAsset` sink so SFX
/// plays at its full requested `target_gain` while music stays at `music_gain`.
pub(crate) fn live_nspc_sfx_routing(
    live_playing_music: bool,
    music_gain: f32,
    target_gain: f32,
) -> Option<(f32, u8)> {
    if target_gain <= 0.0 {
        return None;
    }
    if !live_playing_music {
        return Some((target_gain, 0x7F));
    }
    if music_gain <= 1e-4 || target_gain > music_gain + 1e-4 {
        return None;
    }
    let hw_vol = ((target_gain / music_gain).clamp(0.0, 1.0) * 127.0).round() as u8;
    Some((music_gain, hw_vol))
}
