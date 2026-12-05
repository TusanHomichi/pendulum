use std::path::PathBuf;

use pendulum_core::ContentStack;
use pendulum_schema::{AudioSettings, AudioSource};

/// Resolved audio asset path and playback mode for a logical track or SFX ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTrack {
    Spc(PathBuf),
    External(PathBuf),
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

/// Resolves logical music/SFX IDs against mounted packs according to player settings.
pub struct AudioRouter;

impl AudioRouter {
    pub fn gains(settings: &AudioSettings) -> ChannelGains {
        let master = f32::from(settings.master_volume.min(100)) / 100.0;
        let music = master * (f32::from(settings.music_volume.min(100)) / 100.0);
        let sfx = master * (f32::from(settings.sfx_volume.min(100)) / 100.0);
        let ambient = master * (f32::from(settings.ambient_volume.min(100)) / 100.0);
        ChannelGains {
            music,
            sfx,
            ambient,
        }
    }

    pub fn resolve_music(
        stack: &ContentStack,
        track_id: &str,
        settings: &AudioSettings,
    ) -> Option<ResolvedTrack> {
        let external = ["ogg", "flac", "wav"]
            .into_iter()
            .find_map(|ext| stack.resolve_file(format!("assets/audio/music/{track_id}.{ext}")))
            .map(ResolvedTrack::External);
        let spc = stack
            .resolve_file(format!("assets/audio/music/{track_id}.spc"))
            .map(ResolvedTrack::Spc);

        match settings.source {
            AudioSource::AuthenticSpc => spc.or(external),
            AudioSource::ModOverride => external.or(spc),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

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
        fs::create_dir_all(dir.join("assets/audio/music")).unwrap();
        fs::write(
            dir.join("pack.json"),
            r#"{"id":"audio_test","name":"Audio Test","version":"0.1.0","author":"Test"}"#,
        )
        .unwrap();
        fs::write(dir.join("assets/audio/music/town.spc"), b"spc").unwrap();
        fs::write(dir.join("assets/audio/music/town.ogg"), b"ogg").unwrap();

        let stack = ContentStack::mount([&dir]).expect("mount pack");

        let spc_pref = AudioSettings {
            source: AudioSource::AuthenticSpc,
            ..AudioSettings::default()
        };
        assert!(matches!(
            AudioRouter::resolve_music(&stack, "town", &spc_pref),
            Some(ResolvedTrack::Spc(_))
        ));

        let mod_pref = AudioSettings {
            source: AudioSource::ModOverride,
            ..AudioSettings::default()
        };
        assert!(matches!(
            AudioRouter::resolve_music(&stack, "town", &mod_pref),
            Some(ResolvedTrack::External(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
