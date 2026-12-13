use std::fs;
use std::path::Path;

use pendulum_schema::{PaletteCycle, PaletteDef, PaletteKeyframeAnim, Rgba8};
use thiserror::Error;

use crate::export::ImportError;
use crate::rom::RomImage;

/// Verified US v1.0 file offset of uncompressed location BG palettes.
pub const LOCATION_PALETTES_OFFSET: usize = 0x36_24C0;
/// Each location palette holds 7 sub-palettes of 15 BGR555 colors (210 bytes).
pub const LOCATION_PALETTE_STRIDE: usize = 210;
/// Number of location palette records in the table (`loc_000`..`loc_087`).
pub const LOCATION_PALETTE_COUNT: usize = 88;
/// Verified US v1.0 file offset of 88 `u16` relative offsets into location palette animation scripts.
pub const LOCATION_PALETTE_ANIMS_OFFSET: usize = 0x3D_F9C7;
/// Base file offset added to entries from [`LOCATION_PALETTE_ANIMS_OFFSET`].
pub const LOCATION_PALETTE_ANIMS_DATA_OFFSET: usize = 0x3D_FA77;
const MAX_PALETTE_ANIM_ENTRIES: usize = 32;

/// Verified US v1.0 file offset of uncompressed sprite palettes.
pub const SPRITE_PALETTES_OFFSET: usize = 0x24_0000;
/// Each sprite palette holds 12 BGR555 colors mapped to CGRAM indices 4..=15.
pub const SPRITE_PALETTE_STRIDE: usize = 24;
/// Number of sprite palette records in the table.
pub const SPRITE_PALETTE_COUNT: usize = 256;

#[derive(Debug, Error)]
pub enum GraphicsError {
    #[error("invalid image dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("invalid indexed palette length {len} (expected 1..=256)")]
    InvalidPaletteLen { len: usize },
    #[error("pixel buffer length {actual} does not match {expected} ({width}x{height})")]
    BufferSizeMismatch {
        actual: usize,
        expected: usize,
        width: u32,
        height: u32,
    },
    #[error("PNG encoding failed: {0}")]
    PngEncode(#[from] png::EncodingError),
    #[error("I/O error writing PNG {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Scale the low five bits to the nearest 8-bit channel value.
const fn snes_channel_to_u8(c5: u16) -> u8 {
    (((c5 & 0x001F) * 255 + 15) / 31) as u8
}

/// Converts a 15-bit SNES BGR555 color (`0bbbbbgggggrrrrr`) to 8-bit RGBA.
pub const fn bgr555_to_rgba8(color: u16, alpha: u8) -> Rgba8 {
    Rgba8 {
        r: snes_channel_to_u8(color),
        g: snes_channel_to_u8(color >> 5),
        b: snes_channel_to_u8(color >> 10),
        a: alpha,
    }
}

/// Decodes little-endian BGR555 color pairs into [`Rgba8`] entries.
pub fn decode_palette_bgr555(bytes: &[u8], transparent_zero: bool) -> Vec<Rgba8> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .map(|(idx, &pair)| {
            let raw = u16::from_le_bytes(pair);
            let alpha = if transparent_zero && idx == 0 { 0 } else { 255 };
            bgr555_to_rgba8(raw, alpha)
        })
        .collect()
}

/// Extracts all 88 location palettes as 128-color (`8 x 16`) [`PaletteDef`] records.
pub fn extract_location_palettes(rom: &RomImage) -> Result<Vec<PaletteDef>, ImportError> {
    let mut palettes = Vec::with_capacity(LOCATION_PALETTE_COUNT);
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    for idx in 0..LOCATION_PALETTE_COUNT {
        let offset = LOCATION_PALETTES_OFFSET + idx * LOCATION_PALETTE_STRIDE;
        let raw = rom.slice(offset, LOCATION_PALETTE_STRIDE)?;

        let mut colors = Vec::with_capacity(128);
        // Sub-palette 0 is reserved/transparent.
        colors.resize(16, transparent);
        for sub in 0..7 {
            colors.push(transparent);
            colors.extend(decode_palette_bgr555(&raw[sub * 30..(sub + 1) * 30], false));
        }

        let (cycles, keyframes) = extract_location_palette_anims(rom, idx)?;
        palettes.push(PaletteDef {
            id: format!("loc_{idx:03}"),
            colors,
            cycles,
            keyframes,
        });
    }

    Ok(palettes)
}

/// Decodes Bank `$3D` (`0x3D_F9C7` / `0x3D_FA77`) palette rotations (`0x20`/`0x30`) and
/// Bank `$F6` BGR555 keyframe animations (`0x1X`/`0x8X`) for location palette `pal_idx`.
fn extract_location_palette_anims(
    rom: &RomImage,
    pal_idx: usize,
) -> Result<(Vec<PaletteCycle>, Vec<PaletteKeyframeAnim>), ImportError> {
    let mut cycles = Vec::new();
    let mut keyframes = Vec::new();

    let table_end = LOCATION_PALETTE_ANIMS_OFFSET + LOCATION_PALETTE_COUNT * 2;
    let bytes = rom.bytes();
    if table_end > bytes.len() {
        return Ok((cycles, keyframes));
    }
    if bytes[LOCATION_PALETTE_ANIMS_OFFSET..table_end]
        .iter()
        .all(|&b| b == 0)
    {
        return Ok((cycles, keyframes));
    }

    let rel = usize::from(rom.read_u16(LOCATION_PALETTE_ANIMS_OFFSET + pal_idx * 2)?);
    let mut pos = LOCATION_PALETTE_ANIMS_DATA_OFFSET + rel;
    let mut entry_count = 0usize;

    while pos < bytes.len() && bytes[pos] != 0x00 && entry_count < MAX_PALETTE_ANIM_ENTRIES {
        let b0 = bytes[pos];
        match b0 >> 4 {
            0x2 | 0x3 => {
                // 4-byte in-place color rotation: [mode, start_idx, count_minus_1, interval].
                // $3D:E532 (0x20) rotates left (`reverse = true`); $3D:E4E8 (0x30) rotates right.
                if pos + 4 > bytes.len() {
                    break;
                }
                let start_index = bytes[pos + 1];
                let count_m1 = bytes[pos + 2];
                let interval_ticks = u16::from(bytes[pos + 3]);
                let end_index = start_index.saturating_add(count_m1);
                if count_m1 > 0 && interval_ticks > 0 && usize::from(end_index) < 128 {
                    cycles.push(PaletteCycle {
                        start_index,
                        end_index,
                        interval_ticks,
                        reverse: (b0 >> 4) == 0x2,
                    });
                }
                pos += 4;
                entry_count += 1;
            }
            0x1 => {
                // 7-byte sequential keyframe animation: [0x10|(n-1), start, count, interval, ptr24].
                if pos + 7 > bytes.len() {
                    break;
                }
                let n_frames = usize::from(b0 & 0x0F) + 1;
                let start_index = bytes[pos + 1];
                let num_colors = usize::from(bytes[pos + 2]);
                let interval_ticks = u16::from(bytes[pos + 3]);
                let ptr24 = rom.read_u24(pos + 4)?;
                pos += 7;
                entry_count += 1;

                if let Some(anim) = decode_keyframe_palette_anim(
                    bytes,
                    start_index,
                    num_colors,
                    interval_ticks,
                    ptr24,
                    &(0..n_frames as u8).collect::<Vec<_>>(),
                ) {
                    keyframes.push(anim);
                }
            }
            0x8 => {
                // Custom-sequence keyframe animation: 7-byte header + ((b0 & 0x0F) + 1) frame indices.
                let seq_len = usize::from(b0 & 0x0F) + 1;
                if pos + 7 + seq_len > bytes.len() {
                    break;
                }
                let start_index = bytes[pos + 1];
                let num_colors = usize::from(bytes[pos + 2]);
                let interval_ticks = u16::from(bytes[pos + 3]);
                let ptr24 = rom.read_u24(pos + 4)?;
                let seq = &bytes[pos + 7..pos + 7 + seq_len];
                pos += 7 + seq_len;
                entry_count += 1;

                if let Some(anim) = decode_keyframe_palette_anim(
                    bytes,
                    start_index,
                    num_colors,
                    interval_ticks,
                    ptr24,
                    seq,
                ) {
                    keyframes.push(anim);
                }
            }
            0x0 => {
                // Skip stray non-zero low-nibble padding byte (present in 3 retail records after 0x8B).
                pos += 1;
            }
            _ => break,
        }
    }

    Ok((cycles, keyframes))
}

fn decode_keyframe_palette_anim(
    bytes: &[u8],
    start_index: u8,
    num_colors: usize,
    interval_ticks: u16,
    ptr24: u32,
    frame_seq: &[u8],
) -> Option<PaletteKeyframeAnim> {
    if num_colors == 0
        || interval_ticks == 0
        || frame_seq.is_empty()
        || usize::from(start_index) + num_colors > 128
    {
        return None;
    }
    let foff = RomImage::snes_to_file_offset(ptr24)?;
    let frame_bytes = num_colors.checked_mul(2)?;
    let mut frames = Vec::with_capacity(frame_seq.len());
    for &frame_idx in frame_seq {
        let start = foff.checked_add(usize::from(frame_idx).checked_mul(frame_bytes)?)?;
        let end = start.checked_add(frame_bytes)?;
        if end > bytes.len() {
            return None;
        }
        frames.push(decode_palette_bgr555(&bytes[start..end], false));
    }
    Some(PaletteKeyframeAnim {
        start_index,
        interval_ticks,
        frames,
    })
}

/// Extracts all 256 sprite palettes as 16-color [`PaletteDef`] records.
pub fn extract_sprite_palettes(rom: &RomImage) -> Result<Vec<PaletteDef>, ImportError> {
    let mut palettes = Vec::with_capacity(SPRITE_PALETTE_COUNT);
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    let opaque_black = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    for idx in 0..SPRITE_PALETTE_COUNT {
        let offset = SPRITE_PALETTES_OFFSET + idx * SPRITE_PALETTE_STRIDE;
        let raw = rom.slice(offset, SPRITE_PALETTE_STRIDE)?;

        let mut colors = Vec::with_capacity(16);
        colors.push(transparent);
        colors.extend([opaque_black; 3]);
        colors.extend(decode_palette_bgr555(raw, false));

        palettes.push(PaletteDef {
            id: format!("spr_{idx:03}"),
            colors,
            cycles: Vec::new(),
            keyframes: Vec::new(),
        });
    }

    Ok(palettes)
}

/// Decodes one 8x8 SNES 2bpp planar tile (16 bytes) into row-major 2-bit palette indices.
pub fn decode_tile_2bpp(tile: &[u8; 16]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for y in 0..8 {
        let bp0 = tile[y * 2];
        let bp1 = tile[y * 2 + 1];
        for x in 0..8 {
            let bit = 7 - x;
            let px = ((bp0 >> bit) & 1) | (((bp1 >> bit) & 1) << 1);
            out[y * 8 + x] = px;
        }
    }
    out
}

/// Decodes one 8x8 SNES 4bpp planar tile (32 bytes) into row-major 4-bit palette indices.
pub fn decode_tile_4bpp(tile: &[u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for y in 0..8 {
        let bp0 = tile[y * 2];
        let bp1 = tile[y * 2 + 1];
        let bp2 = tile[16 + y * 2];
        let bp3 = tile[16 + y * 2 + 1];
        for x in 0..8 {
            let bit = 7 - x;
            let px = ((bp0 >> bit) & 1)
                | (((bp1 >> bit) & 1) << 1)
                | (((bp2 >> bit) & 1) << 2)
                | (((bp3 >> bit) & 1) << 3);
            out[y * 8 + x] = px;
        }
    }
    out
}

/// Packs decoded 8x8 tiles into a row-major indexed image grid (`tiles_per_row` tiles wide).
pub fn assemble_tile_sheet(tiles: &[[u8; 64]], tiles_per_row: u32) -> (u32, u32, Vec<u8>) {
    if tiles.is_empty() || tiles_per_row == 0 {
        return (0, 0, Vec::new());
    }
    let cols = tiles_per_row as usize;
    let rows = tiles.len().div_ceil(cols);
    let width_px = cols * 8;
    let height_px = rows * 8;
    let mut pixels = vec![0u8; width_px * height_px];

    for (idx, tile) in tiles.iter().enumerate() {
        let tx = (idx % cols) * 8;
        let ty = (idx / cols) * 8;
        for py in 0..8 {
            let dst_start = (ty + py) * width_px + tx;
            let src_start = py * 8;
            pixels[dst_start..dst_start + 8].copy_from_slice(&tile[src_start..src_start + 8]);
        }
    }

    (width_px as u32, height_px as u32, pixels)
}

/// Encodes row-major palette indices and RGBA palette entries into an indexed PNG byte buffer.
pub fn encode_indexed_png(
    width: u32,
    height: u32,
    indices: &[u8],
    palette: &[Rgba8],
) -> Result<Vec<u8>, GraphicsError> {
    if width == 0 || height == 0 {
        return Err(GraphicsError::InvalidDimensions { width, height });
    }
    if palette.is_empty() || palette.len() > 256 {
        return Err(GraphicsError::InvalidPaletteLen { len: palette.len() });
    }
    let expected = width
        .checked_mul(height)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(GraphicsError::InvalidDimensions { width, height })?;
    if indices.len() != expected {
        return Err(GraphicsError::BufferSizeMismatch {
            actual: indices.len(),
            expected,
            width,
            height,
        });
    }

    let rgb: Vec<u8> = palette.iter().flat_map(|c| [c.r, c.g, c.b]).collect();
    let trns: Vec<u8> = palette.iter().map(|c| c.a).collect();

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(rgb);
        encoder.set_trns(trns);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(indices)?;
    }
    Ok(out)
}

/// Encodes and writes an indexed PNG image to disk.
pub fn write_indexed_png(
    path: &Path,
    width: u32,
    height: u32,
    indices: &[u8],
    palette: &[Rgba8],
) -> Result<(), GraphicsError> {
    let encoded = encode_indexed_png(width, height, indices, palette)?;
    fs::write(path, encoded).map_err(|source| GraphicsError::Io {
        path: path.display().to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn converts_bgr555_colors_accurately() {
        assert_eq!(
            bgr555_to_rgba8(0x0000, 0),
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0
            }
        );
        assert_eq!(
            bgr555_to_rgba8(0x7FFF, 255),
            Rgba8 {
                r: 255,
                g: 255,
                b: 255,
                a: 255
            }
        );
        assert_eq!(
            bgr555_to_rgba8(0x001F, 255),
            Rgba8 {
                r: 255,
                g: 0,
                b: 0,
                a: 255
            }
        );
        assert_eq!(
            bgr555_to_rgba8(0x03E0, 255),
            Rgba8 {
                r: 0,
                g: 255,
                b: 0,
                a: 255
            }
        );
        assert_eq!(
            bgr555_to_rgba8(0x7C00, 255),
            Rgba8 {
                r: 0,
                g: 0,
                b: 255,
                a: 255
            }
        );
    }

    #[test]
    fn every_bgr555_word_decodes_to_the_nearest_rgb8_values() {
        let bytes: Vec<_> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
        let colors = decode_palette_bgr555(&bytes, true);
        assert_eq!(colors.len(), 1 << 16);
        for (word, color) in (0..=u16::MAX).zip(colors) {
            // With denominator 31 there is one unique nearest integer.
            // Check the error bound directly, including words with bit 15 set.
            for (shift, channel) in [(0, color.r), (5, color.g), (10, color.b)] {
                let value = (word >> shift) & 31;
                assert!(
                    (u16::from(channel) * 31).abs_diff(value * 255) <= 15,
                    "word {word:#06x} at bit {shift} yielded {channel}"
                );
            }
            assert_eq!(color.a, if word == 0 { 0 } else { 255 });
        }
        assert_eq!(bgr555_to_rgba8(0xffff, 128).a, 128);
    }

    #[test]
    fn decodes_2bpp_and_4bpp_planar_tiles() {
        let mut tile2 = [0u8; 16];
        // Row 0: bp0=0b1010_0000, bp1=0b1100_0000 -> pixels [3, 2, 1, 0, 0, 0, 0, 0]
        tile2[0] = 0b1010_0000;
        tile2[1] = 0b1100_0000;
        let out2 = decode_tile_2bpp(&tile2);
        assert_eq!(&out2[0..8], &[3, 2, 1, 0, 0, 0, 0, 0]);

        let mut tile4 = [0u8; 32];
        // Row 0: bp0=0x80, bp1=0x40, bp2=0x20, bp3=0x10 -> pixels [1, 2, 4, 8, 0, 0, 0, 0]
        tile4[0] = 0x80;
        tile4[1] = 0x40;
        tile4[16] = 0x20;
        tile4[17] = 0x10;
        let out4 = decode_tile_4bpp(&tile4);
        assert_eq!(&out4[0..8], &[1, 2, 4, 8, 0, 0, 0, 0]);
    }

    #[test]
    fn assembles_tile_sheet_and_roundtrips_indexed_png() {
        let mut t0 = [0u8; 64];
        t0[0] = 1;
        let mut t1 = [0u8; 64];
        t1[63] = 2;

        let (w, h, pixels) = assemble_tile_sheet(&[t0, t1], 2);
        assert_eq!((w, h), (16, 8));
        assert_eq!(pixels[0], 1);
        assert_eq!(pixels[7 * 16 + 15], 2);

        let palette = vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            Rgba8 {
                r: 255,
                g: 40,
                b: 10,
                a: 255,
            },
            Rgba8 {
                r: 20,
                g: 200,
                b: 240,
                a: 128,
            },
        ];

        let encoded = encode_indexed_png(w, h, &pixels, &palette).expect("encode indexed PNG");
        let decoder = png::Decoder::new(Cursor::new(encoded));
        let mut reader = decoder.read_info().expect("read PNG header");
        let info = reader.info();
        assert_eq!(info.width, 16);
        assert_eq!(info.height, 8);
        assert_eq!(info.color_type, png::ColorType::Indexed);
        assert_eq!(
            info.palette.as_deref(),
            Some(&[0, 0, 0, 255, 40, 10, 20, 200, 240][..])
        );
        assert_eq!(info.trns.as_deref(), Some(&[0, 255, 128][..]));

        let mut decoded_pixels = vec![0u8; reader.output_buffer_size().expect("buf size")];
        reader
            .next_frame(&mut decoded_pixels)
            .expect("decode PNG pixels");
        assert_eq!(decoded_pixels, pixels);
    }

    #[test]
    fn extracts_location_palette_rotations_and_keyframe_animations() {
        let mut bytes = vec![0u8; crate::rom::HIROM_4MB_SIZE];

        // Put two BGR555 frame colors at 0x36_7000 (SNES 0xF6_7000): frame 0 = red, frame 1 = green.
        bytes[0x36_7000..0x36_7002].copy_from_slice(&0x001Fu16.to_le_bytes());
        bytes[0x36_7002..0x36_7004].copy_from_slice(&0x03E0u16.to_le_bytes());
        // Put 3-frame 2-color table at 0x36_7100 (SNES 0xF6_7100): f0=(red,blue), f1=(green,white), f2=(blue,red).
        bytes[0x36_7100..0x36_7104].copy_from_slice(&[0x1F, 0x00, 0x00, 0x7C]);
        bytes[0x36_7104..0x36_7108].copy_from_slice(&[0xE0, 0x03, 0xFF, 0x7F]);
        bytes[0x36_7108..0x36_710C].copy_from_slice(&[0x00, 0x7C, 0x1F, 0x00]);

        // Palette 1 points to rel offset 0x0002 (leave rel 0x0000 = 0x00 terminator for all other palettes!).
        bytes[LOCATION_PALETTE_ANIMS_OFFSET + 2..LOCATION_PALETTE_ANIMS_OFFSET + 4]
            .copy_from_slice(&2u16.to_le_bytes());
        let mut script = Vec::new();
        // 1) 0x30 rotate right: start=0x61, count_m1=3 (indices 0x61..=0x64), interval=6
        script.extend_from_slice(&[0x30, 0x61, 0x03, 0x06]);
        // 2) 0x20 rotate left: start=0x7D, count_m1=2 (indices 0x7D..=0x7F), interval=12
        script.extend_from_slice(&[0x20, 0x7D, 0x02, 0x0C]);
        // 3) 0x11 sequential 2-frame keyframe: start=0x28, count=1, interval=8, ptr=0xF6_7000
        script.extend_from_slice(&[0x11, 0x28, 0x01, 0x08, 0x00, 0x70, 0xF6]);
        // 4) 0x83 ping-pong 4-step keyframe: start=0x31, count=2, interval=10, ptr=0xF6_7100, seq=[0,1,2,1]
        script.extend_from_slice(&[0x83, 0x31, 0x02, 0x0A, 0x00, 0x71, 0xF6, 0, 1, 2, 1]);
        // 5) stray 0x01 padding byte followed by another valid 0x30 rotation and 0x00 terminator
        script.push(0x01);
        script.extend_from_slice(&[0x30, 0x11, 0x02, 0x04]);
        script.push(0x00);
        bytes[LOCATION_PALETTE_ANIMS_DATA_OFFSET + 2
            ..LOCATION_PALETTE_ANIMS_DATA_OFFSET + 2 + script.len()]
            .copy_from_slice(&script);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let pals = extract_location_palettes(&rom).expect("extract location palettes");
        assert!(pals[0].cycles.is_empty());
        assert!(pals[0].keyframes.is_empty());

        let p1 = &pals[1];
        assert_eq!(p1.cycles.len(), 3);
        assert_eq!(
            p1.cycles[0],
            PaletteCycle {
                start_index: 0x61,
                end_index: 0x64,
                interval_ticks: 6,
                reverse: false,
            }
        );
        assert_eq!(
            p1.cycles[1],
            PaletteCycle {
                start_index: 0x7D,
                end_index: 0x7F,
                interval_ticks: 12,
                reverse: true,
            }
        );
        assert_eq!(p1.cycles[2].start_index, 0x11);
        assert_eq!(p1.cycles[2].end_index, 0x13);

        assert_eq!(p1.keyframes.len(), 2);
        assert_eq!(p1.keyframes[0].start_index, 0x28);
        assert_eq!(p1.keyframes[0].interval_ticks, 8);
        assert_eq!(p1.keyframes[0].frames.len(), 2);
        assert_eq!(p1.keyframes[0].frames[0][0].r, 255);
        assert_eq!(p1.keyframes[0].frames[1][0].g, 255);

        assert_eq!(p1.keyframes[1].start_index, 0x31);
        assert_eq!(p1.keyframes[1].frames.len(), 4);
        assert_eq!(p1.keyframes[1].frames[1], p1.keyframes[1].frames[3]);

        // Verify pendulum-core evaluates keyframe updates across ticks.
        let eval0 = pendulum_core::eval_cycled_palette(p1, 0);
        let eval8 = pendulum_core::eval_cycled_palette(p1, 8);
        assert_eq!(eval0[0x28].r, 255);
        assert_eq!(eval8[0x28].g, 255);
    }
}
