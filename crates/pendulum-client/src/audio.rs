use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;

use bevy::audio::{
    AddAudioSource, AudioSink, AudioSinkPlayback, Decodable, PlaybackSettings, Volume,
};
use bevy::prelude::*;
pub use kit_bevy_shell::audio::{
    ExternalMusicAsset, KitAudioAssetsPlugin, PcmAudioAsset, SingleUseStreamAsset,
};
use kit_ui::AudioBus;
use pendulum_audio::{
    AudioRouter, ChannelGains, DSP_SAMPLE_RATE, ExternalMusicSource, LiveNspcHandle, LiveSendError,
    ResolvedSfx, ResolvedTrack, SfxResolverCache, StereoStream, decode_audio_file,
    live_nspc_stream, render_brr_sample_pcm, render_spc_one_shot_pcm, render_spc_sfx_bank_pcm,
    silent_spc_stream, spc_stream, supports_shared_nspc_sfx,
};
use pendulum_core::DEFAULT_AUDIO_CUE_EXTENSIONS;
use pendulum_schema::{AudioSettings, AudioSource};

use crate::settings_store::SettingsState;
use crate::world::{SimResource, WorldSyncSet};

const MAX_SPC_SFX_FRAMES: usize = (DSP_SAMPLE_RATE as usize) * 3;
const MAX_BRR_SFX_FRAMES: usize = (DSP_SAMPLE_RATE as usize) * 2;
const RETAIL_SFX_BANK_ARAM: u16 = 0x2F00;
const RETAIL_SFX_BANK_MAX_LEN: usize = 0x1800;
const MAX_LOOPING_SFX_ENTITIES: usize = 8;

/// Per-entity cue gain multiplier and bus preserved across volume changes.
#[derive(Component, Debug, Clone, Copy)]
struct CuePlaybackGain {
    bus: AudioBus,
    scale: f32,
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

fn pitch_cents_to_speed(pitch_cents: i16) -> f32 {
    2.0_f32
        .powf(f32::from(pitch_cents) / 1200.0)
        .clamp(0.25, 4.0)
}

fn channel_gain_for_bus(gains: ChannelGains, bus: AudioBus) -> f32 {
    match bus {
        AudioBus::Music => gains.music,
        AudioBus::Ambient => gains.ambient,
        AudioBus::Sfx | AudioBus::Voice | AudioBus::Ui => gains.sfx,
    }
}

fn effective_cue_gain(gains: ChannelGains, bus: AudioBus, scale: f32) -> f32 {
    (channel_gain_for_bus(gains, bus) * scale).clamp(0.0, 2.0)
}

/// Streamable Bevy asset wrapping a raw `.spc` snapshot buffer.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct SpcTrackAsset {
    pub bytes: Arc<[u8]>,
}

impl Decodable for SpcTrackAsset {
    type Decoder = StereoStream;

    fn decoder(&self) -> Self::Decoder {
        match spc_stream(&self.bytes) {
            Ok(source) => source,
            Err(err) => {
                warn!("invalid SPC snapshot audio stream: {err}");
                silent_spc_stream()
            }
        }
    }
}

#[derive(Component)]
struct MusicPlaybackEntity;

#[derive(Component)]
struct LiveNspcPlaybackEntity;

#[derive(Component)]
struct AmbientPlaybackEntity;

#[derive(Component)]
struct SfxPlaybackEntity;

#[derive(Component)]
struct AmbientSfxPlaybackEntity;

#[derive(Clone, Copy)]
enum LoopingChannel {
    Music,
    Ambient,
}

enum PendingLiveMusic {
    Load {
        spc_bytes: Arc<[u8]>,
        driver_spc: Option<Arc<[u8]>>,
    },
    Stop,
}

#[derive(Resource, Default)]
struct AudioPlaybackState {
    rendered_pack_generation: u64,
    active_source: Option<AudioSource>,
    active_map_id: String,
    active_resolved: Option<ResolvedTrack>,
    active_music_cue: Option<(AudioBus, f32, f32)>,
    active_ambient: Option<ResolvedTrack>,
    active_ambient_cue: Option<(AudioBus, f32, f32)>,
    music_entity: Option<Entity>,
    live_nspc_entity: Option<Entity>,
    live_nspc_handle: Option<LiveNspcHandle>,
    pending_live_music: Option<PendingLiveMusic>,
    live_nspc_playing_music: bool,
    ambient_entity: Option<Entity>,
    looping_sfx_entities: BTreeMap<String, Entity>,
    last_music_gain: f32,
    last_ambient_gain: f32,
    last_sfx_gain: f32,
    sfx_pcm_cache: BTreeMap<ResolvedSfx, Option<Handle<PcmAudioAsset>>>,
    sfx_resolver_cache: SfxResolverCache,
    brr_bank_cache: BTreeMap<String, Arc<[u8]>>,
}

impl AudioPlaybackState {
    fn clear_looping_sfx(&mut self, commands: &mut Commands) {
        for (_, entity) in std::mem::take(&mut self.looping_sfx_entities) {
            commands.entity(entity).despawn();
        }
    }

    fn sync_pack_and_source(
        &mut self,
        commands: &mut Commands,
        pack_generation: u64,
        source: AudioSource,
    ) {
        if self.rendered_pack_generation != pack_generation {
            self.rendered_pack_generation = pack_generation;
            self.sfx_pcm_cache.clear();
            self.sfx_resolver_cache.clear();
            self.brr_bank_cache.clear();
            self.active_resolved = None;
            self.active_music_cue = None;
            self.active_ambient = None;
            self.active_ambient_cue = None;
            self.live_nspc_playing_music = false;
            self.pending_live_music = None;
            self.clear_looping_sfx(commands);
            if let Some(handle) = self.live_nspc_handle.take() {
                handle.shutdown();
            }
            if let Some(entity) = self.live_nspc_entity.take() {
                commands.entity(entity).despawn();
            }
            if let Some(entity) = self.music_entity.take() {
                commands.entity(entity).despawn();
            }
            if let Some(entity) = self.ambient_entity.take() {
                commands.entity(entity).despawn();
            }
        }
        if self.active_source != Some(source) {
            self.active_source = Some(source);
            self.sfx_pcm_cache.clear();
            self.clear_looping_sfx(commands);
        }
    }

    fn ensure_live_nspc(
        &mut self,
        commands: &mut Commands,
        live_assets: &mut Assets<SingleUseStreamAsset>,
        initial_gain: f32,
    ) -> LiveNspcHandle {
        if let Some(handle) = &self.live_nspc_handle {
            return handle.clone();
        }
        let rate = NonZeroU32::new(DSP_SAMPLE_RATE).expect("non-zero DSP sample rate");
        let (handle, stream) = live_nspc_stream();
        let asset_handle = live_assets.add(SingleUseStreamAsset::new(stream, rate));
        let entity = commands
            .spawn((
                LiveNspcPlaybackEntity,
                AudioPlayer(asset_handle),
                PlaybackSettings::ONCE.with_volume(Volume::Linear(initial_gain)),
            ))
            .id();
        self.live_nspc_entity = Some(entity);
        self.live_nspc_handle = Some(handle.clone());
        handle
    }

    fn flush_live_outbox(&mut self) {
        let Some(handle) = self.live_nspc_handle.clone() else {
            self.pending_live_music = None;
            return;
        };
        let Some(pending) = self.pending_live_music.take() else {
            return;
        };
        let res = match pending {
            PendingLiveMusic::Load {
                spc_bytes,
                driver_spc,
            } => handle
                .load_music(spc_bytes, driver_spc)
                .map_err(|err| match err {
                    LiveSendError::Full(pendulum_audio::LiveNspcCommand::LoadMusic {
                        spc_bytes,
                        driver_spc,
                    }) => Some(PendingLiveMusic::Load {
                        spc_bytes,
                        driver_spc,
                    }),
                    _ => None,
                }),
            PendingLiveMusic::Stop => handle.stop_music().map_err(|err| match err {
                LiveSendError::Full(_) => Some(PendingLiveMusic::Stop),
                LiveSendError::Disconnected(_) => None,
            }),
        };
        if let Err(Some(retry)) = res {
            self.pending_live_music = Some(retry);
        }
    }

    fn set_live_music(&mut self, next: PendingLiveMusic) {
        self.pending_live_music = Some(next);
        self.flush_live_outbox();
    }
}

pub fn plugin(app: &mut App) {
    app.add_plugins(KitAudioAssetsPlugin)
        .add_audio_source::<SpcTrackAsset>()
        .init_resource::<AudioPlaybackState>()
        .add_systems(
            Update,
            (
                sync_music_playback,
                sync_ambient_playback,
                drain_and_play_sfx,
            )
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
    mut live_assets: ResMut<Assets<SingleUseStreamAsset>>,
    mut ext_music_assets: ResMut<Assets<ExternalMusicAsset>>,
    mut state: ResMut<AudioPlaybackState>,
    mut music_sinks: Query<(&mut AudioSink, Option<&CuePlaybackGain>), With<MusicPlaybackEntity>>,
    mut live_sinks: Query<
        &mut AudioSink,
        (With<LiveNspcPlaybackEntity>, Without<MusicPlaybackEntity>),
    >,
) {
    state.sync_pack_and_source(
        &mut commands,
        sim_res.pack_generation,
        settings.settings.audio.source,
    );
    state.flush_live_outbox();

    let gains = AudioRouter::gains(&settings.settings.audio);
    let desired_cue = sim_res.sim.active_music().and_then(|id| {
        resolve_music_with_cues(
            &sim_res.stack,
            sim_res.sim.db(),
            id,
            &settings.settings.audio,
        )
    });
    let (desired, cue_bus, cue_scale, pitch_speed) = match desired_cue {
        Some(cue) => (Some(cue.asset), cue.bus, cue.volume_scale, cue.pitch_speed),
        None => (None, AudioBus::Music, 1.0, 1.0),
    };
    let effective_music_gain = effective_cue_gain(gains, cue_bus, cue_scale);
    let cue_meta = desired.as_ref().map(|_| (cue_bus, cue_scale, pitch_speed));

    if desired != state.active_resolved || cue_meta != state.active_music_cue {
        let shared_driver = sim_res
            .stack
            .resolve_file("audio/sfx/sfx_driver.spc")
            .and_then(|p| read_cached_audio_blob(&p, &mut state.brr_bank_cache));

        if let (Some(ResolvedTrack::Spc(path)), Some(driver)) = (&desired, shared_driver)
            && effective_music_gain > 0.0
            && (pitch_speed - 1.0).abs() < 1e-4
            && let Ok(song_bytes) = fs::read(path)
            && supports_shared_nspc_sfx(
                &song_bytes,
                &driver,
                RETAIL_SFX_BANK_ARAM,
                RETAIL_SFX_BANK_MAX_LEN,
            )
        {
            if let Some(prev) = state.music_entity.take() {
                commands.entity(prev).despawn();
            }
            let _ = state.ensure_live_nspc(&mut commands, &mut live_assets, effective_music_gain);
            state.set_live_music(PendingLiveMusic::Load {
                spc_bytes: song_bytes.into(),
                driver_spc: Some(driver),
            });
            state.live_nspc_playing_music = true;
            state.active_resolved = desired;
            state.active_music_cue = cue_meta;
            state.last_music_gain = effective_music_gain;
            for mut sink in &mut live_sinks {
                sink.set_volume(Volume::Linear(effective_music_gain));
            }
            return;
        }

        if state.live_nspc_playing_music {
            state.set_live_music(PendingLiveMusic::Stop);
            state.live_nspc_playing_music = false;
        }
        state.active_music_cue = cue_meta;
        switch_music_track_with_cue(
            &mut commands,
            desired,
            effective_music_gain,
            CuePlaybackGain {
                bus: cue_bus,
                scale: cue_scale,
            },
            pitch_speed,
            &mut spc_assets,
            &mut ext_music_assets,
            &mut state,
        );
        return;
    }

    if (effective_music_gain - state.last_music_gain).abs() > 1e-4 {
        state.last_music_gain = effective_music_gain;
        for (mut sink, cg) in &mut music_sinks {
            let vol = cg.map_or(effective_music_gain, |c| {
                effective_cue_gain(gains, c.bus, c.scale)
            });
            sink.set_volume(Volume::Linear(vol));
        }
        if state.live_nspc_playing_music {
            if effective_music_gain <= 0.0 {
                state.set_live_music(PendingLiveMusic::Stop);
                state.live_nspc_playing_music = false;
                state.active_resolved = None;
                state.active_music_cue = None;
            } else {
                for mut sink in &mut live_sinks {
                    sink.set_volume(Volume::Linear(effective_music_gain));
                }
            }
        }
    }
}

fn is_ambient_sfx_id(sfx_id: &str) -> bool {
    sfx_id.starts_with("ambient.")
}

fn resolve_active_ambient(
    sim_res: &SimResource,
    audio: &AudioSettings,
) -> Option<ResolvedCuePlayback<ResolvedTrack>> {
    let map_id = &sim_res.sim.current_map().id;
    if let Some(track) = resolve_ambient_with_cues(&sim_res.stack, sim_res.sim.db(), map_id, audio)
    {
        return Some(track);
    }
    if sim_res
        .sim
        .wind_hazard()
        .is_some_and(|wind| !wind.suppressed_by_flag)
        && let Some(track) =
            resolve_ambient_with_cues(&sim_res.stack, sim_res.sim.db(), "wind", audio)
    {
        return Some(track);
    }
    sim_res.sim.current_era().and_then(|era_id| {
        resolve_ambient_with_cues(&sim_res.stack, sim_res.sim.db(), era_id, audio)
    })
}

type AmbientSinkQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut AudioSink, Option<&'static CuePlaybackGain>),
    Or<(With<AmbientPlaybackEntity>, With<AmbientSfxPlaybackEntity>)>,
>;

#[allow(clippy::too_many_arguments)]
fn sync_ambient_playback(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    mut spc_assets: ResMut<Assets<SpcTrackAsset>>,
    mut ext_music_assets: ResMut<Assets<ExternalMusicAsset>>,
    mut state: ResMut<AudioPlaybackState>,
    mut ambient_sinks: AmbientSinkQuery,
) {
    state.sync_pack_and_source(
        &mut commands,
        sim_res.pack_generation,
        settings.settings.audio.source,
    );

    let gains = AudioRouter::gains(&settings.settings.audio);
    let desired_cue = resolve_active_ambient(&sim_res, &settings.settings.audio);
    let (desired, cue_bus, cue_scale, pitch_speed) = match desired_cue {
        Some(cue) => (Some(cue.asset), cue.bus, cue.volume_scale, cue.pitch_speed),
        None => (None, AudioBus::Ambient, 1.0, 1.0),
    };
    let effective_ambient_gain = effective_cue_gain(gains, cue_bus, cue_scale);
    let cue_meta = desired.as_ref().map(|_| (cue_bus, cue_scale, pitch_speed));

    if desired != state.active_ambient || cue_meta != state.active_ambient_cue {
        let state = &mut *state;
        state.active_ambient_cue = cue_meta;
        replace_looping_track(
            &mut commands,
            &mut state.ambient_entity,
            &mut state.active_ambient,
            &mut state.last_ambient_gain,
            desired,
            effective_ambient_gain,
            CuePlaybackGain {
                bus: cue_bus,
                scale: cue_scale,
            },
            pitch_speed,
            LoopingChannel::Ambient,
            &mut spc_assets,
            &mut ext_music_assets,
        );
    }

    if (effective_ambient_gain - state.last_ambient_gain).abs() > 1e-4 {
        state.last_ambient_gain = effective_ambient_gain;
        for (mut sink, cg) in &mut ambient_sinks {
            let vol = cg.map_or(effective_ambient_gain, |c| {
                effective_cue_gain(gains, c.bus, c.scale)
            });
            sink.set_volume(Volume::Linear(vol));
        }
    }
}

#[cfg(test)]
fn switch_music_track(
    commands: &mut Commands,
    desired: Option<ResolvedTrack>,
    music_gain: f32,
    spc_assets: &mut Assets<SpcTrackAsset>,
    ext_music_assets: &mut Assets<ExternalMusicAsset>,
    state: &mut AudioPlaybackState,
) {
    switch_music_track_with_cue(
        commands,
        desired,
        music_gain,
        CuePlaybackGain {
            bus: AudioBus::Music,
            scale: 1.0,
        },
        1.0,
        spc_assets,
        ext_music_assets,
        state,
    );
}

#[cfg(test)]
fn switch_ambient_track(
    commands: &mut Commands,
    desired: Option<ResolvedTrack>,
    ambient_gain: f32,
    spc_assets: &mut Assets<SpcTrackAsset>,
    ext_music_assets: &mut Assets<ExternalMusicAsset>,
    state: &mut AudioPlaybackState,
) {
    replace_looping_track(
        commands,
        &mut state.ambient_entity,
        &mut state.active_ambient,
        &mut state.last_ambient_gain,
        desired,
        ambient_gain,
        CuePlaybackGain {
            bus: AudioBus::Ambient,
            scale: 1.0,
        },
        1.0,
        LoopingChannel::Ambient,
        spc_assets,
        ext_music_assets,
    );
}

#[allow(clippy::too_many_arguments)]
fn switch_music_track_with_cue(
    commands: &mut Commands,
    desired: Option<ResolvedTrack>,
    music_gain: f32,
    cue_gain: CuePlaybackGain,
    pitch_speed: f32,
    spc_assets: &mut Assets<SpcTrackAsset>,
    ext_music_assets: &mut Assets<ExternalMusicAsset>,
    state: &mut AudioPlaybackState,
) {
    replace_looping_track(
        commands,
        &mut state.music_entity,
        &mut state.active_resolved,
        &mut state.last_music_gain,
        desired,
        music_gain,
        cue_gain,
        pitch_speed,
        LoopingChannel::Music,
        spc_assets,
        ext_music_assets,
    );
}

#[allow(clippy::too_many_arguments)]
fn replace_looping_track(
    commands: &mut Commands,
    slot_entity: &mut Option<Entity>,
    slot_resolved: &mut Option<ResolvedTrack>,
    slot_gain: &mut f32,
    desired: Option<ResolvedTrack>,
    gain: f32,
    cue_gain: CuePlaybackGain,
    pitch_speed: f32,
    channel: LoopingChannel,
    spc_assets: &mut Assets<SpcTrackAsset>,
    ext_music_assets: &mut Assets<ExternalMusicAsset>,
) {
    if let Some(prev) = slot_entity.take() {
        commands.entity(prev).despawn();
    }
    *slot_resolved = desired.clone();
    *slot_gain = gain;

    if let Some(track) = desired {
        let playback = PlaybackSettings::ONCE
            .with_volume(Volume::Linear(gain))
            .with_speed(pitch_speed);
        let spawned = match &track {
            ResolvedTrack::Spc(path) => {
                load_spc_music(path, spc_assets).map(|handle| match channel {
                    LoopingChannel::Music => commands
                        .spawn((MusicPlaybackEntity, cue_gain, AudioPlayer(handle), playback))
                        .id(),
                    LoopingChannel::Ambient => commands
                        .spawn((
                            AmbientPlaybackEntity,
                            cue_gain,
                            AudioPlayer(handle),
                            playback,
                        ))
                        .id(),
                })
            }
            ResolvedTrack::External(path) => {
                load_ext_music(path, ext_music_assets).map(|handle| match channel {
                    LoopingChannel::Music => commands
                        .spawn((MusicPlaybackEntity, cue_gain, AudioPlayer(handle), playback))
                        .id(),
                    LoopingChannel::Ambient => commands
                        .spawn((
                            AmbientPlaybackEntity,
                            cue_gain,
                            AudioPlayer(handle),
                            playback,
                        ))
                        .id(),
                })
            }
        };
        *slot_entity = spawned;
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_and_play_sfx(
    mut commands: Commands,
    mut sim_res: ResMut<SimResource>,
    settings: Res<SettingsState>,
    mut pcm_assets: ResMut<Assets<PcmAudioAsset>>,
    mut live_assets: ResMut<Assets<SingleUseStreamAsset>>,
    mut state: ResMut<AudioPlaybackState>,
    mut sfx_sinks: Query<(&mut AudioSink, Option<&CuePlaybackGain>), With<SfxPlaybackEntity>>,
    mut live_sinks: Query<
        &mut AudioSink,
        (With<LiveNspcPlaybackEntity>, Without<SfxPlaybackEntity>),
    >,
) {
    state.sync_pack_and_source(
        &mut commands,
        sim_res.pack_generation,
        settings.settings.audio.source,
    );
    state.flush_live_outbox();

    let current_map_id = sim_res.sim.current_map().id.clone();
    if state.active_map_id != current_map_id {
        state.active_map_id = current_map_id;
        state.clear_looping_sfx(&mut commands);
    }

    let gains = AudioRouter::gains(&settings.settings.audio);
    if (gains.sfx - state.last_sfx_gain).abs() > 1e-4 {
        state.last_sfx_gain = gains.sfx;
        for (mut sink, cg) in &mut sfx_sinks {
            let vol = cg.map_or(gains.sfx, |c| effective_cue_gain(gains, c.bus, c.scale));
            sink.set_volume(Volume::Linear(vol));
        }
        if !state.live_nspc_playing_music {
            for mut sink in &mut live_sinks {
                sink.set_volume(Volume::Linear(gains.sfx));
            }
        }
    }

    let queued = sim_res.sim.take_queued_sfx();
    for sfx_id in queued {
        let Some(cue) = resolve_sfx_with_cues(
            &sim_res.stack,
            sim_res.sim.db(),
            &sfx_id,
            &settings.settings.audio,
            &mut state.sfx_resolver_cache,
        ) else {
            continue;
        };
        let target_gain = effective_cue_gain(gains, cue.bus, cue.volume_scale);

        if let ResolvedSfx::SpcBank {
            driver_path,
            bank_path,
            bank_aram_addr,
            sfx_id: resolved_id,
        } = &cue.asset
        {
            if target_gain <= 0.0 {
                continue;
            }
            let can_use_live = state
                .live_nspc_handle
                .as_ref()
                .is_none_or(LiveNspcHandle::accepts_shared_bank_sfx);
            // Use `state.last_music_gain` (effective music gain including any
            // per-cue volume multiplier) so shared N-SPC hardware volume stays
            // consistent with the active live N-SPC sink gain.
            if can_use_live
                && (cue.pitch_speed - 1.0).abs() < 1e-4
                && !cue.looping
                && let Some((sink_gain, hw_vol)) = live_nspc_sfx_routing(
                    state.live_nspc_playing_music,
                    state.last_music_gain,
                    target_gain,
                )
                && let (Some(driver), Some(bank)) = (
                    read_cached_audio_blob(driver_path, &mut state.brr_bank_cache),
                    read_cached_audio_blob(bank_path, &mut state.brr_bank_cache),
                )
            {
                if state.pending_live_music.is_some() {
                    continue;
                }
                let handle = state.ensure_live_nspc(&mut commands, &mut live_assets, sink_gain);
                if !state.live_nspc_playing_music {
                    for mut sink in &mut live_sinks {
                        sink.set_volume(Volume::Linear(target_gain));
                    }
                }
                match handle.play_bank_sfx(
                    driver,
                    bank,
                    *bank_aram_addr,
                    *resolved_id,
                    0x80,
                    hw_vol,
                ) {
                    Ok(()) | Err(LiveSendError::Full(_)) => continue,
                    Err(LiveSendError::Disconnected(_)) => {}
                }
            }
        }

        if let Some(handle) = load_or_cache_sfx(&cue.asset, &mut pcm_assets, &mut state) {
            let cue_gain = CuePlaybackGain {
                bus: cue.bus,
                scale: cue.volume_scale,
            };
            let playback = if cue.looping {
                PlaybackSettings::LOOP
            } else {
                PlaybackSettings::DESPAWN
            }
            .with_volume(Volume::Linear(target_gain))
            .with_speed(cue.pitch_speed);

            let is_ambient_bus = matches!(cue.bus, AudioBus::Ambient) || is_ambient_sfx_id(&sfx_id);
            let entity = if is_ambient_bus {
                commands
                    .spawn((
                        AmbientSfxPlaybackEntity,
                        cue_gain,
                        AudioPlayer(handle),
                        playback,
                    ))
                    .id()
            } else {
                commands
                    .spawn((SfxPlaybackEntity, cue_gain, AudioPlayer(handle), playback))
                    .id()
            };
            if cue.looping {
                let loop_key = cue.cue_key.unwrap_or(sfx_id);
                if let Some(prev) = state.looping_sfx_entities.insert(loop_key, entity) {
                    commands.entity(prev).despawn();
                }
                while state.looping_sfx_entities.len() > MAX_LOOPING_SFX_ENTITIES {
                    if let Some((oldest_key, oldest_ent)) = state
                        .looping_sfx_entities
                        .iter()
                        .next()
                        .map(|(k, &e)| (k.clone(), e))
                    {
                        state.looping_sfx_entities.remove(&oldest_key);
                        commands.entity(oldest_ent).despawn();
                    }
                }
            }
        }
    }
}

fn resolve_cue_entry_for_track(
    stack: &pendulum_core::ContentStack,
    db: &pendulum_core::GameDatabase,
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
    stack: &pendulum_core::ContentStack,
    db: &pendulum_core::GameDatabase,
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
    stack: &pendulum_core::ContentStack,
    db: &pendulum_core::GameDatabase,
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
    stack: &pendulum_core::ContentStack,
    db: &pendulum_core::GameDatabase,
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
    stack: &pendulum_core::ContentStack,
    db: &pendulum_core::GameDatabase,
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
fn live_nspc_sfx_routing(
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

fn load_spc_music(
    path: &Path,
    assets: &mut Assets<SpcTrackAsset>,
) -> Option<Handle<SpcTrackAsset>> {
    match fs::read(path) {
        Ok(bytes) => match spc_stream(&bytes) {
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
    }
}

fn load_ext_music(
    path: &Path,
    assets: &mut Assets<ExternalMusicAsset>,
) -> Option<Handle<ExternalMusicAsset>> {
    match ExternalMusicSource::open(path) {
        Ok(source) => Some(assets.add(ExternalMusicAsset::from_open(source))),
        Err(err) => {
            warn!("failed to open external track {}: {err}", path.display());
            None
        }
    }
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
        ResolvedSfx::SpcBank {
            driver_path,
            bank_path,
            bank_aram_addr,
            sfx_id,
        } => {
            let driver_bytes = read_cached_audio_blob(driver_path, &mut state.brr_bank_cache);
            let bank_bytes = read_cached_audio_blob(bank_path, &mut state.brr_bank_cache);
            match (driver_bytes, bank_bytes) {
                (Some(driver), Some(bank)) => match render_spc_sfx_bank_pcm(
                    &driver,
                    &bank,
                    *bank_aram_addr,
                    *sfx_id,
                    MAX_SPC_SFX_FRAMES,
                ) {
                    Ok(pcm) => Some(pcm),
                    Err(err) => {
                        warn!(
                            "failed to render SPC SFX bank {} id 0x{sfx_id:02X}: {err}",
                            bank_path.display()
                        );
                        None
                    }
                },
                _ => None,
            }
        }
        ResolvedSfx::BrrSample {
            samples_path,
            start_offset,
            loop_offset,
            pitch,
            adsr,
        } => read_cached_audio_blob(samples_path, &mut state.brr_bank_cache).map(|raw| {
            render_brr_sample_pcm(
                &raw,
                *start_offset,
                *loop_offset,
                *pitch,
                *adsr,
                MAX_BRR_SFX_FRAMES,
            )
        }),
    };

    let handle = decoded.filter(|pcm| !pcm.samples().is_empty()).map(|pcm| {
        assets.add(PcmAudioAsset {
            pcm: Arc::new(pcm),
            looping: false,
        })
    });
    state.sfx_pcm_cache.insert(key.clone(), handle.clone());
    handle
}

fn read_cached_audio_blob(
    path: &Path,
    cache: &mut BTreeMap<String, Arc<[u8]>>,
) -> Option<Arc<[u8]>> {
    let key = path.to_string_lossy().into_owned();
    if let Some(cached) = cache.get(&key) {
        return Some(Arc::clone(cached));
    }
    match fs::read(path) {
        Ok(raw) => {
            let arc: Arc<[u8]> = raw.into();
            cache.insert(key, Arc::clone(&arc));
            Some(arc)
        }
        Err(err) => {
            warn!("failed to read audio bank {}: {err}", path.display());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pendulum_audio::DecodedPcm;
    use std::path::PathBuf;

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
        let pcm = Arc::new(DecodedPcm::new(1, 22_050, vec![0.25, -0.25]).unwrap());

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
    fn external_music_asset_streams_and_falls_back_cleanly_when_missing() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-client-ext-{nanos}"));
        fs::create_dir_all(&root).expect("create temp dir");
        let wav_path = root.join("track.wav");
        let wav_bytes = pendulum_audio::sandbox_synth::encode_wav_pcm16_mono(
            &[1_200, -1_200, 2_400, -2_400],
            22_050,
        );
        fs::write(&wav_path, wav_bytes).expect("write wav");

        let asset = ExternalMusicAsset::from_path(wav_path);
        let samples: Vec<f32> = asset.decoder().take(8).collect();
        assert_eq!(samples.len(), 8);
        assert!(samples.iter().any(|&s| s.abs() > 0.01));

        let missing = ExternalMusicAsset::from_path(root.join("missing.wav"));
        assert!(missing.decoder().next().is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audio_playback_state_invalidates_caches_on_pack_and_source_changes() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let ambient_entity = world.spawn_empty().id();
        let mut state = AudioPlaybackState {
            rendered_pack_generation: 0,
            active_source: Some(AudioSource::AuthenticSpc),
            active_resolved: Some(ResolvedTrack::Spc(PathBuf::from("a.spc"))),
            active_ambient: Some(ResolvedTrack::Spc(PathBuf::from("wind.spc"))),
            music_entity: Some(entity),
            ambient_entity: Some(ambient_entity),
            ..default()
        };
        state
            .sfx_pcm_cache
            .insert(ResolvedSfx::External(PathBuf::from("cursor.wav")), None);
        state
            .brr_bank_cache
            .insert("bank.brr".to_string(), Arc::from([1u8, 2u8]));

        {
            let mut commands = world.commands();
            state.sync_pack_and_source(&mut commands, 0, AudioSource::ModOverride);
        }
        world.flush();
        assert!(state.sfx_pcm_cache.is_empty());
        assert_eq!(state.brr_bank_cache.len(), 1);
        assert!(world.get_entity(entity).is_ok());
        assert!(world.get_entity(ambient_entity).is_ok());

        {
            let mut commands = world.commands();
            state.sync_pack_and_source(&mut commands, 1, AudioSource::ModOverride);
        }
        world.flush();
        assert!(state.sfx_pcm_cache.is_empty());
        assert!(state.brr_bank_cache.is_empty());
        assert!(state.active_resolved.is_none());
        assert!(state.active_ambient.is_none());
        assert!(state.music_entity.is_none());
        assert!(state.ambient_entity.is_none());
        assert!(world.get_entity(entity).is_err());
        assert!(world.get_entity(ambient_entity).is_err());
    }

    #[test]
    fn ambient_playback_resolves_map_wind_era_and_routes_ambient_gain() {
        use kit_pack::manifest::{MANIFEST_FILE, PackKind};
        use pendulum_core::{ContentStack, WorldSim};
        use pendulum_schema::{
            EraDef, MapDef, MapKind, MapSpawn, PackManifest, PendulumExt, SpawnAnchor,
            WindHazardConfig,
        };

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-ambient-test-{nanos}"));
        fs::create_dir_all(root.join("maps")).unwrap();
        fs::create_dir_all(root.join("data")).unwrap();
        fs::create_dir_all(root.join("audio/ambient")).unwrap();

        let manifest = PackManifest::try_new("amb_test", "Ambient Test", "0.1.0", PackKind::Base)
            .unwrap()
            .with_game(PendulumExt {
                entry_map: Some("ridge".to_string()),
                entry_spawn: Some("start".to_string()),
            });
        fs::write(
            root.join(MANIFEST_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let mut eras = BTreeMap::new();
        eras.insert(
            "antiquity".to_string(),
            EraDef {
                name: "Antiquity".to_string(),
                year_label: "12000 B.C.".to_string(),
                overworld_map: "ridge".to_string(),
                default_spawn: Some("start".to_string()),
                unlock_flag: None,
                sort_order: 0,
            },
        );
        fs::write(
            root.join("data/eras.json"),
            serde_json::to_string_pretty(&eras).unwrap(),
        )
        .unwrap();

        let ridge = MapDef {
            id: "ridge".to_string(),
            name: "Wind Ridge".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: Some("antiquity".to_string()),
            mode7: None,
            wind_hazard: Some(WindHazardConfig::default()),
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 4],
            spawns: vec![MapSpawn {
                id: "start".to_string(),
                tile_x: 0,
                tile_y: 0,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        fs::write(
            root.join("maps/ridge.json"),
            serde_json::to_string_pretty(&ridge).unwrap(),
        )
        .unwrap();

        let wav_bytes =
            pendulum_audio::sandbox_synth::encode_wav_pcm16_mono(&[1_000, -1_000], 22_050);
        let era_wav = root.join("audio/ambient/antiquity.wav");
        let wind_wav = root.join("audio/ambient/wind.wav");
        let map_wav = root.join("audio/ambient/ridge.wav");
        fs::write(&era_wav, &wav_bytes).unwrap();
        fs::write(&wind_wav, &wav_bytes).unwrap();
        fs::write(&map_wav, &wav_bytes).unwrap();

        // The packs' files are listed when they mount, so each removal below
        // is followed by a remount, as a reload does.
        let mount = || {
            let stack = ContentStack::mount(std::slice::from_ref(&root)).unwrap();
            let db = stack.load_database().unwrap();
            let sim = WorldSim::new(db).unwrap();
            SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: String::new(),
                queued_confirm: false,
                queued_cancel: false,
            }
        };
        let sim_res = mount();
        let audio_settings = AudioSettings {
            master_volume: 50,
            ambient_volume: 40,
            ..AudioSettings::default()
        };
        assert!((AudioRouter::gains(&audio_settings).ambient - 0.2).abs() < 1e-6);

        // Precedence: map ID > active wind hazard ("wind") > era ID.
        assert_eq!(
            resolve_active_ambient(&sim_res, &audio_settings).map(|c| c.asset),
            Some(ResolvedTrack::External(map_wav.clone()))
        );
        fs::remove_file(&map_wav).unwrap();
        let sim_res = mount();
        assert_eq!(
            resolve_active_ambient(&sim_res, &audio_settings).map(|c| c.asset),
            Some(ResolvedTrack::External(wind_wav.clone()))
        );
        fs::remove_file(&wind_wav).unwrap();
        let sim_res = mount();
        assert_eq!(
            resolve_active_ambient(&sim_res, &audio_settings).map(|c| c.asset),
            Some(ResolvedTrack::External(era_wav.clone()))
        );
        assert!(is_ambient_sfx_id("ambient.gust"));
        assert!(!is_ambient_sfx_id("sfx.cursor"));

        // Removing the current ambient track cleans up spawned AmbientPlaybackEntity & asset handle.
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<SpcTrackAsset>()
            .init_asset::<ExternalMusicAsset>()
            .init_resource::<AudioPlaybackState>();
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut spc_assets: Mut<Assets<SpcTrackAsset>>| {
                world.resource_scope(|world, mut ext_assets: Mut<Assets<ExternalMusicAsset>>| {
                    world.resource_scope(|world, mut state: Mut<AudioPlaybackState>| {
                        let mut commands = world.commands();
                        switch_ambient_track(
                            &mut commands,
                            Some(ResolvedTrack::External(era_wav)),
                            0.2,
                            &mut spc_assets,
                            &mut ext_assets,
                            &mut state,
                        );
                    });
                });
            });
            app.update();
        }
        assert_eq!(
            app.world().resource::<Assets<ExternalMusicAsset>>().len(),
            1
        );
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut spc_assets: Mut<Assets<SpcTrackAsset>>| {
                world.resource_scope(|world, mut ext_assets: Mut<Assets<ExternalMusicAsset>>| {
                    world.resource_scope(|world, mut state: Mut<AudioPlaybackState>| {
                        let mut commands = world.commands();
                        switch_ambient_track(
                            &mut commands,
                            None,
                            0.0,
                            &mut spc_assets,
                            &mut ext_assets,
                            &mut state,
                        );
                    });
                });
            });
            app.update();
        }
        assert_eq!(
            app.world().resource::<Assets<ExternalMusicAsset>>().len(),
            0
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn switching_music_tracks_releases_previous_asset_handles() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-music-release-{nanos}"));
        fs::create_dir_all(&root).expect("create temp dir");

        let wav_a = root.join("track_a.wav");
        let wav_b = root.join("track_b.wav");
        let wav_bytes =
            pendulum_audio::sandbox_synth::encode_wav_pcm16_mono(&[1_000, -1_000], 22_050);
        fs::write(&wav_a, &wav_bytes).expect("write wav a");
        fs::write(&wav_b, &wav_bytes).expect("write wav b");

        let spc_a = root.join("track_a.spc");
        fs::write(
            &spc_a,
            pendulum_audio::spc_file_to_bytes(&pendulum_audio::SpcFile::default()),
        )
        .expect("write spc a");

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<SpcTrackAsset>()
            .init_asset::<ExternalMusicAsset>()
            .init_resource::<AudioPlaybackState>();

        let apply_switch = |app: &mut App, desired: Option<ResolvedTrack>| {
            let world = app.world_mut();
            world.resource_scope(|world, mut spc_assets: Mut<Assets<SpcTrackAsset>>| {
                world.resource_scope(|world, mut ext_assets: Mut<Assets<ExternalMusicAsset>>| {
                    world.resource_scope(|world, mut state: Mut<AudioPlaybackState>| {
                        let mut commands = world.commands();
                        switch_music_track(
                            &mut commands,
                            desired,
                            1.0,
                            &mut spc_assets,
                            &mut ext_assets,
                            &mut state,
                        );
                    });
                });
            });
            app.update();
        };

        apply_switch(&mut app, Some(ResolvedTrack::External(wav_a)));
        let first_ext_id = {
            let ext_assets = app.world().resource::<Assets<ExternalMusicAsset>>();
            assert_eq!(ext_assets.len(), 1);
            ext_assets.ids().next().expect("first ext asset id")
        };

        apply_switch(&mut app, Some(ResolvedTrack::External(wav_b)));
        {
            let ext_assets = app.world().resource::<Assets<ExternalMusicAsset>>();
            assert_eq!(ext_assets.len(), 1);
            assert!(ext_assets.get(first_ext_id).is_none());
        }

        apply_switch(&mut app, Some(ResolvedTrack::Spc(spc_a)));
        {
            let ext_assets = app.world().resource::<Assets<ExternalMusicAsset>>();
            assert_eq!(ext_assets.len(), 0);
            let spc_assets = app.world().resource::<Assets<SpcTrackAsset>>();
            assert_eq!(spc_assets.len(), 1);
        }

        apply_switch(&mut app, None);
        {
            let spc_assets = app.world().resource::<Assets<SpcTrackAsset>>();
            assert_eq!(spc_assets.len(), 0);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn live_nspc_sfx_routing_decouples_when_sfx_exceeds_music_gain() {
        // Music quieter than SFX (or muted): bypass shared live APU so SFX is never clamped.
        assert_eq!(live_nspc_sfx_routing(true, 0.0, 1.0), None);
        assert_eq!(live_nspc_sfx_routing(true, 0.2, 0.8), None);
        // Music louder than or equal to SFX: share live APU with exact relative hardware volume.
        assert_eq!(live_nspc_sfx_routing(true, 1.0, 0.5), Some((1.0, 64)));
        assert_eq!(live_nspc_sfx_routing(true, 0.8, 0.8), Some((0.8, 127)));
        // Idle (no music playing): use live APU directly at target SFX gain.
        assert_eq!(live_nspc_sfx_routing(false, 0.0, 0.7), Some((0.7, 127)));
    }

    #[test]
    fn logical_audio_cues_resolve_primary_fallback_and_volume_in_client_router() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-audio-cues-{nanos}"));
        fs::create_dir_all(dir.join("patches/audio_cues")).unwrap();
        fs::create_dir_all(dir.join("assets/audio/custom")).unwrap();
        fs::write(
            dir.join("mod.json"),
            r#"{"schema_version":1,"id":"cue_mod","name":"Cue Mod","version":"0.1.0","kind":"overlay","requires":{"sandbox":"*"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("patches/audio_cues/cues.json"),
            r#"{
                "cues": {
                    "bgm.clockwork_town": {
                        "bus": "music",
                        "asset_stem": "audio/custom/town_theme",
                        "volume_pct": 80,
                        "looping": true
                    },
                    "sfx.confirm": {
                        "bus": "sfx",
                        "asset_stem": "audio/custom/missing_confirm",
                        "fallback_stem": "audio/custom/confirm_fallback",
                        "volume_pct": 60
                    }
                }
            }"#,
        )
        .unwrap();
        let wav = pendulum_audio::sandbox_synth::encode_wav_pcm16_mono(&[1_000, -1_000], 22_050);
        fs::write(dir.join("assets/audio/custom/town_theme.wav"), &wav).unwrap();
        fs::write(dir.join("assets/audio/custom/confirm_fallback.wav"), &wav).unwrap();
        fs::create_dir_all(dir.join("assets/audio/music")).unwrap();
        fs::write(
            dir.join("assets/audio/music/clockwork_town.spc"),
            pendulum_audio::spc_file_to_bytes(&pendulum_audio::SpcFile::default()),
        )
        .unwrap();

        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let stack = pendulum_core::ContentStack::mount([&sandbox, &dir]).expect("mount");
        let db = stack.load_database().expect("load db");

        // 1. ModOverride honors external `.wav` cues, fallback stems, volume_pct, bus, pitch_cents.
        let mod_audio = AudioSettings {
            source: AudioSource::ModOverride,
            ..AudioSettings::default()
        };
        let music =
            resolve_music_with_cues(&stack, &db, "clockwork_town", &mod_audio).expect("music cue");
        assert_eq!(
            music.asset,
            ResolvedTrack::External(dir.join("assets/audio/custom/town_theme.wav"))
        );
        assert!((music.volume_scale - 0.80).abs() < 1e-4);

        let mut cache = SfxResolverCache::default();
        let sfx =
            resolve_sfx_with_cues(&stack, &db, "confirm", &mod_audio, &mut cache).expect("sfx cue");
        assert_eq!(
            sfx.asset,
            ResolvedSfx::External(dir.join("assets/audio/custom/confirm_fallback.wav"))
        );
        assert!((sfx.volume_scale - 0.60).abs() < 1e-4);

        // 2. AuthenticSpc keeps authentic `.spc` ahead of external `.wav` cues!
        let auth_audio = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };
        let auth_music = resolve_music_with_cues(&stack, &db, "clockwork_town", &auth_audio)
            .expect("authentic music");
        assert_eq!(
            auth_music.asset,
            ResolvedTrack::Spc(dir.join("assets/audio/music/clockwork_town.spc"))
        );

        // 3. Muted cue (`volume_pct = 0`) stays silent across arbitrary channel volume gains!
        let loud_gains = ChannelGains {
            music: 1.0,
            sfx: 1.0,
            ambient: 1.0,
        };
        assert_eq!(effective_cue_gain(loud_gains, AudioBus::Music, 0.0), 0.0);
        assert!((pitch_cents_to_speed(1200) - 2.0).abs() < 1e-4);
        assert!((pitch_cents_to_speed(-1200) - 0.5).abs() < 1e-4);

        let _ = fs::remove_dir_all(&dir);
    }
}
