use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{PaletteDef, SpriteAnimDef, SpriteClip, SpriteFrame, SpriteHitbox};

use crate::export::ImportError;
use crate::graphics::{assemble_tile_sheet, decode_tile_4bpp};
use crate::rom::RomImage;
use crate::sprites_oam::{
    AssembledOamFrame, PackedOamFrame, assemble_oam_frame, compute_asm_table_spans, pack_oam_frames,
};
use crate::tilesets::{IndexedImage, decompress_snes_ptr, default_grayscale_palette};

/// Verified US v1.0 file offset of 3-byte HiROM pointers to sprite 4bpp tile data.
pub const SPRITE_GFX_PTRS_OFFSET: usize = 0x24_2000;
/// Total sprite graphics slots (`0..7` PCs, `7..248` NPCs/enemies).
pub const SPRITE_COUNT: usize = 248;
/// Number of playable-character uncompressed sprite slots.
pub const PC_SPRITE_COUNT: usize = 7;

/// Verified US v1.0 file offset of 3-byte HiROM pointers to multi-tile OAM frame assembly tables.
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
/// (`[gfx_slot, asm_slot, palette_slot, anim_slot, size_flags, ...]`).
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

type AtlasKey = (usize, usize, u8);
type RawDirectionalClips = BTreeMap<String, Vec<(u8, u16)>>;

/// Extracted sprite sheets and companion `.anim.json` animation metadata.
#[derive(Debug, Clone, Default)]
pub struct ExtractedSprites {
    pub sheets: Vec<IndexedImage>,
    pub anims: Vec<SpriteAnimDef>,
}

struct AtlasRequest {
    needed_frames: BTreeSet<u8>,
    sample_pal_idx: usize,
    is_default: bool,
}

struct AnimJob {
    id: String,
    key: AtlasKey,
    anim_idx: usize,
    pal_idx: usize,
    emit_when_empty: bool,
}

struct BuiltAtlas {
    sheet_id: String,
    width: u32,
    height: u32,
    frames: BTreeMap<u8, PackedOamFrame>,
    blank_frame: Option<PackedOamFrame>,
}

/// Extracts default populated sprite sheets (`pc_0`..`pc_6`, `spr_007`..`spr_247`) and animations.
pub fn extract_sprites(
    rom: &RomImage,
    sprite_palettes: &[PaletteDef],
) -> Result<ExtractedSprites, ImportError> {
    extract_sprites_with_packets(rom, sprite_palettes, [], [])
}

/// Extracts OAM-assembled sprite sheets and animations for default slots plus referenced
/// enemy (`enemy_NNN`) and NPC (`npc_NNN`) graphics packets, sharing deduplicated indexed
/// sheets across palette-swapped packets with identical `(gfx_idx, asm_idx, size_cls)`.
pub fn extract_sprites_with_packets(
    rom: &RomImage,
    sprite_palettes: &[PaletteDef],
    enemy_indices: impl IntoIterator<Item = usize>,
    npc_indices: impl IntoIterator<Item = usize>,
) -> Result<ExtractedSprites, ImportError> {
    let fallback_palette = default_grayscale_palette(16);
    let asm_spans = compute_asm_table_spans(rom, SPRITE_ASM_PTRS_OFFSET, SPRITE_ASM_COUNT);

    // 1. Decode all valid 4bpp sprite tile banks once.
    let mut tiles_by_gfx: BTreeMap<usize, Vec<[u8; 64]>> = BTreeMap::new();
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
        if !tiles.is_empty() {
            tiles_by_gfx.insert(idx, tiles);
        }
    }

    // 2. Collect raw clips and merge needed frame IDs per `(gfx_idx, asm_idx, size_cls)` atlas.
    let mut raw_clips_cache: BTreeMap<usize, RawDirectionalClips> = BTreeMap::new();
    let mut atlas_reqs: BTreeMap<AtlasKey, AtlasRequest> = BTreeMap::new();
    let mut jobs: Vec<AnimJob> = Vec::new();

    for &idx in tiles_by_gfx.keys() {
        let key = (idx, idx, 0u8);
        let req = atlas_reqs.entry(key).or_insert_with(|| AtlasRequest {
            needed_frames: BTreeSet::new(),
            sample_pal_idx: idx,
            is_default: true,
        });
        req.is_default = true;
        if idx < SPRITE_ANIM_COUNT {
            let clips = cached_raw_clips(rom, idx, &mut raw_clips_cache)?;
            for frames in clips.values() {
                for &(fid, _) in frames {
                    req.needed_frames.insert(fid);
                }
            }
            jobs.push(AnimJob {
                id: sprite_id(idx),
                key,
                anim_idx: idx,
                pal_idx: idx,
                emit_when_empty: false,
            });
        }
    }

    collect_packet_jobs(
        rom,
        SpritePacketTable {
            base_offset: ENEMY_GFX_PACKETS_OFFSET,
            count: ENEMY_GFX_PACKET_COUNT,
            stride: ENEMY_GFX_PACKET_STRIDE,
            id_prefix: "enemy",
            has_size_class: true,
        },
        enemy_indices,
        &tiles_by_gfx,
        &mut raw_clips_cache,
        &mut atlas_reqs,
        &mut jobs,
    )?;

    collect_packet_jobs(
        rom,
        SpritePacketTable {
            base_offset: NPC_GFX_PACKETS_OFFSET,
            count: NPC_GFX_PACKET_COUNT,
            stride: NPC_GFX_PACKET_STRIDE,
            id_prefix: "npc",
            has_size_class: false,
        },
        npc_indices,
        &tiles_by_gfx,
        &mut raw_clips_cache,
        &mut atlas_reqs,
        &mut jobs,
    )?;

    // 3. Assemble and pack ONE deduplicated indexed PNG sheet per unique AtlasKey.
    let mut out = ExtractedSprites::default();
    let mut built_atlases: BTreeMap<AtlasKey, BuiltAtlas> = BTreeMap::new();

    for (key @ (gfx_idx, asm_idx, size_cls), req) in atlas_reqs {
        let Some(tiles) = tiles_by_gfx.get(&gfx_idx) else {
            continue;
        };
        let asm_info = asm_spans.get(asm_idx).and_then(|&x| x);
        let mut assembled: BTreeMap<u8, AssembledOamFrame> = BTreeMap::new();
        let mut had_missing_frame = false;

        if let Some((asm_base, asm_span)) = asm_info {
            if req.needed_frames.is_empty() {
                // Static/unclipped sprite with a valid assembly table: try frame 0.
                if let Some(frame0) =
                    assemble_oam_frame(rom, tiles, asm_base, asm_span, size_cls, 0)
                {
                    assembled.insert(0, frame0);
                }
            } else {
                for &fid in &req.needed_frames {
                    if let Some(frame) =
                        assemble_oam_frame(rom, tiles, asm_base, asm_span, size_cls, fid)
                    {
                        assembled.insert(fid, frame);
                    } else {
                        had_missing_frame = true;
                    }
                }
            }
        }

        let palette = sprite_palettes
            .get(req.sample_pal_idx)
            .or_else(|| sprite_palettes.get(gfx_idx))
            .or_else(|| sprite_palettes.first())
            .map(|p| p.colors.clone())
            .unwrap_or_else(|| fallback_palette.clone());

        if let Some(packed) = pack_oam_frames(&assembled, had_missing_frame) {
            let sheet_id = atlas_sheet_id(gfx_idx, asm_idx, size_cls);
            out.sheets.push(IndexedImage {
                id: sheet_id.clone(),
                width: packed.width,
                height: packed.height,
                pixels: packed.pixels,
                palette,
            });
            built_atlases.insert(
                key,
                BuiltAtlas {
                    sheet_id,
                    width: packed.width,
                    height: packed.height,
                    frames: packed.frames,
                    blank_frame: packed.blank_frame,
                },
            );
        } else if req.is_default {
            let (width, height, pixels) = assemble_tile_sheet(tiles, 16);
            let sheet_id = sprite_id(gfx_idx);
            out.sheets.push(IndexedImage {
                id: sheet_id.clone(),
                width,
                height,
                pixels,
                palette,
            });
            built_atlases.insert(
                key,
                BuiltAtlas {
                    sheet_id,
                    width,
                    height,
                    frames: BTreeMap::new(),
                    blank_frame: None,
                },
            );
        }
    }

    // 4. Emit SpriteAnimDef metadata linking each sprite/enemy/NPC to its assembled atlas.
    for job in jobs {
        let Some(atlas) = built_atlases
            .get(&job.key)
            .or_else(|| built_atlases.get(&(job.key.0, job.key.0, 0)))
        else {
            continue;
        };

        let raw_clips = raw_clips_cache.get(&job.anim_idx);
        let mut clips = BTreeMap::new();
        if let Some(raw_map) = raw_clips {
            for (clip_name, raw_frames) in raw_map {
                let mut clip_frames = Vec::with_capacity(raw_frames.len());
                for &(fid, duration_ticks) in raw_frames {
                    clip_frames.push(resolve_packed_sprite_frame(atlas, fid, duration_ticks));
                }
                if !clip_frames.is_empty() {
                    clips.insert(
                        clip_name.clone(),
                        SpriteClip {
                            looping: true,
                            frames: clip_frames,
                        },
                    );
                }
            }
        }

        // Static packet (e.g., boss part or motionless NPC) whose assembly table has frame 0:
        // emit an idle_down clip so the renderer draws its assembled frame instead of a fallback box.
        if clips.is_empty()
            && job.emit_when_empty
            && let Some(frame0) = atlas.frames.get(&0).copied()
        {
            clips.insert(
                "idle_down".to_string(),
                SpriteClip {
                    looping: true,
                    frames: vec![packed_to_sprite_frame(frame0, 8)],
                },
            );
        }

        if clips.is_empty() && !job.emit_when_empty {
            continue;
        }

        out.anims.push(SpriteAnimDef {
            id: job.id,
            sheet: format!("assets/sprites/{}.png", atlas.sheet_id),
            palette: Some(format!("spr_{:03}", job.pal_idx)),
            hitbox: Some(SpriteHitbox {
                x: -8,
                y: -12,
                width: 16,
                height: 16,
            }),
            clips,
        });
    }

    out.sheets.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

struct SpritePacketTable<'a> {
    base_offset: usize,
    count: usize,
    stride: usize,
    id_prefix: &'a str,
    has_size_class: bool,
}

fn collect_packet_jobs(
    rom: &RomImage,
    table: SpritePacketTable<'_>,
    indices: impl IntoIterator<Item = usize>,
    tiles_by_gfx: &BTreeMap<usize, Vec<[u8; 64]>>,
    raw_clips_cache: &mut BTreeMap<usize, RawDirectionalClips>,
    atlas_reqs: &mut BTreeMap<AtlasKey, AtlasRequest>,
    jobs: &mut Vec<AnimJob>,
) -> Result<(), ImportError> {
    let unique_indices: BTreeSet<usize> = indices.into_iter().collect();

    for idx in unique_indices {
        if idx >= table.count {
            continue;
        }
        let pkt = rom.slice(table.base_offset + idx * table.stride, table.stride)?;
        let gfx_idx = usize::from(pkt[0]);
        let asm_idx = usize::from(pkt[1]);
        let pal_idx = usize::from(pkt[2]);
        let anim_idx = usize::from(pkt[3]);
        let size_cls = if table.has_size_class {
            pkt[4] & 0x03
        } else {
            0
        };

        if !tiles_by_gfx.contains_key(&gfx_idx) {
            continue;
        }

        let clips = cached_raw_clips(rom, anim_idx, raw_clips_cache)?;
        let key = if clips.is_empty() && asm_idx >= SPRITE_ASM_COUNT {
            (gfx_idx, gfx_idx, 0)
        } else {
            let k = (gfx_idx, asm_idx, size_cls);
            let req = atlas_reqs.entry(k).or_insert_with(|| AtlasRequest {
                needed_frames: BTreeSet::new(),
                sample_pal_idx: pal_idx,
                is_default: false,
            });
            for frames in clips.values() {
                for &(fid, _) in frames {
                    req.needed_frames.insert(fid);
                }
            }
            k
        };

        jobs.push(AnimJob {
            id: format!("{}_{idx:03}", table.id_prefix),
            key,
            anim_idx,
            pal_idx,
            emit_when_empty: true,
        });
    }

    Ok(())
}

fn packed_to_sprite_frame(packed: PackedOamFrame, duration_ticks: u16) -> SpriteFrame {
    SpriteFrame {
        x: packed.x,
        y: packed.y,
        width: packed.width,
        height: packed.height,
        offset_x: packed.offset_x,
        offset_y: packed.offset_y,
        flip_x: false,
        flip_y: false,
        duration_ticks,
    }
}

fn resolve_packed_sprite_frame(
    atlas: &BuiltAtlas,
    frame_id: u8,
    duration_ticks: u16,
) -> SpriteFrame {
    if let Some(&packed) = atlas.frames.get(&frame_id) {
        return packed_to_sprite_frame(packed, duration_ticks);
    }
    if let Some(blank) = atlas.blank_frame {
        return packed_to_sprite_frame(blank, duration_ticks);
    }
    let sheet_w = u16::try_from(atlas.width).unwrap_or(u16::MAX);
    let sheet_h = u16::try_from(atlas.height).unwrap_or(u16::MAX);
    SpriteFrame {
        x: 0,
        y: 0,
        width: 16u16.min(sheet_w),
        height: 16u16.min(sheet_h),
        offset_x: 0,
        offset_y: 0,
        flip_x: false,
        flip_y: false,
        duration_ticks,
    }
}

fn sprite_id(idx: usize) -> String {
    if idx < PC_SPRITE_COUNT {
        format!("pc_{idx}")
    } else {
        format!("spr_{idx:03}")
    }
}

fn atlas_sheet_id(gfx_idx: usize, asm_idx: usize, size_cls: u8) -> String {
    if asm_idx == gfx_idx && size_cls == 0 {
        sprite_id(gfx_idx)
    } else {
        format!("{}_a{:03}_c{}", sprite_id(gfx_idx), asm_idx, size_cls)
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

fn cached_raw_clips<'a>(
    rom: &RomImage,
    anim_idx: usize,
    cache: &'a mut BTreeMap<usize, RawDirectionalClips>,
) -> Result<&'a RawDirectionalClips, ImportError> {
    if let std::collections::btree_map::Entry::Vacant(slot) = cache.entry(anim_idx) {
        let parsed = parse_raw_directional_clips(rom, anim_idx)?;
        slot.insert(parsed);
    }
    Ok(&cache[&anim_idx])
}

fn parse_raw_directional_clips(
    rom: &RomImage,
    anim_idx: usize,
) -> Result<RawDirectionalClips, ImportError> {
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
    for (dir_idx, dir_name) in DIRECTIONS.iter().enumerate() {
        let dir_frames = rom.slice(frames_off + dir_idx * dir_len, dir_len)?;
        parse_single_dir_clips(dir_frames, durs, dir_name, &mut clips);
    }

    Ok(clips)
}

fn parse_single_dir_clips(
    frames: &[u8],
    durs: &[u8],
    dir_name: &str,
    clips: &mut RawDirectionalClips,
) {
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
            clip_frames.push((frames[cursor], u16::from(durs[cursor].max(1))));
            cursor += 1;
        }

        if !clip_frames.is_empty() {
            let clip_name = match clip_idx {
                0 => format!("idle_{dir_name}"),
                1 => format!("walk_{dir_name}"),
                _ => format!("clip_{clip_idx:02}_{dir_name}"),
            };
            clips.insert(clip_name, clip_frames);
            clip_idx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::tilesets::tests::wrap_lzss_literals;

    /// Encodes a single 8x8 4bpp tile whose pixel `(x, y)` has color `px_fn(x, y) & 0x0F`.
    fn encode_tile_4bpp(px_fn: impl Fn(usize, usize) -> u8) -> [u8; 32] {
        let mut out = [0u8; 32];
        for y in 0..8 {
            let mut bp = [0u8; 4];
            for x in 0..8 {
                let c = px_fn(x, y) & 0x0F;
                let bit = 7 - x;
                for (plane, slot) in bp.iter_mut().enumerate() {
                    if ((c >> plane) & 1) != 0 {
                        *slot |= 1 << bit;
                    }
                }
            }
            out[y * 2] = bp[0];
            out[y * 2 + 1] = bp[1];
            out[16 + y * 2] = bp[2];
            out[16 + y * 2 + 1] = bp[3];
        }
        out
    }

    #[test]
    fn extracts_oam_assembled_pc_and_npc_sprites_with_per_tile_flips() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // PC 0 uncompressed 4bpp tiles at 0x1272C0 (SNES 0xD272C0).
        // Put asymmetric pixel at (0, 0)=5 in tile 1 and (7, 7)=9 in tile 2.
        bytes[SPRITE_GFX_PTRS_OFFSET..SPRITE_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xC0, 0x72, 0xD2]);
        let t1 = encode_tile_4bpp(|x, y| if x == 0 && y == 0 { 5 } else { 0 });
        let t2 = encode_tile_4bpp(|x, y| if x == 7 && y == 7 { 9 } else { 0 });
        bytes[0x12_72C0 + 32..0x12_72C0 + 64].copy_from_slice(&t1);
        bytes[0x12_72C0 + 64..0x12_72C0 + 96].copy_from_slice(&t2);

        // PC 0 frame assembly table at 0x1C27B0 (SNES 0xDC27B0).
        bytes[SPRITE_ASM_PTRS_OFFSET..SPRITE_ASM_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xB0, 0x27, 0xDC]);
        // Frame 3: block 0 at (-8, -16) has TL=tile 1 | flip_x (0x4001), BR=tile 2 | flip_y (0x8002).
        // Block 1 at (-8, 0) has TL=tile 1 unflipped (0x0001).
        // Total OAM bounds: x in [-8..8) (w=16), y in [-16..8) (h=24), center=(-8+8=0, -16+12=-4).
        let f3 = 0x1C_27B0 + 3 * 40;
        bytes[f3..f3 + 2].copy_from_slice(&0x4001u16.to_le_bytes()); // block 0 TL (word 0)
        bytes[f3 + 4..f3 + 6].copy_from_slice(&0x0001u16.to_le_bytes()); // block 1 TL (word 2)
        bytes[f3 + 18..f3 + 20].copy_from_slice(&0x8002u16.to_le_bytes()); // block 0 BR (word 9)
        bytes[f3 + 32] = (-8i8) as u8;
        bytes[f3 + 33] = (-16i8) as u8;
        bytes[f3 + 34] = (-8i8) as u8;
        bytes[f3 + 35] = 0;

        // PC 0 animation clips: 4 directions x 8 bytes.
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2]
            .copy_from_slice(&0x3000u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 4]
            .copy_from_slice(&0x3020u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET..SPRITE_ANIM_DURS_PTRS_OFFSET + 2]
            .copy_from_slice(&0xA800u16.to_le_bytes());

        // Down direction clip 0 = [3], clip 1 = [4, 5] (4 and 5 empty -> blank slot).
        bytes[0x24_3000..0x24_3006].copy_from_slice(&[0x03, 0xFF, 0x04, 0x05, 0xFF, 0x00]);
        bytes[0x24_3008..0x24_300A].copy_from_slice(&[0x03, 0xFF]);
        bytes[0x24_3010..0x24_3012].copy_from_slice(&[0x03, 0xFF]);
        bytes[0x24_3018..0x24_301A].copy_from_slice(&[0x03, 0xFF]);
        bytes[0x24_A800..0x24_A806].copy_from_slice(&[5, 0, 7, 7, 0, 0]);

        // NPC sprite 7 LZSS-compressed 4bpp tile (no asm entry -> raw tile sheet fallback).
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

        let pc0_sheet = &extracted.sheets[0];
        let anim = &extracted.anims[0];
        let idle = &anim.clips["idle_down"];
        assert_eq!(idle.frames.len(), 1);
        let f = idle.frames[0];
        assert_eq!(f.width, 16);
        assert_eq!(f.height, 24);
        assert_eq!(f.offset_x, 0);
        assert_eq!(f.offset_y, -4);
        assert!(!f.flip_x);
        assert!(!f.flip_y);
        assert_eq!(f.duration_ticks, 5);

        // Verify per-tile flipped pixels were baked into the assembled atlas frame!
        let px = |x: u16, y: u16| -> u8 {
            pc0_sheet.pixels[usize::from(f.y + y) * pc0_sheet.width as usize + usize::from(f.x + x)]
        };
        // Block 0 TL at (0, 0) had tile 1 flip_x -> pixel (0,0) moved to (7,0) = 5.
        assert_eq!(px(7, 0), 5);
        assert_eq!(px(0, 0), 0);
        // Block 0 BR at (8, 8) had tile 2 flip_y -> pixel (7,7) moved to (7,0) => (15,8) = 9.
        assert_eq!(px(15, 8), 9);
        // Block 1 TL at (0, 16) had tile 1 unflipped -> pixel (0,0) at (0,16) = 5.
        assert_eq!(px(0, 16), 5);

        // Empty frames 4 & 5 point to the dedicated transparent blank slot.
        let walk = &anim.clips["walk_down"];
        assert_eq!(walk.frames.len(), 2);
        assert_eq!(walk.frames[0].width, 8);
        assert_eq!(walk.frames[0].height, 8);

        let json = serde_json::to_string(anim).expect("serialize anim");
        let parsed: SpriteAnimDef = serde_json::from_str(&json).expect("roundtrip anim");
        assert_eq!(&parsed, anim);
    }

    #[test]
    fn extracts_multi_chunk_enemy_oam_and_deduplicates_palette_swaps() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // PC 0 uncompressed 4bpp tile at 0x1272C0 (SNES 0xD272C0).
        bytes[SPRITE_GFX_PTRS_OFFSET..SPRITE_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0xC0, 0x72, 0xD2]);
        bytes[0x12_72C0] = 0xAA;

        // Enemy sheet slot 79 (spr_079): 16 tiles, tiles 1 and 2 have distinct pixels.
        let mut sheet_tiles = vec![0u8; 16 * 32];
        sheet_tiles[32..64].copy_from_slice(&encode_tile_4bpp(|x, y| {
            if x == 1 && y == 1 { 3 } else { 0 }
        }));
        sheet_tiles[64..96].copy_from_slice(&encode_tile_4bpp(|x, y| {
            if x == 2 && y == 2 { 11 } else { 0 }
        }));
        let lz = wrap_lzss_literals(&sheet_tiles);
        bytes[0x29_0000..0x29_0000 + lz.len()].copy_from_slice(&lz);
        bytes[SPRITE_GFX_PTRS_OFFSET + 79 * 3..SPRITE_GFX_PTRS_OFFSET + 79 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE9]);

        // Large enemy assembly slot 34 at 0x1C3000 (SNES 0xDC3000), size_cls = 1 (8 blocks, 80B/frame).
        // Frame 2: block 0 at (-16, -16) has TL=tile 1; block 7 at (16, 0) has BR=tile 2.
        // Strip [8]: block 0 TL = word 0, block 7 BR = word (16 + 7*2 + 1) = word 31; offsets at +64.
        bytes[SPRITE_ASM_PTRS_OFFSET + 34 * 3..SPRITE_ASM_PTRS_OFFSET + 34 * 3 + 3]
            .copy_from_slice(&[0x00, 0x30, 0xDC]);
        let f2 = 0x1C_3000 + 2 * 80;
        bytes[f2..f2 + 2].copy_from_slice(&0x0001u16.to_le_bytes()); // block 0 TL (word 0)
        bytes[f2 + 31 * 2..f2 + 31 * 2 + 2].copy_from_slice(&0x0002u16.to_le_bytes()); // block 7 BR (word 31)
        bytes[f2 + 64] = (-16i8) as u8;
        bytes[f2 + 65] = (-16i8) as u8;
        bytes[f2 + 64 + 7 * 2] = 16;
        bytes[f2 + 64 + 7 * 2 + 1] = 0;

        // Animation slot 26: frame 2 in all 4 directions, duration 9.
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0x3100u16.to_le_bytes());
        bytes[SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2..SPRITE_ANIM_FRAMES_PTRS_OFFSET + 27 * 2 + 2]
            .copy_from_slice(&0x3110u16.to_le_bytes());
        bytes[SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2..SPRITE_ANIM_DURS_PTRS_OFFSET + 26 * 2 + 2]
            .copy_from_slice(&0xA820u16.to_le_bytes());
        for dir in 0..4usize {
            bytes[0x24_3100 + dir * 4..0x24_3100 + dir * 4 + 2].copy_from_slice(&[0x02, 0xFF]);
        }
        bytes[0x24_A820] = 9;

        // Enemy 0 & Enemy 3 share (gfx=79, asm=34, size_cls=1) with DIFFERENT palettes (16 vs 17).
        let p0 = ENEMY_GFX_PACKETS_OFFSET;
        bytes[p0..p0 + 5].copy_from_slice(&[79, 34, 16, 26, 0x01]);
        let p3 = ENEMY_GFX_PACKETS_OFFSET + 3 * ENEMY_GFX_PACKET_STRIDE;
        bytes[p3..p3 + 5].copy_from_slice(&[79, 34, 17, 26, 0x01]);

        // Enemy 1 -> gfx=0 (pc_0), asm=0 (unset), pal=215, anim=193 (no clips -> links pc_0.png).
        let p1 = ENEMY_GFX_PACKETS_OFFSET + ENEMY_GFX_PACKET_STRIDE;
        bytes[p1..p1 + 5].copy_from_slice(&[0, 0, 215, 193, 0x00]);

        // Enemy 2 -> gfx=120 (unexported) -> skipped cleanly.
        let p2 = ENEMY_GFX_PACKETS_OFFSET + 2 * ENEMY_GFX_PACKET_STRIDE;
        bytes[p2..p2 + 5].copy_from_slice(&[120, 0, 0, 0, 0x00]);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let extracted =
            extract_sprites_with_packets(&rom, &[], [0, 1, 2, 3], []).expect("extract sprites");

        // Sheets: pc_0, spr_079 (default raw), and ONE deduplicated spr_079_a034_c1!
        let sheet_ids: Vec<&str> = extracted.sheets.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(sheet_ids, vec!["pc_0", "spr_079", "spr_079_a034_c1"]);

        let e0 = extracted
            .anims
            .iter()
            .find(|a| a.id == "enemy_000")
            .expect("enemy_000");
        let e3 = extracted
            .anims
            .iter()
            .find(|a| a.id == "enemy_003")
            .expect("enemy_003");
        let e1 = extracted
            .anims
            .iter()
            .find(|a| a.id == "enemy_001")
            .expect("enemy_001");

        assert_eq!(e0.sheet, "assets/sprites/spr_079_a034_c1.png");
        assert_eq!(e0.palette.as_deref(), Some("spr_016"));
        assert_eq!(e3.sheet, "assets/sprites/spr_079_a034_c1.png");
        assert_eq!(e3.palette.as_deref(), Some("spr_017"));

        // Large enemy bounds: x in [-16..32) => width=48, offset_x=8; y in [-16..16) => height=32, offset_y=0.
        let f = e0.clips["idle_down"].frames[0];
        assert_eq!(f.width, 48);
        assert_eq!(f.height, 32);
        assert_eq!(f.offset_x, 8);
        assert_eq!(f.offset_y, 0);
        assert_eq!(f.duration_ticks, 9);

        // Verify both block 0 TL pixel (1,1)=3 and block 7 BR pixel (40+2, 24+2)=11 are assembled!
        let large_sheet = extracted
            .sheets
            .iter()
            .find(|s| s.id == "spr_079_a034_c1")
            .unwrap();
        let px = |x: u16, y: u16| -> u8 {
            large_sheet.pixels
                [usize::from(f.y + y) * large_sheet.width as usize + usize::from(f.x + x)]
        };
        assert_eq!(px(1, 1), 3);
        assert_eq!(px(42, 26), 11);

        assert_eq!(e1.sheet, "assets/sprites/pc_0.png");
        assert_eq!(e1.palette.as_deref(), Some("spr_215"));
        assert!(e1.clips.is_empty());
    }
}
