pub mod apu;
pub mod external;
pub mod live;
pub mod sandbox_synth;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use kit_audio::pcm::linear_gain_percent;
use pendulum_core::ContentStack;
use pendulum_schema::{AudioSettings, AudioSource};
use serde::Deserialize;

pub use apu::{SpcApu, decode_brr_sample, spc_file_to_bytes};
pub use external::{
    render_brr_sample_pcm, render_spc_one_shot_pcm, render_spc_sfx_bank_pcm, silent_spc_stream,
    spc_stream,
};
pub use kit_audio::{
    AudioError, DecodedPcm, ExternalMusicSource, LiveSendError, LiveStreamStats, PcmSampleSource,
    StereoStream, decode_audio_bytes, decode_audio_file,
};
pub use live::{
    LiveNspcCommand, LiveNspcHandle, LiveNspcSession, LiveNspcStats, live_nspc_stream,
    supports_shared_nspc_sfx,
};
pub use s_apu::{
    DSP_SAMPLE_RATE, Dsp, OutputFilter, ResampleMode, SPC_FILE_SIZE, SPC_HEADER_MAGIC, SnesApu,
    Spc700, SpcError, SpcFile, VoiceState,
};

/// Resolved audio asset path and playback mode for a logical music track ID.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResolvedTrack {
    Spc(PathBuf),
    External(PathBuf),
}

/// Resolved audio asset and playback mode for a queued sound effect ID.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResolvedSfx {
    External(PathBuf),
    Spc(PathBuf),
    SpcBank {
        driver_path: PathBuf,
        bank_path: PathBuf,
        bank_aram_addr: u16,
        sfx_id: u8,
    },
    BrrSample {
        samples_path: PathBuf,
        start_offset: usize,
        loop_offset: usize,
        pitch: u16,
        adsr: u16,
    },
}

/// Effective linear gains (`0.0..=1.0`) derived from [`AudioSettings`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelGains {
    pub music: f32,
    pub sfx: f32,
    pub ambient: f32,
}

/// Backend contract for pure-Rust SPC700 + S-DSP audio synthesis.
pub trait SpcSynthesizer: Send {
    fn load_spc(&mut self, spc_bytes: &[u8]) -> Result<(), String>;
    fn render_stereo(&mut self, interleaved_out: &mut [f32]);
    fn stop(&mut self);
}

#[derive(Debug, Deserialize)]
struct SfxSampleEntry {
    index: usize,
    start_aram: u16,
    loop_aram: u16,
    pitch: u16,
    adsr: u16,
}

#[derive(Debug, Deserialize)]
struct SfxBankRecord {
    id: String,
    file: String,
    aram_addr: u16,
}

#[derive(Debug, Deserialize)]
struct SfxBanksManifest {
    #[serde(default)]
    driver_file: Option<String>,
    samples_file: String,
    samples_aram_addr: u16,
    #[serde(default)]
    banks: Vec<SfxBankRecord>,
    samples: Vec<SfxSampleEntry>,
}

#[derive(Debug)]
enum CachedRead<T> {
    Loaded(T),
    DefinitiveMiss,
    TransientIoError,
}

/// Cached SFX manifest, bank payloads, and resolved lookups scoped to one
/// mounted pack generation. Clear on pack reload.
#[derive(Debug, Default)]
pub struct SfxResolverCache {
    manifest_loaded: bool,
    manifest: Option<SfxBanksManifest>,
    bank_bytes: BTreeMap<PathBuf, Vec<u8>>,
    resolved: BTreeMap<(bool, String), Option<ResolvedSfx>>,
}

impl SfxResolverCache {
    /// Drops all cached manifest, bank, and resolution entries (call on pack reload).
    pub fn clear(&mut self) {
        self.manifest_loaded = false;
        self.manifest = None;
        self.bank_bytes.clear();
        self.resolved.clear();
    }

    /// Resolves `sfx_id` using cached manifest/bank/resolution entries so hot
    /// SFX triggers avoid repeated filesystem reads and JSON parsing.
    ///
    /// Transient filesystem read errors are not cached so subsequent triggers
    /// can recover once the file becomes readable again.
    pub fn resolve(
        &mut self,
        stack: &ContentStack,
        sfx_id: &str,
        settings: &AudioSettings,
    ) -> Option<ResolvedSfx> {
        let key = (
            matches!(settings.source, AudioSource::ModOverride),
            sfx_id.to_owned(),
        );
        if let Some(cached) = self.resolved.get(&key) {
            return cached.clone();
        }
        let mut had_transient_io = false;
        let result = resolve_sfx_with_cache(
            stack,
            sfx_id,
            settings.source,
            Some(self),
            &mut had_transient_io,
        );
        if !had_transient_io {
            self.resolved.insert(key, result.clone());
        }
        result
    }

    fn manifest(
        &mut self,
        stack: &ContentStack,
        had_transient_io: &mut bool,
    ) -> Option<&SfxBanksManifest> {
        if !self.manifest_loaded {
            match load_sfx_banks_manifest(stack) {
                CachedRead::Loaded(manifest) => {
                    self.manifest_loaded = true;
                    self.manifest = Some(manifest);
                }
                CachedRead::DefinitiveMiss => {
                    self.manifest_loaded = true;
                    self.manifest = None;
                }
                CachedRead::TransientIoError => {
                    *had_transient_io = true;
                    return None;
                }
            }
        }
        self.manifest.as_ref()
    }

    fn bank_bytes(&mut self, path: &PathBuf, had_transient_io: &mut bool) -> Option<&[u8]> {
        if !self.bank_bytes.contains_key(path) {
            match fs::read(path) {
                Ok(bytes) => {
                    self.bank_bytes.insert(path.clone(), bytes);
                }
                Err(_) => {
                    *had_transient_io = true;
                    return None;
                }
            }
        }
        self.bank_bytes.get(path).map(Vec::as_slice)
    }
}

/// Resolves logical music/SFX IDs against mounted packs according to player settings.
pub struct AudioRouter;

impl AudioRouter {
    pub fn gains(settings: &AudioSettings) -> ChannelGains {
        ChannelGains {
            music: linear_gain_percent(settings.master_volume, settings.music_volume),
            sfx: linear_gain_percent(settings.master_volume, settings.sfx_volume),
            ambient: linear_gain_percent(settings.master_volume, settings.ambient_volume),
        }
    }

    pub fn resolve_music(
        stack: &ContentStack,
        track_id: &str,
        settings: &AudioSettings,
    ) -> Option<ResolvedTrack> {
        resolve_looping_track(stack, "music", track_id, settings)
    }

    pub fn resolve_ambient(
        stack: &ContentStack,
        track_id: &str,
        settings: &AudioSettings,
    ) -> Option<ResolvedTrack> {
        resolve_looping_track(stack, "ambient", track_id, settings)
    }

    pub fn resolve_sfx(
        stack: &ContentStack,
        sfx_id: &str,
        settings: &AudioSettings,
    ) -> Option<ResolvedSfx> {
        let mut ignored = false;
        resolve_sfx_with_cache(stack, sfx_id, settings.source, None, &mut ignored)
    }
}

fn load_sfx_banks_manifest(stack: &ContentStack) -> CachedRead<SfxBanksManifest> {
    let Some(manifest_path) = stack.resolve_file("audio/sfx/sfx_banks.json") else {
        return CachedRead::DefinitiveMiss;
    };
    let Ok(raw) = fs::read_to_string(&manifest_path) else {
        return CachedRead::TransientIoError;
    };
    match serde_json::from_str(&raw) {
        Ok(manifest) => CachedRead::Loaded(manifest),
        Err(_) => CachedRead::DefinitiveMiss,
    }
}

fn resolve_sfx_with_cache(
    stack: &ContentStack,
    sfx_id: &str,
    source: AudioSource,
    mut cache: Option<&mut SfxResolverCache>,
    had_transient_io: &mut bool,
) -> Option<ResolvedSfx> {
    if !is_safe_audio_id(sfx_id) {
        return None;
    }

    let mut stems = Vec::with_capacity(2);
    stems.push(sfx_id);
    if let Some(stripped) = sfx_id.strip_prefix("sfx.")
        && !stripped.is_empty()
    {
        stems.push(stripped);
    }

    let resolve_external = || {
        let external_candidates: Vec<String> = stems
            .iter()
            .flat_map(|stem| {
                ["wav", "ogg", "flac"]
                    .into_iter()
                    .map(move |ext| format!("audio/sfx/{stem}.{ext}"))
            })
            .collect();
        stack
            .resolve_latest(&external_candidates)
            .map(ResolvedSfx::External)
    };
    let resolve_spc = || {
        let spc_candidates: Vec<String> = stems
            .iter()
            .map(|stem| format!("audio/sfx/{stem}.spc"))
            .collect();
        stack.resolve_latest(&spc_candidates).map(ResolvedSfx::Spc)
    };
    let mut resolve_bank = || -> Option<ResolvedSfx> {
        if let Some(c) = cache.as_deref_mut() {
            // Load manifest at most once; clone the small bank/sample metadata
            // decision without re-reading or re-parsing `sfx_banks.json`.
            let spc_plan = c
                .manifest(stack, had_transient_io)
                .and_then(|m| plan_spc_bank_sfx(stack, m, sfx_id));
            if let Some((driver_path, bank_path, bank_aram_addr, desired_id)) = spc_plan
                && let Some(bank_bytes) = c.bank_bytes(&bank_path, had_transient_io)
                && usize::from(bank_aram_addr)
                    .checked_add(bank_bytes.len())
                    .is_some_and(|end| end <= 65_536)
                && let Some(resolved_id) = select_populated_sfx_id(bank_bytes, desired_id)
            {
                return Some(ResolvedSfx::SpcBank {
                    driver_path,
                    bank_path,
                    bank_aram_addr,
                    sfx_id: resolved_id,
                });
            }
            c.manifest(stack, had_transient_io)
                .and_then(|m| resolve_brr_bank_sfx_from_manifest(stack, m, sfx_id))
        } else {
            let CachedRead::Loaded(manifest) = load_sfx_banks_manifest(stack) else {
                return None;
            };
            if let Some((driver_path, bank_path, bank_aram_addr, desired_id)) =
                plan_spc_bank_sfx(stack, &manifest, sfx_id)
                && let Ok(bank_bytes) = fs::read(&bank_path)
                && usize::from(bank_aram_addr)
                    .checked_add(bank_bytes.len())
                    .is_some_and(|end| end <= 65_536)
                && let Some(resolved_id) = select_populated_sfx_id(&bank_bytes, desired_id)
            {
                return Some(ResolvedSfx::SpcBank {
                    driver_path,
                    bank_path,
                    bank_aram_addr,
                    sfx_id: resolved_id,
                });
            }
            resolve_brr_bank_sfx_from_manifest(stack, &manifest, sfx_id)
        }
    };

    match source {
        AudioSource::AuthenticSpc => resolve_spc()
            .or_else(&mut resolve_bank)
            .or_else(resolve_external),
        AudioSource::ModOverride => resolve_external()
            .or_else(resolve_spc)
            .or_else(&mut resolve_bank),
    }
}

fn is_safe_audio_id(id: &str) -> bool {
    !id.is_empty() && !id.contains("..") && !id.contains('/') && !id.contains('\\')
}

fn plan_spc_bank_sfx(
    stack: &ContentStack,
    manifest: &SfxBanksManifest,
    sfx_id: &str,
) -> Option<(PathBuf, PathBuf, u16, u8)> {
    let driver_file = manifest.driver_file.as_deref()?;
    if !is_safe_audio_id(driver_file) || manifest.banks.is_empty() {
        return None;
    }
    let driver_path = stack.resolve_file(format!("audio/sfx/{driver_file}"))?;

    let (preferred_bank, desired_id) = sfx_bank_and_id(sfx_id);
    let bank_rec = manifest
        .banks
        .iter()
        .find(|b| b.id == preferred_bank)
        .or_else(|| manifest.banks.first())?;
    if !is_safe_audio_id(&bank_rec.file) {
        return None;
    }
    let bank_path = stack.resolve_file(format!("audio/sfx/{}", bank_rec.file))?;
    Some((driver_path, bank_path, bank_rec.aram_addr, desired_id))
}

fn sfx_bank_and_id(sfx_id: &str) -> (&'static str, u8) {
    if let Some(hex) = sfx_id.strip_prefix("sfx_")
        && let Ok(id) = u8::from_str_radix(hex, 16)
    {
        return ("sfx_bank_0", id);
    }
    match sfx_id {
        "sfx.cursor" => ("sfx_bank_0", 0x00),
        "sfx.buzzer" => ("sfx_bank_0", 0x02),
        "sfx.atb_ready" => ("sfx_bank_0", 0x04),
        "sfx.join_chime" => ("sfx_bank_0", 0x08),
        "sfx.portal_open" => ("sfx_bank_0", 0x10),
        "sfx.attack" => ("sfx_bank_1", 0x05),
        "sfx.tech" => ("sfx_bank_1", 0x08),
        "sfx.heal" => ("sfx_bank_1", 0x0A),
        "sfx.enemy_hit" => ("sfx_bank_1", 0x06),
        "sfx.victory" => ("sfx_bank_1", 0x0C),
        _ => ("sfx_bank_0", (sfx_slot_for_id(sfx_id) & 0xFF) as u8),
    }
}

fn select_populated_sfx_id(bank_bytes: &[u8], desired: u8) -> Option<u8> {
    let max_entries = (bank_bytes.len() / 4).min(256);
    if max_entries == 0 {
        return None;
    }
    let has_entry = |id: usize| {
        let base = id * 4;
        base + 4 <= bank_bytes.len() && bank_bytes[base..base + 4].iter().any(|&b| b != 0)
    };
    let want = usize::from(desired);
    if want < max_entries && has_entry(want) {
        return Some(desired);
    }
    let populated: Vec<u8> = (0..max_entries)
        .filter(|&id| has_entry(id))
        .map(|id| id as u8)
        .collect();
    if populated.is_empty() {
        None
    } else {
        Some(populated[want % populated.len()])
    }
}

fn resolve_brr_bank_sfx_from_manifest(
    stack: &ContentStack,
    manifest: &SfxBanksManifest,
    sfx_id: &str,
) -> Option<ResolvedSfx> {
    if !is_safe_audio_id(&manifest.samples_file) {
        return None;
    }
    let samples_path = stack.resolve_file(format!("audio/sfx/{}", manifest.samples_file))?;

    let valid: Vec<&SfxSampleEntry> = manifest
        .samples
        .iter()
        .filter(|entry| entry.start_aram >= manifest.samples_aram_addr)
        .collect();
    if valid.is_empty() {
        return None;
    }

    let slot_hint = sfx_slot_for_id(sfx_id);
    let chosen = valid
        .iter()
        .copied()
        .find(|entry| entry.index == slot_hint)
        .unwrap_or(valid[slot_hint % valid.len()]);

    let start_offset = usize::from(chosen.start_aram - manifest.samples_aram_addr);
    let loop_offset = usize::from(chosen.loop_aram.saturating_sub(manifest.samples_aram_addr));

    Some(ResolvedSfx::BrrSample {
        samples_path,
        start_offset,
        loop_offset,
        pitch: chosen.pitch,
        adsr: chosen.adsr,
    })
}

fn sfx_slot_for_id(sfx_id: &str) -> usize {
    if let Some(hex) = sfx_id.strip_prefix("sfx_")
        && let Ok(num) = usize::from_str_radix(hex, 16)
    {
        return num;
    }
    if let Some(num) = sfx_id
        .strip_prefix("sfx.")
        .and_then(|s| s.parse::<usize>().ok())
    {
        return num;
    }
    match sfx_id {
        "sfx.cursor" => 0,
        "sfx.buzzer" => 1,
        "sfx.atb_ready" => 2,
        "sfx.attack" => 3,
        "sfx.tech" => 4,
        "sfx.heal" => 5,
        "sfx.enemy_hit" => 6,
        "sfx.victory" => 7,
        "sfx.join_chime" | "sfx.portal_open" => 8,
        other => {
            let mut hash = 0x811C_9DC5u32;
            for b in other.as_bytes() {
                hash ^= u32::from(*b);
                hash = hash.wrapping_mul(0x0100_0193);
            }
            hash as usize
        }
    }
}

fn resolve_looping_track(
    stack: &ContentStack,
    subdir: &str,
    track_id: &str,
    settings: &AudioSettings,
) -> Option<ResolvedTrack> {
    if !is_safe_audio_id(track_id) {
        return None;
    }
    let external_candidates: Vec<String> = ["ogg", "flac", "wav"]
        .into_iter()
        .map(|ext| format!("audio/{subdir}/{track_id}.{ext}"))
        .collect();
    let external = stack
        .resolve_latest(&external_candidates)
        .map(ResolvedTrack::External);
    let spc = stack
        .resolve_file(format!("audio/{subdir}/{track_id}.spc"))
        .map(ResolvedTrack::Spc);

    match settings.source {
        AudioSource::AuthenticSpc => spc.or(external),
        AudioSource::ModOverride => external.or(spc),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::sandbox_synth::generate_sandbox_audio_files;

    use super::*;

    #[test]
    fn gains_scale_by_master_volume() {
        let settings = AudioSettings {
            source: AudioSource::AuthenticSpc,
            master_volume: 50,
            music_volume: 80,
            sfx_volume: 100,
            ambient_volume: 40,
        };
        let gains = AudioRouter::gains(&settings);
        assert!((gains.music - 0.40).abs() < 1e-6);
        assert!((gains.sfx - 0.50).abs() < 1e-6);
        assert!((gains.ambient - 0.20).abs() < 1e-6);
    }

    #[test]
    fn resolves_spc_vs_external_according_to_source_preference() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-audio-{nanos}"));
        fs::create_dir_all(dir.join("audio/music")).unwrap();
        fs::create_dir_all(dir.join("audio/sfx")).unwrap();
        fs::write(
            dir.join("mod.json"),
            r#"{"schema_version":1,"id":"audio_test","name":"Audio Test","version":"0.1.0","kind":"base"}"#,
        )
        .unwrap();
        fs::write(dir.join("audio/music/town.spc"), b"spc").unwrap();
        fs::write(dir.join("audio/music/town.ogg"), b"ogg").unwrap();
        fs::write(dir.join("audio/sfx/cursor.wav"), b"wav").unwrap();
        fs::write(
            dir.join("audio/sfx/sfx_samples.brr"),
            [0xB1, 1, 2, 3, 4, 5, 6, 7, 8],
        )
        .unwrap();
        fs::write(
            dir.join("audio/sfx/sfx_banks.json"),
            r#"{"samples_file":"sfx_samples.brr","samples_aram_addr":18176,"samples":[{"index":0,"start_aram":18176,"loop_aram":18176,"pitch":4096,"adsr":57599}]}"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&dir]).expect("mount pack");

        let spc_pref = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };
        assert!(matches!(
            AudioRouter::resolve_music(&stack, "town", &spc_pref),
            Some(ResolvedTrack::Spc(_))
        ));
        assert!(matches!(
            AudioRouter::resolve_sfx(&stack, "sfx.cursor", &spc_pref),
            Some(ResolvedSfx::BrrSample { .. })
        ));

        let mod_pref = AudioSettings {
            source: AudioSource::ModOverride,
            ..AudioSettings::default()
        };
        assert!(matches!(
            AudioRouter::resolve_music(&stack, "town", &mod_pref),
            Some(ResolvedTrack::External(_))
        ));
        assert!(matches!(
            AudioRouter::resolve_sfx(&stack, "sfx.cursor", &mod_pref),
            Some(ResolvedSfx::External(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn committed_sandbox_audio_assets_stay_fresh_and_render_cleanly() {
        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let audio_dir = sandbox_dir.join("audio");

        let expected = generate_sandbox_audio_files();
        assert!(!expected.is_empty());

        for (rel_path, expected_bytes) in &expected {
            let disk_path = audio_dir.join(rel_path);
            let actual = fs::read(&disk_path).unwrap_or_else(|err| {
                panic!(
                    "missing sandbox audio asset {} ({err}); run `cargo run -p pendulum-audio --bin gen_sandbox_audio`",
                    disk_path.display()
                )
            });
            assert_eq!(
                &actual, expected_bytes,
                "sandbox audio asset {rel_path} is out of date"
            );

            if rel_path.ends_with(".spc") {
                let mut apu_a = SpcApu::from_spc_bytes(&actual).expect("boot sandbox spc");
                let mut apu_b = SpcApu::from_spc_bytes(&actual).expect("boot sandbox spc");
                let mut buf_a = vec![0.0f32; 16_000 * 2];
                let mut buf_b = vec![0.0f32; 16_000 * 2];
                apu_a.render_stereo(&mut buf_a);
                apu_b.render_stereo(&mut buf_b);
                assert_eq!(buf_a, buf_b, "{rel_path} must synthesize deterministically");
                let mut stream = crate::spc_stream(&actual).expect("start desktop source");
                for (index, &direct) in buf_a.iter().enumerate() {
                    assert_eq!(
                        stream.next(),
                        Some(direct),
                        "desktop output for {rel_path} diverged at sample {index}"
                    );
                }
                let peak = buf_a.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
                assert!(
                    peak > 0.02 && peak <= 1.0,
                    "{rel_path} peak {peak} out of audible 0.02..=1.0 range"
                );
                let step_off = apu_a.cpu().aram[0x0000];
                assert!(
                    step_off >= 4 && step_off.is_multiple_of(4),
                    "{rel_path} sequencer did not advance cleanly (step_off={step_off})"
                );
                if rel_path == "music/battle_theme.spc" {
                    let mut tail = vec![0.0f32; 70_000 * 2];
                    apu_a.render_stereo(&mut tail);
                    let tail_peak = tail
                        .iter()
                        .rev()
                        .take(8_000 * 2)
                        .fold(0.0f32, |m, &s| m.max(s.abs()));
                    assert!(
                        tail_peak > 0.02 && tail_peak <= 1.0,
                        "battle_theme tail peak {tail_peak} dropped unexpectedly after loop"
                    );
                    let wrapped_off = apu_a.cpu().aram[0x0000];
                    assert!(
                        wrapped_off.is_multiple_of(4),
                        "battle_theme sequencer misaligned after wrap (step_off={wrapped_off})"
                    );
                }
            } else if rel_path.ends_with(".wav") {
                let decoded = decode_audio_file(&disk_path).expect("decode sandbox wav");
                assert!(!decoded.samples().is_empty(), "{rel_path} has empty PCM");
                let peak = decoded
                    .samples()
                    .iter()
                    .fold(0.0f32, |m, &s| m.max(s.abs()));
                assert!(peak > 0.05, "{rel_path} peak {peak} is unexpectedly quiet");
            }
        }

        // Verify all sandbox music and SFX IDs resolve cleanly through ContentStack.
        let stack = ContentStack::mount([&sandbox_dir]).expect("mount sandbox");
        let settings = AudioSettings::default();
        for track in ["square_theme", "fairground_theme", "battle_theme"] {
            assert!(
                matches!(
                    AudioRouter::resolve_music(&stack, track, &settings),
                    Some(ResolvedTrack::Spc(_))
                ),
                "expected sandbox track {track} to resolve as .spc"
            );
        }
        for sfx in [
            "sfx.cursor",
            "sfx.buzzer",
            "sfx.atb_ready",
            "sfx.attack",
            "sfx.tech",
            "sfx.heal",
            "sfx.enemy_hit",
            "sfx.victory",
            "sfx.join_chime",
            "sfx.portal_open",
        ] {
            assert!(
                matches!(
                    AudioRouter::resolve_sfx(&stack, sfx, &settings),
                    Some(ResolvedSfx::External(_))
                ),
                "expected sandbox sfx {sfx} to resolve"
            );
        }

        // Also smoke-test BRR sample rendering directly (2-block non-looping BRR so the
        // first block survives S-DSP's hardware 5-sample KON startup prefetch).
        let dummy_brr = [
            0xA0, 0x55, 0x55, 0x55, 0x55, 0xAA, 0xAA, 0xAA, 0xAA, 0xA1, 0x55, 0x55, 0x55, 0x55,
            0xAA, 0xAA, 0xAA, 0xAA,
        ];
        let pcm = render_brr_sample_pcm(&dummy_brr, 0, 0, 0x1000, 0xE0FF, 4096);
        assert!(!pcm.samples().is_empty());
    }

    #[test]
    fn higher_priority_pack_wins_over_audio_format_and_stem_preference() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-audio-prio-{nanos}"));
        let lower_pack = root.join("lower");
        let upper_pack = root.join("upper");

        fs::create_dir_all(&lower_pack).unwrap();
        fs::create_dir_all(&upper_pack).unwrap();
        fs::write(
            lower_pack.join("mod.json"),
            r#"{"schema_version":1,"id":"lower","name":"Lower","version":"0.1.0","kind":"base"}"#,
        )
        .unwrap();
        fs::write(
            upper_pack.join("mod.json"),
            r#"{"schema_version":1,"id":"upper","name":"Upper","version":"0.1.0","kind":"overlay","requires":{"lower":"*"}}"#,
        )
        .unwrap();

        // The root holds assets at their pack paths; the overlay replaces
        // them under `assets/`.
        let lower_music = lower_pack.join("audio/music/town.ogg");
        let upper_music = upper_pack.join("assets/audio/music/town.wav");
        let lower_sfx_ext = lower_pack.join("audio/sfx/sfx.cursor.wav");
        let upper_sfx_ext = upper_pack.join("assets/audio/sfx/cursor.ogg");
        let lower_sfx_spc = lower_pack.join("audio/sfx/sfx.cursor.spc");
        let upper_sfx_spc = upper_pack.join("assets/audio/sfx/cursor.spc");
        let lower_ambient_spc = lower_pack.join("audio/ambient/wind.spc");
        let upper_ambient_ogg = upper_pack.join("assets/audio/ambient/wind.ogg");

        for p in [
            &lower_music,
            &upper_music,
            &lower_sfx_ext,
            &upper_sfx_ext,
            &lower_sfx_spc,
            &upper_sfx_spc,
            &lower_ambient_spc,
            &upper_ambient_ogg,
        ] {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"audio").unwrap();
        }

        let stack = ContentStack::mount([&lower_pack, &upper_pack]).expect("mount pack stack");

        let mod_pref = AudioSettings {
            source: AudioSource::ModOverride,
            ..AudioSettings::default()
        };
        assert_eq!(
            AudioRouter::resolve_music(&stack, "town", &mod_pref),
            Some(ResolvedTrack::External(upper_music))
        );
        assert_eq!(
            AudioRouter::resolve_sfx(&stack, "sfx.cursor", &mod_pref),
            Some(ResolvedSfx::External(upper_sfx_ext))
        );

        let spc_pref = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };
        assert_eq!(
            AudioRouter::resolve_sfx(&stack, "sfx.cursor", &spc_pref),
            Some(ResolvedSfx::Spc(upper_sfx_spc))
        );
        assert_eq!(
            AudioRouter::resolve_ambient(&stack, "wind", &mod_pref),
            Some(ResolvedTrack::External(upper_ambient_ogg))
        );
        assert_eq!(
            AudioRouter::resolve_ambient(&stack, "wind", &spc_pref),
            Some(ResolvedTrack::Spc(lower_ambient_spc))
        );
        assert_eq!(stack.save_plan().art_only.len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_spc_sfx_banks_with_hex_ids_and_battle_bank_routing() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-sfx-bank-{nanos}"));
        fs::create_dir_all(dir.join("audio/sfx")).unwrap();
        fs::write(
            dir.join("mod.json"),
            r#"{"schema_version":1,"id":"sfx_bank_test","name":"SFX Bank Test","version":"0.1.0","kind":"base"}"#,
        )
        .unwrap();
        fs::write(dir.join("audio/sfx/sfx_driver.spc"), b"driver").unwrap();
        fs::write(
            dir.join("audio/sfx/sfx_samples.brr"),
            [0xB1, 1, 2, 3, 4, 5, 6, 7, 8],
        )
        .unwrap();
        let mut bank0 = vec![0u8; 0x100];
        bank0[0x00..0x02].copy_from_slice(&0x3300u16.to_le_bytes()); // id 0x00
        bank0[0x1A * 4..0x1A * 4 + 2].copy_from_slice(&0x3400u16.to_le_bytes()); // id 0x1A
        let mut bank1 = vec![0u8; 0x100];
        bank1[0x05 * 4..0x05 * 4 + 2].copy_from_slice(&0x334Cu16.to_le_bytes()); // id 0x05
        fs::write(dir.join("audio/sfx/sfx_bank_0.bin"), &bank0).unwrap();
        fs::write(dir.join("audio/sfx/sfx_bank_1.bin"), &bank1).unwrap();
        fs::write(
            dir.join("audio/sfx/sfx_banks.json"),
            r#"{
              "driver_file":"sfx_driver.spc",
              "samples_file":"sfx_samples.brr",
              "samples_aram_addr":18176,
              "banks":[
                {"id":"sfx_bank_0","file":"sfx_bank_0.bin","aram_addr":12032},
                {"id":"sfx_bank_1","file":"sfx_bank_1.bin","aram_addr":12032}
              ],
              "samples":[{"index":0,"start_aram":18176,"loop_aram":18176,"pitch":4096,"adsr":57599}]
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&dir]).expect("mount pack");
        let spc_pref = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };

        // Hex event SFX ID routes to sfx_bank_0 with exact hex byte 0x1A.
        assert_eq!(
            AudioRouter::resolve_sfx(&stack, "sfx_1a", &spc_pref),
            Some(ResolvedSfx::SpcBank {
                driver_path: dir.join("audio/sfx/sfx_driver.spc"),
                bank_path: dir.join("audio/sfx/sfx_bank_0.bin"),
                bank_aram_addr: 0x2F00,
                sfx_id: 0x1A,
            })
        );
        // Battle SFX routes to sfx_bank_1.
        assert_eq!(
            AudioRouter::resolve_sfx(&stack, "sfx.attack", &spc_pref),
            Some(ResolvedSfx::SpcBank {
                driver_path: dir.join("audio/sfx/sfx_driver.spc"),
                bank_path: dir.join("audio/sfx/sfx_bank_1.bin"),
                bank_aram_addr: 0x2F00,
                sfx_id: 0x05,
            })
        );

        // SfxResolverCache caches manifest, bank bytes, and resolved lookups.
        let mut cache = SfxResolverCache::default();
        let first = cache.resolve(&stack, "sfx_1a", &spc_pref);
        let second = cache.resolve(&stack, "sfx.attack", &spc_pref);
        assert_eq!(first, AudioRouter::resolve_sfx(&stack, "sfx_1a", &spc_pref));
        assert_eq!(
            second,
            AudioRouter::resolve_sfx(&stack, "sfx.attack", &spc_pref)
        );
        // Remove manifest; new SFX IDs still resolve from the cached manifest
        // and cached bank bytes without re-reading or re-parsing JSON.
        fs::remove_file(dir.join("audio/sfx/sfx_banks.json")).unwrap();
        assert_eq!(
            cache.resolve(&stack, "sfx.cursor", &spc_pref),
            Some(ResolvedSfx::SpcBank {
                driver_path: dir.join("audio/sfx/sfx_driver.spc"),
                bank_path: dir.join("audio/sfx/sfx_bank_0.bin"),
                bank_aram_addr: 0x2F00,
                sfx_id: 0x00,
            })
        );
        // Remove bank file too; previously resolved entries stay cached.
        fs::remove_file(dir.join("audio/sfx/sfx_bank_0.bin")).unwrap();
        assert_eq!(cache.resolve(&stack, "sfx_1a", &spc_pref), first);
        cache.clear();
        assert_eq!(cache.resolve(&stack, "sfx_1a", &spc_pref), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn sfx_resolver_cache_retries_after_transient_manifest_or_bank_read_error() {
        use std::os::unix::fs::PermissionsExt;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-sfx-retry-{nanos}"));
        fs::create_dir_all(dir.join("audio/sfx")).unwrap();
        fs::write(
            dir.join("mod.json"),
            r#"{"schema_version":1,"id":"sfx_retry_test","name":"SFX Retry Test","version":"0.1.0","kind":"base"}"#,
        )
        .unwrap();
        fs::write(dir.join("audio/sfx/sfx_driver.spc"), b"driver").unwrap();
        fs::write(
            dir.join("audio/sfx/sfx_samples.brr"),
            [0xB1, 1, 2, 3, 4, 5, 6, 7, 8],
        )
        .unwrap();
        let mut bank0 = vec![0u8; 0x100];
        bank0[0x00..0x02].copy_from_slice(&0x3300u16.to_le_bytes());
        let bank0_path = dir.join("audio/sfx/sfx_bank_0.bin");
        let manifest_path = dir.join("audio/sfx/sfx_banks.json");
        fs::write(&bank0_path, &bank0).unwrap();
        fs::write(
            &manifest_path,
            r#"{
              "driver_file":"sfx_driver.spc",
              "samples_file":"sfx_samples.brr",
              "samples_aram_addr":18176,
              "banks":[{"id":"sfx_bank_0","file":"sfx_bank_0.bin","aram_addr":12032}],
              "samples":[{"index":0,"start_aram":18176,"loop_aram":18176,"pitch":4096,"adsr":57599}]
            }"#,
        )
        .unwrap();
        let stack = ContentStack::mount([&dir]).expect("mount pack");
        let spc_pref = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };

        // 1. Transient unreadable manifest must not poison the cache.
        fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read_to_string(&manifest_path).is_err();
        if unreadable {
            let mut cache = SfxResolverCache::default();
            assert_eq!(cache.resolve(&stack, "sfx.cursor", &spc_pref), None);
            fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                cache.resolve(&stack, "sfx.cursor", &spc_pref),
                Some(ResolvedSfx::SpcBank { sfx_id: 0x00, .. })
            ));
        } else {
            fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        // 2. Transient unreadable bank falls back to BRR for that call, then recovers to SpcBank.
        fs::set_permissions(&bank0_path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&bank0_path).is_err() {
            let mut cache = SfxResolverCache::default();
            assert!(matches!(
                cache.resolve(&stack, "sfx.cursor", &spc_pref),
                Some(ResolvedSfx::BrrSample { .. })
            ));
            fs::set_permissions(&bank0_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                cache.resolve(&stack, "sfx.cursor", &spc_pref),
                Some(ResolvedSfx::SpcBank { sfx_id: 0x00, .. })
            ));
        } else {
            fs::set_permissions(&bank0_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
