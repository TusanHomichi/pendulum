use std::fs;
use std::io::{BufReader, Cursor};
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rodio::Source;
use thiserror::Error;

use crate::SpcSynthesizer;
use crate::dsp::{DSP_SAMPLE_RATE, Dsp};
use crate::spc_file::SpcError;
use crate::spc700::SpcApu;

const CHUNK_FLOATS: usize = 1024;

/// Errors returned while loading or decoding `.spc`, `.ogg`, `.flac`, or `.wav` audio.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("audio I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Spc(#[from] SpcError),
    #[error("failed to decode audio stream: {0}")]
    Decode(String),
}

/// Decoded interleaved floating-point PCM buffer ready for client playback or caching.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedPcm {
    pub channels: u16,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

/// Decodes raw `.ogg`, `.flac`, or `.wav` bytes into interleaved 32-bit float PCM.
pub fn decode_audio_bytes(bytes: &[u8]) -> Result<DecodedPcm, AudioError> {
    let decoder = rodio::Decoder::builder()
        .with_byte_len(bytes.len() as u64)
        .with_data(Cursor::new(bytes.to_vec()))
        .build()
        .map_err(|err| AudioError::Decode(err.to_string()))?;

    let channels = decoder.channels().get();
    let sample_rate = decoder.sample_rate().get();
    let samples = decoder.collect();
    Ok(DecodedPcm {
        channels,
        sample_rate,
        samples,
    })
}

/// Loads and decodes an `.ogg`, `.flac`, or `.wav` file from disk.
pub fn decode_audio_file(path: &Path) -> Result<DecodedPcm, AudioError> {
    let bytes = fs::read(path).map_err(|source| AudioError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    decode_audio_bytes(&bytes)
}

/// Infinite 32 kHz stereo streaming [`rodio::Source`] backed by a pure-Rust [`SpcApu`].
pub struct SpcSampleSource {
    apu: Option<Box<SpcApu>>,
    chunk: [f32; CHUNK_FLOATS],
    cursor: usize,
}

impl SpcSampleSource {
    /// Parses `bytes` and constructs a ready-to-stream SPC700/S-DSP playback iterator.
    pub fn from_spc_bytes(bytes: &[u8]) -> Result<Self, SpcError> {
        let apu = SpcApu::from_spc_bytes(bytes)?;
        Ok(Self {
            apu: Some(Box::new(apu)),
            chunk: [0.0; CHUNK_FLOATS],
            cursor: CHUNK_FLOATS,
        })
    }

    /// Creates a silent 32 kHz stereo stream used as a non-panicking fallback if an asset is corrupt.
    pub fn silent() -> Self {
        Self {
            apu: None,
            chunk: [0.0; CHUNK_FLOATS],
            cursor: 0,
        }
    }
}

impl Iterator for SpcSampleSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor >= CHUNK_FLOATS {
            if let Some(apu) = &mut self.apu {
                apu.render_stereo(&mut self.chunk);
            } else {
                self.chunk.fill(0.0);
            }
            self.cursor = 0;
        }
        let sample = self.chunk[self.cursor];
        self.cursor += 1;
        Some(sample)
    }
}

impl Source for SpcSampleSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(2).expect("stereo channels non-zero")
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(DSP_SAMPLE_RATE).expect("DSP sample rate non-zero")
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Finite or looping [`rodio::Source`] backed by decoded interleaved [`DecodedPcm`] samples.
pub struct PcmSampleSource {
    pcm: Arc<DecodedPcm>,
    cursor: usize,
    looping: bool,
}

impl PcmSampleSource {
    pub fn new(pcm: Arc<DecodedPcm>, looping: bool) -> Self {
        Self {
            pcm,
            cursor: 0,
            looping,
        }
    }
}

impl Iterator for PcmSampleSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pcm.samples.is_empty() {
            return None;
        }
        if self.cursor >= self.pcm.samples.len() {
            if self.looping {
                self.cursor = 0;
            } else {
                return None;
            }
        }
        let sample = self.pcm.samples[self.cursor];
        self.cursor += 1;
        Some(sample)
    }
}

impl Source for PcmSampleSource {
    fn current_span_len(&self) -> Option<usize> {
        if self.pcm.samples.is_empty() || (!self.looping && self.cursor >= self.pcm.samples.len()) {
            Some(0)
        } else if self.looping {
            None
        } else {
            Some(self.pcm.samples.len())
        }
    }

    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(self.pcm.channels.max(1)).expect("channels non-zero")
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(self.pcm.sample_rate.max(1)).expect("sample rate non-zero")
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Streaming looped [`rodio::Source`] backed by an on-disk `.ogg`, `.flac`, or `.wav` file.
pub struct ExternalMusicSource {
    decoder: Option<rodio::decoder::LoopedDecoder<BufReader<fs::File>>>,
}

impl ExternalMusicSource {
    /// Opens `path` and validates its format for bounded-memory looped streaming.
    pub fn open(path: &Path) -> Result<Self, AudioError> {
        let file = fs::File::open(path).map_err(|source| AudioError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let byte_len = file
            .metadata()
            .map_err(|source| AudioError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        let mut builder = rodio::Decoder::builder()
            .with_data(BufReader::new(file))
            .with_byte_len(byte_len)
            .with_seekable(true);
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            builder = builder.with_hint(ext);
        }
        let decoder = builder
            .build_looped()
            .map_err(|err| AudioError::Decode(err.to_string()))?;
        Ok(Self {
            decoder: Some(decoder),
        })
    }

    /// Creates a non-panicking ended fallback stream if a track becomes unavailable.
    pub fn silent() -> Self {
        Self { decoder: None }
    }
}

impl Iterator for ExternalMusicSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        self.decoder.as_mut()?.next()
    }
}

impl Source for ExternalMusicSource {
    fn current_span_len(&self) -> Option<usize> {
        self.decoder
            .as_ref()
            .map_or(Some(0), Source::current_span_len)
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.decoder.as_ref().map_or_else(
            || NonZero::new(2).expect("stereo channels non-zero"),
            Source::channels,
        )
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.decoder.as_ref().map_or_else(
            || NonZero::new(44_100).expect("sample rate non-zero"),
            Source::sample_rate,
        )
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Renders one extracted BRR SFX sample entry through the pure-Rust [`Dsp`] into stereo PCM.
pub fn render_brr_sample_pcm(
    brr_bytes: &[u8],
    start_offset: usize,
    loop_offset: usize,
    pitch: u16,
    adsr: u16,
    max_frames: usize,
) -> DecodedPcm {
    let mut aram = [0u8; 65_536];
    let base_aram = 0x4700usize;
    let copy_len = brr_bytes.len().min(aram.len() - base_aram);
    aram[base_aram..base_aram + copy_len].copy_from_slice(&brr_bytes[..copy_len]);

    let start_aram = (base_aram.saturating_add(start_offset).min(0xFFFF)) as u16;
    let loop_aram = (base_aram.saturating_add(loop_offset).min(0xFFFF)) as u16;
    aram[0x1E00..0x1E02].copy_from_slice(&start_aram.to_le_bytes());
    aram[0x1E02..0x1E04].copy_from_slice(&loop_aram.to_le_bytes());

    let mut dsp = Dsp::new();
    dsp.write_reg(0x5D, 0x1E);
    dsp.write_reg(0x0C, 0x7F);
    dsp.write_reg(0x1C, 0x7F);
    dsp.write_reg(0x6C, 0x20);
    dsp.write_reg(0x00, 0x7F);
    dsp.write_reg(0x01, 0x7F);
    let [p_lo, p_hi] = (pitch & 0x3FFF).max(0x0080).to_le_bytes();
    dsp.write_reg(0x02, p_lo);
    dsp.write_reg(0x03, p_hi);
    dsp.write_reg(0x04, 0x00);

    let [a1, a2] = adsr.to_le_bytes();
    if (a1 & 0x80) != 0 {
        dsp.write_reg(0x05, a1);
        dsp.write_reg(0x06, a2);
    } else {
        dsp.write_reg(0x05, 0x00);
        dsp.write_reg(0x07, 0x7F);
    }
    dsp.write_reg(0x4C, 0x01);

    let mut samples = Vec::with_capacity(max_frames.min(DSP_SAMPLE_RATE as usize * 4) * 2);
    let release_frame = (max_frames * 3) / 4;
    let mut seen_non_zero_env = false;
    let mut sent_kof = false;

    for frame in 0..max_frames {
        if !sent_kof && frame >= release_frame && release_frame > 0 {
            dsp.write_reg(0x5C, 0x01);
            sent_kof = true;
        }
        let (l, r) = dsp.step_sample(&mut aram);
        samples.push(f32::from(l) / 32_768.0);
        samples.push(f32::from(r) / 32_768.0);

        let env = dsp.voice_env(0);
        if env > 0 {
            seen_non_zero_env = true;
        }
        if !dsp.voice_active(0) || (seen_non_zero_env && env == 0) {
            break;
        }
    }

    trim_trailing_silence(&mut samples);
    DecodedPcm {
        channels: 2,
        sample_rate: DSP_SAMPLE_RATE,
        samples,
    }
}

/// Renders a standalone one-shot `.spc` sound effect into a bounded stereo PCM buffer.
pub fn render_spc_one_shot_pcm(
    spc_bytes: &[u8],
    max_frames: usize,
) -> Result<DecodedPcm, SpcError> {
    let mut apu = SpcApu::from_spc_bytes(spc_bytes)?;
    let mut samples = vec![0.0f32; max_frames * 2];
    apu.render_stereo(&mut samples);
    trim_trailing_silence(&mut samples);
    Ok(DecodedPcm {
        channels: 2,
        sample_rate: DSP_SAMPLE_RATE,
        samples,
    })
}

fn trim_trailing_silence(interleaved_stereo: &mut Vec<f32>) {
    let last_audible_pair = interleaved_stereo
        .as_chunks::<2>()
        .0
        .iter()
        .rposition(|pair| pair[0].abs() >= 1e-4 || pair[1].abs() >= 1e-4);
    match last_audible_pair {
        Some(idx) => {
            let keep_len = ((idx + 32) * 2).min(interleaved_stereo.len());
            interleaved_stereo.truncate(keep_len);
        }
        None => interleaved_stereo.clear(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spc_file::SpcFile;

    #[test]
    fn decodes_wav_bytes_via_pure_rust_decoder() {
        let mut wav_bytes = Vec::with_capacity(44 + 512 * 2);
        let data_len = (512 * 2) as u32;
        wav_bytes.extend_from_slice(b"RIFF");
        wav_bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav_bytes.extend_from_slice(b"WAVEfmt ");
        wav_bytes.extend_from_slice(&16u32.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&22_050u32.to_le_bytes());
        wav_bytes.extend_from_slice(&(22_050u32 * 2).to_le_bytes());
        wav_bytes.extend_from_slice(&2u16.to_le_bytes());
        wav_bytes.extend_from_slice(&16u16.to_le_bytes());
        wav_bytes.extend_from_slice(b"data");
        wav_bytes.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..512 {
            let s = ((i as f32 * 0.2).sin() * 12_000.0) as i16;
            wav_bytes.extend_from_slice(&s.to_le_bytes());
        }

        let decoded = decode_audio_bytes(&wav_bytes).expect("decode wav bytes");
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.sample_rate, 22_050);
        assert_eq!(decoded.samples.len(), 512);
        assert!(decoded.samples.iter().any(|&s| s.abs() > 0.1));
    }

    #[test]
    fn renders_non_looping_brr_sfx_into_finite_audible_pcm() {
        let mut brr = [0u8; 18];
        brr[0] = 11 << 4;
        brr[1..9].copy_from_slice(&[0x6A; 8]);
        brr[9] = (10 << 4) | 0x01; // End flag set, no loop
        brr[10..18].copy_from_slice(&[0x3D; 8]);

        let pcm = render_brr_sample_pcm(&brr, 0, 0, 0x1000, 0xE0FF, 8_000);
        assert_eq!(pcm.channels, 2);
        assert_eq!(pcm.sample_rate, DSP_SAMPLE_RATE);
        assert!(!pcm.samples.is_empty());
        assert!(pcm.samples.len() < 8_000 * 2);
    }

    #[test]
    fn spc_sample_source_handles_valid_and_silent_streams() {
        let silent = SpcSampleSource::silent();
        let zeros: Vec<f32> = silent.take(64).collect();
        assert_eq!(zeros, vec![0.0; 64]);

        let invalid = SpcSampleSource::from_spc_bytes(&[0u8; 10]);
        assert!(invalid.is_err());

        let blank_spc = SpcFile::default().to_bytes();
        let source = SpcSampleSource::from_spc_bytes(&blank_spc).expect("valid empty spc");
        assert_eq!(source.channels().get(), 2);
        assert_eq!(source.sample_rate().get(), DSP_SAMPLE_RATE);
    }

    #[test]
    fn external_music_source_streams_and_loops_from_disk() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pendulum-ext-stream-{nanos}"));
        fs::create_dir_all(&root).expect("create temp dir");
        let wav_path = root.join("loop.wav");
        let wav_bytes =
            crate::sandbox_synth::encode_wav_pcm16_mono(&[1_000, -1_000, 2_000, -2_000], 22_050);
        fs::write(&wav_path, wav_bytes).expect("write wav");

        let source = ExternalMusicSource::open(&wav_path).expect("open external wav stream");
        assert_eq!(source.channels().get(), 1);
        assert_eq!(source.sample_rate().get(), 22_050);
        let samples: Vec<f32> = source.take(12).collect();
        assert_eq!(samples.len(), 12);
        assert!(samples.iter().any(|&s| s.abs() > 0.01));
        for i in 0..8 {
            assert!(
                (samples[i] - samples[i + 4]).abs() < 1e-6,
                "expected looped disk stream at index {i}: {} vs {}",
                samples[i],
                samples[i + 4]
            );
        }

        assert!(ExternalMusicSource::open(&root.join("missing.wav")).is_err());
        assert!(ExternalMusicSource::silent().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
