use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use bevy::audio::{
    AddAudioSource, AudioSink, AudioSinkPlayback, Decodable, PlaybackSettings, Volume,
};
use bevy::prelude::*;
use pendulum_audio::{
    AudioRouter, DSP_SAMPLE_RATE, DecodedPcm, PcmSampleSource, ResolvedSfx, ResolvedTrack,
    SpcSampleSource, decode_audio_file, render_brr_sample_pcm, render_spc_one_shot_pcm,
};
use pendulum_schema::AudioSource;

use crate::settings_store::SettingsState;
use crate::world::{SimResource, WorldSyncSet};

const MAX_SPC_SFX_FRAMES: usize = (DSP_SAMPLE_RATE as usize) * 3;
const MAX_BRR_SFX_FRAMES: usize = (DSP_SAMPLE_RATE as usize) * 2;

/// Streamable Bevy asset wrapping a raw `.spc` snapshot buffer.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct SpcTrackAsset {
    pub bytes: Arc<[u8]>,
}

impl Decodable for SpcTrackAsset {
    type Decoder = SpcSampleSource;

    fn decoder(&self) -> Self::Decoder {
        match SpcSampleSource::from_spc_bytes(&self.bytes) {
            Ok(source) => source,
            Err(err) => {
                warn!("invalid SPC snapshot audio stream: {err}");
                SpcSampleSource::silent()
            }
        }
    }
}

/// Finite or looping Bevy asset wrapping decoded interleaved 32-bit float PCM.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct PcmAudioAsset {
    pub pcm: Arc<DecodedPcm>,
    pub looping: bool,
}

impl Decodable for PcmAudioAsset {
    type Decoder = PcmSampleSource;

    fn decoder(&self) -> Self::Decoder {
        PcmSampleSource::new(Arc::clone(&self.pcm), self.looping)
    }
}

#[derive(Component)]
struct MusicPlaybackEntity;

#[derive(Component)]
struct SfxPlaybackEntity;

#[derive(Resource, Default)]
struct AudioPlaybackState {
    rendered_pack_generation: u64,
    active_source: Option<AudioSource>,
    active_resolved: Option<ResolvedTrack>,
    music_entity: Option<Entity>,
    last_music_gain: f32,
    last_sfx_gain: f32,
    spc_music_cache: BTreeMap<ResolvedTrack, Option<Handle<SpcTrackAsset>>>,
    ext_music_cache: BTreeMap<ResolvedTrack, Option<Handle<PcmAudioAsset>>>,
    sfx_pcm_cache: BTreeMap<ResolvedSfx, Option<Handle<PcmAudioAsset>>>,
    brr_bank_cache: BTreeMap<String, Arc<[u8]>>,
}

impl AudioPlaybackState {
    fn sync_pack_and_source(
        &mut self,
        commands: &mut Commands,
        pack_generation: u64,
        source: AudioSource,
    ) {
        if self.rendered_pack_generation != pack_generation {
            self.rendered_pack_generation = pack_generation;
            self.spc_music_cache.clear();
            self.ext_music_cache.clear();
            self.sfx_pcm_cache.clear();
            self.brr_bank_cache.clear();
            self.active_resolved = None;
            if let Some(entity) = self.music_entity.take() {
                commands.entity(entity).despawn();
            }
        }
        if self.active_source != Some(source) {
            self.active_source = Some(source);
            self.sfx_pcm_cache.clear();
        }
    }
}

pub fn plugin(app: &mut App) {
    app.add_audio_source::<SpcTrackAsset>()
        .add_audio_source::<PcmAudioAsset>()
        .init_resource::<AudioPlaybackState>()
        .add_systems(
            Update,
            (sync_music_playback, drain_and_play_sfx)
                .chain()
                .after(WorldSyncSet),
        );
}

#[allow(clippy::too_many_arguments)]
fn sync_music_playback(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    mut spc_assets: ResMut<Assets<SpcTrackAsset>>,
    mut pcm_assets: ResMut<Assets<PcmAudioAsset>>,
    mut state: ResMut<AudioPlaybackState>,
    mut music_sinks: Query<&mut AudioSink, (With<MusicPlaybackEntity>, Without<SfxPlaybackEntity>)>,
) {
    state.sync_pack_and_source(
        &mut commands,
        sim_res.pack_generation,
        settings.settings.audio.source,
    );

    let gains = AudioRouter::gains(&settings.settings.audio);
    let desired = sim_res
        .sim
        .active_music()
        .and_then(|id| AudioRouter::resolve_music(&sim_res.stack, id, &settings.settings.audio));

    if desired != state.active_resolved {
        if let Some(prev) = state.music_entity.take() {
            commands.entity(prev).despawn();
        }
        state.active_resolved = desired.clone();
        state.last_music_gain = gains.music;

        if let Some(track) = desired {
            // SpcSampleSource and looping PcmSampleSource already stream indefinitely, so ONCE
            // avoids PlaybackMode::Loop's repeat_infinite().buffered() unbounded RAM growth.
            let playback = PlaybackSettings::ONCE.with_volume(Volume::Linear(gains.music));
            let spawned = match &track {
                ResolvedTrack::Spc(path) => {
                    load_or_cache_spc_music(&track, path, &mut spc_assets, &mut state).map(
                        |handle| {
                            commands
                                .spawn((MusicPlaybackEntity, AudioPlayer(handle), playback))
                                .id()
                        },
                    )
                }
                ResolvedTrack::External(path) => {
                    load_or_cache_ext_music(&track, path, &mut pcm_assets, &mut state).map(
                        |handle| {
                            commands
                                .spawn((MusicPlaybackEntity, AudioPlayer(handle), playback))
                                .id()
                        },
                    )
                }
            };
            state.music_entity = spawned;
        }
        return;
    }

    if (gains.music - state.last_music_gain).abs() > 1e-4 {
        state.last_music_gain = gains.music;
        for mut sink in &mut music_sinks {
            sink.set_volume(Volume::Linear(gains.music));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_and_play_sfx(
    mut commands: Commands,
    mut sim_res: ResMut<SimResource>,
    settings: Res<SettingsState>,
    mut pcm_assets: ResMut<Assets<PcmAudioAsset>>,
    mut state: ResMut<AudioPlaybackState>,
    mut sfx_sinks: Query<&mut AudioSink, (With<SfxPlaybackEntity>, Without<MusicPlaybackEntity>)>,
) {
    state.sync_pack_and_source(
        &mut commands,
        sim_res.pack_generation,
        settings.settings.audio.source,
    );

    let gains = AudioRouter::gains(&settings.settings.audio);
    if (gains.sfx - state.last_sfx_gain).abs() > 1e-4 {
        state.last_sfx_gain = gains.sfx;
        for mut sink in &mut sfx_sinks {
            sink.set_volume(Volume::Linear(gains.sfx));
        }
    }

    let queued = sim_res.sim.take_queued_sfx();
    for sfx_id in queued {
        let Some(resolved) =
            AudioRouter::resolve_sfx(&sim_res.stack, &sfx_id, &settings.settings.audio)
        else {
            continue;
        };
        if let Some(handle) = load_or_cache_sfx(&resolved, &mut pcm_assets, &mut state) {
            commands.spawn((
                SfxPlaybackEntity,
                AudioPlayer(handle),
                PlaybackSettings::DESPAWN.with_volume(Volume::Linear(gains.sfx)),
            ));
        }
    }
}

fn load_or_cache_spc_music(
    key: &ResolvedTrack,
    path: &Path,
    assets: &mut Assets<SpcTrackAsset>,
    state: &mut AudioPlaybackState,
) -> Option<Handle<SpcTrackAsset>> {
    if let Some(cached) = state.spc_music_cache.get(key) {
        return cached.clone();
    }
    let handle = match fs::read(path) {
        Ok(bytes) => match SpcSampleSource::from_spc_bytes(&bytes) {
            Ok(_) => Some(assets.add(SpcTrackAsset {
                bytes: bytes.into(),
            })),
            Err(err) => {
                warn!("failed to parse SPC track {}: {err}", path.display());
                None
            }
        },
        Err(err) => {
            warn!("failed to read SPC track {}: {err}", path.display());
            None
        }
    };
    state.spc_music_cache.insert(key.clone(), handle.clone());
    handle
}

fn load_or_cache_ext_music(
    key: &ResolvedTrack,
    path: &Path,
    assets: &mut Assets<PcmAudioAsset>,
    state: &mut AudioPlaybackState,
) -> Option<Handle<PcmAudioAsset>> {
    if let Some(cached) = state.ext_music_cache.get(key) {
        return cached.clone();
    }
    let handle = match decode_audio_file(path) {
        Ok(pcm) => Some(assets.add(PcmAudioAsset {
            pcm: Arc::new(pcm),
            looping: true,
        })),
        Err(err) => {
            warn!("failed to decode external track {}: {err}", path.display());
            None
        }
    };
    state.ext_music_cache.insert(key.clone(), handle.clone());
    handle
}

fn load_or_cache_sfx(
    key: &ResolvedSfx,
    assets: &mut Assets<PcmAudioAsset>,
    state: &mut AudioPlaybackState,
) -> Option<Handle<PcmAudioAsset>> {
    if let Some(cached) = state.sfx_pcm_cache.get(key) {
        return cached.clone();
    }

    let decoded = match key {
        ResolvedSfx::External(path) => match decode_audio_file(path) {
            Ok(pcm) => Some(pcm),
            Err(err) => {
                warn!("failed to decode SFX {}: {err}", path.display());
                None
            }
        },
        ResolvedSfx::Spc(path) => match fs::read(path) {
            Ok(bytes) => match render_spc_one_shot_pcm(&bytes, MAX_SPC_SFX_FRAMES) {
                Ok(pcm) => Some(pcm),
                Err(err) => {
                    warn!("failed to render SPC SFX {}: {err}", path.display());
                    None
                }
            },
            Err(err) => {
                warn!("failed to read SPC SFX {}: {err}", path.display());
                None
            }
        },
        ResolvedSfx::BrrSample {
            samples_path,
            start_offset,
            loop_offset,
            pitch,
            adsr,
        } => {
            let bank_key = samples_path.to_string_lossy().into_owned();
            let brr_bytes = if let Some(cached_bank) = state.brr_bank_cache.get(&bank_key) {
                Some(Arc::clone(cached_bank))
            } else {
                match fs::read(samples_path) {
                    Ok(raw) => {
                        let arc: Arc<[u8]> = raw.into();
                        state.brr_bank_cache.insert(bank_key, Arc::clone(&arc));
                        Some(arc)
                    }
                    Err(err) => {
                        warn!("failed to read BRR bank {}: {err}", samples_path.display());
                        None
                    }
                }
            };
            brr_bytes.map(|raw| {
                render_brr_sample_pcm(
                    &raw,
                    *start_offset,
                    *loop_offset,
                    *pitch,
                    *adsr,
                    MAX_BRR_SFX_FRAMES,
                )
            })
        }
    };

    let handle = decoded.filter(|pcm| !pcm.samples.is_empty()).map(|pcm| {
        assets.add(PcmAudioAsset {
            pcm: Arc::new(pcm),
            looping: false,
        })
    });
    state.sfx_pcm_cache.insert(key.clone(), handle.clone());
    handle
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn spc_track_asset_falls_back_to_silence_without_panicking_on_corrupt_bytes() {
        let corrupt = SpcTrackAsset {
            bytes: vec![0u8; 32].into(),
        };
        let samples: Vec<f32> = corrupt.decoder().take(16).collect();
        assert_eq!(samples, vec![0.0; 16]);
    }

    #[test]
    fn pcm_audio_asset_supports_one_shot_and_looping_decoders() {
        let pcm = Arc::new(DecodedPcm {
            channels: 1,
            sample_rate: 22_050,
            samples: vec![0.25, -0.25],
        });

        let one_shot = PcmAudioAsset {
            pcm: Arc::clone(&pcm),
            looping: false,
        };
        assert_eq!(one_shot.decoder().collect::<Vec<_>>(), vec![0.25, -0.25]);

        let looping = PcmAudioAsset { pcm, looping: true };
        assert_eq!(
            looping.decoder().take(5).collect::<Vec<_>>(),
            vec![0.25, -0.25, 0.25, -0.25, 0.25]
        );
    }

    #[test]
    fn audio_playback_state_invalidates_caches_on_pack_and_source_changes() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let mut state = AudioPlaybackState {
            rendered_pack_generation: 0,
            active_source: Some(AudioSource::AuthenticSpc),
            active_resolved: Some(ResolvedTrack::Spc(PathBuf::from("a.spc"))),
            music_entity: Some(entity),
            ..default()
        };
        state
            .spc_music_cache
            .insert(ResolvedTrack::Spc(PathBuf::from("a.spc")), None);
        state
            .sfx_pcm_cache
            .insert(ResolvedSfx::External(PathBuf::from("cursor.wav")), None);

        {
            let mut commands = world.commands();
            state.sync_pack_and_source(&mut commands, 0, AudioSource::ModOverride);
        }
        world.flush();
        assert!(state.sfx_pcm_cache.is_empty());
        assert_eq!(state.spc_music_cache.len(), 1);
        assert!(world.get_entity(entity).is_ok());

        {
            let mut commands = world.commands();
            state.sync_pack_and_source(&mut commands, 1, AudioSource::ModOverride);
        }
        world.flush();
        assert!(state.spc_music_cache.is_empty());
        assert!(state.active_resolved.is_none());
        assert!(state.music_entity.is_none());
        assert!(world.get_entity(entity).is_err());
    }
}
