use pendulum_schema::{
    BlendMode, LayerDriftClock, LayerOverlaySpec, LayerScrollOrigin, MapLayer, Rgba8, TileCell,
};

use super::entry::{LoadedOverworldScript, OverworldEntryState};
use super::{OVERWORLD_GFX_PTRS_OFFSET, OverworldEraHeader};
use crate::export::ImportError;
use crate::graphics::{assemble_tile_sheet, decode_tile_2bpp};
use crate::maps::decode_bg_word;
use crate::rom::RomImage;
use crate::tilesets::{IndexedImage, decompress_snes_ptr};

/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed `64x32` SNES BG3
/// overlay screenblock tilemaps (`4096` bytes = `2048` 16-bit BG words, indexed by `hdr[20]`).
pub const OVERWORLD_BG3_MAPS_OFFSET: usize = 0x06_FF40;

pub(crate) const OVERWORLD_BG3_WIDTH_TILES: u16 = 64;
pub(crate) const OVERWORLD_BG3_HEIGHT_TILES: u16 = 32;
pub(crate) const OVERWORLD_BG3_MAP_WORDS: usize =
    (OVERWORLD_BG3_WIDTH_TILES as usize) * (OVERWORLD_BG3_HEIGHT_TILES as usize);
pub(crate) const OVERWORLD_BG3_MAP_BYTES: usize = OVERWORLD_BG3_MAP_WORDS * 2;
const OVERWORLD_BG3_MAX_TILES: usize = 256;

const BANK_C2_BASE: usize = 0x02_0000;
const SCREEN_BG3: u8 = 0x04;
const SUBSCREEN_LAYERS_MASK: u8 = 0x13; // BG1 | BG2 | OBJ
const BGMODE_BG3_PRIORITY_BIT: u8 = 0x08;
const CGWSEL_SUBSCREEN_ENABLE: u8 = 0x02;
const CGADSUB_BG3_ENABLE: u8 = 0x04;
const CGADSUB_HALF_COLOR: u8 = 0x40;
const CGADSUB_SUBTRACT: u8 = 0x80;

/// Extracted overworld `bg3` overlay layer and its companion 2bpp 8x8 indexed tileset sheet.
#[derive(Debug, Clone)]
pub(crate) struct ExtractedOverworldBg3 {
    pub layer: MapLayer,
    pub tileset: IndexedImage,
}

/// Decodes a `2048`-word SNES `BG3SC` `64x32` nametable (`2 x 32x32` side-by-side screenblocks)
/// into row-major `64x32` [`TileCell`]s.
#[must_use]
pub fn decode_snes_64x32_screenblocks(words: &[u16]) -> Option<Vec<TileCell>> {
    if words.len() != OVERWORLD_BG3_MAP_WORDS {
        return None;
    }
    let mut out = vec![TileCell::default(); OVERWORLD_BG3_MAP_WORDS];
    for ty in 0..usize::from(OVERWORLD_BG3_HEIGHT_TILES) {
        for tx in 0..usize::from(OVERWORLD_BG3_WIDTH_TILES) {
            let screenblock = tx >> 5;
            let src_idx = screenblock * 1024 + ty * 32 + (tx & 31);
            out[ty * usize::from(OVERWORLD_BG3_WIDTH_TILES) + tx] = decode_bg_word(words[src_idx]);
        }
    }
    Some(out)
}

/// Decodes the SNES color-math blend mode for an enabled main-screen overworld `BG3` overlay
/// from the Bank `$C2` PPU mirror values `(TM, TS, CGWSEL, CGADSUB)`.
#[must_use]
pub(crate) const fn decode_overworld_bg3_blend(
    tm: u8,
    ts: u8,
    cgwsel: u8,
    cgadsub: u8,
) -> BlendMode {
    if (tm & SCREEN_BG3) != 0
        && (cgwsel & CGWSEL_SUBSCREEN_ENABLE) != 0
        && (cgadsub & CGADSUB_BG3_ENABLE) != 0
        && (ts & SUBSCREEN_LAYERS_MASK) != 0
    {
        if (cgadsub & CGADSUB_SUBTRACT) != 0 {
            BlendMode::Subtractive
        } else if (cgadsub & CGADSUB_HALF_COLOR) != 0 {
            BlendMode::AlphaHalf
        } else {
            BlendMode::Additive5Bit
        }
    } else {
        BlendMode::Normal
    }
}

/// Decodes a Bank `$C2` `op $35 fn16` native BG3 scroll-drift task directly from its 65816
/// instruction stream, supporting both counter-mask integer stepping (`IntervalStep`) and
/// `$C2:0F38` 16.16 fixed-point accumulation (`FixedPoint16_16`) without hardcoding era IDs.
pub(crate) fn decode_bank_c2_bg3_drift(rom: &RomImage, fn_addr: u16) -> Option<LayerDriftClock> {
    let start = BANK_C2_BASE.checked_add(usize::from(fn_addr))?;
    let bytes = rom.bytes().get(start..)?;

    // Both BG3 drift idioms begin with the pause gate `LDA $0294; BIT #$10; BNE exit`.
    if bytes.len() < 7 || bytes[..5] != [0xAD, 0x94, 0x02, 0x89, 0x10] || bytes[5] != 0xD0 {
        return None;
    }
    let exit_rel = bytes[6] as i8;
    if exit_rel <= 0 {
        return None;
    }
    let body = bytes.get(7..)?;
    decode_interval_step_drift(body).or_else(|| decode_fixed_point_drift(body))
}

/// Matches the camera-delta coupling epilogue shared by all overworld BG3 drift tasks:
/// `LDA $24; CLC; ADC $1BF1; STA $24; LDA $2A; CLC; ADC $1BF3; STA $2A`.
const CAM_DELTA_COUPLING: [u8; 16] = [
    0xA5, 0x24, 0x18, 0x6D, 0xF1, 0x1B, 0x85, 0x24, // BG3HOFS += $1BF1
    0xA5, 0x2A, 0x18, 0x6D, 0xF3, 0x1B, 0x85, 0x2A, // BG3VOFS += $1BF3
];

/// Decodes `REP #$20; LDX $4E; INC $0022,X` followed by 1..=2 `(v22 & mask) == 0` step blocks
/// modifying `$24` (`BG3HOFS`) / `$2A` (`BG3VOFS`) and camera-delta coupling.
fn decode_interval_step_drift(body: &[u8]) -> Option<LayerDriftClock> {
    const PREFIX: [u8; 7] = [0xC2, 0x20, 0xA6, 0x4E, 0xFE, 0x22, 0x00];
    if !body.starts_with(&PREFIX) {
        return None;
    }
    let mut pos = PREFIX.len();
    let mut step_x_px: i8 = 0;
    let mut period_x_ticks: u16 = 0;
    let mut step_y_px: i8 = 0;
    let mut period_y_ticks: u16 = 0;

    // Decode 1 or 2 `LDA $0022,X; AND #mask16; BNE next; <INC/DEC $24/$2A>...` blocks.
    while body.get(pos..pos + 3) == Some(&[0xBD, 0x22, 0x00]) {
        if body.get(pos + 3) != Some(&0x29) || body.get(pos + 6) != Some(&0xD0) {
            return None;
        }
        let mask = u16::from_le_bytes([*body.get(pos + 4)?, *body.get(pos + 5)?]);
        let period = mask.checked_add(1)?;
        if period == 0 || (period & mask) != 0 {
            return None;
        }
        let rel = *body.get(pos + 7)? as i8;
        if rel <= 0 || (rel & 1) != 0 {
            return None;
        }
        let block_start = pos + 8;
        let block_end = block_start + usize::try_from(rel).ok()?;
        let ops = body.get(block_start..block_end)?;
        for pair in ops.as_chunks::<2>().0 {
            match pair {
                [0xC6, 0x24] => {
                    if period_x_ticks != 0 && period_x_ticks != period {
                        return None;
                    }
                    period_x_ticks = period;
                    step_x_px = step_x_px.checked_sub(1)?;
                }
                [0xE6, 0x24] => {
                    if period_x_ticks != 0 && period_x_ticks != period {
                        return None;
                    }
                    period_x_ticks = period;
                    step_x_px = step_x_px.checked_add(1)?;
                }
                [0xC6, 0x2A] => {
                    if period_y_ticks != 0 && period_y_ticks != period {
                        return None;
                    }
                    period_y_ticks = period;
                    step_y_px = step_y_px.checked_sub(1)?;
                }
                [0xE6, 0x2A] => {
                    if period_y_ticks != 0 && period_y_ticks != period {
                        return None;
                    }
                    period_y_ticks = period;
                    step_y_px = step_y_px.checked_add(1)?;
                }
                _ => return None,
            }
        }
        pos = block_end;
    }

    if (period_x_ticks == 0 && period_y_ticks == 0)
        || body.get(pos..pos + CAM_DELTA_COUPLING.len()) != Some(&CAM_DELTA_COUPLING)
    {
        return None;
    }

    Some(LayerDriftClock::IntervalStep {
        step_x_px,
        period_x_ticks,
        step_y_px,
        period_y_ticks,
    })
}

/// Decodes one-time 16.16 velocity initialization into task slots `$001A/$001C/$001E/$0020,X`
/// followed by `$C2:0F38` integration into `$24`/`$2A` and camera-delta coupling.
fn decode_fixed_point_drift(body: &[u8]) -> Option<LayerDriftClock> {
    // LDX $4E; LDA $0002,X; REP #$20; BNE loop
    const PREFIX: [u8; 8] = [0xA6, 0x4E, 0xBD, 0x02, 0x00, 0xC2, 0x20, 0xD0];
    if !body.starts_with(&PREFIX) {
        return None;
    }
    let rel = *body.get(PREFIX.len())? as i8;
    if rel <= 0 {
        return None;
    }
    let init_start = PREFIX.len() + 1;
    let init_end = init_start + usize::try_from(rel).ok()?;
    let init = body.get(init_start..init_end)?;

    // Init block must begin with `INC $0002,X`.
    if !init.starts_with(&[0xFE, 0x02, 0x00]) {
        return None;
    }
    let mut ip = 3usize;
    let mut acc: Option<u16> = None;
    let mut vx_lo: Option<u16> = None;
    let mut vx_hi: Option<u16> = None;
    let mut vy_lo: Option<u16> = None;
    let mut vy_hi: Option<u16> = None;

    while ip < init.len() {
        let op = init[ip];
        let imm = u16::from_le_bytes([*init.get(ip + 1)?, *init.get(ip + 2)?]);
        ip += 3;
        let write_slot = |slot: u16,
                          val: u16,
                          vx_lo: &mut Option<u16>,
                          vx_hi: &mut Option<u16>,
                          vy_lo: &mut Option<u16>,
                          vy_hi: &mut Option<u16>|
         -> Option<()> {
            match slot {
                0x001A => *vx_lo = Some(val),
                0x001C => *vx_hi = Some(val),
                0x001E => *vy_lo = Some(val),
                0x0020 => *vy_hi = Some(val),
                _ => return None,
            }
            Some(())
        };
        match op {
            0xA9 => acc = Some(imm),
            0x9D => write_slot(imm, acc?, &mut vx_lo, &mut vx_hi, &mut vy_lo, &mut vy_hi)?,
            0x9E => write_slot(imm, 0, &mut vx_lo, &mut vx_hi, &mut vy_lo, &mut vy_hi)?,
            _ => return None,
        }
    }

    // Verify exact `$0F38` fixed-point update on `$24`/`$2A` plus camera coupling.
    const INTEGRATE_AND_COUPLE: [u8; 23] = [
        0xA5, 0x24, 0x9D, 0x14, 0x00, // LDA $24; STA $0014,X
        0xA5, 0x2A, 0x9D, 0x18, 0x00, // LDA $2A; STA $0018,X
        0x20, 0x38, 0x0F, // JSR $0F38
        0xBD, 0x14, 0x00, 0x85, 0x24, // LDA $0014,X; STA $24
        0xBD, 0x18, 0x00, 0x85, 0x2A, // LDA $0018,X; STA $2A
    ];
    let after_init = body.get(init_end..)?;
    if !after_init.starts_with(&INTEGRATE_AND_COUPLE)
        || after_init
            .get(INTEGRATE_AND_COUPLE.len()..INTEGRATE_AND_COUPLE.len() + CAM_DELTA_COUPLING.len())
            != Some(&CAM_DELTA_COUPLING)
    {
        return None;
    }

    let vel_x_subpx = ((u32::from(vx_hi?) << 16) | u32::from(vx_lo?)) as i32;
    let vel_y_subpx = ((u32::from(vy_hi?) << 16) | u32::from(vy_lo?)) as i32;
    Some(LayerDriftClock::FixedPoint16_16 {
        vel_x_subpx,
        vel_y_subpx,
    })
}

/// Extracts an overworld era's `bg3` 2bpp overlay layer and tileset sheet, strictly gated on
/// `(TM & 0x04) != 0` from the era's Bank `$06` entry script and valid `hdr[8]`/`hdr[20]` chunks.
pub(crate) fn extract_overworld_bg3(
    rom: &RomImage,
    era_idx: usize,
    hdr: &OverworldEraHeader,
    script: Option<&LoadedOverworldScript>,
    overworld_colors: &[Rgba8],
) -> Result<Option<ExtractedOverworldBg3>, ImportError> {
    let default_entry = OverworldEntryState::default();
    let entry = if hdr.script_idx.is_some() {
        let Some(loaded) = script else {
            return Ok(None);
        };
        let Some(entry) = loaded.entry.as_ref() else {
            return Ok(None);
        };
        entry
    } else {
        &default_entry
    };

    if (entry.tm & SCREEN_BG3) == 0 {
        return Ok(None);
    }

    let (Some(gfx_idx), Some(map_idx)) = (hdr.bg3_gfx_idx, hdr.bg3_map_idx) else {
        return Ok(None);
    };

    let gfx_ptr_off = OVERWORLD_GFX_PTRS_OFFSET + gfx_idx * 3;
    let map_ptr_off = OVERWORLD_BG3_MAPS_OFFSET + map_idx * 3;
    if gfx_ptr_off + 3 > rom.bytes().len() || map_ptr_off + 3 > rom.bytes().len() {
        return Ok(None);
    }

    let gfx_ptr = rom.read_u24(gfx_ptr_off)?;
    let Some(raw_gfx) = decompress_snes_ptr(rom, gfx_ptr)? else {
        return Ok(None);
    };
    let map_ptr = rom.read_u24(map_ptr_off)?;
    let Some(raw_map) = decompress_snes_ptr(rom, map_ptr)? else {
        return Ok(None);
    };
    if raw_map.len() != OVERWORLD_BG3_MAP_BYTES {
        return Ok(None);
    }

    let tiles_2bpp: Vec<[u8; 64]> = raw_gfx
        .as_chunks::<16>()
        .0
        .iter()
        .take(OVERWORLD_BG3_MAX_TILES)
        .map(decode_tile_2bpp)
        .collect();
    if tiles_2bpp.is_empty() {
        return Ok(None);
    }

    let words: Vec<u16> = raw_map
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    let Some(cells) = decode_snes_64x32_screenblocks(&words) else {
        return Ok(None);
    };

    let (width, height, pixels) = assemble_tile_sheet(&tiles_2bpp, 16);
    let mut vis_palette = if overworld_colors.len() >= 20 {
        overworld_colors[16..20].to_vec()
    } else if overworld_colors.len() >= 4 {
        overworld_colors[..4].to_vec()
    } else {
        vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            Rgba8 {
                r: 96,
                g: 96,
                b: 96,
                a: 255,
            },
            Rgba8 {
                r: 176,
                g: 176,
                b: 176,
                a: 255,
            },
            Rgba8 {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        ]
    };
    if let Some(first) = vis_palette.first_mut() {
        first.a = 0;
    }

    let tileset_id = format!("ts_ow_{era_idx:02}_l3");
    let blend = decode_overworld_bg3_blend(entry.tm, entry.ts, entry.cgwsel, entry.cgadsub);
    let drift = entry
        .native_tasks
        .iter()
        .find_map(|&fn_addr| decode_bank_c2_bg3_drift(rom, fn_addr));

    let layer = MapLayer {
        name: "bg3".to_string(),
        z_order: 10,
        tileset: Some(tileset_id.clone()),
        tileset_bpp: Some(2),
        blend,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y: 1.0,
        overlay: Some(LayerOverlaySpec {
            width_tiles: OVERWORLD_BG3_WIDTH_TILES,
            height_tiles: OVERWORLD_BG3_HEIGHT_TILES,
            wrap: true,
            scroll_origin: LayerScrollOrigin::MapEntryCamera,
            reset_on_map_enter: true,
            high_priority_over_obj: (entry.bgmode & BGMODE_BG3_PRIORITY_BIT) != 0,
            drift,
        }),
        tiles: cells,
    };

    Ok(Some(ExtractedOverworldBg3 {
        layer,
        tileset: IndexedImage {
            id: tileset_id,
            width,
            height,
            pixels,
            palette: vis_palette,
        },
    }))
}

#[cfg(test)]
mod tests;
