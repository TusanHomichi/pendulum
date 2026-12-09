use serde::Serialize;

use crate::export::ImportError;
use crate::rom::RomImage;

/// Verified US v1.0 file offset of bank `0x07` containing the SPC700 audio driver and tables.
pub const AUDIO_BANK_BASE: usize = 0x07_0000;
/// Six 16-bit offsets in bank `0x07` to length-prefixed SPC700 IPL upload blocks.
pub const AUDIO_IPL_SRC_TABLE_OFFSET: usize = 0x07_0010;
/// Six 16-bit ARAM destination addresses for the IPL upload blocks.
pub const AUDIO_IPL_DST_TABLE_OFFSET: usize = 0x07_001C;
/// Number of initial SPC700 ARAM upload blocks.
pub const AUDIO_IPL_BLOCK_COUNT: usize = 6;

/// Length-prefixed field SFX sequence bank (`$2F00` in ARAM).
pub const SFX_BANK_0_OFFSET: usize = 0x07_4309;
/// Length-prefixed battle/menu SFX sequence bank (`$2F00` in ARAM).
pub const SFX_BANK_1_OFFSET: usize = 0x07_5B0B;

/// Verified US v1.0 file offset of `62 × 3`-byte HiROM pointers to length-prefixed BRR samples.
pub const BRR_SAMPLE_PTRS_OFFSET: usize = 0x07_0AEA;
/// Number of music BRR sample entries.
pub const BRR_SAMPLE_COUNT: usize = 62;
/// `62 × u16` relative byte loop offsets for music BRR samples.
pub const BRR_LOOP_OFFSETS_OFFSET: usize = 0x07_0BA4;
/// `62 × u16` fine-tuning pitch words (`$1F40..$1F5E` in ARAM).
pub const BRR_PITCH_OFFSET: usize = 0x07_0C20;
/// `62 × u16` ADSR envelope words (`$1FC0..$1FDE` in ARAM).
pub const BRR_ADSR_OFFSET: usize = 0x07_0C9C;

/// Verified US v1.0 file offset of `83 × 3`-byte HiROM pointers to length-prefixed song sequences.
pub const SONG_PTRS_OFFSET: usize = 0x07_0D18;
/// Total number of music track slots in the audio table.
pub const SONG_COUNT: usize = 83;
/// `83 × 32`-byte per-song instrument tables (`16 × u16` 1-based BRR sample IDs).
pub const SONG_INSTRUMENTS_OFFSET: usize = 0x07_0E11;
/// `83 × 36`-byte per-song percussion note maps uploaded to ARAM `$F120`.
pub const SONG_PERCUSSION_OFFSET: usize = 0x07_1871;
/// `83 × 2`-byte per-song parameters (`[echo_delay_byte, master_volume]`).
pub const SONG_PARAMS_OFFSET: usize = 0x07_241D;

/// Standard size in bytes of an SPC700 v0.30 snapshot file (`256 + 65536 + 128 + 128`).
pub const SPC_FILE_SIZE: usize = 66_048;
/// Magic header prefix of an SPC700 v0.30 snapshot file.
pub const SPC_HEADER_MAGIC: &[u8; 33] = b"SNES-SPC700 Sound File Data v0.30";

const ARAM_SIZE: usize = 65_536;
const SFX_ARAM_ADDR: u16 = 0x2F00;
const SFX_BANK_MAX_LEN: usize = 0x1800;
const SFX_DIR_ARAM: usize = 0x1E00;
const SFX_PITCH_ARAM: usize = 0x1F00;
const SFX_ADSR_ARAM: usize = 0x1F80;
const SFX_SAMPLE_COUNT: usize = 9;
const SFX_BRR_ARAM_ADDR: u16 = 0x4700;
const DEFAULT_SONG_BRR_ARAM: usize = 0x4901;

const SONG_SEQ_ARAM: usize = 0x2000;
const SONG_DIR_ARAM: usize = 0x1E80;
const SONG_PITCH_ARAM: usize = 0x1F40;
const SONG_ADSR_ARAM: usize = 0x1FC0;
const SONG_PERCUSSION_ARAM: usize = 0xF120;
const SONG_PERCUSSION_LEN: usize = 36;
const SONG_INSTRUMENT_SLOTS: usize = 16;

const SPC_ENTRY_PC: u16 = 0x0200;
const DRIVER_HOOK_ARAM: usize = 0x0299;
const DRIVER_HOOK_EXPECTED: [u8; 3] = [0x3F, 0x96, 0x0B];
const TRAMPOLINE_ARAM: usize = 0xFF80;

/// Extracted self-contained `.spc` music snapshot ready to write to `assets/audio/music/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSpcTrack {
    pub id: String,
    pub bytes: Vec<u8>,
}

/// Metadata for one hardware SFX BRR sample entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SfxSampleEntry {
    pub index: usize,
    pub start_aram: u16,
    pub loop_aram: u16,
    pub pitch: u16,
    pub adsr: u16,
}

/// Metadata for an extracted N-SPC SFX sequence bank binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SfxBankRecord {
    pub id: String,
    pub file: String,
    pub aram_addr: u16,
    pub byte_len: usize,
}

/// Manifest describing the extracted SFX sequence banks and shared BRR sample table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SfxBanksManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_file: Option<String>,
    pub samples_file: String,
    pub samples_aram_addr: u16,
    pub samples_byte_len: usize,
    pub banks: Vec<SfxBankRecord>,
    pub samples: Vec<SfxSampleEntry>,
}

/// Extracted SFX binary blobs and JSON manifest for `assets/audio/sfx/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSfxData {
    pub driver_spc: Vec<u8>,
    pub bank_0: Vec<u8>,
    pub bank_1: Vec<u8>,
    pub samples_brr: Vec<u8>,
    pub manifest: SfxBanksManifest,
}

/// Extracted `.spc` music snapshots and SFX bank bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedAudio {
    pub music_tracks: Vec<ExtractedSpcTrack>,
    pub sfx: Option<ExtractedSfxData>,
}

/// Extracts all populated music tracks as bootable 66,048-byte `.spc` snapshots and the SFX banks.
pub fn extract_audio(rom: &RomImage) -> Result<ExtractedAudio, ImportError> {
    let mut base_aram = vec![0u8; ARAM_SIZE];
    let mut samples_brr = Vec::new();
    let mut block2_len = 0usize;

    for block_idx in 0..AUDIO_IPL_BLOCK_COUNT {
        let src16 = usize::from(rom.read_u16(AUDIO_IPL_SRC_TABLE_OFFSET + block_idx * 2)?);
        let dst16 = usize::from(rom.read_u16(AUDIO_IPL_DST_TABLE_OFFSET + block_idx * 2)?);
        if src16 == 0 {
            continue;
        }
        let block_off = AUDIO_BANK_BASE + src16;
        if block_off + 2 > rom.bytes().len() {
            continue;
        }
        let len = usize::from(rom.read_u16(block_off)?);
        if len == 0 || block_off + 2 + len > rom.bytes().len() || dst16 + len > ARAM_SIZE {
            continue;
        }
        let payload = rom.slice(block_off + 2, len)?;
        base_aram[dst16..dst16 + len].copy_from_slice(payload);
        if block_idx == 2 {
            block2_len = len;
            samples_brr = payload.to_vec();
        }
    }

    let brr_start = if block2_len > 0 {
        usize::from(SFX_BRR_ARAM_ADDR) + block2_len
    } else {
        DEFAULT_SONG_BRR_ARAM
    };

    let sfx = extract_sfx_data(rom, &base_aram, samples_brr)?;
    let mut music_tracks = Vec::new();

    for song_idx in 0..SONG_COUNT {
        if let Some(track) = extract_song_track(rom, &base_aram, song_idx, brr_start)? {
            music_tracks.push(track);
        }
    }

    Ok(ExtractedAudio { music_tracks, sfx })
}

fn extract_sfx_data(
    rom: &RomImage,
    base_aram: &[u8],
    samples_brr: Vec<u8>,
) -> Result<Option<ExtractedSfxData>, ImportError> {
    let bank_0 = read_bounded_sfx_bank(rom, SFX_BANK_0_OFFSET)?;
    let bank_1 = read_bounded_sfx_bank(rom, SFX_BANK_1_OFFSET)?;

    if bank_0.is_empty() && bank_1.is_empty() && samples_brr.is_empty() {
        return Ok(None);
    }

    let mut banks = Vec::new();
    if !bank_0.is_empty() {
        banks.push(SfxBankRecord {
            id: "sfx_bank_0".to_string(),
            file: "sfx_bank_0.bin".to_string(),
            aram_addr: SFX_ARAM_ADDR,
            byte_len: bank_0.len(),
        });
    }
    if !bank_1.is_empty() {
        banks.push(SfxBankRecord {
            id: "sfx_bank_1".to_string(),
            file: "sfx_bank_1.bin".to_string(),
            aram_addr: SFX_ARAM_ADDR,
            byte_len: bank_1.len(),
        });
    }

    let mut samples = Vec::with_capacity(SFX_SAMPLE_COUNT);
    for index in 0..SFX_SAMPLE_COUNT {
        let dir_off = SFX_DIR_ARAM + index * 4;
        let pitch_off = SFX_PITCH_ARAM + index * 2;
        let adsr_off = SFX_ADSR_ARAM + index * 2;
        samples.push(SfxSampleEntry {
            index,
            start_aram: u16::from_le_bytes([base_aram[dir_off], base_aram[dir_off + 1]]),
            loop_aram: u16::from_le_bytes([base_aram[dir_off + 2], base_aram[dir_off + 3]]),
            pitch: u16::from_le_bytes([base_aram[pitch_off], base_aram[pitch_off + 1]]),
            adsr: u16::from_le_bytes([base_aram[adsr_off], base_aram[adsr_off + 1]]),
        });
    }

    let has_driver = base_aram[usize::from(SPC_ENTRY_PC)..usize::from(SPC_ENTRY_PC) + 0x100]
        .iter()
        .any(|&b| b != 0);
    let (driver_file, driver_spc) = if has_driver && (!bank_0.is_empty() || !bank_1.is_empty()) {
        (
            Some("sfx_driver.spc".to_string()),
            build_spc_file("sfx_driver", base_aram, 0),
        )
    } else {
        (None, Vec::new())
    };

    let manifest = SfxBanksManifest {
        driver_file,
        samples_file: "sfx_samples.brr".to_string(),
        samples_aram_addr: SFX_BRR_ARAM_ADDR,
        samples_byte_len: samples_brr.len(),
        banks,
        samples,
    };

    Ok(Some(ExtractedSfxData {
        driver_spc,
        bank_0,
        bank_1,
        samples_brr,
        manifest,
    }))
}

fn read_bounded_sfx_bank(rom: &RomImage, offset: usize) -> Result<Vec<u8>, ImportError> {
    if offset + 2 > rom.bytes().len() {
        return Ok(Vec::new());
    }
    let len = usize::from(rom.read_u16(offset)?);
    if len == 0 || len > SFX_BANK_MAX_LEN || offset + 2 + len > rom.bytes().len() {
        return Ok(Vec::new());
    }
    Ok(rom.slice(offset + 2, len)?.to_vec())
}

fn extract_song_track(
    rom: &RomImage,
    base_aram: &[u8],
    song_idx: usize,
    brr_start: usize,
) -> Result<Option<ExtractedSpcTrack>, ImportError> {
    let ptr24 = rom.read_u24(SONG_PTRS_OFFSET + song_idx * 3)?;
    if !(0xC0_0000..=0xFF_FFFF).contains(&ptr24) {
        return Ok(None);
    }
    let Some(seq_off) = RomImage::snes_to_file_offset(ptr24) else {
        return Ok(None);
    };
    if seq_off + 2 > rom.bytes().len() {
        return Ok(None);
    }
    let seq_len = usize::from(rom.read_u16(seq_off)?);
    if seq_len == 0
        || seq_off + 2 + seq_len > rom.bytes().len()
        || SONG_SEQ_ARAM + seq_len > ARAM_SIZE
    {
        return Ok(None);
    }

    let mut aram = base_aram.to_vec();
    let seq_bytes = rom.slice(seq_off + 2, seq_len)?;
    aram[SONG_SEQ_ARAM..SONG_SEQ_ARAM + seq_len].copy_from_slice(seq_bytes);

    let perc_slice = rom.slice(
        SONG_PERCUSSION_OFFSET + song_idx * SONG_PERCUSSION_LEN,
        SONG_PERCUSSION_LEN,
    )?;
    aram[SONG_PERCUSSION_ARAM..SONG_PERCUSSION_ARAM + SONG_PERCUSSION_LEN]
        .copy_from_slice(perc_slice);

    pack_song_instruments(rom, song_idx, brr_start, &mut aram)?;

    let edl = rom.read_u8(SONG_PARAMS_OFFSET + song_idx * 2)? & 0x0F;
    let vol_param = rom.read_u8(SONG_PARAMS_OFFSET + song_idx * 2 + 1)?;
    install_autostart_trampoline(&mut aram, song_idx as u8, vol_param, edl);

    let id = format!("track_{song_idx:02x}");
    let bytes = build_spc_file(&id, &aram, edl);
    Ok(Some(ExtractedSpcTrack { id, bytes }))
}

fn pack_song_instruments(
    rom: &RomImage,
    song_idx: usize,
    brr_start: usize,
    aram: &mut [u8],
) -> Result<(), ImportError> {
    let mut brr_cursor = brr_start;

    for slot in 0..SONG_INSTRUMENT_SLOTS {
        let dir_off = SONG_DIR_ARAM + slot * 4;
        let pitch_off = SONG_PITCH_ARAM + slot * 2;
        let adsr_off = SONG_ADSR_ARAM + slot * 2;
        aram[dir_off..dir_off + 4].fill(0);
        aram[pitch_off..pitch_off + 2].fill(0);
        aram[adsr_off..adsr_off + 2].fill(0);

        let sample_id =
            usize::from(rom.read_u16(SONG_INSTRUMENTS_OFFSET + song_idx * 32 + slot * 2)?);
        if !(1..=BRR_SAMPLE_COUNT).contains(&sample_id) {
            continue;
        }
        let s = sample_id - 1;
        let sample_ptr = rom.read_u24(BRR_SAMPLE_PTRS_OFFSET + s * 3)?;
        if !(0xC0_0000..=0xFF_FFFF).contains(&sample_ptr) {
            continue;
        }
        let Some(brr_off) = RomImage::snes_to_file_offset(sample_ptr) else {
            continue;
        };
        if brr_off + 2 > rom.bytes().len() {
            continue;
        }
        let brr_len = usize::from(rom.read_u16(brr_off)?);
        if brr_len == 0
            || brr_off + 2 + brr_len > rom.bytes().len()
            || brr_cursor + brr_len > SONG_PERCUSSION_ARAM
        {
            continue;
        }

        let brr_bytes = rom.slice(brr_off + 2, brr_len)?;
        aram[brr_cursor..brr_cursor + brr_len].copy_from_slice(brr_bytes);

        let start_aram = brr_cursor as u16;
        let loop_rel = rom.read_u16(BRR_LOOP_OFFSETS_OFFSET + s * 2)?;
        let loop_aram = start_aram.wrapping_add(loop_rel);
        aram[dir_off..dir_off + 2].copy_from_slice(&start_aram.to_le_bytes());
        aram[dir_off + 2..dir_off + 4].copy_from_slice(&loop_aram.to_le_bytes());

        let pitch = rom.read_u16(BRR_PITCH_OFFSET + s * 2)?;
        aram[pitch_off..pitch_off + 2].copy_from_slice(&pitch.to_le_bytes());

        let adsr = rom.read_u16(BRR_ADSR_OFFSET + s * 2)?;
        aram[adsr_off..adsr_off + 2].copy_from_slice(&adsr.to_le_bytes());

        brr_cursor += brr_len;
    }

    Ok(())
}

fn install_autostart_trampoline(aram: &mut [u8], song_u8: u8, vol_param: u8, edl: u8) {
    if aram[DRIVER_HOOK_ARAM..DRIVER_HOOK_ARAM + 3] != DRIVER_HOOK_EXPECTED {
        return;
    }

    aram[DRIVER_HOOK_ARAM..DRIVER_HOOK_ARAM + 3].copy_from_slice(&[0x5F, 0x80, 0xFF]);
    let trampoline: [u8; 39] = [
        0xE8, 0x3F, 0xC5, 0x99, 0x02, // MOV A, #$3F ; MOV !$0299, A
        0xE8, 0x96, 0xC5, 0x9A, 0x02, // MOV A, #$96 ; MOV !$029A, A
        0xE8, 0x0B, 0xC5, 0x9B, 0x02, // MOV A, #$0B ; MOV !$029B, A
        0x8F, edl, 0x8E, // MOV $8E, #edl
        0x3F, 0x2E, 0x13, // CALL !$132E (configure echo EDL/ESA & clear echo buffer)
        0x8F, 0x10, 0xB9, // MOV $B9, #$10 (cmd $10 primary channel header offset)
        0x8F, song_u8, 0x80, // MOV $80, #song_id
        0x8F, song_u8, 0xBC, // MOV $BC, #song_id
        0x8F, 0xFF, 0xBB, // MOV $BB, #$FF (ensure $BB != $BC -> branch to $0C5E)
        0x8F, vol_param, 0x4D, // MOV $4D, #vol_param
        0x5F, 0x08, 0x0C, // JMP !$0C08 (skip CPUIO $100E wait; init song & JMP $0299)
    ];
    aram[TRAMPOLINE_ARAM..TRAMPOLINE_ARAM + trampoline.len()].copy_from_slice(&trampoline);
}

fn build_spc_file(track_id: &str, aram: &[u8], edl: u8) -> Vec<u8> {
    let mut spc = vec![0u8; SPC_FILE_SIZE];

    spc[0x00..0x21].copy_from_slice(SPC_HEADER_MAGIC);
    spc[0x21..0x25].copy_from_slice(&[0x1A, 0x1A, 0x1A, 30]);
    spc[0x25..0x27].copy_from_slice(&SPC_ENTRY_PC.to_le_bytes());
    spc[0x2A] = 0x02;
    spc[0x2B] = 0xEF;

    write_tag_field(&mut spc[0x2E..0x4E], track_id);
    write_tag_field(&mut spc[0x4E..0x6E], "Pendulum Base Pack");
    write_tag_field(&mut spc[0x6E..0x7E], "pendulum-import");
    write_tag_field(&mut spc[0x7E..0x9E], "Extracted from local ROM");
    write_tag_field(&mut spc[0xA9..0xAC], "180");
    write_tag_field(&mut spc[0xAC..0xB1], "10000");

    spc[0x0100..0x1_0100].copy_from_slice(aram);

    let dsp = &mut spc[0x1_0100..0x1_0180];
    dsp[0x0C] = 0x7F;
    dsp[0x1C] = 0x7F;
    dsp[0x5D] = 0x1E;
    dsp[0x6C] = 0x20;
    dsp[0x6D] = 0xF1u8.saturating_sub(edl << 3);
    dsp[0x7D] = edl;

    spc
}

fn write_tag_field(dst: &mut [u8], value: &str) {
    let bytes = value.as_bytes();
    let len = bytes.len().min(dst.len());
    dst[..len].copy_from_slice(&bytes[..len]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;

    #[test]
    fn extracts_spc_track_with_trampoline_and_sfx_banks() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // IPL boot blocks:
        // Block 0 -> ARAM $0200 (0x0100 bytes), including hook [0x3F, 0x96, 0x0B] at $0299.
        let b0_src16 = 0x24C3usize;
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET..AUDIO_IPL_SRC_TABLE_OFFSET + 2]
            .copy_from_slice(&(b0_src16 as u16).to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET..AUDIO_IPL_DST_TABLE_OFFSET + 2]
            .copy_from_slice(&0x0200u16.to_le_bytes());
        let b0_off = AUDIO_BANK_BASE + b0_src16;
        bytes[b0_off..b0_off + 2].copy_from_slice(&0x0100u16.to_le_bytes());
        bytes[b0_off + 2 + 0x99..b0_off + 2 + 0x9C].copy_from_slice(&DRIVER_HOOK_EXPECTED);

        // Block 2 -> ARAM $4700 (9 bytes of BRR samples -> brr_start = 0x4709).
        let b2_src16 = 0x40B4usize;
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET + 4..AUDIO_IPL_SRC_TABLE_OFFSET + 6]
            .copy_from_slice(&(b2_src16 as u16).to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET + 4..AUDIO_IPL_DST_TABLE_OFFSET + 6]
            .copy_from_slice(&SFX_BRR_ARAM_ADDR.to_le_bytes());
        let b2_off = AUDIO_BANK_BASE + b2_src16;
        bytes[b2_off..b2_off + 2].copy_from_slice(&9u16.to_le_bytes());
        bytes[b2_off + 2..b2_off + 11].copy_from_slice(&[0xB0, 1, 2, 3, 4, 5, 6, 7, 0x01]);

        // Block 3 -> ARAM $1E00 SFX sample directory (9 entries x 4B).
        let b3_src16 = 0x42B7usize;
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET + 6..AUDIO_IPL_SRC_TABLE_OFFSET + 8]
            .copy_from_slice(&(b3_src16 as u16).to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET + 6..AUDIO_IPL_DST_TABLE_OFFSET + 8]
            .copy_from_slice(&(SFX_DIR_ARAM as u16).to_le_bytes());
        let b3_off = AUDIO_BANK_BASE + b3_src16;
        bytes[b3_off..b3_off + 2].copy_from_slice(&36u16.to_le_bytes());
        bytes[b3_off + 2..b3_off + 6].copy_from_slice(&[0x00, 0x47, 0x09, 0x47]);

        // Block 4 & 5 -> ARAM $1F80 ADSR and $1F00 pitch.
        let b4_src16 = 0x42DDusize;
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET + 8..AUDIO_IPL_SRC_TABLE_OFFSET + 10]
            .copy_from_slice(&(b4_src16 as u16).to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET + 8..AUDIO_IPL_DST_TABLE_OFFSET + 10]
            .copy_from_slice(&(SFX_ADSR_ARAM as u16).to_le_bytes());
        let b4_off = AUDIO_BANK_BASE + b4_src16;
        bytes[b4_off..b4_off + 2].copy_from_slice(&18u16.to_le_bytes());
        bytes[b4_off + 2..b4_off + 4].copy_from_slice(&0xE0FFu16.to_le_bytes());

        let b5_src16 = 0x42F3usize;
        bytes[AUDIO_IPL_SRC_TABLE_OFFSET + 10..AUDIO_IPL_SRC_TABLE_OFFSET + 12]
            .copy_from_slice(&(b5_src16 as u16).to_le_bytes());
        bytes[AUDIO_IPL_DST_TABLE_OFFSET + 10..AUDIO_IPL_DST_TABLE_OFFSET + 12]
            .copy_from_slice(&(SFX_PITCH_ARAM as u16).to_le_bytes());
        let b5_off = AUDIO_BANK_BASE + b5_src16;
        bytes[b5_off..b5_off + 2].copy_from_slice(&18u16.to_le_bytes());
        bytes[b5_off + 2..b5_off + 4].copy_from_slice(&0x0120u16.to_le_bytes());

        // SFX banks 0 and 1.
        bytes[SFX_BANK_0_OFFSET..SFX_BANK_0_OFFSET + 2].copy_from_slice(&4u16.to_le_bytes());
        bytes[SFX_BANK_0_OFFSET + 2..SFX_BANK_0_OFFSET + 6].copy_from_slice(&[1, 2, 3, 4]);
        bytes[SFX_BANK_1_OFFSET..SFX_BANK_1_OFFSET + 2].copy_from_slice(&4u16.to_le_bytes());
        bytes[SFX_BANK_1_OFFSET + 2..SFX_BANK_1_OFFSET + 6].copy_from_slice(&[5, 6, 7, 8]);

        // BRR sample 1 (table index 0) at file 0x080000 (SNES 0xC80000): 9 bytes.
        bytes[BRR_SAMPLE_PTRS_OFFSET..BRR_SAMPLE_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xC8]);
        bytes[0x08_0000..0x08_0002].copy_from_slice(&9u16.to_le_bytes());
        bytes[0x08_0002..0x08_000B].copy_from_slice(&[0x03, 9, 8, 7, 6, 5, 4, 3, 0x01]);
        bytes[BRR_LOOP_OFFSETS_OFFSET..BRR_LOOP_OFFSETS_OFFSET + 2]
            .copy_from_slice(&0x0009u16.to_le_bytes());
        bytes[BRR_PITCH_OFFSET..BRR_PITCH_OFFSET + 2].copy_from_slice(&0x0040u16.to_le_bytes());
        bytes[BRR_ADSR_OFFSET..BRR_ADSR_OFFSET + 2].copy_from_slice(&0xFFE0u16.to_le_bytes());

        // Song 5 sequence at file 0x090000 (SNES 0xC90000).
        let song_idx = 5usize;
        bytes[SONG_PTRS_OFFSET + song_idx * 3..SONG_PTRS_OFFSET + song_idx * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xC9]);
        bytes[0x09_0000..0x09_0002].copy_from_slice(&6u16.to_le_bytes());
        bytes[0x09_0002..0x09_0008].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        bytes[SONG_INSTRUMENTS_OFFSET + song_idx * 32..SONG_INSTRUMENTS_OFFSET + song_idx * 32 + 2]
            .copy_from_slice(&1u16.to_le_bytes());
        bytes[SONG_PERCUSSION_OFFSET + song_idx * SONG_PERCUSSION_LEN] = 0x27;
        bytes[SONG_PARAMS_OFFSET + song_idx * 2] = 0xF4;
        bytes[SONG_PARAMS_OFFSET + song_idx * 2 + 1] = 0x60;

        let rom = RomImage::from_bytes(bytes).expect("synthetic audio rom");
        let audio = extract_audio(&rom).expect("extract audio");

        let sfx = audio.sfx.expect("sfx bundle");
        assert_eq!(sfx.driver_spc.len(), SPC_FILE_SIZE);
        assert_eq!(sfx.manifest.driver_file.as_deref(), Some("sfx_driver.spc"));
        assert_eq!(sfx.bank_0, vec![1, 2, 3, 4]);
        assert_eq!(sfx.bank_1, vec![5, 6, 7, 8]);
        assert_eq!(sfx.samples_brr.len(), 9);
        assert_eq!(sfx.manifest.banks.len(), 2);
        assert_eq!(sfx.manifest.samples.len(), 9);
        assert_eq!(sfx.manifest.samples[0].start_aram, 0x4700);
        assert_eq!(sfx.manifest.samples[0].loop_aram, 0x4709);
        assert_eq!(sfx.manifest.samples[0].pitch, 0x0120);
        assert_eq!(sfx.manifest.samples[0].adsr, 0xE0FF);

        assert_eq!(audio.music_tracks.len(), 1);
        let track = &audio.music_tracks[0];
        assert_eq!(track.id, "track_05");
        assert_eq!(track.bytes.len(), SPC_FILE_SIZE);
        assert_eq!(&track.bytes[..33], SPC_HEADER_MAGIC);
        assert_eq!(&track.bytes[0x25..0x27], &SPC_ENTRY_PC.to_le_bytes());

        let aram = &track.bytes[0x0100..0x1_0100];
        assert_eq!(
            &aram[SONG_SEQ_ARAM..SONG_SEQ_ARAM + 6],
            &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]
        );
        assert_eq!(aram[SONG_PERCUSSION_ARAM], 0x27);
        assert_eq!(&aram[0x4709..0x4712], &[0x03, 9, 8, 7, 6, 5, 4, 3, 0x01]);
        assert_eq!(
            u16::from_le_bytes([aram[SONG_DIR_ARAM], aram[SONG_DIR_ARAM + 1]]),
            0x4709
        );
        assert_eq!(
            u16::from_le_bytes([aram[SONG_DIR_ARAM + 2], aram[SONG_DIR_ARAM + 3]]),
            0x4709 + 9
        );
        assert_eq!(
            u16::from_le_bytes([aram[SONG_PITCH_ARAM], aram[SONG_PITCH_ARAM + 1]]),
            0x0040
        );
        assert_eq!(
            u16::from_le_bytes([aram[SONG_ADSR_ARAM], aram[SONG_ADSR_ARAM + 1]]),
            0xFFE0
        );
        assert_eq!(
            &aram[DRIVER_HOOK_ARAM..DRIVER_HOOK_ARAM + 3],
            &[0x5F, 0x80, 0xFF]
        );
        assert_eq!(
            &aram[TRAMPOLINE_ARAM..TRAMPOLINE_ARAM + 5],
            &[0xE8, 0x3F, 0xC5, 0x99, 0x02]
        );
        assert_eq!(aram[TRAMPOLINE_ARAM + 16], 0x04);
        assert_eq!(aram[TRAMPOLINE_ARAM + 25], 5);
        assert_eq!(aram[TRAMPOLINE_ARAM + 34], 0x60);
        assert_eq!(
            &aram[TRAMPOLINE_ARAM + 36..TRAMPOLINE_ARAM + 39],
            &[0x5F, 0x08, 0x0C]
        );

        let dsp = &track.bytes[0x1_0100..0x1_0180];
        assert_eq!(dsp[0x5D], 0x1E);
        assert_eq!(dsp[0x6D], 0xF1 - (0x04 << 3));
        assert_eq!(dsp[0x7D], 0x04);
    }
}
