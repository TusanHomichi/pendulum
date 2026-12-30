use std::collections::BTreeMap;

use pendulum_schema::{
    BlendMode, MapDef, MapExit, MapKind, MapLayer, MapSpawn, SpawnAnchor, TileCell,
};

use crate::export::ImportError;
use crate::rom::RomImage;
use crate::tilesets::{L3_TILESET_COUNT, L12_TILESET_COUNT, TileAssembly, decompress_snes_ptr};

/// Verified US v1.0 file offset of the 512-entry location metadata table (14 bytes each).
pub const LOCATION_TABLE_OFFSET: usize = 0x36_0000;
/// Base location ID (`0x1F0`) where indoor scene slots end and overworld eras begin.
pub const OVERWORLD_LOC_BASE: usize = 0x01F0;
/// Number of indoor location slots (`0..0x1F0`).
pub const INDOOR_LOCATION_COUNT: usize = OVERWORLD_LOC_BASE;
/// The seven indoor field and battle samples on the comparison route
/// blank rows 211 through 223 of the 224-line display (docs/ORACLE.md).
pub const INDOOR_FIELD_BOTTOM_BLANK_ROWS: u8 = 13;
/// Number of location entries.
pub const LOCATION_COUNT: usize = 512;
pub(crate) const LOCATION_STRIDE: usize = 14;

/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed maps.
pub const MAP_PTRS_OFFSET: usize = 0x36_1E00;
/// Number of raw tilemap definitions.
pub const MAP_COUNT: usize = 201;

/// Verified US v1.0 file offset of the location exits pointer table (`513` u16 offsets).
pub const LOCATION_EXITS_OFFSET: usize = 0x25_0000;
pub(crate) const EXITS_TABLE_END_SENTINEL: u16 = 0x0402;

/// Decompressed binary map payload containing metatile indices, `p0` bank bits, BG3 blend mode, and per-tile solidity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMap {
    pub l1_w: usize,
    pub l1_h: usize,
    pub l2_w: usize,
    pub l2_h: usize,
    pub l3_w: usize,
    pub l3_h: usize,
    pub has_l3: bool,
    /// BG3 layer blend decoded from raw map header bytes `4..=5` (`Normal` when `!has_l3`).
    pub bg3_blend: BlendMode,
    pub l1: Vec<u8>,
    pub l2: Vec<u8>,
    pub l3: Vec<u8>,
    /// One pair of bank bits per cell in the `l1_w * l1_h` property grid.
    /// [`RawMap::L1_BANK_BIT`] adds `256` to L1 and [`RawMap::L2_BANK_BIT`] adds `256` to L2.
    pub metatile_banks: Vec<u8>,
    /// Five-bit `$C0:9AE3` elevation collision shape (`p0 >> 2`) per cell in `l1_w * l1_h`.
    pub metatile_shapes: Vec<u8>,
    pub solid: Vec<bool>,
}

impl RawMap {
    /// Bit 0 selects the upper 256 metatiles for L1.
    pub const L1_BANK_BIT: u8 = 0x01;
    /// Bit 1 selects the upper 256 metatiles for L2.
    pub const L2_BANK_BIT: u8 = 0x02;

    /// Resolves the 9-bit (`0..512`) L1 metatile index at `(x, y)` (wrapped to L1 bounds).
    pub fn l1_metatile(&self, x: usize, y: usize) -> Option<usize> {
        self.metatile_at(&self.l1, self.l1_w, self.l1_h, x, y, Self::L1_BANK_BIT)
    }

    /// Resolves the 9-bit (`0..512`) L2 metatile index at `(x, y)` (wrapped to L2 bounds).
    pub fn l2_metatile(&self, x: usize, y: usize) -> Option<usize> {
        self.metatile_at(&self.l2, self.l2_w, self.l2_h, x, y, Self::L2_BANK_BIT)
    }

    /// Resolves the 8-bit (`0..256`) L3 metatile index at `(x, y)` (wrapped to L3 bounds),
    /// or `None` when the map has no third layer.
    pub fn l3_metatile(&self, x: usize, y: usize) -> Option<usize> {
        if !self.has_l3 {
            return None;
        }
        self.metatile_at(&self.l3, self.l3_w, self.l3_h, x, y, 0)
    }

    fn metatile_at(
        &self,
        layer_bytes: &[u8],
        layer_w: usize,
        layer_h: usize,
        x: usize,
        y: usize,
        bank_bit: u8,
    ) -> Option<usize> {
        if layer_w == 0 || layer_h == 0 {
            return None;
        }
        let lx = x % layer_w;
        let ly = y % layer_h;
        let index = ly.checked_mul(layer_w)?.checked_add(lx)?;
        let low = usize::from(*layer_bytes.get(index)?);
        let bank_hi = if bank_bit != 0 && lx < self.l1_w && ly < self.l1_h {
            let at = ly.checked_mul(self.l1_w)?.checked_add(lx)?;
            self.metatile_banks.get(at)? & bank_bit != 0
        } else {
            false
        };
        Some(low | (usize::from(bank_hi) << 8))
    }
}

const SCREEN_BG1: u8 = 0x01;
const SCREEN_BG2: u8 = 0x02;
const SCREEN_BG3: u8 = 0x04;
const SCREEN_OBJ: u8 = 0x10;
const CGADSUB_HALF: u8 = 0x40;
const CGADSUB_SUBTRACT: u8 = 0x80;

/// Decodes the BG3 blend mode from raw map header bytes `4..=5` (`$7EB504` packed
/// main/sub screen masks -> `$212C`/`$212D` and `$7EB505` -> `$2131` `CGADSUB`,
/// loaded at `$C0:A40B..$C0:A458`).
pub(crate) const fn decode_bg3_blend(screen_masks: u8, cgadsub: u8) -> BlendMode {
    let tm = (screen_masks & 0x07) | ((screen_masks & 0x08) << 1);
    let ts = ((screen_masks & 0x70) >> 4) | ((screen_masks & 0x80) >> 3);
    let subscreen_bg3_math =
        (ts & SCREEN_BG3) != 0 && (tm & cgadsub & (SCREEN_BG1 | SCREEN_BG2)) != 0;
    let mainscreen_bg3_math = (tm & SCREEN_BG3) != 0
        && (cgadsub & SCREEN_BG3) != 0
        && (ts & (SCREEN_BG1 | SCREEN_BG2 | SCREEN_OBJ)) != 0;
    if !(subscreen_bg3_math || mainscreen_bg3_math) {
        return BlendMode::Normal;
    }
    if (cgadsub & CGADSUB_SUBTRACT) != 0 {
        BlendMode::Subtractive
    } else if (cgadsub & CGADSUB_HALF) != 0 {
        BlendMode::AlphaHalf
    } else {
        BlendMode::Additive5Bit
    }
}

/// Decodes a decompressed SNES map payload into BG1/BG2/BG3 metatile grids, `p0` bank bits, and
/// SNES `$C0:9AE3` elevation-projected collision flags.
pub fn decode_raw_map(bytes: &[u8]) -> Option<RawMap> {
    if bytes.len() < 6 {
        return None;
    }

    let b0 = bytes[0];
    let b1 = bytes[1];
    let l1_w = (usize::from(b0 & 3) + 1) * 16;
    let l1_h = (usize::from((b0 >> 2) & 3) + 1) * 16;
    let l2_w = (usize::from((b0 >> 4) & 3) + 1) * 16;
    let l2_h = (usize::from((b0 >> 6) & 3) + 1) * 16;
    let has_l3 = (b1 & 0x80) != 0;
    let l3_w = (usize::from(b1 & 3) + 1) * 16;
    let l3_h = (usize::from((b1 >> 2) & 3) + 1) * 16;
    let bg3_blend = if has_l3 {
        decode_bg3_blend(bytes[4], bytes[5])
    } else {
        BlendMode::Normal
    };

    let l1_len = l1_w * l1_h;
    let l2_len = l2_w * l2_h;
    let l3_len = if has_l3 { l3_w * l3_h } else { 0 };
    let layers_end = 6 + l1_len + l2_len + l3_len;
    if bytes.len() < layers_end {
        return None;
    }

    let l1 = bytes[6..6 + l1_len].to_vec();
    let l2 = bytes[6 + l1_len..6 + l1_len + l2_len].to_vec();
    let l3 = if has_l3 {
        bytes[6 + l1_len + l2_len..layers_end].to_vec()
    } else {
        Vec::new()
    };

    let mut solid = Vec::with_capacity(l1_len);
    let mut metatile_banks = Vec::with_capacity(l1_len);
    let mut metatile_shapes = Vec::with_capacity(l1_len);
    let mut pos = layers_end;
    while pos + 3 <= bytes.len() && solid.len() < l1_len {
        let p0 = bytes[pos];
        let p2 = bytes[pos + 2];
        let (p0_val, run) = if (p0 & 0x80) != 0 {
            if pos + 4 > bytes.len() {
                break;
            }
            let cnt = bytes[pos + 3];
            let count = if cnt == 0 { 256 } else { usize::from(cnt) };
            pos += 4;
            (p0 & 0x7F, count)
        } else {
            pos += 3;
            (p0, 1)
        };

        // $C0:A5F5 expands the first property byte into $7E:30C0.
        // BG1 ($C0:762D) and BG2 ($C0:79EA) use its bottom two bits; $C0:9AE3 uses `p0 >> 2`.
        let bank_bits = p0_val & (RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT);
        let shape_bits = p0_val >> 2;
        let count = run.min(l1_len - solid.len());
        solid.extend(std::iter::repeat_n(solid_metatile(p0_val, p2), count));
        metatile_banks.extend(std::iter::repeat_n(bank_bits, count));
        metatile_shapes.extend(std::iter::repeat_n(shape_bits, count));
    }
    solid.resize(l1_len, false);
    metatile_banks.resize(l1_len, 0);
    metatile_shapes.resize(l1_len, 0);

    Some(RawMap {
        l1_w,
        l1_h,
        l2_w,
        l2_h,
        l3_w,
        l3_h,
        has_l3,
        bg3_blend,
        l1,
        l2,
        l3,
        metatile_banks,
        metatile_shapes,
        solid,
    })
}

/// Decompresses and decodes `raw_map_id` from `MAP_PTRS_OFFSET`, memoizing the result in `cache`.
pub(crate) fn load_raw_map_cached<'a>(
    rom: &RomImage,
    cache: &'a mut BTreeMap<usize, Option<RawMap>>,
    raw_map_id: usize,
) -> Result<Option<&'a RawMap>, ImportError> {
    if raw_map_id >= MAP_COUNT {
        return Ok(None);
    }
    let entry = match cache.entry(raw_map_id) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            let ptr24 = rom.read_u24(MAP_PTRS_OFFSET + raw_map_id * 3)?;
            let decoded = decompress_snes_ptr(rom, ptr24)?.and_then(|bytes| decode_raw_map(&bytes));
            entry.insert(decoded)
        }
    };
    Ok(entry.as_ref())
}

/// Static projection for the pack's single collision grid. $C0:9AE3 selects
/// the first surface, the second, or a spatial split between them. The two
/// elevation codes come from $C0:9B41 and $C0:9B62. At $C0:9C37, a flagged
/// surface can admit a player even at zero elevation. Only block a whole
/// tile if no player level can enter either applicable region.
fn solid_metatile(shape: u8, terrain: u8) -> bool {
    let first = terrain & 7;
    let second = (terrain >> 3) & 7;
    match shape >> 2 {
        0 | 30 | 31 => first == 0,
        1 => second == 0,
        _ => first == 0 && second == 0,
    }
}

#[derive(Debug, Clone, Copy)]
struct LocBounds {
    map_idx: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

/// Decodes a 14-byte location record's inclusive `(x0, y0, x1, y1)` metatile bounds.
///
/// Records with bit 7 set on `rec[10]` disable sub-region cropping and span `(0, 0)..(max_w - 1, max_h - 1)`.
pub(crate) fn location_metatile_bounds(
    rec: &[u8],
    max_w: usize,
    max_h: usize,
) -> Option<(usize, usize, usize, usize)> {
    if max_w == 0 || max_h == 0 || rec.len() < LOCATION_STRIDE {
        return None;
    }
    if rec[10] >= 0x80 {
        return Some((0, 0, max_w - 1, max_h - 1));
    }
    let x0 = usize::from(rec[10]);
    let y0 = usize::from(rec[11]);
    let x1 = usize::from(rec[12]).min(max_w - 1);
    let y1 = usize::from(rec[13]).min(max_h - 1);
    (x0 <= x1 && y0 <= y1).then_some((x0, y0, x1, y1))
}

/// Returns the `(x0, y0)` metatile origin of a location record (`(0, 0)` when uncropped).
pub(crate) fn location_metatile_origin(rec: &[u8]) -> (usize, usize) {
    if rec.len() < LOCATION_STRIDE || rec[10] >= 0x80 {
        (0, 0)
    } else {
        (usize::from(rec[10]), usize::from(rec[11]))
    }
}

/// Reconstructs the inclusive `(x0, y0, x1, y1)` metatile bounds for an already-sized indoor `MapDef`.
pub(crate) fn indoor_metatile_bounds_for_map(
    rec: &[u8],
    map: &MapDef,
) -> Option<(usize, usize, usize, usize)> {
    let (ox, oy) = location_metatile_origin(rec);
    location_metatile_bounds(
        rec,
        ox + usize::from(map.width).div_ceil(2),
        oy + usize::from(map.height).div_ceil(2),
    )
}

/// Decodes the 2-bit spawn facing stored in an exit's destination word (`bits 9..=10`).
pub(crate) fn decode_exit_facing(dst_word: u16) -> &'static str {
    match (dst_word >> 9) & 3 {
        0 => "up",
        1 => "down",
        2 => "left",
        _ => "right",
    }
}

/// Reads the 7-byte exit trigger records belonging to `loc_id` from `LOCATION_EXITS_OFFSET`.
pub(crate) fn read_location_exit_records(
    rom: &RomImage,
    loc_id: usize,
) -> Result<Option<&[[u8; 7]]>, ImportError> {
    let start = usize::from(rom.read_u16(LOCATION_EXITS_OFFSET + loc_id * 2)?);
    let end = usize::from(rom.read_u16(LOCATION_EXITS_OFFSET + (loc_id + 1) * 2)?);
    if end <= start || !(end - start).is_multiple_of(7) {
        return Ok(None);
    }
    let table_off = LOCATION_EXITS_OFFSET + start;
    if table_off + (end - start) > rom.bytes().len() {
        return Ok(None);
    }
    let records = rom.slice(table_off, end - start)?;
    Ok(Some(records.as_chunks::<7>().0))
}

/// Converts and clamps an indoor 7-byte exit strip to `(tile_x, tile_y, width, height)` within `map_w x map_h`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn clamped_indoor_exit_rect(
    src_x: usize,
    src_y: usize,
    flags: u8,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    map_w: u16,
    map_h: u16,
) -> Option<(u16, u16, u16, u16)> {
    let vertical = (flags & 0x80) != 0;
    // Retail locations sometimes place an edge exit strip one metatile past the bottom/right
    // crop edge (e.g., `loc_008` Telepod Exhibit south exit at `y = 14` on `y1 = 13`).
    // Clamp that single boundary metatile onto the room's edge row/column.
    let eff_x = if vertical && src_x == x1 + 1 {
        x1
    } else {
        src_x
    };
    let eff_y = if !vertical && src_y == y1 + 1 {
        y1
    } else {
        src_y
    };
    if eff_x < x0 || eff_x > x1 || eff_y < y0 || eff_y > y1 {
        return None;
    }
    let tx = ((eff_x - x0) * 2) as u16;
    let ty = ((eff_y - y0) * 2) as u16;
    let len_8 = (u16::from(flags & 0x7F) + 1) * 2;
    let (raw_w, raw_h) = if vertical { (2, len_8) } else { (len_8, 2) };
    let width = raw_w.min(map_w.saturating_sub(tx));
    let height = raw_h.min(map_h.saturating_sub(ty));
    (width > 0 && height > 0).then_some((tx, ty, width, height))
}

/// Extracts all valid indoor location maps (`loc_000`..) with SNES Mode 1 BG1/BG2/BG3
/// priority (`bg2` behind `bg1`, `bg3` above), `p0` bank-1 metatile selection, collision,
/// spawns, and exits.
pub fn extract_maps(
    rom: &RomImage,
    l12_assemblies: &[Option<TileAssembly>],
    l3_assemblies: &[Option<TileAssembly>],
) -> Result<Vec<MapDef>, ImportError> {
    let mut raw_maps = Vec::with_capacity(MAP_COUNT);
    for map_id in 0..MAP_COUNT {
        let ptr24 = rom.read_u24(MAP_PTRS_OFFSET + map_id * 3)?;
        let decoded = decompress_snes_ptr(rom, ptr24)?.and_then(|bytes| decode_raw_map(&bytes));
        raw_maps.push(decoded);
    }

    let mut maps: Vec<MapDef> = Vec::new();
    let mut loc_meta: BTreeMap<usize, LocBounds> = BTreeMap::new();

    for loc_id in 0..INDOOR_LOCATION_COUNT {
        let rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let music = rec[0];
        let ts12 = rec[1];
        let ts3 = rec[2];
        let pal = rec[3];
        let map_id = usize::from(u16::from_le_bytes([rec[4], rec[5]]));
        let Some(Some(raw)) = raw_maps.get(map_id) else {
            continue;
        };

        let Some((x0, y0, x1, y1)) = location_metatile_bounds(rec, raw.l1_w, raw.l1_h) else {
            continue;
        };

        let meta_w = x1 - x0 + 1;
        let meta_h = y1 - y0 + 1;
        let width = (meta_w * 2) as u16;
        let height = (meta_h * 2) as u16;

        let l12_asm = l12_assemblies
            .get(usize::from(ts12))
            .and_then(|opt| opt.as_ref());
        let l3_asm = l3_assemblies
            .get(usize::from(ts3))
            .and_then(|opt| opt.as_ref());

        // SNES Mode 1 priority: BG1 renders over BG2 in both low- and high-priority
        // lanes (`z_order` sorts ascending in the PPU), with optional BG3 above both.
        let mut layers = vec![
            MapLayer {
                name: "bg1".to_string(),
                z_order: 5,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: expand_layer(x0, y0, meta_w, meta_h, l12_asm, |x, y| {
                    raw.l1_metatile(x, y)
                }),
            },
            MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: expand_layer(x0, y0, meta_w, meta_h, l12_asm, |x, y| {
                    raw.l2_metatile(x, y)
                }),
            },
        ];

        if raw.has_l3 {
            layers.push(MapLayer {
                name: "bg3".to_string(),
                z_order: 10,
                tileset: (usize::from(ts3) < L3_TILESET_COUNT).then(|| format!("ts_l3_{ts3:02}")),
                tileset_bpp: (usize::from(ts3) < L3_TILESET_COUNT).then_some(2),
                blend: raw.bg3_blend,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: expand_layer(x0, y0, meta_w, meta_h, l3_asm, |x, y| raw.l3_metatile(x, y)),
            });
        }

        let collision = expand_collision(&raw.solid, raw.l1_w, x0, y0, meta_w, meta_h);
        let default_spawn = find_default_spawn(&raw.solid, raw.l1_w, x0, y0, meta_w, meta_h);

        let idx = maps.len();
        loc_meta.insert(
            loc_id,
            LocBounds {
                map_idx: idx,
                x0,
                y0,
                x1,
                y1,
            },
        );
        maps.push(MapDef {
            id: format!("loc_{loc_id:03}"),
            name: format!("Location {loc_id:03}"),
            width,
            height,
            tile_size: 8,
            bottom_blank_rows: INDOOR_FIELD_BOTTOM_BLANK_ROWS,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: (usize::from(ts12) < L12_TILESET_COUNT).then(|| format!("ts_l12_{ts12:03}")),
            palette: (usize::from(pal) < crate::graphics::LOCATION_PALETTE_COUNT)
                .then(|| format!("loc_{pal:03}")),
            music: (music != 0xFF).then(|| format!("track_{music:02x}")),
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers,
            collision,
            spawns: vec![default_spawn],
            exits: Vec::new(),
            actors: Vec::new(),
        });
    }

    attach_location_exits(rom, &loc_meta, &mut maps)?;
    Ok(maps)
}

pub(crate) fn expand_layer(
    x0: usize,
    y0: usize,
    meta_w: usize,
    meta_h: usize,
    assembly: Option<&TileAssembly>,
    metatile_at: impl Fn(usize, usize) -> Option<usize>,
) -> Vec<TileCell> {
    let width_8 = meta_w * 2;
    let height_8 = meta_h * 2;
    let mut cells = vec![TileCell::default(); width_8 * height_8];

    for my in 0..meta_h {
        for mx in 0..meta_w {
            let words = metatile_at(x0 + mx, y0 + my)
                .zip(assembly)
                .and_then(|(meta_id, asm)| asm.metatiles.get(meta_id))
                .copied()
                .unwrap_or([0; 4]);

            let dst_x = mx * 2;
            let dst_y = my * 2;
            cells[dst_y * width_8 + dst_x] = decode_bg_word(words[0]);
            cells[dst_y * width_8 + dst_x + 1] = decode_bg_word(words[1]);
            cells[(dst_y + 1) * width_8 + dst_x] = decode_bg_word(words[2]);
            cells[(dst_y + 1) * width_8 + dst_x + 1] = decode_bg_word(words[3]);
        }
    }

    cells
}

pub(crate) const fn decode_bg_word(word: u16) -> TileCell {
    if word == 0 {
        return TileCell {
            tile: 0,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority: false,
        };
    }
    TileCell {
        tile: (word & 0x03FF) + 1,
        palette: ((word >> 10) & 0x07) as u8,
        flip_x: (word & 0x4000) != 0,
        flip_y: (word & 0x8000) != 0,
        high_priority: (word & 0x2000) != 0,
    }
}

pub(crate) fn expand_collision(
    solid: &[bool],
    l1_w: usize,
    x0: usize,
    y0: usize,
    meta_w: usize,
    meta_h: usize,
) -> Vec<bool> {
    let width_8 = meta_w * 2;
    let height_8 = meta_h * 2;
    let mut out = vec![false; width_8 * height_8];

    for my in 0..meta_h {
        for mx in 0..meta_w {
            // Sparse source patches can extend past a shorter collision
            // plane. Never let a column beyond its edge alias the next row.
            let sx = x0 + mx;
            let is_solid = sx < l1_w && solid.get((y0 + my) * l1_w + sx).copied().unwrap_or(false);
            let dx = mx * 2;
            let dy = my * 2;
            out[dy * width_8 + dx] = is_solid;
            out[dy * width_8 + dx + 1] = is_solid;
            out[(dy + 1) * width_8 + dx] = is_solid;
            out[(dy + 1) * width_8 + dx + 1] = is_solid;
        }
    }

    out
}

fn find_default_spawn(
    solid: &[bool],
    l1_w: usize,
    x0: usize,
    y0: usize,
    meta_w: usize,
    meta_h: usize,
) -> MapSpawn {
    let cx = meta_w as isize / 2;
    let cy = meta_h as isize / 2;
    let mut best: Option<(isize, usize, usize)> = None;

    for my in 0..meta_h {
        for mx in 0..meta_w {
            if solid[(y0 + my) * l1_w + (x0 + mx)] {
                continue;
            }
            let dist = (mx as isize - cx).abs() + (my as isize - cy).abs();
            if best.is_none_or(|(best_d, _, _)| dist < best_d) {
                best = Some((dist, mx, my));
            }
        }
    }

    let (tile_x, tile_y) = match best {
        Some((_, mx, my)) => ((mx * 2) as u16, (my * 2) as u16),
        None => (
            1u16.min((meta_w * 2).saturating_sub(1) as u16),
            1u16.min((meta_h * 2).saturating_sub(1) as u16),
        ),
    };

    MapSpawn {
        id: "default".to_string(),
        tile_x,
        tile_y,
        facing: "down".to_string(),
        anchor: SpawnAnchor::Center,
    }
}

fn attach_location_exits(
    rom: &RomImage,
    loc_meta: &BTreeMap<usize, LocBounds>,
    maps: &mut [MapDef],
) -> Result<(), ImportError> {
    let p0 = rom.read_u16(LOCATION_EXITS_OFFSET)?;
    if p0 != EXITS_TABLE_END_SENTINEL {
        return Ok(());
    }

    for (&loc_id, &src_bounds) in loc_meta {
        let LocBounds {
            map_idx: src_idx,
            x0,
            y0,
            x1,
            y1,
        } = src_bounds;
        let Some(records) = read_location_exit_records(rom, loc_id)? else {
            continue;
        };

        for (e_idx, rec) in records.iter().enumerate() {
            let src_x = usize::from(rec[0]);
            let src_y = usize::from(rec[1]);
            let flags = rec[2];
            let Some((tile_x, tile_y, width, height)) = clamped_indoor_exit_rect(
                src_x,
                src_y,
                flags,
                x0,
                y0,
                x1,
                y1,
                maps[src_idx].width,
                maps[src_idx].height,
            ) else {
                continue;
            };

            let dst_word = u16::from_le_bytes([rec[3], rec[4]]);
            let target_loc = usize::from(dst_word & 0x01FF);
            let Some(&dst_bounds) = loc_meta.get(&target_loc) else {
                continue;
            };
            let target_idx = dst_bounds.map_idx;
            let tx0 = dst_bounds.x0;
            let ty0 = dst_bounds.y0;

            let facing = decode_exit_facing(dst_word);
            let dst_x = usize::from(rec[5]);
            let dst_y = usize::from(rec[6]);

            let target_w = maps[target_idx].width;
            let target_h = maps[target_idx].height;
            let spawn_x =
                (dst_x.saturating_sub(tx0) * 2).min(usize::from(target_w.saturating_sub(1))) as u16;
            let spawn_y =
                (dst_y.saturating_sub(ty0) * 2).min(usize::from(target_h.saturating_sub(1))) as u16;
            let spawn_id = format!("from_loc_{loc_id:03}_{e_idx:02}");

            maps[target_idx].spawns.push(MapSpawn {
                id: spawn_id.clone(),
                tile_x: spawn_x,
                tile_y: spawn_y,
                facing: facing.to_string(),
                anchor: SpawnAnchor::Center,
            });

            maps[src_idx].exits.push(MapExit {
                id: format!("exit_{e_idx:02}"),
                tile_x,
                tile_y,
                width,
                height,
                target_map: format!("loc_{target_loc:03}"),
                target_spawn: spawn_id,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::test_lzss::wrap_lzss_literals;

    #[test]
    fn terrain_uses_the_selected_elevation_independent_of_the_high_bit() {
        let mut bytes = vec![0; 6 + 2 * 256];
        for high in [0, 0x80] {
            for shape in [0, 4, 8] {
                for elevations in [0, 1, 1 << 3, 1 | (1 << 3)] {
                    bytes.extend_from_slice(&[shape, 0, high | elevations]);
                }
            }
        }
        let raw = decode_raw_map(&bytes).unwrap();
        let expected = [
            true, false, true, false, // first surface
            true, true, false, false, // second surface
            true, false, false, false, // split
        ];
        assert_eq!(raw.solid[..12], expected);
        assert_eq!(raw.solid[12..24], expected);
        assert_eq!(raw.solid.len(), 256);
        assert!(!raw.solid[255]);
        assert!(!solid_metatile(1, 0x81));
        assert!(!solid_metatile(0, 4));
        assert!(!solid_metatile(4, 32));
        assert!(solid_metatile(30 << 2, 8));
        assert!(solid_metatile(31 << 2, 8));
    }

    #[test]
    fn decodes_raw_map_rle_properties_including_256_run_and_padding() {
        let mut bytes = vec![0u8; 6 + 256 + 256];
        bytes[0] = 0x00; // L1=16x16, L2=16x16
        bytes[1] = 0x00; // L3 off
        // 1 solid tile + RLE run 256 (0x00) walkable, truncated early by 1 -> padded to 256.
        bytes.extend_from_slice(&[0x04, 0x00, 0x81]);
        bytes.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);

        let raw = decode_raw_map(&bytes).expect("raw map");
        assert_eq!((raw.l1_w, raw.l1_h), (16, 16));
        assert!(!raw.has_l3);
        assert_eq!(raw.solid.len(), 256);
        assert!(raw.solid[0]);
        assert!(!raw.solid[1]);
        assert!(!raw.solid[255]);
    }

    #[test]
    fn expands_layers_metatiles_and_connected_exits() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Assembly 0: metatile 1 has [tl=0xE005 (flip_x|flip_y|high_priority|pal 0|tile 5), tr=0, bl=0x040A (pal 1|tile 10), br=0].
        let asm = TileAssembly {
            metatiles: vec![[0, 0, 0, 0], [0xE005, 0, 0x040A, 0]],
        };

        // Raw map 1 (16x16 L1/L2, L3 enabled): metatile 1 at (1, 1), solid at (0, 0).
        // Map 0 stays unpopulated so untouched location slots skip cleanly.
        let mut raw_map = vec![0u8; 6 + 256 * 3];
        raw_map[0] = 0x00;
        raw_map[1] = 0x80; // has_l3
        raw_map[4] = 0x4B; // TM=$13, TS=$04 (BG3 on subscreen)
        raw_map[5] = 0x43; // CGADSUB=$43 (half-blend BG1/BG2 with subscreen)
        raw_map[6 + 16 + 1] = 1;
        raw_map.extend_from_slice(&[0x04, 0x00, 0x81]); // tile (0,0) solid
        raw_map.extend_from_slice(&[0x01, 0x00, 0x81]); // only open under the terrain projection
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]); // rest walkable
        let lz_map = wrap_lzss_literals(&raw_map);
        bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
        bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);

        // Location 0: map 1, ts12=0, ts3=0, pal=0, bounds=(0,0)..(3,3).
        let loc0 = LOCATION_TABLE_OFFSET;
        bytes[loc0] = 0x1E;
        bytes[loc0 + 4..loc0 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 3, 3]);

        // Location 1: map 1, bounds=(0,0)..(3,3).
        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        bytes[loc1] = 0x1E;
        bytes[loc1 + 4..loc1 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc1 + 10..loc1 + 14].copy_from_slice(&[0, 0, 3, 3]);

        // Exits table at 0x250000 (sentinel 0x0402).
        bytes[LOCATION_EXITS_OFFSET..LOCATION_EXITS_OFFSET + 2]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        bytes[LOCATION_EXITS_OFFSET + 2..LOCATION_EXITS_OFFSET + 4]
            .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        for loc in 2..=LOCATION_COUNT {
            bytes[LOCATION_EXITS_OFFSET + loc * 2..LOCATION_EXITS_OFFSET + loc * 2 + 2]
                .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        }
        // Exit from loc 0 at (2, 1) width 2 metatiles -> loc 1 (facing right = 3<<9 | 1) at (1, 2).
        let dst_word = (3u16 << 9) | 1u16;
        let rec_off = LOCATION_EXITS_OFFSET + usize::from(EXITS_TABLE_END_SENTINEL);
        bytes[rec_off] = 2;
        bytes[rec_off + 1] = 1;
        bytes[rec_off + 2] = 0x01; // horizontal, 2 metatiles => 4x2 8px tiles
        bytes[rec_off + 3..rec_off + 5].copy_from_slice(&dst_word.to_le_bytes());
        bytes[rec_off + 5] = 1;
        bytes[rec_off + 6] = 2;

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let l12 = vec![Some(asm)];
        let mut maps = extract_maps(&rom, &l12, &[]).expect("extract maps");
        assert_eq!(maps.len(), 2);
        // Metatile (0,0) has shape=1 (second surface == 0 -> solid), while (1,0) has
        // shape=0 with first surface == 1 (walkable regardless of high bit 0x80).
        assert!(!maps[0].collision[2]);
        assert!(!maps[1].collision[2]);

        let m0 = &maps.remove(0);
        assert_eq!(m0.id, "loc_000");
        assert_eq!((m0.width, m0.height, m0.tile_size), (8, 8, 8));
        assert_eq!(m0.layers.len(), 3);
        assert_eq!(m0.layers[2].tileset.as_deref(), Some("ts_l3_00"));
        assert_eq!(m0.layers[2].blend, BlendMode::AlphaHalf);

        // Metatile (1, 1) -> 8x8 top-left is (2, 2), bottom-left is (2, 3).
        let tl = m0.layers[0].tiles[2 * 8 + 2];
        assert_eq!(tl.tile, 6);
        assert!(tl.flip_x && tl.flip_y && tl.high_priority);
        let bl = m0.layers[0].tiles[3 * 8 + 2];
        assert_eq!(bl.tile, 11);
        assert_eq!(bl.palette, 1);

        // Collision at 16x16 (0,0) blocks 8x8 (0..2, 0..2).
        assert!(m0.collision[0] && m0.collision[1] && m0.collision[8] && m0.collision[9]);
        assert!(!m0.collision[2 * 8 + 2]);

        // Exit & destination spawn check.
        assert_eq!(m0.exits.len(), 1);
        assert_eq!(m0.exits[0].target_map, "loc_001");
        assert_eq!((m0.exits[0].tile_x, m0.exits[0].tile_y), (4, 2));
        assert_eq!((m0.exits[0].width, m0.exits[0].height), (4, 2));

        let m1 = &maps[0];
        assert!(m1.spawns.iter().any(|s| s.id == "from_loc_000_00"
            && s.tile_x == 2
            && s.tile_y == 4
            && s.facing == "right"));
    }

    #[test]
    fn extracts_uncropped_high_bit_location_and_clamps_edge_exits() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];
        let asm = TileAssembly {
            metatiles: vec![[0, 0, 0, 0], [1, 1, 1, 1]],
        };

        let mut raw_map = vec![0u8; 6 + 256 * 2];
        raw_map[0] = 0x00;
        raw_map[1] = 0x00;
        raw_map[6 + 16 + 1] = 1;
        raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);
        let lz_map = wrap_lzss_literals(&raw_map);
        bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
        bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);

        let loc0 = LOCATION_TABLE_OFFSET;
        bytes[loc0 + 4..loc0 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 15, 15]);

        let loc1 = LOCATION_TABLE_OFFSET + LOCATION_STRIDE;
        bytes[loc1 + 4..loc1 + 6].copy_from_slice(&1u16.to_le_bytes());
        bytes[loc1 + 10..loc1 + 14].copy_from_slice(&[0x80, 0, 0, 0]);

        bytes[LOCATION_EXITS_OFFSET..LOCATION_EXITS_OFFSET + 2]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        bytes[LOCATION_EXITS_OFFSET + 2..LOCATION_EXITS_OFFSET + 4]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        for loc in 2..=LOCATION_COUNT {
            bytes[LOCATION_EXITS_OFFSET + loc * 2..LOCATION_EXITS_OFFSET + loc * 2 + 2]
                .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        }
        let rec_off = LOCATION_EXITS_OFFSET + usize::from(EXITS_TABLE_END_SENTINEL);
        bytes[rec_off] = 15;
        bytes[rec_off + 1] = 15;
        bytes[rec_off + 2] = 0x02; // horizontal strip of 3 metatiles (6 tiles -> clamps to 2)
        bytes[rec_off + 3..rec_off + 5].copy_from_slice(&(1u16 << 9).to_le_bytes());
        bytes[rec_off + 5] = 1;
        bytes[rec_off + 6] = 1;

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let l12 = vec![Some(asm)];
        let maps = extract_maps(&rom, &l12, &[]).expect("extract maps");
        assert_eq!(maps.len(), 2);

        let m1 = &maps[1];
        assert_eq!(m1.id, "loc_001");
        assert_eq!((m1.width, m1.height), (32, 32));
        assert_eq!(m1.exits.len(), 1);
        assert_eq!((m1.exits[0].tile_x, m1.exits[0].tile_y), (30, 30));
        assert_eq!((m1.exits[0].width, m1.exits[0].height), (2, 2));
        assert!(m1.exits[0].tile_x + m1.exits[0].width <= m1.width);
        assert!(m1.exits[0].tile_y + m1.exits[0].height <= m1.height);
    }

    #[test]
    fn decodes_bg3_blend_from_raw_map_header_screen_masks_and_cgadsub() {
        let cases = [
            // Subscreen BG3 color math (TM=$13, TS=$04).
            (0x4B, 0x03, BlendMode::Additive5Bit),
            (0x4B, 0x43, BlendMode::AlphaHalf),
            (0x4B, 0x83, BlendMode::Subtractive),
            (0x4B, 0xC3, BlendMode::Subtractive),
            // Main-screen BG3 color math (TM=$07, TS=$13).
            (0xB7, 0x04, BlendMode::Additive5Bit),
            (0xB7, 0x44, BlendMode::AlphaHalf),
            (0xB7, 0x84, BlendMode::Subtractive),
            // Color math disabled or targeting unrelated channels -> Normal.
            (0x07, 0x00, BlendMode::Normal),
            (0x00, 0x00, BlendMode::Normal),
            (0x4B, 0x10, BlendMode::Normal),
            // Enabling math for a layer absent from TM has no effect.
            (0x40, 0x03, BlendMode::Normal),
            (0x42, 0x01, BlendMode::Normal),
            (0x42, 0x02, BlendMode::Additive5Bit),
            (0x07, 0x04, BlendMode::Normal),
        ];

        for (b4, b5, expected) in cases {
            let mut with_l3 = vec![0u8; 6 + 256 * 3];
            with_l3[1] = 0x80;
            with_l3[4] = b4;
            with_l3[5] = b5;
            let raw = decode_raw_map(&with_l3).expect("raw map with l3");
            assert_eq!(
                raw.bg3_blend, expected,
                "header bytes[4..6] = ({b4:#04x}, {b5:#04x}) should decode to {expected:?}"
            );
        }

        // Maps without L3 always report Normal even if bytes[4..6] carry math bits.
        let mut without_l3 = vec![0u8; 6 + 256 * 2];
        without_l3[1] = 0x00;
        without_l3[4] = 0x4B;
        without_l3[5] = 0x03;
        let raw_no_l3 = decode_raw_map(&without_l3).expect("raw map without l3");
        assert!(!raw_no_l3.has_l3);
        assert_eq!(raw_no_l3.bg3_blend, BlendMode::Normal);
    }

    #[test]
    fn clamped_indoor_exit_rect_recovers_single_boundary_metatile_exits() {
        // Horizontal bottom-edge exit placed one metatile past `y1 = 13` (as in `loc_008`).
        assert_eq!(
            clamped_indoor_exit_rect(6, 14, 0x03, 0, 0, 15, 13, 32, 28),
            Some((12, 26, 8, 2))
        );
        // Vertical right-edge exit placed one metatile past `x1 = 15`.
        assert_eq!(
            clamped_indoor_exit_rect(16, 4, 0x82, 0, 0, 15, 13, 32, 28),
            Some((30, 8, 2, 6))
        );
        // Exits two metatiles past the boundary remain rejected.
        assert_eq!(
            clamped_indoor_exit_rect(6, 15, 0x03, 0, 0, 15, 13, 32, 28),
            None
        );
    }
}

#[cfg(test)]
mod bank_tests;
