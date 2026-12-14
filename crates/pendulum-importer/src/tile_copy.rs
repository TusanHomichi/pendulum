use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use pendulum_schema::{
    MAX_TILE_COPY_PATCH_TILES, MAX_TILE_COPY_PATCHES, MapDef, TILE_COPY_MASK_BG1,
    TILE_COPY_MASK_BG2, TILE_COPY_MASK_BG3, TILE_COPY_MASK_COLLISION, TileCell, TileCopyConfig,
    TileCopyLayerPatch, TileCopyPatch,
};

use crate::export::ImportError;
use crate::maps::{
    INDOOR_LOCATION_COUNT, LOCATION_STRIDE, LOCATION_TABLE_OFFSET, MAP_COUNT, MAP_PTRS_OFFSET,
    RawMap, decode_with_terrain, expand_collision, expand_layer, location_metatile_bounds,
};
use crate::rom::RomImage;
use crate::tilesets::{TileAssembly, decompress_snes_ptr};

/// Retail SNES WRAM map grid dimension in 16x16 metatile cells (`64x64`, row stride `0x100`).
pub(crate) const SNES_WRAM_MAP_DIM: u16 = 64;
/// Number of 8x8 map tiles per 16x16 metatile copy cell along each axis.
pub(crate) const METATILE_CELL_TILES: u16 = 2;

// Retail `$C0:AF4E` copy-plane flags byte (`$44`):
const FLAG_L1_LO: u8 = 0x01;
const FLAG_L2_LO: u8 = 0x02;
const FLAG_L3: u8 = 0x04;
const FLAG_P0_FULL: u8 = 0x08;
const FLAG_P1: u8 = 0x10;
const FLAG_P2: u8 = 0x20;
const FLAG_L1_BANK: u8 = 0x40;
const FLAG_L2_BANK: u8 = 0x80;

/// One rectangular region in 64x64 SNES metatile coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TileCopyRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Backing-canvas source rectangles required by `copy_tiles` ops emitted for one map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapTileCopyReqs {
    /// Distinct source rectangles mapped to the bitwise OR of emitted `copy_tiles` masks.
    pub source_rects: BTreeMap<TileCopyRect, u8>,
}

impl MapTileCopyReqs {
    /// Records one emitted `copy_tiles` source rectangle and plane mask, coalescing duplicates.
    pub fn record(&mut self, rect: TileCopyRect, mask: u8) {
        if mask == 0 {
            return;
        }
        *self.source_rects.entry(rect).or_insert(0) |= mask;
    }

    /// Merges requirements from another decompilation pass into `self`.
    pub fn merge(&mut self, other: Self) {
        for (rect, mask) in other.source_rects {
            self.record(rect, mask);
        }
    }

    /// Returns `true` when no `copy_tiles` ops were recorded for this map.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.source_rects.is_empty()
    }
}

/// Exact reason a `0xE4`/`0xE5` bytecode instruction was not emitted as `copy_tiles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileCopySkipReason {
    /// Fewer than 8 bytes remained in the function slice.
    Truncated,
    /// Inclusive source coordinates wrapped (`sx1 < sx0` or `sy1 < sy0`).
    InvertedRect,
    /// Source or destination rectangle exceeded the 64x64 WRAM metatile grid.
    OutOfBounds,
    /// `$44` flags byte was zero (retail no-op).
    ZeroFlags,
    /// L1/L2 low byte and `p0` bank bit were copied independently, which pre-expanded
    /// `TileCell` patches cannot represent without altering destination bank bits.
    SplitBank,
    /// Only part of the shape/terrain pair is available and no visual plane is independent.
    SplitCollision,
    /// Only unmodeled planes were requested (`p1`-only or L3 on a map without L3).
    UnmodeledPlanesOnly,
}

/// Reason `obj_00` slot 1 (`$C0:595C`) `copy_tiles` stayed in original order
/// behind a yielding or barrier prelude instead of hoisting to tick 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Slot1HoistBlockReason {
    /// A deferred prelude statement contains an interactive or control-flow barrier
    /// (`say`, `choice`, `open_shop`, `start_*battle`, `warp`).
    PreludeBarrier,
    /// A deferred prelude statement also emits `copy_tiles`, so hoisting `obj_00` slot 1
    /// would reverse tile-copy overwrite order.
    DeferredTileCopy,
    /// A deferred prelude write is read by `obj_00` slot 1 (RAW dependency).
    PreludeWriteReadBySlot1,
    /// `obj_00` slot 1 writes a state key read or written by deferred prelude statements
    /// (WAR/WAW scratch-local or state clobbering).
    Slot1WriteConflictsWithDeferred,
    /// `obj_00` slot 1 itself contains a non-synchronous or conflicting effect.
    Slot1NonSync,
}

/// Strictly numeric diagnostic counts for `0xE4`/`0xE5` tile-copy decompilation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TileCopyImportAudit {
    /// Emitted `copy_tiles` ops sourced from synchronous `0xE4` (`$C0:3D97`).
    pub emitted_sync_0xe4: usize,
    /// Emitted `copy_tiles` ops sourced from VRAM-rebuilding `0xE5` (`$C0:3DC5`).
    pub emitted_vram_0xe5: usize,
    pub skipped_truncated: usize,
    pub skipped_inverted_rect: usize,
    pub skipped_out_of_bounds: usize,
    pub skipped_zero_flags: usize,
    pub skipped_split_bank: usize,
    pub skipped_split_collision: usize,
    pub skipped_unmodeled_planes_only: usize,
    /// Emitted ops whose `$44` flags also set `p1` (`0x10`, unmodeled by single-plane collision).
    pub emitted_with_unmodeled_p1: usize,
    /// An independent visual copy accompanied by an unsupported change to only shape or terrain.
    pub emitted_with_split_collision: usize,
    /// Non-tile-copy opcodes skipped inside `obj_00` slot 1 (`$C0:595C`) on maps where
    /// `obj_00` slot 1 emitted `copy_tiles` (for example yielding `0xAD` wait or `0xF1` fade).
    pub obj00_slot1_skipped_ops: BTreeMap<u8, usize>,
    /// Number of maps where `obj_00` slot 1 (`$C0:595C`) `copy_tiles` could not be safely
    /// hoisted ahead of a yielding/barrier prelude and therefore kept original order.
    pub obj00_slot1_hoist_blocked: usize,
    /// Breakdown of reasons `obj_00` slot 1 hoisting fell back to original order.
    pub obj00_slot1_hoist_block_reasons: BTreeMap<Slot1HoistBlockReason, usize>,
}

impl TileCopyImportAudit {
    /// Total number of `copy_tiles` commands emitted (`0xE4` + `0xE5`).
    #[must_use]
    pub const fn total_emitted(&self) -> usize {
        self.emitted_sync_0xe4 + self.emitted_vram_0xe5
    }

    /// Total number of `0xE4`/`0xE5` instructions skipped across all reasons.
    #[must_use]
    pub const fn total_skipped(&self) -> usize {
        self.skipped_truncated
            + self.skipped_inverted_rect
            + self.skipped_out_of_bounds
            + self.skipped_zero_flags
            + self.skipped_split_bank
            + self.skipped_split_collision
            + self.skipped_unmodeled_planes_only
    }

    pub(crate) fn record_emitted(&mut self, decoded: DecodedTileCopy) {
        if decoded.opcode == 0xE4 {
            self.emitted_sync_0xe4 += 1;
        } else {
            self.emitted_vram_0xe5 += 1;
        }
        if decoded.has_unmodeled_p1 {
            self.emitted_with_unmodeled_p1 += 1;
        }
        if decoded.has_split_collision {
            self.emitted_with_split_collision += 1;
        }
    }

    pub(crate) fn record_skipped(&mut self, reason: TileCopySkipReason) {
        match reason {
            TileCopySkipReason::Truncated => self.skipped_truncated += 1,
            TileCopySkipReason::InvertedRect => self.skipped_inverted_rect += 1,
            TileCopySkipReason::OutOfBounds => self.skipped_out_of_bounds += 1,
            TileCopySkipReason::ZeroFlags => self.skipped_zero_flags += 1,
            TileCopySkipReason::SplitBank => self.skipped_split_bank += 1,
            TileCopySkipReason::SplitCollision => self.skipped_split_collision += 1,
            TileCopySkipReason::UnmodeledPlanesOnly => self.skipped_unmodeled_planes_only += 1,
        }
    }

    pub(crate) fn record_obj00_slot1_skipped_op(&mut self, op: u8) {
        *self.obj00_slot1_skipped_ops.entry(op).or_insert(0) += 1;
    }

    pub(crate) fn record_obj00_slot1_hoist_blocked(&mut self, reason: Slot1HoistBlockReason) {
        self.obj00_slot1_hoist_blocked += 1;
        *self
            .obj00_slot1_hoist_block_reasons
            .entry(reason)
            .or_insert(0) += 1;
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.emitted_sync_0xe4 += other.emitted_sync_0xe4;
        self.emitted_vram_0xe5 += other.emitted_vram_0xe5;
        self.merge_skipped_copy_ops(&other);
        self.emitted_with_unmodeled_p1 += other.emitted_with_unmodeled_p1;
        self.emitted_with_split_collision += other.emitted_with_split_collision;
        for (op, cnt) in other.obj00_slot1_skipped_ops {
            *self.obj00_slot1_skipped_ops.entry(op).or_insert(0) += cnt;
        }
        self.obj00_slot1_hoist_blocked += other.obj00_slot1_hoist_blocked;
        for (reason, cnt) in other.obj00_slot1_hoist_block_reasons {
            *self
                .obj00_slot1_hoist_block_reasons
                .entry(reason)
                .or_insert(0) += cnt;
        }
    }

    pub(crate) fn merge_skipped_copy_ops(&mut self, other: &Self) {
        self.skipped_truncated += other.skipped_truncated;
        self.skipped_inverted_rect += other.skipped_inverted_rect;
        self.skipped_out_of_bounds += other.skipped_out_of_bounds;
        self.skipped_zero_flags += other.skipped_zero_flags;
        self.skipped_split_bank += other.skipped_split_bank;
        self.skipped_split_collision += other.skipped_split_collision;
        self.skipped_unmodeled_planes_only += other.skipped_unmodeled_planes_only;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecodedTileCopy {
    pub(crate) opcode: u8,
    pub(crate) src_x: u16,
    pub(crate) src_y: u16,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) dst_x: u16,
    pub(crate) dst_y: u16,
    pub(crate) mask: u8,
    pub(crate) has_unmodeled_p1: bool,
    pub(crate) has_split_collision: bool,
}

impl DecodedTileCopy {
    pub(crate) const fn src_rect(self) -> TileCopyRect {
        TileCopyRect {
            x: self.src_x,
            y: self.src_y,
            width: self.width,
            height: self.height,
        }
    }

    pub(crate) fn format_stmt(self, indent: &str) -> String {
        format!(
            "{indent}copy_tiles({}, {}, {}, {}, {}, {}, {})",
            self.src_x, self.src_y, self.width, self.height, self.dst_x, self.dst_y, self.mask
        )
    }
}

mod decode;
pub(crate) use decode::TileCopySyncState;
#[cfg(test)]
use decode::{decode_copy_tiles_op, decode_copy_tiles_op_with_prior};

/// Attaches sparse [`TileCopyConfig`] backing-canvas metadata and off-screen patches
/// only to indoor maps whose decompiled scripts emitted `copy_tiles`.
pub fn attach_tile_copy_patches(
    rom: &RomImage,
    l12_assemblies: &[Option<TileAssembly>],
    l3_assemblies: &[Option<TileAssembly>],
    reqs: &BTreeMap<String, MapTileCopyReqs>,
    maps: &mut [MapDef],
) -> Result<usize, ImportError> {
    let route = crate::opening::route(rom)?;
    attach_tile_copy_patches_for_route(rom, l12_assemblies, l3_assemblies, route, reqs, maps)
}

pub(crate) fn attach_tile_copy_patches_for_route(
    rom: &RomImage,
    l12_assemblies: &[Option<TileAssembly>],
    l3_assemblies: &[Option<TileAssembly>],
    route: Option<[usize; 2]>,
    reqs: &BTreeMap<String, MapTileCopyReqs>,
    maps: &mut [MapDef],
) -> Result<usize, ImportError> {
    if reqs.is_empty() {
        return Ok(0);
    }

    let mut raw_cache: BTreeMap<usize, Option<(RawMap, Vec<bool>)>> = BTreeMap::new();
    let mut attached = 0usize;

    for map in maps.iter_mut() {
        let Some(map_reqs) = reqs.get(&map.id) else {
            continue;
        };
        if map_reqs.is_empty() {
            continue;
        }
        let Some(loc_id) = map
            .id
            .strip_prefix("loc_")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&id| id < INDOOR_LOCATION_COUNT)
        else {
            continue;
        };

        let rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let ts12 = rec[1];
        let ts3 = rec[2];
        let raw_map_id = usize::from(u16::from_le_bytes([rec[4], rec[5]]));
        if raw_map_id >= MAP_COUNT {
            continue;
        }

        let raw_entry = match raw_cache.entry(raw_map_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let ptr24 = rom.read_u24(MAP_PTRS_OFFSET + raw_map_id * 3)?;
                let decoded =
                    decompress_snes_ptr(rom, ptr24)?.and_then(|bytes| decode_with_terrain(&bytes));
                entry.insert(decoded)
            }
        };
        let Some((raw, terrain)) = raw_entry.as_ref() else {
            continue;
        };
        let Some((x0, y0, _x1, _y1)) = location_metatile_bounds(rec, raw.l1_w, raw.l1_h) else {
            continue;
        };

        let solid = if route.is_some_and(|ids| ids.contains(&loc_id)) {
            if terrain.len() != raw.solid.len() {
                return Err(ImportError::Opening("incomplete terrain"));
            }
            terrain.as_slice()
        } else {
            raw.solid.as_slice()
        };

        let l12_asm = l12_assemblies
            .get(usize::from(ts12))
            .and_then(Option::as_ref);
        let l3_asm = l3_assemblies.get(usize::from(ts3)).and_then(Option::as_ref);

        if let Some(cfg) =
            build_tile_copy_config(map, raw, solid, l12_asm, l3_asm, (x0, y0), map_reqs)
        {
            map.tile_copy = Some(cfg);
            attached += 1;
        }
    }

    Ok(attached)
}

pub(crate) fn build_tile_copy_config(
    map: &MapDef,
    raw: &RawMap,
    solid: &[bool],
    l12_asm: Option<&TileAssembly>,
    l3_asm: Option<&TileAssembly>,
    crop_origin: (usize, usize),
    reqs: &MapTileCopyReqs,
) -> Option<TileCopyConfig> {
    if reqs.is_empty() {
        return None;
    }

    let (x0, y0) = crop_origin;
    let cell_tiles = usize::from(METATILE_CELL_TILES);
    let canvas_tiles = usize::from(SNES_WRAM_MAP_DIM) * cell_tiles;
    if x0
        .checked_mul(cell_tiles)?
        .checked_add(usize::from(map.width))?
        > canvas_tiles
        || y0
            .checked_mul(cell_tiles)?
            .checked_add(usize::from(map.height))?
            > canvas_tiles
    {
        return None;
    }

    let crop_meta_w = usize::from(map.width) / cell_tiles;
    let crop_meta_h = usize::from(map.height) / cell_tiles;
    let has_bg1 = map.layers.iter().any(|l| l.name == "bg1");
    let has_bg2 = map.layers.iter().any(|l| l.name == "bg2");
    let has_bg3 = raw.has_l3 && map.layers.iter().any(|l| l.name == "bg3");

    let is_inside_crop = |rx0: usize, ry0: usize, rx1: usize, ry1: usize| {
        rx0 >= x0
            && ry0 >= y0
            && rx1 <= x0.saturating_add(crop_meta_w)
            && ry1 <= y0.saturating_add(crop_meta_h)
    };

    let mut clipped_reqs: BTreeMap<TileCopyRect, u8> = BTreeMap::new();
    for (&rect, &mask) in &reqs.source_rects {
        let sx0 = usize::from(rect.x);
        let sy0 = usize::from(rect.y);
        let sx1 = sx0.saturating_add(usize::from(rect.width));
        let sy1 = sy0.saturating_add(usize::from(rect.height));
        if is_inside_crop(sx0, sy0, sx1, sy1) {
            continue;
        }

        let mut raw_max_w = 0usize;
        let mut raw_max_h = 0usize;
        if (mask & TILE_COPY_MASK_BG1) != 0 && has_bg1 {
            raw_max_w = raw_max_w.max(raw.l1_w);
            raw_max_h = raw_max_h.max(raw.l1_h);
        }
        if (mask & TILE_COPY_MASK_BG2) != 0 && has_bg2 {
            raw_max_w = raw_max_w.max(raw.l2_w);
            raw_max_h = raw_max_h.max(raw.l2_h);
        }
        if (mask & TILE_COPY_MASK_BG3) != 0 && has_bg3 {
            raw_max_w = raw_max_w.max(raw.l3_w);
            raw_max_h = raw_max_h.max(raw.l3_h);
        }
        if (mask & TILE_COPY_MASK_COLLISION) != 0 {
            raw_max_w = raw_max_w.max(raw.l1_w);
            raw_max_h = raw_max_h.max(raw.l1_h);
        }

        let px1 = sx1.min(raw_max_w).min(usize::from(SNES_WRAM_MAP_DIM));
        let py1 = sy1.min(raw_max_h).min(usize::from(SNES_WRAM_MAP_DIM));
        if sx0 >= px1 || sy0 >= py1 || is_inside_crop(sx0, sy0, px1, py1) {
            continue;
        }

        let clipped = TileCopyRect {
            x: sx0 as u16,
            y: sy0 as u16,
            width: (px1 - sx0) as u16,
            height: (py1 - sy0) as u16,
        };
        *clipped_reqs.entry(clipped).or_insert(0) |= mask;
    }

    // Bound the sum of layer payloads too. Overlapping sources can
    // repeat the same cells many times while staying below the count cap.
    // A single enclosing rectangle fits even with all four planes.
    let mut budget = MAX_TILE_COPY_PATCH_TILES;
    let fits = clipped_reqs.iter().all(|(rect, mask)| {
        let tiles = usize::from(rect.width)
            * usize::from(rect.height)
            * usize::from(METATILE_CELL_TILES).pow(2)
            * mask.count_ones() as usize;
        let Some(left) = budget.checked_sub(tiles) else {
            return false;
        };
        budget = left;
        true
    });
    if clipped_reqs.len() > MAX_TILE_COPY_PATCHES || !fits {
        let mut min_x = u16::MAX;
        let mut min_y = u16::MAX;
        let mut max_x = 0u16;
        let mut max_y = 0u16;
        let mut union_mask = 0u8;
        for (&rect, &mask) in &clipped_reqs {
            min_x = min_x.min(rect.x);
            min_y = min_y.min(rect.y);
            max_x = max_x.max(rect.x + rect.width);
            max_y = max_y.max(rect.y + rect.height);
            union_mask |= mask;
        }
        clipped_reqs.clear();
        clipped_reqs.insert(
            TileCopyRect {
                x: min_x,
                y: min_y,
                width: max_x - min_x,
                height: max_y - min_y,
            },
            union_mask,
        );
    }

    let mut patches = Vec::new();
    for (&rect, &mask) in &clipped_reqs {
        let px = usize::from(rect.x);
        let py = usize::from(rect.y);
        let pw = usize::from(rect.width);
        let ph = usize::from(rect.height);
        let mut layers = Vec::new();

        if (mask & TILE_COPY_MASK_BG1) != 0 && has_bg1 {
            let tiles = expand_layer(px, py, pw, ph, l12_asm, |x, y| {
                (x < raw.l1_w && y < raw.l1_h)
                    .then(|| raw.l1_metatile(x, y))
                    .flatten()
            });
            if tiles.iter().any(|&c| c != TileCell::default()) {
                layers.push(TileCopyLayerPatch {
                    name: "bg1".to_string(),
                    tiles,
                });
            }
        }
        if (mask & TILE_COPY_MASK_BG2) != 0 && has_bg2 {
            let tiles = expand_layer(px, py, pw, ph, l12_asm, |x, y| {
                (x < raw.l2_w && y < raw.l2_h)
                    .then(|| raw.l2_metatile(x, y))
                    .flatten()
            });
            if tiles.iter().any(|&c| c != TileCell::default()) {
                layers.push(TileCopyLayerPatch {
                    name: "bg2".to_string(),
                    tiles,
                });
            }
        }
        if (mask & TILE_COPY_MASK_BG3) != 0 && has_bg3 {
            let tiles = expand_layer(px, py, pw, ph, l3_asm, |x, y| {
                (x < raw.l3_w && y < raw.l3_h)
                    .then(|| raw.l3_metatile(x, y))
                    .flatten()
            });
            if tiles.iter().any(|&c| c != TileCell::default()) {
                layers.push(TileCopyLayerPatch {
                    name: "bg3".to_string(),
                    tiles,
                });
            }
        }

        let collision = if (mask & TILE_COPY_MASK_COLLISION) != 0 {
            let col = expand_collision(solid, raw.l1_w, px, py, pw, ph);
            if col.iter().any(|&s| s) {
                col
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        if !layers.is_empty() || !collision.is_empty() {
            patches.push(TileCopyPatch {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                layers,
                collision,
            });
        }
    }

    Some(TileCopyConfig {
        cell_tiles: METATILE_CELL_TILES,
        canvas_width: SNES_WRAM_MAP_DIM,
        canvas_height: SNES_WRAM_MAP_DIM,
        crop_origin_x: x0 as u16,
        crop_origin_y: y0 as u16,
        patches,
    })
}

#[cfg(test)]
mod tests;
