use std::collections::BTreeMap;

use crate::rom::RomImage;

/// Maximum pixel width of a packed OAM sprite atlas row (expanded if a single frame is wider).
const ATLAS_TARGET_WIDTH: u32 = 512;

/// One assembled SNES multi-tile OAM sprite frame with tight bounds in OAM pixel space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AssembledOamFrame {
    pub width: u32,
    pub height: u32,
    /// Center offset in SNES Y-down OAM space (`min_x + width / 2`).
    pub offset_x: i16,
    /// Center offset in SNES Y-down OAM space (`min_y + height / 2`).
    pub offset_y: i16,
    /// Indexed 4bpp pixels (`0..=15`, `0` = transparent), row-major `width * height`.
    pub pixels: Vec<u8>,
}

/// Packed frame placement inside an assembled indexed PNG atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PackedOamFrame {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub offset_x: i16,
    pub offset_y: i16,
}

/// Packed indexed sprite atlas containing assembled OAM frames and optional transparent slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackedOamAtlas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub frames: BTreeMap<u8, PackedOamFrame>,
    pub blank_frame: Option<PackedOamFrame>,
}

/// Number of 16x16 OAM blocks per frame for enemy/sprite `size_cls` (`0..=3` -> `4, 8, 12, 16`).
pub(crate) const fn oam_block_count(size_cls: u8) -> usize {
    ((size_cls & 0x03) as usize + 1) * 4
}

/// Byte stride of one assembly frame record (`n_blocks * 10` = `40, 80, 120, 160`).
pub(crate) const fn oam_frame_stride(size_cls: u8) -> usize {
    oam_block_count(size_cls) * 10
}

/// Strip partition describing how 8x8 quadrant words map to 16x16 OAM blocks for each `size_cls`.
///
/// Within each strip of `sb` blocks (`sb * 4` little-endian `u16` tile words):
/// for local block `lb in 0..sb`, the four 8x8 quadrants `[TL, TR, BL, BR]` live at
/// `[base + lb*2, base + lb*2 + 1, base + sb*2 + lb*2, base + sb*2 + lb*2 + 1]`.
pub(crate) const fn oam_strip_blocks(size_cls: u8) -> &'static [usize] {
    match size_cls & 0x03 {
        0 => &[4],
        1 => &[8],
        2 => &[4, 4, 4],
        _ => &[8, 8],
    }
}

/// Computes `(file_offset, byte_span)` for each valid entry in the sprite assembly pointer table.
pub(crate) fn compute_asm_table_spans(
    rom: &RomImage,
    ptrs_offset: usize,
    count: usize,
) -> Vec<Option<(usize, usize)>> {
    let mut raw_offsets = Vec::with_capacity(count);
    let mut sorted = Vec::new();
    let rom_len = rom.bytes().len();

    for idx in 0..count {
        let off = rom
            .read_u24(ptrs_offset + idx * 3)
            .ok()
            .filter(|ptr| (0xC0_0000..=0xFF_FFFF).contains(ptr))
            .and_then(RomImage::snes_to_file_offset)
            .filter(|&off| off < rom_len);
        raw_offsets.push(off);
        if let Some(o) = off {
            sorted.push(o);
        }
    }

    sorted.sort_unstable();
    sorted.dedup();

    raw_offsets
        .into_iter()
        .map(|opt| {
            let base = opt?;
            let next = sorted
                .get(sorted.partition_point(|&o| o <= base))
                .copied()
                .unwrap_or(rom_len);
            let span = next.saturating_sub(base);
            (span > 0).then_some((base, span))
        })
        .collect()
}

/// Assembles one SNES multi-tile OAM sprite frame into an indexed 4bpp pixel buffer.
pub(crate) fn assemble_oam_frame(
    rom: &RomImage,
    tiles: &[[u8; 64]],
    asm_base: usize,
    asm_span: usize,
    size_cls: u8,
    frame_id: u8,
) -> Option<AssembledOamFrame> {
    let n_blocks = oam_block_count(size_cls);
    let stride = oam_frame_stride(size_cls);
    let rel_off = usize::from(frame_id).checked_mul(stride)?;
    if rel_off.checked_add(stride)? > asm_span {
        return None;
    }
    let rec_off = asm_base.checked_add(rel_off)?;
    let rec = rom.slice(rec_off, stride).ok()?;

    let offsets_base = n_blocks * 8;
    let strips = oam_strip_blocks(size_cls);

    // Pass 1: collect all valid non-zero 8x8 tile placements and compute tight OAM bounds.
    let mut placements: Vec<(usize, bool, bool, i32, i32)> = Vec::with_capacity(n_blocks * 4);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    let mut word_base = 0usize;
    let mut block_base = 0usize;
    for &sb in strips {
        for lb in 0..sb {
            let block_idx = block_base + lb;
            let dx = i32::from(rec[offsets_base + block_idx * 2] as i8);
            let dy = i32::from(rec[offsets_base + block_idx * 2 + 1] as i8);
            let quad_words = [
                (word_base + lb * 2, 0, 0),
                (word_base + lb * 2 + 1, 8, 0),
                (word_base + sb * 2 + lb * 2, 0, 8),
                (word_base + sb * 2 + lb * 2 + 1, 8, 8),
            ];
            for (w_idx, qdx, qdy) in quad_words {
                let word = u16::from_le_bytes([rec[w_idx * 2], rec[w_idx * 2 + 1]]);
                let tile_idx = usize::from(word & 0x0FFF);
                if tile_idx == 0 || tile_idx >= tiles.len() {
                    continue;
                }
                let flip_x = (word & 0x4000) != 0;
                let flip_y = (word & 0x8000) != 0;
                let qx = dx + qdx;
                let qy = dy + qdy;
                min_x = min_x.min(qx);
                min_y = min_y.min(qy);
                max_x = max_x.max(qx + 8);
                max_y = max_y.max(qy + 8);
                placements.push((tile_idx, flip_x, flip_y, qx, qy));
            }
        }
        word_base += sb * 4;
        block_base += sb;
    }

    if placements.is_empty() {
        return None;
    }

    let width = u32::try_from(max_x - min_x).ok()?;
    let height = u32::try_from(max_y - min_y).ok()?;
    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let mut pixels = vec![0u8; w_usize.checked_mul(h_usize)?];

    // Pass 2: blit in OAM index order (lower OAM index has higher priority on SNES).
    for (tile_idx, flip_x, flip_y, qx, qy) in placements {
        let tile = &tiles[tile_idx];
        let dst_x0 = usize::try_from(qx - min_x).ok()?;
        let dst_y0 = usize::try_from(qy - min_y).ok()?;
        for py in 0..8usize {
            let sy = if flip_y { 7 - py } else { py };
            let row_base = (dst_y0 + py) * w_usize + dst_x0;
            for px in 0..8usize {
                let sx = if flip_x { 7 - px } else { px };
                let color = tile[sy * 8 + sx];
                if color != 0 && pixels[row_base + px] == 0 {
                    pixels[row_base + px] = color;
                }
            }
        }
    }

    let offset_x = i16::try_from(min_x + (max_x - min_x) / 2).unwrap_or(0);
    let offset_y = i16::try_from(min_y + (max_y - min_y) / 2).unwrap_or(0);

    Some(AssembledOamFrame {
        width,
        height,
        offset_x,
        offset_y,
        pixels,
    })
}

/// Shelf-packs assembled OAM frames into a single compact indexed 4bpp atlas.
pub(crate) fn pack_oam_frames(
    assembled: &BTreeMap<u8, AssembledOamFrame>,
    include_blank_slot: bool,
) -> Option<PackedOamAtlas> {
    if assembled.is_empty() {
        return None;
    }

    let max_frame_w = assembled.values().map(|f| f.width).max().unwrap_or(8);
    let max_row_w = ATLAS_TARGET_WIDTH.max(max_frame_w);

    let mut placements: Vec<(Option<u8>, u32, u32, u32, u32)> =
        Vec::with_capacity(assembled.len() + usize::from(include_blank_slot));
    let mut cur_x = 0u32;
    let mut cur_y = 0u32;
    let mut row_h = 0u32;
    let mut atlas_w = 0u32;

    for (&frame_id, frame) in assembled {
        if cur_x > 0 && cur_x.saturating_add(frame.width) > max_row_w {
            cur_x = 0;
            cur_y = cur_y.saturating_add(row_h);
            row_h = 0;
        }
        placements.push((Some(frame_id), cur_x, cur_y, frame.width, frame.height));
        cur_x = cur_x.saturating_add(frame.width);
        row_h = row_h.max(frame.height);
        atlas_w = atlas_w.max(cur_x);
    }

    let mut blank_pos = None;
    if include_blank_slot {
        let bw = 8u32;
        let bh = 8u32;
        if cur_x > 0 && cur_x.saturating_add(bw) > max_row_w {
            cur_x = 0;
            cur_y = cur_y.saturating_add(row_h);
            row_h = 0;
        }
        blank_pos = Some((cur_x, cur_y, bw, bh));
        cur_x = cur_x.saturating_add(bw);
        row_h = row_h.max(bh);
        atlas_w = atlas_w.max(cur_x);
    }

    let atlas_h = cur_y.saturating_add(row_h);
    if atlas_w == 0 || atlas_h == 0 {
        return None;
    }

    let aw = usize::try_from(atlas_w).ok()?;
    let ah = usize::try_from(atlas_h).ok()?;
    let mut pixels = vec![0u8; aw.checked_mul(ah)?];
    let mut frames = BTreeMap::new();

    for (opt_id, x, y, w, h) in placements {
        let Some(frame_id) = opt_id else {
            continue;
        };
        let frame = &assembled[&frame_id];
        let (Ok(fx), Ok(fy), Ok(fw), Ok(fh)) = (
            u16::try_from(x),
            u16::try_from(y),
            u16::try_from(w),
            u16::try_from(h),
        ) else {
            continue;
        };
        let fw_u = usize::from(fw);
        let fh_u = usize::from(fh);
        let fx_u = usize::from(fx);
        let fy_u = usize::from(fy);
        for row in 0..fh_u {
            let src = &frame.pixels[row * fw_u..(row + 1) * fw_u];
            let dst_off = (fy_u + row) * aw + fx_u;
            pixels[dst_off..dst_off + fw_u].copy_from_slice(src);
        }
        frames.insert(
            frame_id,
            PackedOamFrame {
                x: fx,
                y: fy,
                width: fw,
                height: fh,
                offset_x: frame.offset_x,
                offset_y: frame.offset_y,
            },
        );
    }

    let blank_frame = blank_pos.and_then(|(x, y, w, h)| {
        Some(PackedOamFrame {
            x: u16::try_from(x).ok()?,
            y: u16::try_from(y).ok()?,
            width: u16::try_from(w).ok()?,
            height: u16::try_from(h).ok()?,
            offset_x: 0,
            offset_y: 0,
        })
    });

    Some(PackedOamAtlas {
        width: atlas_w,
        height: atlas_h,
        pixels,
        frames,
        blank_frame,
    })
}
