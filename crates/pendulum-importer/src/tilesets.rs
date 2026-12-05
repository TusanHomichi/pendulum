use pendulum_schema::{PaletteDef, Rgba8};

use crate::export::ImportError;
use crate::graphics::{assemble_tile_sheet, decode_tile_2bpp, decode_tile_4bpp};
use crate::lzss::decompress_lzss;
use crate::rom::RomImage;

/// Verified US v1.0 file offset of the 54 L1/L2 tileset chunk-slot definitions (8 bytes each).
pub const L12_TILESET_TABLE_OFFSET: usize = 0x36_1C00;
/// Number of L1/L2 background tilesets.
pub const L12_TILESET_COUNT: usize = 54;
/// Number of L3 overlay 2bpp background tilesets.
pub const L3_TILESET_COUNT: usize = 19;

/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed metatile tables.
pub const TILE_ASSEMBLY_PTRS_OFFSET: usize = 0x36_2100;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed tileset graphics.
pub const TILESET_GFX_PTRS_OFFSET: usize = 0x36_2220;

/// Verified US v1.0 file offset of the uncompressed 8x8 2bpp bitmap font (96 glyphs).
pub const FONT_8X8_OFFSET: usize = 0x3F_3000;
const FONT_8X8_GLYPHS: usize = 96;

const L12_VRAM_TILES: usize = 1024;
const L3_ASSEMBLY_BASE_INDEX: usize = 64;
const MAX_LZSS_BYTES: usize = 64 * 1024;

/// Decoded indexed-palette image ready to encode as a PNG asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedImage {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub palette: Vec<Rgba8>,
}

/// Collection of 16x16 metatiles (four 16-bit SNES BG map entries `[tl, tr, bl, br]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileAssembly {
    pub metatiles: Vec<[u16; 4]>,
}

/// Pair of extracted L1/L2 and L3 metatile assembly tables.
pub type TileAssemblySets = (Vec<Option<TileAssembly>>, Vec<Option<TileAssembly>>);

/// Extracts L1/L2 (`0..54`) and L3 (`64..83`) metatile assemblies from `TILE_ASSEMBLY_PTRS_OFFSET`.
pub fn extract_tile_assemblies(rom: &RomImage) -> Result<TileAssemblySets, ImportError> {
    let mut l12 = Vec::with_capacity(L12_TILESET_COUNT);
    for idx in 0..L12_TILESET_COUNT {
        l12.push(decode_assembly_at(rom, idx)?);
    }

    let mut l3 = Vec::with_capacity(L3_TILESET_COUNT);
    for idx in 0..L3_TILESET_COUNT {
        l3.push(decode_assembly_at(rom, L3_ASSEMBLY_BASE_INDEX + idx)?);
    }

    Ok((l12, l3))
}

/// Extracts all populated L1/L2 (`ts_l12_NNN`) and L3 (`ts_l3_NN`) indexed tileset sheets.
pub fn extract_tilesets(
    rom: &RomImage,
    location_palettes: &[PaletteDef],
) -> Result<Vec<IndexedImage>, ImportError> {
    let pal_4bpp = visualization_palette_4bpp(location_palettes);
    let pal_2bpp = default_grayscale_palette(4);
    let mut out = Vec::new();

    for ts in 0..L12_TILESET_COUNT {
        let slots = rom.slice(L12_TILESET_TABLE_OFFSET + ts * 8, 8)?;
        let mut tiles = vec![[0u8; 64]; L12_VRAM_TILES];
        let mut any_chunk = false;

        for (slot, &chunk_id) in slots.iter().take(6).enumerate() {
            if chunk_id == 0xFF {
                continue;
            }
            let Some(raw) = decompress_gfx_chunk(rom, chunk_id)? else {
                continue;
            };
            any_chunk = true;
            for (t, tile_bytes) in raw.as_chunks::<32>().0.iter().enumerate() {
                let dst = 256 + slot * 128 + t;
                if dst < tiles.len() {
                    tiles[dst] = decode_tile_4bpp(tile_bytes);
                }
            }
        }

        let slot6 = slots[6];
        if slot6 != 0xFF
            && let Some(raw) = decompress_gfx_chunk(rom, slot6)?
        {
            any_chunk = true;
            for (t, tile_bytes) in raw.as_chunks::<32>().0.iter().take(256).enumerate() {
                tiles[t] = decode_tile_4bpp(tile_bytes);
            }
        }

        if any_chunk {
            let (width, height, pixels) = assemble_tile_sheet(&tiles, 16);
            out.push(IndexedImage {
                id: format!("ts_l12_{ts:03}"),
                width,
                height,
                pixels,
                palette: pal_4bpp.clone(),
            });
        }
    }

    for ts3 in 0..L3_TILESET_COUNT {
        let Some(raw) = decompress_gfx_chunk(rom, ts3 as u8)? else {
            continue;
        };
        let decoded: Vec<[u8; 64]> = raw
            .as_chunks::<16>()
            .0
            .iter()
            .map(decode_tile_2bpp)
            .collect();
        if decoded.is_empty() {
            continue;
        }
        let (width, height, pixels) = assemble_tile_sheet(&decoded, 16);
        out.push(IndexedImage {
            id: format!("ts_l3_{ts3:02}"),
            width,
            height,
            pixels,
            palette: pal_2bpp.clone(),
        });
    }

    Ok(out)
}

/// Extracts the 96-glyph 8x8 2bpp bitmap font (`font_8x8`) as a 128x48 indexed sheet.
pub fn extract_font_8x8(rom: &RomImage) -> Result<IndexedImage, ImportError> {
    let raw = rom.slice(FONT_8X8_OFFSET, FONT_8X8_GLYPHS * 16)?;
    let tiles: Vec<[u8; 64]> = raw
        .as_chunks::<16>()
        .0
        .iter()
        .map(decode_tile_2bpp)
        .collect();
    let (width, height, pixels) = assemble_tile_sheet(&tiles, 16);
    let palette = vec![
        Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        },
        Rgba8 {
            r: 64,
            g: 64,
            b: 72,
            a: 255,
        },
        Rgba8 {
            r: 160,
            g: 164,
            b: 176,
            a: 255,
        },
        Rgba8 {
            r: 248,
            g: 248,
            b: 252,
            a: 255,
        },
    ];

    Ok(IndexedImage {
        id: "font_8x8".to_string(),
        width,
        height,
        pixels,
        palette,
    })
}

/// Builds an indexed grayscale visualization palette (`0` = transparent, `1..len` = opaque gray).
pub(crate) fn default_grayscale_palette(len: usize) -> Vec<Rgba8> {
    let mut palette = Vec::with_capacity(len);
    for idx in 0..len {
        if idx == 0 {
            palette.push(Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            });
        } else {
            let v = ((idx * 255) / (len - 1).max(1)) as u8;
            palette.push(Rgba8 {
                r: v,
                g: v,
                b: v,
                a: 255,
            });
        }
    }
    palette
}

fn visualization_palette_4bpp(location_palettes: &[PaletteDef]) -> Vec<Rgba8> {
    if let Some(first) = location_palettes.first()
        && first.colors.len() >= 32
        && first.colors[17..32]
            .iter()
            .any(|c| c.r != 0 || c.g != 0 || c.b != 0)
    {
        return first.colors[16..32].to_vec();
    }
    default_grayscale_palette(16)
}

fn decode_assembly_at(rom: &RomImage, ptr_idx: usize) -> Result<Option<TileAssembly>, ImportError> {
    let ptr24 = rom.read_u24(TILE_ASSEMBLY_PTRS_OFFSET + ptr_idx * 3)?;
    let Some(raw) = decompress_snes_ptr(rom, ptr24)? else {
        return Ok(None);
    };
    if raw.len() < 8 {
        return Ok(None);
    }
    let metatiles = raw
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| {
            [
                u16::from_le_bytes([chunk[0], chunk[1]]),
                u16::from_le_bytes([chunk[2], chunk[3]]),
                u16::from_le_bytes([chunk[4], chunk[5]]),
                u16::from_le_bytes([chunk[6], chunk[7]]),
            ]
        })
        .collect();
    Ok(Some(TileAssembly { metatiles }))
}

fn decompress_gfx_chunk(rom: &RomImage, chunk_id: u8) -> Result<Option<Vec<u8>>, ImportError> {
    let ptr24 = rom.read_u24(TILESET_GFX_PTRS_OFFSET + usize::from(chunk_id) * 3)?;
    decompress_snes_ptr(rom, ptr24)
}

pub(crate) fn decompress_snes_ptr(
    rom: &RomImage,
    ptr24: u32,
) -> Result<Option<Vec<u8>>, ImportError> {
    if !(0xC0_0000..=0xFF_FFFF).contains(&ptr24) {
        return Ok(None);
    }
    let Some(file_off) = RomImage::snes_to_file_offset(ptr24) else {
        return Ok(None);
    };
    let avail = MAX_LZSS_BYTES.min(rom.bytes().len().saturating_sub(file_off));
    let slice = rom.slice(file_off, avail)?;
    Ok(decompress_lzss(slice, MAX_LZSS_BYTES).ok())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::graphics::encode_indexed_png;
    use crate::rom::HIROM_4MB_SIZE;

    pub(crate) fn wrap_lzss_literals(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut body = Vec::new();
        for chunk in payload.chunks(8) {
            body.push(0x00);
            body.extend_from_slice(chunk);
            if chunk.len() < 8 {
                body.resize(body.len() + (8 - chunk.len()), 0x00);
            }
        }
        out.extend_from_slice(&(body.len() as u16).to_le_bytes());
        out.extend_from_slice(&body);
        out.push(0x00);
        out
    }

    #[test]
    fn extracts_l12_vram_slots_l3_tiles_assemblies_and_font_8x8() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Clear unused L1/L2 slots to 0xFF.
        bytes[L12_TILESET_TABLE_OFFSET..L12_TILESET_TABLE_OFFSET + L12_TILESET_COUNT * 8]
            .fill(0xFF);
        // Tileset 0 uses chunk 20 in slot 0 (VRAM tile 256) and chunk 21 in slot 6 (VRAM tile 0).
        bytes[L12_TILESET_TABLE_OFFSET] = 20;
        bytes[L12_TILESET_TABLE_OFFSET + 6] = 21;

        // Chunk 20 (1x 4bpp tile with pixel 1 at top-left) at 0x280000 (SNES 0xE80000).
        let mut tile_a = [0u8; 32];
        tile_a[0] = 0x80;
        let lz_a = wrap_lzss_literals(&tile_a);
        bytes[0x28_0000..0x28_0000 + lz_a.len()].copy_from_slice(&lz_a);
        bytes[TILESET_GFX_PTRS_OFFSET + 20 * 3..TILESET_GFX_PTRS_OFFSET + 20 * 3 + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE8]);

        // Chunk 21 (1x 4bpp tile with pixel 2 at top-left) at 0x281000 (SNES 0xE81000).
        let mut tile_b = [0u8; 32];
        tile_b[1] = 0x80;
        let lz_b = wrap_lzss_literals(&tile_b);
        bytes[0x28_1000..0x28_1000 + lz_b.len()].copy_from_slice(&lz_b);
        bytes[TILESET_GFX_PTRS_OFFSET + 21 * 3..TILESET_GFX_PTRS_OFFSET + 21 * 3 + 3]
            .copy_from_slice(&[0x00, 0x10, 0xE8]);

        // L3 chunk 0 (1x 2bpp tile with pixel 3 at top-left) at 0x282000 (SNES 0xE82000).
        let mut tile_l3 = [0u8; 16];
        tile_l3[0] = 0x80;
        tile_l3[1] = 0x80;
        let lz_l3 = wrap_lzss_literals(&tile_l3);
        bytes[0x28_2000..0x28_2000 + lz_l3.len()].copy_from_slice(&lz_l3);
        bytes[TILESET_GFX_PTRS_OFFSET..TILESET_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x20, 0xE8]);

        // L1/L2 assembly 0 (1 metatile = [1, 2, 3, 4]) at 0x283000 (SNES 0xE83000).
        let mut asm0 = Vec::new();
        for w in [1u16, 2, 3, 4] {
            asm0.extend_from_slice(&w.to_le_bytes());
        }
        let lz_asm = wrap_lzss_literals(&asm0);
        bytes[0x28_3000..0x28_3000 + lz_asm.len()].copy_from_slice(&lz_asm);
        bytes[TILE_ASSEMBLY_PTRS_OFFSET..TILE_ASSEMBLY_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x30, 0xE8]);

        // Font 8x8 glyph 0 pixel (0,0) = 3.
        bytes[FONT_8X8_OFFSET] = 0x80;
        bytes[FONT_8X8_OFFSET + 1] = 0x80;

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let (l12_asm, l3_asm) = extract_tile_assemblies(&rom).expect("assemblies");
        assert_eq!(l12_asm.len(), L12_TILESET_COUNT);
        assert_eq!(l3_asm.len(), L3_TILESET_COUNT);
        assert_eq!(
            l12_asm[0].as_ref().expect("asm 0").metatiles[0],
            [1, 2, 3, 4]
        );

        let sheets = extract_tilesets(&rom, &[]).expect("tilesets");
        assert_eq!(sheets.len(), 2);
        let l12_sheet = &sheets[0];
        assert_eq!(l12_sheet.id, "ts_l12_000");
        assert_eq!((l12_sheet.width, l12_sheet.height), (128, 512));
        // Slot 6 lands at VRAM tile 0 -> pixel (0, 0).
        assert_eq!(l12_sheet.pixels[0], 2);
        // Slot 0 lands at VRAM tile 256 (row 16, col 0 -> y=128, x=0).
        assert_eq!(l12_sheet.pixels[128 * 128], 1);

        let l3_sheet = &sheets[1];
        assert_eq!(l3_sheet.id, "ts_l3_00");
        assert_eq!(l3_sheet.pixels[0], 3);

        let font = extract_font_8x8(&rom).expect("font_8x8");
        assert_eq!(font.id, "font_8x8");
        assert_eq!((font.width, font.height), (128, 48));
        assert_eq!(font.pixels[0], 3);
        let png_bytes =
            encode_indexed_png(font.width, font.height, &font.pixels, &font.palette).expect("png");
        assert!(!png_bytes.is_empty());
    }
}
