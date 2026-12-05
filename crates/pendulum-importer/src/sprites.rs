use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{PaletteDef, SpriteAnimDef, SpriteClip, SpriteFrame, SpriteHitbox};

use crate::export::ImportError;
use crate::graphics::{assemble_tile_sheet, decode_tile_4bpp};
use crate::rom::RomImage;
use crate::tilesets::{IndexedImage, decompress_snes_ptr, default_grayscale_palette};

/// Verified US v1.0 file offset of 3-byte HiROM pointers to sprite 4bpp tile data.
pub const SPRITE_GFX_PTRS_OFFSET: usize = 0x24_2000;
/// Total sprite graphics slots (`0..7` PCs, `7..248` NPCs/enemies).
pub const SPRITE_COUNT: usize = 248;
/// Number of playable-character uncompressed sprite slots.
pub const PC_SPRITE_COUNT: usize = 7;

/// Verified US v1.0 file offset of 3-byte HiROM pointers to 40-byte frame assembly tables.
pub const SPRITE_ASM_PTRS_OFFSET: usize = 0x24_2300;
/// Number of sprite frame assembly tables.
pub const SPRITE_ASM_COUNT: usize = 231;

/// Verified US v1.0 file offset of 16-bit animation frame-sequence pointers (bank `0x24`).
pub const SPRITE_ANIM_FRAMES_PTRS_OFFSET: usize = 0x24_2600;
/// Verified US v1.0 file offset of 16-bit animation frame-duration pointers (bank `0x24`).
pub const SPRITE_ANIM_DURS_PTRS_OFFSET: usize = 0x24_2800;
/// Number of sprites with animation clips.
pub const SPRITE_ANIM_COUNT: usize = 194;

/// Verified US v1.0 file offset of 10-byte enemy graphics packet records
/// (`[gfx_slot, asm_slot, palette_slot, anim_slot, ...]`).
pub const ENEMY_GFX_PACKETS_OFFSET: usize = 0x24_F600;
/// Number of enemy graphics packet entries.
pub const ENEMY_GFX_PACKET_COUNT: usize = 256;
/// Byte stride of each enemy graphics packet entry.
pub const ENEMY_GFX_PACKET_STRIDE: usize = 10;

/// Verified US v1.0 file offset of 5-byte NPC graphics packet records
/// (`[gfx_slot, asm_slot, palette_slot, anim_slot, flags]`).
pub const NPC_GFX_PACKETS_OFFSET: usize = 0x24_F023;
/// Number of NPC graphics packet entries.
pub const NPC_GFX_PACKET_COUNT: usize = 256;
/// Byte stride of each NPC graphics packet entry.
pub const NPC_GFX_PACKET_STRIDE: usize = 5;

const BANK_24_BASE: usize = 0x24_0000;
const PC_BYTE_LENGTHS: [usize; PC_SPRITE_COUNT] = [36160, 31808, 38080, 33728, 27456, 35840, 29376];
const DIRECTIONS: [&str; 4] = ["down", "up", "left", "right"];
const MAX_CLIPS_PER_DIR: usize = 16;

/// Extracted sprite sheets and companion `.anim.json` animation metadata.
#[derive(Debug, Clone, Default)]
pub struct ExtractedSprites {
    pub sheets: Vec<IndexedImage>,
    pub anims: Vec<SpriteAnimDef>,
}

/// Extracts all populated sprite sheets (`pc_0`..`pc_6`, `spr_007`..`spr_247`) and animations.
pub fn extract_sprites(
    rom: &RomImage,
    sprite_palettes: &[PaletteDef],
) -> Result<ExtractedSprites, ImportError> {
    let fallback_palette = default_grayscale_palette(16);
    let mut out = ExtractedSprites::default();

    for idx in 0..SPRITE_COUNT {
        let ptr24 = rom.read_u24(SPRITE_GFX_PTRS_OFFSET + idx * 3)?;
        if !(0xC0_0000..=0xFF_FFFF).contains(&ptr24) {
            continue;
        }
        let Some(raw) = load_sprite_tiles_raw(rom, idx, ptr24)? else {
            continue;
        };
        let tiles: Vec<[u8; 64]> = raw
            .as_chunks::<32>()
            .0
            .iter()
            .map(decode_tile_4bpp)
            .collect();
        if tiles.is_empty() {
            continue;
        }

        let (width, height, pixels) = assemble_tile_sheet(&tiles, 16);
        let id = sprite_id(idx);
        let palette = sprite_palettes
            .get(idx)
            .or_else(|| sprite_palettes.first())
            .map(|p| p.colors.clone())
            .unwrap_or_else(|| fallback_palette.clone());

        out.sheets.push(IndexedImage {
            id: id.clone(),
            width,
            height,
            pixels,
            palette,
        });

        if idx < SPRITE_ANIM_COUNT
            && let Some(anim) = extract_sprite_anim(
                rom,
                SpriteAnimTarget {
                    id: &id,
                    sheet_id: &id,
                    anim_idx: idx,
                    asm_idx: idx,
                    pal_idx: idx,
                    sheet_w: width,
                    sheet_h: height,
                    emit_when_empty: false,
                },
            )?
        {
            out.anims.push(anim);
        }
    }

    Ok(out)
}

/// Extracts [`SpriteAnimDef`] records (`enemy_NNN`) linking each enemy record
/// to its graphics sheet, palette, and directional clips via the enemy graphics packet table.
pub fn extract_enemy_sprite_anims(
    rom: &RomImage,
    enemy_indices: impl IntoIterator<Item = usize>,
    sheets: &[IndexedImage],
) -> Result<Vec<SpriteAnimDef>, ImportError> {
    extract_packet_sprite_anims(
        rom,
        SpritePacketTable {
            base_offset: ENEMY_GFX_PACKETS_OFFSET,
            count: ENEMY_GFX_PACKET_COUNT,
            stride: ENEMY_GFX_PACKET_STRIDE,
            id_prefix: "enemy",
        },
        enemy_indices,
        sheets,
    )
}

/// Extracts [`SpriteAnimDef`] records (`npc_NNN`) linking each referenced NPC
/// packet to its graphics sheet, palette, and directional clips.
pub fn extract_npc_sprite_anims(
    rom: &RomImage,
    npc_indices: impl IntoIterator<Item = usize>,
    sheets: &[IndexedImage],
) -> Result<Vec<SpriteAnimDef>, ImportError> {
    extract_packet_sprite_anims(
        rom,
        SpritePacketTable {
            base_offset: NPC_GFX_PACKETS_OFFSET,
            count: NPC_GFX_PACKET_COUNT,
            stride: NPC_GFX_PACKET_STRIDE,
            id_prefix: "npc",
        },
        npc_indices,
        sheets,
    )
}

struct SpritePacketTable<'a> {
    base_offset: usize,
    count: usize,
    stride: usize,
    id_prefix: &'a str,
}

fn extract_packet_sprite_anims(
    rom: &RomImage,
    table: SpritePacketTable<'_>,
    indices: impl IntoIterator<Item = usize>,
    sheets: &[IndexedImage],
) -> Result<Vec<SpriteAnimDef>, ImportError> {
    let sheet_dims: BTreeMap<&str, (u32, u32)> = sheets
        .iter()
        .map(|s| (s.id.as_str(), (s.width, s.height)))
        .collect();
    let unique_indices: BTreeSet<usize> = indices.into_iter().collect();
    let mut out = Vec::new();

    for idx in unique_indices {
        if idx >= table.count {
            continue;
        }
        let pkt = rom.slice(table.base_offset + idx * table.stride, table.stride)?;
        let gfx_idx = usize::from(pkt[0]);
        let asm_idx = usize::from(pkt[1]);
        let pal_idx = usize::from(pkt[2]);
        let anim_idx = usize::from(pkt[3]);

        let sheet_id = sprite_id(gfx_idx);
        let Some(&(sheet_w, sheet_h)) = sheet_dims.get(sheet_id.as_str()) else {
            continue;
        };

        let id = format!("{}_{idx:03}", table.id_prefix);
        if let Some(anim) = extract_sprite_anim(
            rom,
            SpriteAnimTarget {
                id: &id,
                sheet_id: &sheet_id,
                anim_idx,
                asm_idx,
                pal_idx,
                sheet_w,
                sheet_h,
                emit_when_empty: true,
            },
        )? {
            out.push(anim);
        }
    }

    Ok(out)
}

fn sprite_id(idx: usize) -> String {
    if idx < PC_SPRITE_COUNT {
        format!("pc_{idx}")
    } else {
        format!("spr_{idx:03}")
    }
}

fn load_sprite_tiles_raw(
    rom: &RomImage,
    idx: usize,
    ptr24: u32,
) -> Result<Option<Vec<u8>>, ImportError> {
    if idx < PC_SPRITE_COUNT {
        let Some(file_off) = RomImage::snes_to_file_offset(ptr24) else {
            return Ok(None);
        };
        let avail = PC_BYTE_LENGTHS[idx].min(rom.bytes().len().saturating_sub(file_off));
        let len = avail - (avail % 32);
        if len < 32 {
            return Ok(None);
        }
        let slice = rom.slice(file_off, len)?;
        if slice.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        Ok(Some(slice.to_vec()))
    } else {
        let Some(raw) = decompress_snes_ptr(rom, ptr24)? else {
            return Ok(None);
        };
        if raw.len() < 32 {
            return Ok(None);
        }
        Ok(Some(raw))
    }
}

struct SpriteAnimTarget<'a> {
    id: &'a str,
    sheet_id: &'a str,
    anim_idx: usize,
    asm_idx: usize,
    pal_idx: usize,
    sheet_w: u32,
    sheet_h: u32,
    emit_when_empty: bool,
}

fn extract_sprite_anim(
    rom: &RomImage,
    target: SpriteAnimTarget<'_>,
) -> Result<Option<SpriteAnimDef>, ImportError> {
    let clips = extract_directional_clips(
        rom,
        target.anim_idx,
        target.asm_idx,
        target.sheet_w,
        target.sheet_h,
    )?;

    if clips.is_empty() && !target.emit_when_empty {
        return Ok(None);
    }

    Ok(Some(SpriteAnimDef {
        id: target.id.to_string(),
        sheet: format!("assets/sprites/{}.png", target.sheet_id),
        palette: Some(format!("spr_{:03}", target.pal_idx)),
        hitbox: Some(SpriteHitbox {
            x: -8,
            y: -12,
            width: 16,
            height: 16,
        }),
        clips,
    }))
}

fn extract_directional_clips(
    rom: &RomImage,
    anim_idx: usize,
    asm_idx: usize,
    sheet_w: u32,
    sheet_h: u32,
) -> Result<BTreeMap<String, SpriteClip>, ImportError> {
    let mut clips = BTreeMap::new();
    if anim_idx >= SPRITE_ANIM_COUNT {
        return Ok(clips);
    }

    let frames_start = usize::from(rom.read_u16(SPRITE_ANIM_FRAMES_PTRS_OFFSET + anim_idx * 2)?);
    let frames_next =
        usize::from(rom.read_u16(SPRITE_ANIM_FRAMES_PTRS_OFFSET + (anim_idx + 1) * 2)?);
    let durs_start = usize::from(rom.read_u16(SPRITE_ANIM_DURS_PTRS_OFFSET + anim_idx * 2)?);

    let frames_end = if frames_next > frames_start && frames_next <= 0xA800 {
        frames_next
    } else {
        return Ok(clips);
    };

    if frames_start < 0x3000 || durs_start < 0xA800 {
        return Ok(clips);
    }
    let total_frame_bytes = frames_end - frames_start;
    let dir_len = total_frame_bytes / 4;
    if dir_len == 0 {
        return Ok(clips);
    }

    let frames_off = BANK_24_BASE + frames_start;
    let durs_off = BANK_24_BASE + durs_start;
    if durs_off + dir_len > rom.bytes().len() || frames_off + dir_len * 4 > rom.bytes().len() {
        return Ok(clips);
    }

    let durs = rom.slice(durs_off, dir_len)?;
    let asm_base = resolve_asm_base(rom, asm_idx)?;

    for (dir_idx, dir_name) in DIRECTIONS.iter().enumerate() {
        let dir_frames = rom.slice(frames_off + dir_idx * dir_len, dir_len)?;
        parse_directional_clips(
            rom, asm_base, dir_frames, durs, dir_name, sheet_w, sheet_h, &mut clips,
        )?;
    }

    Ok(clips)
}

fn resolve_asm_base(rom: &RomImage, idx: usize) -> Result<Option<usize>, ImportError> {
    if idx >= SPRITE_ASM_COUNT {
        return Ok(None);
    }
    let ptr24 = rom.read_u24(SPRITE_ASM_PTRS_OFFSET + idx * 3)?;
    if !(0xC0_0000..=0xFF_FFFF).contains(&ptr24) {
        return Ok(None);
    }
    Ok(RomImage::snes_to_file_offset(ptr24))
}

#[allow(clippy::too_many_arguments)]
fn parse_directional_clips(
    rom: &RomImage,
    asm_base: Option<usize>,
    frames: &[u8],
    durs: &[u8],
    dir_name: &str,
    sheet_w: u32,
    sheet_h: u32,
    clips: &mut BTreeMap<String, SpriteClip>,
) -> Result<(), ImportError> {
    let mut cursor = 0usize;
    let mut clip_idx = 0usize;

    while cursor < frames.len() && clip_idx < MAX_CLIPS_PER_DIR {
        while cursor < frames.len() && (frames[cursor] == 0xFF || durs[cursor] == 0x00) {
            cursor += 1;
        }
        if cursor >= frames.len() {
            break;
        }

        let mut clip_frames = Vec::new();
        while cursor < frames.len() && frames[cursor] != 0xFF && durs[cursor] != 0x00 {
            let frame_id = frames[cursor];
            let duration_ticks = u16::from(durs[cursor].max(1));
            let frame =
                build_sprite_frame(rom, asm_base, frame_id, duration_ticks, sheet_w, sheet_h)?;
            clip_frames.push(frame);
            cursor += 1;
        }

        if !clip_frames.is_empty() {
            let clip_name = match clip_idx {
                0 => format!("idle_{dir_name}"),
                1 => format!("walk_{dir_name}"),
                _ => format!("clip_{clip_idx:02}_{dir_name}"),
            };
            clips.insert(
                clip_name,
                SpriteClip {
                    looping: true,
                    frames: clip_frames,
                },
            );
            clip_idx += 1;
        }
    }

    Ok(())
}

fn build_sprite_frame(
    rom: &RomImage,
    asm_base: Option<usize>,
    frame_id: u8,
    duration_ticks: u16,
    sheet_w: u32,
    sheet_h: u32,
) -> Result<SpriteFrame, ImportError> {
    let sheet_w_u16 = u16::try_from(sheet_w).unwrap_or(u16::MAX);
    let sheet_h_u16 = u16::try_from(sheet_h).unwrap_or(u16::MAX);

    if let Some(base) = asm_base {
        let rec_off = base + usize::from(frame_id) * 40;
        if rec_off + 40 <= rom.bytes().len() {
            let rec = rom.slice(rec_off, 40)?;
            let mut bounds: Option<(u16, u16, u16, u16, bool, bool)> = None;

            for slot in 0..16 {
                let word = u16::from_le_bytes([rec[slot * 2], rec[slot * 2 + 1]]);
                let tile = word & 0x0FFF;
                if tile == 0 {
                    continue;
                }
                let col = (tile % 16) * 8;
                let row = (tile / 16) * 8;
                if col.saturating_add(8) > sheet_w_u16 || row.saturating_add(8) > sheet_h_u16 {
                    continue;
                }
                let end_x = col + 8;
                let end_y = row + 8;
                let flip_x = (word & 0x4000) != 0;
                let flip_y = (word & 0x8000) != 0;

                bounds = Some(match bounds {
                    Some((min_x, min_y, max_x, max_y, first_fx, first_fy)) => (
                        min_x.min(col),
                        min_y.min(row),
                        max_x.max(end_x),
                        max_y.max(end_y),
                        first_fx,
                        first_fy,
                    ),
                    None => (col, row, end_x, end_y, flip_x, flip_y),
                });
            }

            if let Some((min_x, min_y, max_x, max_y, flip_x, flip_y)) = bounds {
                return Ok(SpriteFrame {
                    x: min_x,
                    y: min_y,
                    width: max_x - min_x,
                    height: max_y - min_y,
                    offset_x: i16::from(rec[32] as i8),
                    offset_y: i16::from(rec[33] as i8),
                    flip_x,
                    flip_y,
                    duration_ticks,
                });
            }
        }
    }

    Ok(SpriteFrame {
        x: 0,
        y: 0,
        width: 16u16.min(sheet_w_u16),
        height: 16u16.min(sheet_h_u16),
        offset_x: 0,
        offset_y: 0,
        flip_x: false,
        flip_y: false,
        duration_ticks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::tilesets::tests::wrap_lzss_literals;

    #[test]
    fn extracts_pc_npc_sprites_and_directional_animations() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // PC 0 uncompressed 4bpp tiles at 0x1272C0 (SNES 0xD272C0).
        bytes[SPRITE_GFX_PTRS_OFFSET..SPRITE_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xC0, 0x72, 0xD2]);
        bytes[0x12_72C0] = 0xAA;

        // PC 0 frame assembly table at 0x1C27B0 (SNES 0xDC27B0).
        bytes[SPRITE_ASM_PTRS_OFFSET..SPRITE_ASM_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xB0, 0x27, 0xDC]);
        // Frame 3 -> slot 2 has tile 0x08 | flip_x (0x4008), OAM offset (-8, -16).
        let f3 = 0x1C_27B0 + 3 * 40;
        bytes[f3 + 4..f3 + 6].copy_from_slice(&0x4008u16.to_le_bytes());
        bytes[f3 + 32] = (-8i8) as u8;
        bytes[f3 + 33] = (-16i8) as u8;

        // PC 0 animation clips: 4 directions x 8 bytes (frames_start=0x3000, frames_end=0x3020).
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2]
            .copy_from_slice(&0x3000u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 4]
            .copy_from_slice(&0x3020u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET..SPRITE_ANIM_DURS_PTRS_OFFSET + 2]
            .copy_from_slice(&0xA800u16.to_le_bytes());

        // Down direction clip 0 = [3], clip 1 = [4, 5].
        bytes[0x24_3000..0x24_3006].copy_from_slice(&[0x03, 0xFF, 0x04, 0x05, 0xFF, 0x00]);
        // Up/Left/Right directions.
        bytes[0x24_3008..0x24_300A].copy_from_slice(&[0x00, 0xFF]);
        bytes[0x24_3010..0x24_3012].copy_from_slice(&[0x01, 0xFF]);
        bytes[0x24_3018..0x24_301A].copy_from_slice(&[0x02, 0xFF]);
        // Shared durations.
        bytes[0x24_A800..0x24_A806].copy_from_slice(&[5, 0, 7, 7, 0, 0]);

        // NPC sprite 7 LZSS-compressed 4bpp tile at 0x290000 (SNES 0xE90000).
        let mut npc_tile = [0u8; 32];
        npc_tile[0] = 0x55;
        let lz_npc = wrap_lzss_literals(&npc_tile);
        bytes[0x29_0000..0x29_0000 + lz_npc.len()].copy_from_slice(&lz_npc);
        bytes[SPRITE_GFX_PTRS_OFFSET + 7 * 3..SPRITE_GFX_PTRS_OFFSET + 7 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE9]);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let extracted = extract_sprites(&rom, &[]).expect("extract sprites");
        assert_eq!(extracted.sheets.len(), 2);
        assert_eq!(extracted.sheets[0].id, "pc_0");
        assert_eq!(extracted.sheets[1].id, "spr_007");
        assert_eq!(extracted.anims.len(), 1);

        let anim = &extracted.anims[0];
        assert_eq!(anim.id, "pc_0");
        let idle = &anim.clips["idle_down"];
        assert_eq!(idle.frames.len(), 1);
        assert_eq!(idle.frames[0].x, 64);
        assert_eq!(idle.frames[0].y, 0);
        assert_eq!(idle.frames[0].width, 8);
        assert_eq!(idle.frames[0].height, 8);
        assert!(idle.frames[0].flip_x);
        assert_eq!(idle.frames[0].offset_x, -8);
        assert_eq!(idle.frames[0].offset_y, -16);
        assert_eq!(idle.frames[0].duration_ticks, 5);
        assert_eq!(anim.clips["walk_down"].frames.len(), 2);
        assert!(anim.clips.contains_key("idle_up"));
        assert!(anim.clips.contains_key("idle_left"));
        assert!(anim.clips.contains_key("idle_right"));

        let json = serde_json::to_string(anim).expect("serialize anim");
        let parsed: SpriteAnimDef = serde_json::from_str(&json).expect("roundtrip anim");
        assert_eq!(&parsed, anim);
    }

    #[test]
    fn extracts_enemy_sprite_anims_from_graphics_packets() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // PC 0 uncompressed 4bpp tile at 0x1272C0 (SNES 0xD272C0).
        bytes[SPRITE_GFX_PTRS_OFFSET..SPRITE_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xC0, 0x72, 0xD2]);
        bytes[0x12_72C0] = 0xAA;

        // NPC/enemy sheet slot 79 (spr_079) LZSS 64x 4bpp tiles (128x32) at 0x290000 (SNES 0xE90000).
        let mut sheet_tiles = vec![0u8; 64 * 32];
        sheet_tiles[0] = 0x55;
        let lz = wrap_lzss_literals(&sheet_tiles);
        bytes[0x29_0000..0x29_0000 + lz.len()].copy_from_slice(&lz);
        bytes[SPRITE_GFX_PTRS_OFFSET + 79 * 3..SPRITE_GFX_PTRS_OFFSET + 79 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE9]);

        // Distinct frame assembly slot 34 at 0x1C3000 (SNES 0xDC3000): flipped-empty slot 0 plus
        // a 4x4-tile span (tiles 0x02..0x35 -> 32x32 crop at x=16, y=0).
        bytes[SPRITE_ASM_PTRS_OFFSET + 34 * 3..SPRITE_ASM_PTRS_OFFSET + 34 * 3 + 3]
            .copy_from_slice(&[0x00, 0x30, 0xDC]);
        let f2 = 0x1C_3000 + 2 * 40;
        bytes[f2..f2 + 2].copy_from_slice(&0x4000u16.to_le_bytes());
        bytes[f2 + 2..f2 + 4].copy_from_slice(&0x8002u16.to_le_bytes());
        bytes[f2 + 4..f2 + 6].copy_from_slice(&0x0005u16.to_le_bytes());
        bytes[f2 + 6..f2 + 8].copy_from_slice(&0x0032u16.to_le_bytes());
        bytes[f2 + 8..f2 + 10].copy_from_slice(&0x0035u16.to_le_bytes());
        bytes[f2 + 32] = (-4i8) as u8;
        bytes[f2 + 33] = (-10i8) as u8;

        // Distinct animation slot 26 (4 dirs x 4 bytes: frames 0x3100..0x3110, durs 0xA820).
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0x3100u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2 + 2]
            .copy_from_slice(&0x3110u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0xA820u16.to_le_bytes());
        bytes[0x24_3100..0x24_3102].copy_from_slice(&[0x02, 0xFF]);
        bytes[0x24_3104..0x24_3106].copy_from_slice(&[0x02, 0xFF]);
        bytes[0x24_3108..0x24_310A].copy_from_slice(&[0x02, 0xFF]);
        bytes[0x24_310C..0x24_310E].copy_from_slice(&[0x02, 0xFF]);
        bytes[0x24_A820] = 9;

        // Enemy 0 packet -> gfx=79 (spr_079), asm=34, pal=16 (spr_016), anim=26.
        let p0 = ENEMY_GFX_PACKETS_OFFSET;
        bytes[p0..p0 + 4].copy_from_slice(&[79, 34, 16, 26]);

        // Enemy 1 packet -> gfx=0 (pc_0), asm=0, pal=215, anim=193 (no anim clips, still links sheet).
        let p1 = ENEMY_GFX_PACKETS_OFFSET + ENEMY_GFX_PACKET_STRIDE;
        bytes[p1..p1 + 4].copy_from_slice(&[0, 0, 215, 193]);

        // Enemy 2 packet -> gfx=120 (unexported sheet) -> skipped cleanly.
        let p2 = ENEMY_GFX_PACKETS_OFFSET + 2 * ENEMY_GFX_PACKET_STRIDE;
        bytes[p2..p2 + 4].copy_from_slice(&[120, 0, 0, 0]);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let extracted = extract_sprites(&rom, &[]).expect("extract sprites");
        let enemy_anims = extract_enemy_sprite_anims(&rom, [0, 1, 2], &extracted.sheets)
            .expect("extract enemy anims");

        assert_eq!(enemy_anims.len(), 2);

        let e0 = &enemy_anims[0];
        assert_eq!(e0.id, "enemy_000");
        assert_eq!(e0.sheet, "assets/sprites/spr_079.png");
        assert_eq!(e0.palette.as_deref(), Some("spr_016"));
        let frame = &e0.clips["idle_down"].frames[0];
        assert_eq!(frame.x, 16);
        assert_eq!(frame.y, 0);
        assert_eq!(frame.width, 32);
        assert_eq!(frame.height, 32);
        assert!(!frame.flip_x);
        assert!(frame.flip_y);
        assert_eq!(frame.offset_x, -4);
        assert_eq!(frame.offset_y, -10);
        assert_eq!(frame.duration_ticks, 9);

        let e1 = &enemy_anims[1];
        assert_eq!(e1.id, "enemy_001");
        assert_eq!(e1.sheet, "assets/sprites/pc_0.png");
        assert_eq!(e1.palette.as_deref(), Some("spr_215"));
        assert!(e1.clips.is_empty());
    }
}
