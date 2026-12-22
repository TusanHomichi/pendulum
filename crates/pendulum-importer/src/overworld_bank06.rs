mod entry;
mod overlay;
mod palette;

pub(crate) use entry::load_overworld_script;
pub(crate) use overlay::extract_overworld_bg3;
pub use overlay::{OVERWORLD_BG3_MAPS_OFFSET, decode_snes_64x32_screenblocks};
pub(crate) use palette::extract_overworld_palette_keyframes_with_script;

use pendulum_schema::{Rgba8, TileCell};

use crate::export::ImportError;
use crate::graphics::{assemble_tile_sheet, decode_palette_bgr555, decode_tile_4bpp};
use crate::maps::decode_bg_word;
use crate::rom::RomImage;
use crate::text::{SubstringDictionary, decode_compressed_lines};
use crate::tilesets::{IndexedImage, decompress_snes_ptr};

/// Verified US v1.0 file offset of Bank `$06` overworld location-name pointers (`112` x `u16` offsets into `$06:F000..$06:F3FF`).
pub const OVERWORLD_LOCATION_NAMES_OFFSET: usize = 0x06_F400;
const OVERWORLD_LOCATION_NAME_COUNT: usize = 112;

/// Verified US v1.0 file offset of Bank `$06` overworld era header pointers (`8` x `u16` offsets).
pub const OVERWORLD_ERA_HDRS_OFFSET: usize = 0x06_FD00;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed 4bpp overworld graphics chunks.
pub const OVERWORLD_GFX_PTRS_OFFSET: usize = 0x06_FE20;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed 256-color overworld BGR555 palettes (`512` bytes each, indexed by `hdr[10]`).
pub const OVERWORLD_PALETTES_OFFSET: usize = 0x06_FEA0;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed overworld L2+L1 metatile assemblies (`4096` bytes each, indexed by `hdr[16]`).
pub const OVERWORLD_METATILES_OFFSET: usize = 0x06_FF00;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed Bank `$06` overworld grids (`12288` bytes = two `96x64` layers, indexed by `hdr[17]`).
pub const OVERWORLD_PTRS_OFFSET: usize = 0x06_FF20;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed 8x8-tile overworld collision tables (`512` bytes = `256` L1 metatiles x 4 nibbles, indexed by `hdr[18]`).
pub const OVERWORLD_COLLISION_OFFSET: usize = 0x06_FF80;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed overworld exit tables (indexed by `hdr[21]`).
pub const OVERWORLD_EXITS_OFFSET: usize = 0x06_FFC0;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed overworld era scripts (indexed by `hdr[22]`, loaded to `$7F:0400`).
pub const OVERWORLD_SCRIPTS_OFFSET: usize = 0x06_FFE0;

pub(crate) const OVERWORLD_META_W: usize = 96;
pub(crate) const OVERWORLD_META_H: usize = 64;
pub(crate) const OVERWORLD_LAYER_BYTES: usize = OVERWORLD_META_W * OVERWORLD_META_H;
pub(crate) const OVERWORLD_GRID_BYTES: usize = OVERWORLD_LAYER_BYTES * 2;
pub(crate) const OVERWORLD_TILE_W: u16 = (OVERWORLD_META_W * 2) as u16;
pub(crate) const OVERWORLD_TILE_H: u16 = (OVERWORLD_META_H * 2) as u16;
pub(crate) const OVERWORLD_PALETTE_BYTES: usize = 512;
pub(crate) const OVERWORLD_COLLISION_BYTES: usize = 512;
pub(crate) const OVERWORLD_METATILES_BYTES: usize = 4096;

const BANK_06_BASE: usize = 0x06_0000;
const OVERWORLD_ERA_HDR_LEN: usize = 23;
const OVERWORLD_VRAM_TILES: usize = 1024;
const CHUNK_SKIP_FLAG: u8 = 0x80;

const DEFAULT_OVERWORLD_PALETTE: [Rgba8; 16] = [
    Rgba8 {
        r: 22,
        g: 54,
        b: 122,
        a: 255,
    },
    Rgba8 {
        r: 62,
        g: 134,
        b: 68,
        a: 255,
    },
    Rgba8 {
        r: 112,
        g: 98,
        b: 92,
        a: 255,
    },
    Rgba8 {
        r: 38,
        g: 96,
        b: 52,
        a: 255,
    },
    Rgba8 {
        r: 196,
        g: 172,
        b: 116,
        a: 255,
    },
    Rgba8 {
        r: 44,
        g: 108,
        b: 178,
        a: 255,
    },
    Rgba8 {
        r: 164,
        g: 148,
        b: 118,
        a: 255,
    },
    Rgba8 {
        r: 218,
        g: 172,
        b: 76,
        a: 255,
    },
    Rgba8 {
        r: 216,
        g: 224,
        b: 234,
        a: 255,
    },
    Rgba8 {
        r: 74,
        g: 148,
        b: 212,
        a: 255,
    },
    Rgba8 {
        r: 152,
        g: 112,
        b: 74,
        a: 255,
    },
    Rgba8 {
        r: 92,
        g: 78,
        b: 110,
        a: 255,
    },
    Rgba8 {
        r: 78,
        g: 114,
        b: 86,
        a: 255,
    },
    Rgba8 {
        r: 192,
        g: 76,
        b: 52,
        a: 255,
    },
    Rgba8 {
        r: 136,
        g: 156,
        b: 92,
        a: 255,
    },
    Rgba8 {
        r: 184,
        g: 150,
        b: 102,
        a: 255,
    },
];

/// Decoded Bank `$06` 23-byte overworld era descriptor (`0x06_FD00` table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverworldEraHeader {
    pub gfx_chunks: [u8; 8],
    pub bg3_gfx_idx: Option<usize>,
    pub palette_idx: usize,
    pub keyframe_palette_idx: Option<usize>,
    pub metatile_idx: usize,
    pub map_idx: usize,
    pub collision_idx: usize,
    pub bg3_map_idx: Option<usize>,
    pub exit_idx: usize,
    pub script_idx: Option<usize>,
}

/// Decoded L2 + L1 metatile assemblies (`256` entries each of four 16-bit SNES BG words).
#[derive(Debug, Clone)]
pub(crate) struct OverworldMetatiles {
    pub l2: [[u16; 4]; 256],
    pub l1: [[u16; 4]; 256],
}

/// Decoded 8x8-tile collision and aerial-vehicle landing eligibility masks for a Mode 7 overworld map.
#[derive(Debug, Clone)]
pub(crate) struct OverworldCollision {
    pub solid: Vec<bool>,
    pub landable: Vec<bool>,
}

/// Reads the 23-byte Bank `$06` descriptor for overworld era `idx`, falling back to
/// identity table indices when a minimal synthetic ROM omits `0x06_FD00`.
pub(crate) fn read_overworld_era_header(
    rom: &RomImage,
    idx: usize,
) -> Result<OverworldEraHeader, ImportError> {
    let ptr = usize::from(rom.read_u16(OVERWORLD_ERA_HDRS_OFFSET + idx * 2)?);
    if ptr != 0 {
        let hdr_off = BANK_06_BASE + ptr;
        if hdr_off + OVERWORLD_ERA_HDR_LEN <= rom.bytes().len() {
            let hdr = rom.slice(hdr_off, OVERWORLD_ERA_HDR_LEN)?;
            let mut gfx_chunks = [CHUNK_SKIP_FLAG; 8];
            gfx_chunks.copy_from_slice(&hdr[..8]);
            return Ok(OverworldEraHeader {
                gfx_chunks,
                bg3_gfx_idx: ((hdr[8] & CHUNK_SKIP_FLAG) == 0).then_some(usize::from(hdr[8])),
                palette_idx: usize::from(hdr[10]),
                keyframe_palette_idx: ((hdr[11] & CHUNK_SKIP_FLAG) == 0)
                    .then_some(usize::from(hdr[11])),
                metatile_idx: usize::from(hdr[16]),
                map_idx: usize::from(hdr[17]),
                collision_idx: usize::from(hdr[18]),
                bg3_map_idx: ((hdr[20] & CHUNK_SKIP_FLAG) == 0).then_some(usize::from(hdr[20])),
                exit_idx: usize::from(hdr[21]),
                script_idx: ((hdr[22] & CHUNK_SKIP_FLAG) == 0).then_some(usize::from(hdr[22])),
            });
        }
    }

    Ok(OverworldEraHeader {
        gfx_chunks: [CHUNK_SKIP_FLAG; 8],
        bg3_gfx_idx: None,
        palette_idx: idx,
        keyframe_palette_idx: None,
        metatile_idx: idx,
        map_idx: idx,
        collision_idx: idx,
        bg3_map_idx: None,
        exit_idx: idx,
        script_idx: None,
    })
}

/// Extracts the 1024-tile 4bpp indexed overworld tileset sheet (`ts_ow_NN`) from `0x06_FE20`.
pub(crate) fn extract_overworld_tileset(
    rom: &RomImage,
    era_idx: usize,
    hdr: &OverworldEraHeader,
    overworld_colors: &[Rgba8],
) -> Result<Option<IndexedImage>, ImportError> {
    let mut tiles = vec![[0u8; 64]; OVERWORLD_VRAM_TILES];
    let mut any_chunk = false;

    for (slot, &chunk_id) in hdr.gfx_chunks.iter().enumerate() {
        if (chunk_id & CHUNK_SKIP_FLAG) != 0 {
            continue;
        }
        let ptr_off = OVERWORLD_GFX_PTRS_OFFSET + usize::from(chunk_id) * 3;
        if ptr_off + 3 > rom.bytes().len() {
            continue;
        }
        let ptr = rom.read_u24(ptr_off)?;
        let Some(raw) = decompress_snes_ptr(rom, ptr)? else {
            continue;
        };
        any_chunk = true;
        for (t, tile_bytes) in raw.as_chunks::<32>().0.iter().take(128).enumerate() {
            let dst = slot * 128 + t;
            if dst < tiles.len() {
                tiles[dst] = decode_tile_4bpp(tile_bytes);
            }
        }
    }

    if !any_chunk {
        return Ok(None);
    }

    let (width, height, pixels) = assemble_tile_sheet(&tiles, 16);
    let mut vis_palette = if overworld_colors.len() >= 48 {
        overworld_colors[32..48].to_vec()
    } else if overworld_colors.len() >= 16 {
        overworld_colors[..16].to_vec()
    } else {
        DEFAULT_OVERWORLD_PALETTE.to_vec()
    };
    if let Some(first) = vis_palette.first_mut() {
        first.a = 0;
    }

    Ok(Some(IndexedImage {
        id: format!("ts_ow_{era_idx:02}"),
        width,
        height,
        pixels,
        palette: vis_palette,
    }))
}

/// Extracts the 256-color BGR555 overworld palette (`512` bytes) from `0x06_FEA0[palette_idx]`.
pub(crate) fn extract_overworld_palette(
    rom: &RomImage,
    palette_idx: usize,
) -> Result<Vec<Rgba8>, ImportError> {
    let ptr_off = OVERWORLD_PALETTES_OFFSET + palette_idx * 3;
    if ptr_off + 3 <= rom.bytes().len() {
        let ptr = rom.read_u24(ptr_off)?;
        if let Some(raw_pal) = decompress_snes_ptr(rom, ptr)?
            && raw_pal.len() == OVERWORLD_PALETTE_BYTES
            && raw_pal.iter().any(|&b| b != 0)
        {
            return Ok(decode_palette_bgr555(&raw_pal, false));
        }
    }

    let mut colors = Vec::with_capacity(256);
    for _ in 0..16 {
        colors.extend_from_slice(&DEFAULT_OVERWORLD_PALETTE);
    }
    Ok(colors)
}

/// Extracts L2 (`0..2048`) and L1 (`2048..4096`) 16x16 metatile assemblies from `0x06_FF00[metatile_idx]`.
pub(crate) fn extract_overworld_metatiles(
    rom: &RomImage,
    metatile_idx: usize,
) -> Result<Option<OverworldMetatiles>, ImportError> {
    let ptr_off = OVERWORLD_METATILES_OFFSET + metatile_idx * 3;
    if ptr_off + 3 > rom.bytes().len() {
        return Ok(None);
    }
    let ptr = rom.read_u24(ptr_off)?;
    let Some(raw) = decompress_snes_ptr(rom, ptr)? else {
        return Ok(None);
    };
    if raw.len() < OVERWORLD_METATILES_BYTES {
        return Ok(None);
    }

    let mut l2 = [[0u16; 4]; 256];
    let mut l1 = [[0u16; 4]; 256];
    for m in 0..256 {
        let lo = m * 8;
        let hi = 2048 + m * 8;
        l2[m] = [
            u16::from_le_bytes([raw[lo], raw[lo + 1]]),
            u16::from_le_bytes([raw[lo + 2], raw[lo + 3]]),
            u16::from_le_bytes([raw[lo + 4], raw[lo + 5]]),
            u16::from_le_bytes([raw[lo + 6], raw[lo + 7]]),
        ];
        l1[m] = [
            u16::from_le_bytes([raw[hi], raw[hi + 1]]),
            u16::from_le_bytes([raw[hi + 2], raw[hi + 3]]),
            u16::from_le_bytes([raw[hi + 4], raw[hi + 5]]),
            u16::from_le_bytes([raw[hi + 6], raw[hi + 7]]),
        ];
    }

    Ok(Some(OverworldMetatiles { l2, l1 }))
}

/// Expands a `96x64` overworld metatile grid into `192x128` 8x8 [`TileCell`]s using real
/// Bank `$06` metatile word definitions (`[tl, tr, bl, br]`).
pub(crate) fn expand_overworld_metatile_layer(
    raw_layer: &[u8],
    metatiles: &[[u16; 4]; 256],
) -> Vec<TileCell> {
    let w = usize::from(OVERWORLD_TILE_W);
    let h = usize::from(OVERWORLD_TILE_H);
    let mut out = vec![TileCell::default(); w * h];

    for my in 0..OVERWORLD_META_H {
        for mx in 0..OVERWORLD_META_W {
            let meta_id = usize::from(raw_layer[my * OVERWORLD_META_W + mx]);
            let words = metatiles[meta_id];
            let tx = mx * 2;
            let ty = my * 2;
            out[ty * w + tx] = decode_bg_word(words[0]);
            out[ty * w + tx + 1] = decode_bg_word(words[1]);
            out[(ty + 1) * w + tx] = decode_bg_word(words[2]);
            out[(ty + 1) * w + tx + 1] = decode_bg_word(words[3]);
        }
    }

    out
}

/// Fallback metatile-ID layer expansion used only when a synthetic ROM omits `0x06_FF00`.
pub(crate) fn expand_overworld_fallback_layer(
    raw: &[u8],
    fallback_zero_to_one: bool,
) -> Vec<TileCell> {
    let w = usize::from(OVERWORLD_TILE_W);
    let h = usize::from(OVERWORLD_TILE_H);
    let mut out = vec![TileCell::default(); w * h];
    for my in 0..OVERWORLD_META_H {
        for mx in 0..OVERWORLD_META_W {
            let raw_tile = u16::from(raw[my * OVERWORLD_META_W + mx]);
            let tile = if fallback_zero_to_one && raw_tile == 0 {
                1
            } else {
                raw_tile
            };
            let cell = TileCell {
                tile,
                palette: 0,
                flip_x: false,
                flip_y: false,
                high_priority: false,
            };
            let tx = mx * 2;
            let ty = my * 2;
            out[ty * w + tx] = cell;
            out[ty * w + tx + 1] = cell;
            out[(ty + 1) * w + tx] = cell;
            out[(ty + 1) * w + tx + 1] = cell;
        }
    }
    out
}

/// Extracts 8x8-tile overworld terrain collision and aerial-vehicle landing masks from `0x06_FF80[collision_idx]`.
///
/// Each L1 metatile maps to 2 bytes (`4` x 4-bit quadrant nibbles: `[TL, TR]` then `[BL, BR]`):
/// - bit 1 (`0x02`): impassable on foot (ocean, mountains, cliffs, void)
/// - bits 0..1 == `0` (`(nib & 0x03) == 0`): valid open terrain for aerial landing
pub(crate) fn extract_overworld_collision(
    rom: &RomImage,
    collision_idx: usize,
    raw_l1_layer: &[u8],
) -> Result<OverworldCollision, ImportError> {
    let w = usize::from(OVERWORLD_TILE_W);
    let h = usize::from(OVERWORLD_TILE_H);
    let total = w * h;
    let mut solid = vec![false; total];
    let mut landable = vec![true; total];

    let ptr_off = OVERWORLD_COLLISION_OFFSET + collision_idx * 3;
    if ptr_off + 3 > rom.bytes().len() {
        return Ok(OverworldCollision { solid, landable });
    }
    let ptr = rom.read_u24(ptr_off)?;
    let Some(raw_col) = decompress_snes_ptr(rom, ptr)? else {
        return Ok(OverworldCollision { solid, landable });
    };
    if raw_col.len() < OVERWORLD_COLLISION_BYTES {
        return Ok(OverworldCollision { solid, landable });
    }

    for my in 0..OVERWORLD_META_H {
        for mx in 0..OVERWORLD_META_W {
            let m1 = usize::from(raw_l1_layer[my * OVERWORLD_META_W + mx]);
            let top = raw_col[m1 * 2];
            let bot = raw_col[m1 * 2 + 1];
            let quads = [
                (mx * 2, my * 2, top >> 4),
                (mx * 2 + 1, my * 2, top & 0x0F),
                (mx * 2, my * 2 + 1, bot >> 4),
                (mx * 2 + 1, my * 2 + 1, bot & 0x0F),
            ];
            for (tx, ty, nib) in quads {
                let idx = ty * w + tx;
                solid[idx] = (nib & 0x02) != 0;
                landable[idx] = (nib & 0x03) == 0;
            }
        }
    }

    Ok(OverworldCollision { solid, landable })
}

/// Extracts Bank `$06` compressed overworld location labels from `0x06_F400` (`0..112`).
pub(crate) fn extract_overworld_location_names(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<Vec<String>, ImportError> {
    let mut names = Vec::with_capacity(OVERWORLD_LOCATION_NAME_COUNT);
    for idx in 0..OVERWORLD_LOCATION_NAME_COUNT {
        let ptr_off = OVERWORLD_LOCATION_NAMES_OFFSET + idx * 2;
        if ptr_off + 2 > rom.bytes().len() {
            break;
        }
        let ptr = usize::from(rom.read_u16(ptr_off)?);
        if !(0xF000..0xF400).contains(&ptr) {
            names.push(String::new());
            continue;
        }
        let str_off = BANK_06_BASE + ptr;
        if str_off >= rom.bytes().len() {
            names.push(String::new());
            continue;
        }
        let lines = decode_compressed_lines(&rom.bytes()[str_off..], dict);
        let label = lines
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        names.push(label);
    }
    Ok(names)
}
