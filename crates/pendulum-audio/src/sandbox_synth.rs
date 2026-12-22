use std::collections::BTreeMap;
use std::f32::consts::TAU;

use s_apu::SpcFile;

use crate::apu::spc_file_to_bytes;

const WAV_SAMPLE_RATE: u32 = 22_050;
const DIR_ARAM_PAGE: u8 = 0x1E;
const BRR_BASE_ARAM: u16 = 0x2000;
const SEQ_ARAM_BASE: u16 = 0x3000;

struct SpcAsm {
    origin: u16,
    code: Vec<u8>,
    labels: BTreeMap<&'static str, u16>,
    rel_fixups: Vec<(usize, &'static str)>,
    abs_fixups: Vec<(usize, &'static str)>,
}

impl SpcAsm {
    fn new(origin: u16) -> Self {
        Self {
            origin,
            code: Vec::new(),
            labels: BTreeMap::new(),
            rel_fixups: Vec::new(),
            abs_fixups: Vec::new(),
        }
    }

    fn pc(&self) -> u16 {
        self.origin.wrapping_add(self.code.len() as u16)
    }

    fn label(&mut self, name: &'static str) {
        self.labels.insert(name, self.pc());
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn mov_dp_imm(&mut self, dp: u8, imm: u8) {
        self.emit(&[0x8F, imm, dp]);
    }

    fn dsp_write(&mut self, reg: u8, val: u8) {
        self.mov_dp_imm(0xF2, reg);
        self.mov_dp_imm(0xF3, val);
    }

    fn branch(&mut self, opcode: u8, target: &'static str) {
        self.code.push(opcode);
        self.rel_fixups.push((self.code.len(), target));
        self.code.push(0);
    }

    fn jmp_abs(&mut self, target: &'static str) {
        self.code.push(0x5F);
        self.abs_fixups.push((self.code.len(), target));
        self.code.extend_from_slice(&[0, 0]);
    }

    fn finish(mut self) -> Vec<u8> {
        for (pos, name) in self.rel_fixups {
            let target = self.labels[name];
            let next_pc = self.origin.wrapping_add((pos + 1) as u16);
            let rel = target.wrapping_sub(next_pc) as i16 as i8;
            self.code[pos] = rel as u8;
        }
        for (pos, name) in self.abs_fixups {
            let target = self.labels[name].to_le_bytes();
            self.code[pos] = target[0];
            self.code[pos + 1] = target[1];
        }
        self.code
    }
}

/// Encodes one 16-sample single-cycle waveform into a 9-byte looping SNES BRR block.
pub fn encode_brr_loop(samples_16: &[i16; 16]) -> [u8; 9] {
    let max_abs = samples_16
        .iter()
        .map(|&s| i32::from(s).abs())
        .max()
        .unwrap_or(0);
    // Find shift in 0..=12 whose decoded output `((nibble << shift) >> 1)` fits cleanly in -8..=7.
    let mut best_shift = 12u8;
    for shift in (0u8..=12).rev() {
        let max_repr = if shift == 0 { 3 } else { 7 << (shift - 1) };
        if max_abs <= max_repr {
            best_shift = shift;
        }
    }

    let mut block = [0u8; 9];
    block[0] = (best_shift << 4) | 0x03; // filter 0, loop=1, end=1
    for i in 0..8 {
        let hi = quantize_brr_nibble(samples_16[i * 2], best_shift);
        let lo = quantize_brr_nibble(samples_16[i * 2 + 1], best_shift);
        block[1 + i] = ((hi as u8) << 4) | ((lo as u8) & 0x0F);
    }
    block
}

fn quantize_brr_nibble(sample: i16, shift: u8) -> i8 {
    let denom = if shift == 0 {
        1.0
    } else {
        f32::from(1i16 << (shift - 1))
    };
    let q = if shift == 0 {
        f32::from(sample) * 2.0
    } else {
        f32::from(sample) / denom
    };
    (q.round() as i32).clamp(-8, 7) as i8
}

fn pitch_for_hz(hz: f32) -> u16 {
    if hz <= 0.0 {
        0
    } else {
        // Keep high byte non-zero (>= 0x0100) so the sequencer treats hi==0 cleanly as rest.
        ((hz * 2.048).round() as i32).clamp(0x0100, 0x3FFF) as u16
    }
}

fn build_wave_brr_banks() -> [(usize, [u8; 9]); 3] {
    let mut warm_tri = [0i16; 16];
    let mut chime_wave = [0i16; 16];
    let mut bass_wave = [0i16; 16];

    for i in 0..16 {
        let phase = (i as f32) / 16.0;
        let tri = 1.0 - 4.0 * ((phase - 0.5).abs() - 0.25).abs();
        let sine = (phase * TAU).sin();
        warm_tri[i] = ((0.65 * sine + 0.35 * tri) * 12_500.0) as i16;
        chime_wave[i] = ((0.6 * (phase * TAU).sin() + 0.4 * (phase * 2.0 * TAU).sin()) * 12_000.0)
            .clamp(-14_000.0, 14_000.0) as i16;
        bass_wave[i] = ((0.7 * (phase * TAU).sin() + 0.3 * if phase < 0.5 { 1.0 } else { -1.0 })
            * 13_000.0) as i16;
    }

    [
        (0, encode_brr_loop(&warm_tri)),
        (1, encode_brr_loop(&chime_wave)),
        (2, encode_brr_loop(&bass_wave)),
    ]
}

fn build_sequencer_spc(
    title: &str,
    lead_srcn: u8,
    tempo_divider: u8,
    notes: &[(f32, f32)],
) -> Vec<u8> {
    let step_count = notes.len().min(64);
    let mut spc = SpcFile {
        pc: 0x0200,
        sp: 0xEF,
        psw: 0x02,
        ..SpcFile::default()
    };
    spc.set_title(title);

    for (idx, brr) in build_wave_brr_banks() {
        let brr_addr = BRR_BASE_ARAM + (idx as u16) * 0x10;
        let dir_off = usize::from(DIR_ARAM_PAGE) * 0x100 + idx * 4;
        spc.aram[dir_off..dir_off + 2].copy_from_slice(&brr_addr.to_le_bytes());
        spc.aram[dir_off + 2..dir_off + 4].copy_from_slice(&brr_addr.to_le_bytes());
        let addr_usize = usize::from(brr_addr);
        spc.aram[addr_usize..addr_usize + 9].copy_from_slice(&brr);
    }

    // Store sequence bytes at SEQ_ARAM_BASE: 4 bytes per step [lead_lo, lead_hi, bass_lo, bass_hi].
    for (idx, &(lead_hz, bass_hz)) in notes.iter().take(step_count).enumerate() {
        let [ll, lh] = pitch_for_hz(lead_hz).to_le_bytes();
        let [bl, bh] = pitch_for_hz(bass_hz).to_le_bytes();
        let off = usize::from(SEQ_ARAM_BASE) + idx * 4;
        spc.aram[off] = ll;
        spc.aram[off + 1] = lh;
        spc.aram[off + 2] = bl;
        spc.aram[off + 3] = bh;
    }

    // Build original clean-room SPC700 sequencer starting at $0200.
    // DP $00 = step_byte_offset (0..step_count*4, step by 4), DP $01 = tick_counter,
    // DP $02 = kon_mask, DP $03 = kof_mask.
    let mut asm = SpcAsm::new(0x0200);
    asm.dsp_write(0x5D, DIR_ARAM_PAGE);
    asm.dsp_write(0x0C, 0x6F); // MVOLL
    asm.dsp_write(0x1C, 0x6F); // MVOLR
    asm.dsp_write(0x2C, 0x1C); // EVOLL
    asm.dsp_write(0x3C, 0x1C); // EVOLR
    asm.dsp_write(0x6D, 0xE0); // ESA = $E000
    asm.dsp_write(0x7D, 0x01); // EDL = 2 KiB
    asm.dsp_write(0x0D, 0x26); // EFB
    asm.dsp_write(0x0F, 0x50); // FIR C0
    asm.dsp_write(0x1F, 0x28); // FIR C1
    asm.dsp_write(0x4D, 0x01); // Echo on voice 0
    // Voice 0 (lead melody)
    asm.dsp_write(0x00, 0x58);
    asm.dsp_write(0x01, 0x52);
    asm.dsp_write(0x04, lead_srcn);
    asm.dsp_write(0x05, 0xCF);
    asm.dsp_write(0x06, 0x6C);
    // Voice 1 (bass)
    asm.dsp_write(0x10, 0x48);
    asm.dsp_write(0x11, 0x4E);
    asm.dsp_write(0x14, 2);
    asm.dsp_write(0x15, 0xBF);
    asm.dsp_write(0x16, 0x8E);
    asm.dsp_write(0x6C, 0x00); // Unmute DSP & enable echo

    asm.mov_dp_imm(0x00, 0);
    asm.mov_dp_imm(0x01, 1); // Trigger first step right away
    asm.mov_dp_imm(0xFA, 240); // Timer 0 period = 30ms (33.3 Hz)
    asm.mov_dp_imm(0xF1, 0x01); // Enable Timer 0

    asm.label("wait_tick");
    asm.emit(&[0xE4, 0xFD]); // MOV A, $FD
    asm.branch(0xF0, "wait_tick"); // BEQ wait_tick
    asm.emit(&[0x6E, 0x01]); // DBNZ $01, wait_tick
    asm.rel_fixups.push((asm.code.len(), "wait_tick"));
    asm.code.push(0);

    asm.mov_dp_imm(0x01, tempo_divider.max(1));
    asm.mov_dp_imm(0x02, 0x00); // clear KON mask
    asm.mov_dp_imm(0x03, 0x00); // clear KOF mask
    asm.emit(&[0xF8, 0x00]); // MOV X, $00

    // Load lead pitch (X .. X+1): key off Voice 0 when high byte == 0; otherwise write pitch & key on
    asm.emit(&[0xF5, SEQ_ARAM_BASE as u8, (SEQ_ARAM_BASE >> 8) as u8]); // MOV A, !$3000+X (lo)
    asm.emit(&[0xFD]); // MOV Y, A
    asm.emit(&[0x3D]); // INC X
    asm.emit(&[0xF5, SEQ_ARAM_BASE as u8, (SEQ_ARAM_BASE >> 8) as u8]); // MOV A, !$3000+X (hi)
    asm.branch(0xF0, "rest_v0"); // BEQ rest_v0
    asm.mov_dp_imm(0xF2, 0x03); // V0PITCHH
    asm.emit(&[0xC4, 0xF3]); // MOV $F3, A
    asm.mov_dp_imm(0xF2, 0x02); // V0PITCHL
    asm.emit(&[0xCB, 0xF3]); // MOV $F3, Y
    asm.emit(&[0x02, 0x02]); // SET1 $02.0 (KON voice 0)
    asm.branch(0x2F, "done_v0"); // BRA done_v0
    asm.label("rest_v0");
    asm.emit(&[0x02, 0x03]); // SET1 $03.0 (KOF voice 0)
    asm.label("done_v0");
    asm.emit(&[0x3D]); // INC X

    // Load bass pitch -> Voice 1: key off when high byte == 0; otherwise write pitch & key on
    asm.emit(&[0xF5, SEQ_ARAM_BASE as u8, (SEQ_ARAM_BASE >> 8) as u8]); // MOV A, !$3000+X (lo)
    asm.emit(&[0xFD]); // MOV Y, A
    asm.emit(&[0x3D]); // INC X
    asm.emit(&[0xF5, SEQ_ARAM_BASE as u8, (SEQ_ARAM_BASE >> 8) as u8]); // MOV A, !$3000+X (hi)
    asm.branch(0xF0, "rest_v1"); // BEQ rest_v1
    asm.mov_dp_imm(0xF2, 0x13); // V1PITCHH
    asm.emit(&[0xC4, 0xF3]); // MOV $F3, A
    asm.mov_dp_imm(0xF2, 0x12); // V1PITCHL
    asm.emit(&[0xCB, 0xF3]); // MOV $F3, Y
    asm.emit(&[0x22, 0x02]); // SET1 $02.1 (KON voice 1)
    asm.branch(0x2F, "done_v1"); // BRA done_v1
    asm.label("rest_v1");
    asm.emit(&[0x22, 0x03]); // SET1 $03.1 (KOF voice 1)
    asm.label("done_v1");
    asm.emit(&[0x3D]); // INC X

    // Write KOF for resting voices before triggering KON for active voices
    asm.mov_dp_imm(0xF2, 0x5C);
    asm.emit(&[0xFA, 0x03, 0xF3]); // MOV $F3, $03 (KOF)
    asm.mov_dp_imm(0xF2, 0x4C);
    asm.emit(&[0xFA, 0x02, 0xF3]); // MOV $F3, $02 (KON)

    // Advance step offset X; wrap at step_count * 4
    asm.emit(&[0x7D]); // MOV A, X
    asm.emit(&[0x68, (step_count * 4) as u8]); // CMP A, #(step_count*4)
    asm.branch(0x90, "store_step"); // BCC store_step
    asm.emit(&[0xE8, 0x00]); // MOV A, #0
    asm.label("store_step");
    asm.emit(&[0xC4, 0x00]); // MOV $00, A
    asm.jmp_abs("wait_tick");

    let code = asm.finish();
    spc.aram[0x0200..0x0200 + code.len()].copy_from_slice(&code);
    spc_file_to_bytes(&spc)
}

/// Encodes a 16-bit mono PCM sample vector as a 22,050 Hz `.wav` file buffer.
pub fn encode_wav_pcm16_mono(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // Mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn synth_tone_wav(duration_ms: u32, mut f: impl FnMut(f32, f32) -> f32) -> Vec<u8> {
    let total = ((WAV_SAMPLE_RATE as usize) * (duration_ms as usize)) / 1000;
    let total_f = total.max(1) as f32;
    let mut samples = Vec::with_capacity(total);
    for idx in 0..total {
        let t = (idx as f32) / (WAV_SAMPLE_RATE as f32);
        let norm = (idx as f32) / total_f;
        let sample = (f(t, norm).clamp(-1.0, 1.0) * 26_000.0) as i16;
        samples.push(sample);
    }
    encode_wav_pcm16_mono(&samples, WAV_SAMPLE_RATE)
}

fn env_ad(norm: f32, attack_end: f32) -> f32 {
    if norm < attack_end {
        (norm / attack_end.max(1e-4)).clamp(0.0, 1.0)
    } else {
        ((1.0 - norm) / (1.0 - attack_end).max(1e-4))
            .clamp(0.0, 1.0)
            .powf(1.4)
    }
}

/// Generates all 100% original MIT audio assets for `packs/sandbox/audio/`.
pub fn generate_sandbox_audio_files() -> Vec<(String, Vec<u8>)> {
    // Original tranquil C-major/G-mixolydian town loop
    let square_notes: [(f32, f32); 16] = [
        (523.25, 130.81), // C5 / C3
        (659.25, 0.0),    // E5
        (783.99, 196.00), // G5 / G3
        (659.25, 0.0),    // E5
        (698.46, 174.61), // F5 / F3
        (587.33, 0.0),    // D5
        (659.25, 164.81), // E5 / E3
        (523.25, 0.0),    // C5
        (587.33, 146.83), // D5 / D3
        (783.99, 0.0),    // G5
        (880.00, 196.00), // A5 / G3
        (783.99, 0.0),    // G5
        (659.25, 164.81), // E5 / E3
        (587.33, 0.0),    // D5
        (523.25, 196.00), // C5 / G3
        (0.0, 0.0),       // breath
    ];

    // Original upbeat D-dorian festival loop
    let fairground_notes: [(f32, f32); 16] = [
        (587.33, 146.83), // D5 / D3
        (698.46, 0.0),    // F5
        (880.00, 220.00), // A5 / A3
        (1046.50, 0.0),   // C6
        (987.77, 196.00), // B5 / G3
        (880.00, 0.0),    // A5
        (783.99, 196.00), // G5 / G3
        (659.25, 0.0),    // E5
        (698.46, 174.61), // F5 / F3
        (880.00, 0.0),    // A5
        (783.99, 146.83), // G5 / D3
        (698.46, 0.0),    // F5
        (659.25, 164.81), // E5 / E3
        (587.33, 0.0),    // D5
        (659.25, 220.00), // E5 / A3
        (587.33, 0.0),    // D5
    ];

    // Original energetic E-minor tactical battle pulse
    let battle_notes: [(f32, f32); 16] = [
        (659.25, 164.81), // E5 / E3
        (783.99, 164.81), // G5 / E3
        (987.77, 196.00), // B5 / G3
        (783.99, 164.81), // G5 / E3
        (880.00, 220.00), // A5 / A3
        (783.99, 220.00), // G5 / A3
        (739.99, 185.00), // F#5 / F#3
        (659.25, 164.81), // E5 / E3
        (659.25, 146.83), // E5 / D3
        (880.00, 146.83), // A5 / D3
        (1046.50, 196.00),
        (987.77, 196.00),
        (880.00, 220.00),
        (783.99, 196.00),
        (739.99, 185.00),
        (987.77, 164.81),
    ];

    let mut files = vec![
        (
            "music/square_theme.spc".to_string(),
            build_sequencer_spc("Pendulum Clockwork Square", 0, 10, &square_notes),
        ),
        (
            "music/fairground_theme.spc".to_string(),
            build_sequencer_spc("Pendulum Fairground Plaza", 1, 7, &fairground_notes),
        ),
        (
            "music/battle_theme.spc".to_string(),
            build_sequencer_spc("Pendulum Gear Clash", 2, 5, &battle_notes),
        ),
    ];

    files.push((
        "sfx/cursor.wav".to_string(),
        synth_tone_wav(45, |t, u| {
            let freq = 880.0 + u * 260.0;
            (t * freq * TAU).sin() * env_ad(u, 0.08) * 0.6
        }),
    ));
    files.push((
        "sfx/buzzer.wav".to_string(),
        synth_tone_wav(160, |t, u| {
            let freq = if u < 0.45 { 155.0 } else { 118.0 };
            let sq = if (t * freq * TAU).sin() >= 0.0 {
                0.55
            } else {
                -0.55
            };
            (sq + 0.35 * (t * freq * 1.5 * TAU).sin()) * env_ad(u, 0.06) * 0.55
        }),
    ));
    files.push((
        "sfx/atb_ready.wav".to_string(),
        synth_tone_wav(180, |t, u| {
            let freq = if u < 0.4 { 880.0 } else { 1318.5 };
            ((t * freq * TAU).sin() + 0.35 * (t * freq * 2.0 * TAU).sin()) * env_ad(u, 0.05) * 0.65
        }),
    ));
    files.push((
        "sfx/attack.wav".to_string(),
        synth_tone_wav(130, |t, u| {
            let sweep = 620.0 * (1.0 - u * 0.72);
            ((t * sweep * TAU).sin() + 0.4 * ((t * sweep * 1.9 * TAU).sin().signum()))
                * env_ad(u, 0.04)
                * 0.75
        }),
    ));
    files.push((
        "sfx/tech.wav".to_string(),
        synth_tone_wav(320, |t, u| {
            let sweep = 420.0 + u * 780.0;
            ((t * sweep * TAU).sin() + 0.45 * (t * sweep * 1.5 * TAU).sin()) * env_ad(u, 0.08) * 0.7
        }),
    ));
    files.push((
        "sfx/heal.wav".to_string(),
        synth_tone_wav(360, |t, u| {
            let note = match (u * 4.0) as usize {
                0 => 523.25,
                1 => 659.25,
                2 => 783.99,
                _ => 1046.50,
            };
            ((t * note * TAU).sin() + 0.3 * (t * note * 2.0 * TAU).sin()) * env_ad(u, 0.05) * 0.65
        }),
    ));
    files.push((
        "sfx/enemy_hit.wav".to_string(),
        synth_tone_wav(150, |t, u| {
            let drop = 240.0 * (1.0 - u * 0.75);
            let gritty = ((t * 1730.0 * TAU).sin() * (1.0 - u)) * 0.28;
            ((t * drop * TAU).sin() * 0.7 + gritty) * env_ad(u, 0.03) * 0.8
        }),
    ));
    files.push((
        "sfx/join_chime.wav".to_string(),
        synth_tone_wav(480, |t, u| {
            let note = match (u * 4.0) as usize {
                0 => 523.25,
                1 => 659.25,
                2 => 783.99,
                _ => 1174.66,
            };
            ((t * note * TAU).sin() + 0.35 * (t * note * 2.0 * TAU).sin()) * env_ad(u, 0.04) * 0.65
        }),
    ));
    files.push((
        "sfx/portal_open.wav".to_string(),
        synth_tone_wav(720, |t, u| {
            let base = 220.0 + u * 440.0 + 35.0 * (t * 14.0 * TAU).sin();
            let harm = (t * base * TAU).sin() + 0.5 * (t * base * 1.498 * TAU).sin();
            harm * 0.55 * env_ad(u, 0.12)
        }),
    ));
    files.push((
        "sfx/victory.wav".to_string(),
        synth_tone_wav(680, |t, u| {
            let note = match (u * 5.0) as usize {
                0 => 523.25,
                1 => 587.33,
                2 => 659.25,
                3 => 783.99,
                _ => 1046.50,
            };
            ((t * note * TAU).sin() + 0.4 * (t * note * 2.0 * TAU).sin()) * env_ad(u, 0.03) * 0.65
        }),
    ));

    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SpcApu, SpcSynthesizer};

    #[test]
    fn sequencer_keys_off_voices_and_preserves_pitch_on_rest_steps() {
        let notes = [(440.0, 220.0), (0.0, 0.0), (523.25, 196.0)];
        let spc_bytes = build_sequencer_spc("Rest Test", 0, 1, &notes);
        let mut apu = SpcApu::from_spc_bytes(&spc_bytes).expect("parse generated spc");

        // Step 0 triggers at ~960 samples (30 ms Timer 0 tick). Render 1,200 frames to enter step 0.
        let mut buf = vec![0.0f32; 1_200 * 2];
        apu.render_stereo(&mut buf);
        assert!(apu.dsp().voice_active(0));
        assert!(apu.dsp().voice_active(1));
        assert_eq!(apu.dsp().read_reg(0x5C), 0x00);
        let v0_pitch_lo = apu.dsp().read_reg(0x02);
        let v1_pitch_lo = apu.dsp().read_reg(0x12);
        assert_ne!(v0_pitch_lo, 0);
        assert_ne!(v1_pitch_lo, 0);

        // Step 1 (rest) triggers at ~1,920 samples; Release reaches zero ~256 samples later.
        // Render 1,300 more frames (total 2,500 frames, still well before step 2 at ~2,880).
        let mut rest_buf = vec![0.0f32; 1_300 * 2];
        apu.render_stereo(&mut rest_buf);
        assert_eq!(
            apu.dsp().read_reg(0x5C),
            0x03,
            "expected KOF bits for both resting voices"
        );
        assert_eq!(
            apu.dsp().read_reg(0x02),
            v0_pitch_lo,
            "rest step must not overwrite voice 0 low pitch byte"
        );
        assert_eq!(
            apu.dsp().read_reg(0x12),
            v1_pitch_lo,
            "rest step must not overwrite voice 1 low pitch byte"
        );
        assert!(
            apu.dsp().voice_env_mode(0) == s_apu::EnvelopeMode::Release
                && apu.dsp().voice_env(0) == 0
                && apu.dsp().voice_env_mode(1) == s_apu::EnvelopeMode::Release
                && apu.dsp().voice_env(1) == 0,
            "both voices should finish releasing to zero envelope during rest step"
        );

        // Step 2 re-triggers both voices cleanly after the rest (render 700 frames -> total 3,200).
        let mut resume_buf = vec![0.0f32; 700 * 2];
        apu.render_stereo(&mut resume_buf);
        assert_eq!(apu.dsp().read_reg(0x5C), 0x00);
        assert!(apu.dsp().voice_active(0));
        assert!(apu.dsp().voice_active(1));
    }
}
