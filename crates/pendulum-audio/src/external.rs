//! Game-specific synthesis feeding the shared audio sources.

use std::num::NonZeroU32;

use crate::SpcSynthesizer;
use crate::apu::SpcApu;
use kit_audio::{DecodedPcm, StereoStream};
use s_apu::{DSP_SAMPLE_RATE, Dsp, SpcError};

/// Start the synthesizer at its native rate. The stream requests only
/// whole stereo frames when playback reaches the end of a block.
pub fn spc_stream(bytes: &[u8]) -> Result<StereoStream, SpcError> {
    let mut apu = SpcApu::from_spc_bytes(bytes)?;
    Ok(StereoStream::new(
        NonZeroU32::new(DSP_SAMPLE_RATE).unwrap(),
        move |out| {
            apu.render_stereo(out);
        },
    ))
}

/// A corrupt snapshot still needs an infinite source for the live decoder.
pub fn silent_spc_stream() -> StereoStream {
    StereoStream::silent(NonZeroU32::new(DSP_SAMPLE_RATE).unwrap())
}

fn stereo_pcm(samples: Vec<f32>) -> DecodedPcm {
    DecodedPcm::new(2, DSP_SAMPLE_RATE, samples)
        .expect("the DSP always emits complete finite stereo frames")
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
    let mut seen_active = false;
    let mut seen_non_zero_env = false;
    let mut sent_kof = false;

    for frame in 0..max_frames {
        if !sent_kof && frame >= release_frame && release_frame > 0 {
            dsp.write_reg(0x5C, 0x01);
            sent_kof = true;
        }
        let [l, r] = dsp.step_sample(&mut aram);
        samples.push(f32::from(l) / 32_768.0);
        samples.push(f32::from(r) / 32_768.0);

        let active = dsp.voice_active(0);
        if active {
            seen_active = true;
        }
        let env = dsp.voice_env(0);
        if env > 0 {
            seen_non_zero_env = true;
        }
        if (seen_active && !active) || (seen_non_zero_env && env == 0) {
            break;
        }
    }

    trim_trailing_silence(&mut samples);
    stereo_pcm(samples)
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
    Ok(stereo_pcm(samples))
}

/// Renders one hardware N-SPC SFX sequence from a mounted sequence bank (`sfx_bank_0.bin` /
/// `sfx_bank_1.bin`) through the booted SPC700 audio driver (`sfx_driver.spc`) via CPUIO cmd `$18`.
pub fn render_spc_sfx_bank_pcm(
    driver_spc: &[u8],
    bank_bytes: &[u8],
    bank_aram_addr: u16,
    sfx_id: u8,
    max_frames: usize,
) -> Result<DecodedPcm, SpcError> {
    const DRIVER_BOOT_FRAMES: usize = 1_200;
    const ACK_WAIT_FRAMES: usize = 1_024;
    const SILENCE_STOP_FRAMES: usize = 2_048;
    const SFX_CMD_PLAY: u8 = 0x18;

    let mut apu = SpcApu::from_spc_bytes(driver_spc)?;
    let dst = usize::from(bank_aram_addr);
    let copy_len = bank_bytes.len().min(65_536usize.saturating_sub(dst));
    apu.cpu_mut().aram[dst..dst + copy_len].copy_from_slice(&bank_bytes[..copy_len]);

    // Step the driver through its reset sequence so Timers, DIR, and MVOL settle into the poll loop.
    for _ in 0..DRIVER_BOOT_FRAMES {
        let _ = apu.cpu_mut().step_dsp_frame();
    }

    // Trigger SFX command $18 (SFX ID in $F5, center pan $80 in $F6, full volume $7F in $F7).
    apu.cpu_mut().write_cpu_port(1, sfx_id);
    apu.cpu_mut().write_cpu_port(2, 0x80);
    apu.cpu_mut().write_cpu_port(3, 0x7F);
    apu.cpu_mut().write_cpu_port(0, SFX_CMD_PLAY);

    let mut samples = Vec::with_capacity(max_frames.min(DSP_SAMPLE_RATE as usize * 4) * 2);
    let mut acked = false;
    let mut seen_audible = false;
    let mut silent_run = 0usize;

    for frame in 0..max_frames {
        let [l, r] = apu.cpu_mut().step_dsp_frame();
        if !acked && (apu.cpu().read_cpu_port(0) == SFX_CMD_PLAY || frame >= ACK_WAIT_FRAMES) {
            apu.cpu_mut().write_cpu_port(0, 0x00);
            acked = true;
        }
        let lf = f32::from(l) / 32_768.0;
        let rf = f32::from(r) / 32_768.0;
        samples.push(lf);
        samples.push(rf);

        if lf.abs() >= 1e-4 || rf.abs() >= 1e-4 {
            seen_audible = true;
            silent_run = 0;
        } else if seen_audible {
            silent_run += 1;
            if silent_run >= SILENCE_STOP_FRAMES {
                break;
            }
        }
    }

    trim_trailing_silence(&mut samples);
    Ok(stereo_pcm(samples))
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
    use crate::apu::spc_file_to_bytes;
    use kit_audio::{ExternalMusicSource, Source, decode_audio_bytes};
    use s_apu::SpcFile;
    use std::fs;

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
        assert_eq!(decoded.channels(), 1);
        assert_eq!(decoded.sample_rate(), 22_050);
        assert_eq!(decoded.samples().len(), 512);
        assert!(decoded.samples().iter().any(|&s| s.abs() > 0.1));
    }

    #[test]
    fn renders_non_looping_brr_sfx_into_finite_audible_pcm() {
        let mut brr = [0u8; 18];
        brr[0] = 11 << 4;
        brr[1..9].copy_from_slice(&[0x6A; 8]);
        brr[9] = (10 << 4) | 0x01; // End flag set, no loop
        brr[10..18].copy_from_slice(&[0x3D; 8]);

        let pcm = render_brr_sample_pcm(&brr, 0, 0, 0x1000, 0xE0FF, 8_000);
        assert_eq!(pcm.channels(), 2);
        assert_eq!(pcm.sample_rate(), DSP_SAMPLE_RATE);
        assert!(!pcm.samples().is_empty());
        assert!(pcm.samples().len() < 8_000 * 2);
    }

    #[test]
    fn spc_sample_source_handles_valid_and_silent_streams() {
        let silent = silent_spc_stream();
        let zeros: Vec<f32> = silent.take(64).collect();
        assert_eq!(zeros, vec![0.0; 64]);

        let invalid = spc_stream(&[0u8; 10]);
        assert!(invalid.is_err());

        let blank_spc = spc_file_to_bytes(&SpcFile::default());
        let source = spc_stream(&blank_spc).expect("valid empty spc");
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

    #[test]
    fn renders_spc_sfx_bank_entry_via_cpuio_command_18() {
        let mut spc = SpcFile::default();
        // Clean-room SPC700 mini-driver at $0200:
        // Poll $F4 for command $18, echo $18 back to $F4, read SFX ID from $F5,
        // look up pitch multiplier from bank at $2F00 + id*4, key on voice 0 with non-looping BRR, then park.
        #[rustfmt::skip]
        let driver: &[u8] = &[
            // poll: MOV A, $F4 ; CMP A, #$18 ; BNE poll
            0xE4, 0xF4, 0x68, 0x18, 0xD0, 0xFA,
            // MOV $F4, A (acknowledge command $18)
            0xC4, 0xF4,
            // MOV A, $F5 ; ASL A ; ASL A ; MOV X, A
            0xE4, 0xF5, 0x1C, 0x1C, 0x5D,
            // MOV A, !$2F00+X ; MOV $02, A (pitch lo from bank)
            0xF5, 0x00, 0x2F, 0xC4, 0x02,
            // MOV A, !$2F01+X ; MOV $03, A (pitch hi from bank)
            0xF5, 0x01, 0x2F, 0xC4, 0x03,
            // Configure DSP: DIR=$1E, MVOL=$7F/$7F, FLG=$20, V0 VOL=$7F/$7F, PITCH=$02/$03, SRCN=0, GAIN=$7F, KON=1
            0x8F, 0x5D, 0xF2, 0x8F, 0x1E, 0xF3,
            0x8F, 0x0C, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x1C, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x6C, 0xF2, 0x8F, 0x20, 0xF3,
            0x8F, 0x00, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x01, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x02, 0xF2, 0xFA, 0x02, 0xF3,
        ];
        #[rustfmt::skip]
        let driver_tail: [u8; 27] = [
            0x8F, 0x03, 0xF2, 0xFA, 0x03, 0xF3,
            0x8F, 0x04, 0xF2, 0x8F, 0x00, 0xF3,
            0x8F, 0x05, 0xF2, 0x8F, 0x00, 0xF3,
            0x8F, 0x07, 0xF2, 0x8F, 0x7F, 0xF3,
            0x8F, 0x4C, 0xF2,
        ];
        #[rustfmt::skip]
        let driver_end: [u8; 5] = [
            0x8F, 0x01, 0xF3,
            0x2F, 0xFE, // BRA -2
        ];
        spc.pc = 0x0200;
        spc.dsp_regs[0x6C] = 0x20; // disable echo buffer writes during boot
        let mut cursor = 0x0200usize;
        for chunk in [driver, &driver_tail[..], &driver_end[..]] {
            spc.aram[cursor..cursor + chunk.len()].copy_from_slice(chunk);
            cursor += chunk.len();
        }
        // Sample dir entry 0 -> non-looping 2-block BRR at $4700.
        spc.aram[0x1E00..0x1E04].copy_from_slice(&[0x00, 0x47, 0x00, 0x47]);
        spc.aram[0x4700] = 11 << 4;
        spc.aram[0x4701..0x4709].copy_from_slice(&[0x6A; 8]);
        spc.aram[0x4709] = (10 << 4) | 0x01; // end flag, no loop
        spc.aram[0x470A..0x4712].copy_from_slice(&[0x3D; 8]);

        // SFX bank mounted at $2F00: entry 3 stores pitch 0x0800.
        let mut bank = vec![0u8; 32];
        bank[3 * 4..3 * 4 + 2].copy_from_slice(&0x0800u16.to_le_bytes());

        let pcm = render_spc_sfx_bank_pcm(&spc_file_to_bytes(&spc), &bank, 0x2F00, 3, 8_000)
            .expect("render spc sfx bank entry");
        assert_eq!(pcm.channels(), 2);
        assert_eq!(pcm.sample_rate(), DSP_SAMPLE_RATE);
        assert!(!pcm.samples().is_empty());
        let peak = pcm.samples().iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(peak > 0.05 && peak <= 1.0, "unexpected peak {peak}");
    }
}
