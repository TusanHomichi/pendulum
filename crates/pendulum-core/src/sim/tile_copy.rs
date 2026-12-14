use std::collections::BTreeSet;

use pendulum_schema::{
    MAX_TILE_COPY_CANVAS_TILES, MAX_TILE_COPY_PATCH_TILES, MAX_TILE_COPY_PATCHES, MapDef,
    TILE_COPY_MASK_ALL, TILE_COPY_MASK_BG1, TILE_COPY_MASK_BG2, TILE_COPY_MASK_BG3,
    TILE_COPY_MASK_COLLISION, TileCell,
};

use crate::vfs::ContentError;

use super::WorldSim;
use super::types::{AppliedTileCopy, SaveData, SimError};

/// Maximum number of compacted `copy_tiles` entries retained on one map and allowed in [`SaveData`].
pub const MAX_SAVED_TILE_COPIES: usize = 256;

/// Copyable layer names addressed by `copy_tiles` mask bits `0x01`, `0x02`, and `0x04`.
pub const COPYABLE_LAYER_NAMES: [&str; 3] = ["bg1", "bg2", "bg3"];

fn layer_slot(name: &str) -> Option<usize> {
    COPYABLE_LAYER_NAMES.iter().position(|&layer| layer == name)
}

const LAYER_MASK_BITS: [u8; 3] = [TILE_COPY_MASK_BG1, TILE_COPY_MASK_BG2, TILE_COPY_MASK_BG3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanvasGeometry {
    cell_tiles: usize,
    canvas_cells_w: u16,
    canvas_cells_h: u16,
    canvas_tiles_w: usize,
    canvas_tiles_h: usize,
    total_tiles: usize,
    layer_indices: [Option<usize>; 3],
    crop_tile_x: usize,
    crop_tile_y: usize,
}

fn checked_canvas_geometry(map: &MapDef) -> Result<CanvasGeometry, String> {
    if map.width == 0 || map.height == 0 {
        return Err(format!(
            "map dimensions ({}x{}) must be >= 1",
            map.width, map.height
        ));
    }
    let (cell_tiles_u16, canvas_cells_w, canvas_cells_h, crop_origin_x, crop_origin_y) =
        match &map.tile_copy {
            Some(cfg) => (
                cfg.cell_tiles,
                cfg.canvas_width,
                cfg.canvas_height,
                cfg.crop_origin_x,
                cfg.crop_origin_y,
            ),
            None => (1, map.width, map.height, 0, 0),
        };
    if cell_tiles_u16 == 0 {
        return Err("tile_copy.cell_tiles must be >= 1".to_string());
    }
    if canvas_cells_w == 0 || canvas_cells_h == 0 {
        return Err(format!(
            "tile_copy canvas dimensions ({canvas_cells_w}x{canvas_cells_h}) must be >= 1"
        ));
    }
    let cell_tiles = usize::from(cell_tiles_u16);
    let canvas_tiles_w = usize::from(canvas_cells_w)
        .checked_mul(cell_tiles)
        .ok_or_else(|| "tile_copy canvas tile width overflow".to_string())?;
    let canvas_tiles_h = usize::from(canvas_cells_h)
        .checked_mul(cell_tiles)
        .ok_or_else(|| "tile_copy canvas tile height overflow".to_string())?;
    let total_tiles = canvas_tiles_w
        .checked_mul(canvas_tiles_h)
        .ok_or_else(|| "tile_copy canvas tile count overflow".to_string())?;
    if total_tiles > MAX_TILE_COPY_CANVAS_TILES {
        return Err(format!(
            "tile_copy canvas {canvas_tiles_w}x{canvas_tiles_h} ({total_tiles} tiles) exceeds limit {MAX_TILE_COPY_CANVAS_TILES}"
        ));
    }
    let crop_tile_x = usize::from(crop_origin_x)
        .checked_mul(cell_tiles)
        .ok_or_else(|| "tile_copy crop_origin_x tile offset overflow".to_string())?;
    let crop_tile_y = usize::from(crop_origin_y)
        .checked_mul(cell_tiles)
        .ok_or_else(|| "tile_copy crop_origin_y tile offset overflow".to_string())?;
    let crop_end_x = crop_tile_x
        .checked_add(usize::from(map.width))
        .ok_or_else(|| "tile_copy crop X extent overflow".to_string())?;
    let crop_end_y = crop_tile_y
        .checked_add(usize::from(map.height))
        .ok_or_else(|| "tile_copy crop Y extent overflow".to_string())?;
    if crop_end_x > canvas_tiles_w || crop_end_y > canvas_tiles_h {
        return Err(format!(
            "visible map crop ({crop_tile_x}..{crop_end_x}, {crop_tile_y}..{crop_end_y}) exceeds canvas ({canvas_tiles_w}x{canvas_tiles_h} tiles)"
        ));
    }
    // The visible crop must be readable before replay changes any state.
    let visible = usize::from(map.width) * usize::from(map.height);
    if map.collision.len() != visible {
        return Err(format!(
            "collision has {} cells, expected {visible}",
            map.collision.len()
        ));
    }
    let mut layer_indices = [None; 3];
    for (index, layer) in map.layers.iter().enumerate() {
        if layer.overlay.is_some() {
            continue;
        }
        let Some(slot) = layer_slot(&layer.name) else {
            continue;
        };
        if layer_indices[slot].replace(index).is_some() {
            return Err(format!("ambiguous duplicate copy layer '{}'", layer.name));
        }
        if layer.tiles.len() != visible {
            return Err(format!(
                "layer '{}' has {} cells, expected {visible}",
                layer.name,
                layer.tiles.len()
            ));
        }
    }
    Ok(CanvasGeometry {
        cell_tiles,
        canvas_cells_w,
        canvas_cells_h,
        canvas_tiles_w,
        canvas_tiles_h,
        total_tiles,
        layer_indices,
        crop_tile_x,
        crop_tile_y,
    })
}

/// A malformed copy command or an incompatible map.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct TileCopyError {
    /// Index in the seven-argument command, or `None` if the map itself is invalid.
    pub argument: Option<usize>,
    message: String,
}

/// Checks a copy before script execution or replay, including the backing grid.
pub fn validate_tile_copy_op_for_map(
    map: &MapDef,
    op: &AppliedTileCopy,
) -> Result<(), TileCopyError> {
    let invalid = |argument, message| TileCopyError {
        argument: Some(argument),
        message,
    };
    if op.width == 0 || op.height == 0 {
        return Err(invalid(
            if op.width == 0 { 2 } else { 3 },
            format!("copy_tiles size ({}x{}) must be >= 1", op.width, op.height),
        ));
    }
    if op.mask == 0 || (op.mask & !TILE_COPY_MASK_ALL) != 0 {
        return Err(invalid(
            6,
            format!(
                "copy_tiles mask {} must be in 1..={TILE_COPY_MASK_ALL}",
                op.mask
            ),
        ));
    }
    let geom = checked_canvas_geometry(map).map_err(|message| TileCopyError {
        argument: None,
        message,
    })?;
    for (name, x, y, argument) in [
        ("source", op.src_x, op.src_y, 0),
        ("destination", op.dst_x, op.dst_y, 4),
    ] {
        let x_out = u32::from(x) + u32::from(op.width) > u32::from(geom.canvas_cells_w);
        let y_out = u32::from(y) + u32::from(op.height) > u32::from(geom.canvas_cells_h);
        if x_out || y_out {
            return Err(invalid(
                if x_out { argument } else { argument + 1 },
                format!(
                    "copy_tiles {name} rect ({x}, {y}) {}x{} exceeds canvas {}x{}",
                    op.width, op.height, geom.canvas_cells_w, geom.canvas_cells_h
                ),
            ));
        }
    }
    Ok(())
}

/// Collects all validation errors on `map.tile_copy` (empty when `tile_copy` is `None` or valid).
pub(crate) fn collect_map_tile_copy_errors(map: &MapDef) -> Vec<ContentError> {
    let Some(cfg) = &map.tile_copy else {
        return Vec::new();
    };
    let err = |reason: String| ContentError::InvalidTileCopy {
        map: map.id.clone(),
        reason,
    };
    let mut errors = Vec::new();
    let geom = match checked_canvas_geometry(map) {
        Ok(g) => Some(g),
        Err(reason) => {
            errors.push(err(reason));
            None
        }
    };
    if cfg.patches.len() > MAX_TILE_COPY_PATCHES {
        errors.push(err(format!(
            "tile_copy has {} patches, exceeding limit {MAX_TILE_COPY_PATCHES}",
            cfg.patches.len()
        )));
        return errors;
    }
    let Some(geom) = geom else {
        return errors;
    };

    let cw = u32::from(geom.canvas_cells_w);
    let ch = u32::from(geom.canvas_cells_h);
    let map_layer_names: BTreeSet<&str> = map
        .layers
        .iter()
        .filter(|l| l.overlay.is_none())
        .map(|l| l.name.as_str())
        .collect();

    // Bound the combined work even when many sparse patches overlap.
    let mut remaining = MAX_TILE_COPY_PATCH_TILES;
    for (idx, patch) in cfg.patches.iter().enumerate() {
        if patch.width == 0 || patch.height == 0 {
            errors.push(err(format!(
                "patch[{idx}] dimensions ({}x{}) must be >= 1",
                patch.width, patch.height
            )));
            continue;
        }
        let end_x = u32::from(patch.x).checked_add(u32::from(patch.width));
        let end_y = u32::from(patch.y).checked_add(u32::from(patch.height));
        if end_x.is_none_or(|x| x > cw) || end_y.is_none_or(|y| y > ch) {
            errors.push(err(format!(
                "patch[{idx}] at ({}, {}) {}x{} exceeds canvas {}x{}",
                patch.x,
                patch.y,
                patch.width,
                patch.height,
                geom.canvas_cells_w,
                geom.canvas_cells_h
            )));
            continue;
        }
        let expected_len = usize::from(patch.width)
            .checked_mul(geom.cell_tiles)
            .and_then(|w| {
                usize::from(patch.height)
                    .checked_mul(geom.cell_tiles)
                    .and_then(|h| w.checked_mul(h))
            });
        let Some(expected_len) = expected_len else {
            errors.push(err(format!("patch[{idx}] tile count overflow")));
            continue;
        };
        let planes = patch.layers.len() + usize::from(!patch.collision.is_empty());
        let Some(left) = remaining.checked_sub(expected_len.saturating_mul(planes)) else {
            errors.push(err(format!(
                "patch[{idx}] exceeds the combined tile_copy patch budget"
            )));
            return errors;
        };
        remaining = left;
        if !patch.collision.is_empty() && patch.collision.len() != expected_len {
            errors.push(err(format!(
                "patch[{idx}] collision length {} does not match {}x{} ({expected_len} tiles)",
                patch.collision.len(),
                usize::from(patch.width) * geom.cell_tiles,
                usize::from(patch.height) * geom.cell_tiles,
            )));
        }
        let mut seen_layers: BTreeSet<&str> = BTreeSet::new();
        for layer in &patch.layers {
            if layer_slot(&layer.name).is_none() {
                errors.push(err(format!(
                    "patch[{idx}] references unsupported layer '{}' (expected one of bg1, bg2, bg3)",
                    layer.name
                )));
                continue;
            }
            if !map_layer_names.contains(layer.name.as_str()) {
                errors.push(err(format!(
                    "patch[{idx}] references layer '{}' not present on map '{}'",
                    layer.name, map.id
                )));
            }
            if !seen_layers.insert(layer.name.as_str()) {
                errors.push(err(format!(
                    "patch[{idx}] defines duplicate layer '{}'",
                    layer.name
                )));
            }
            if layer.tiles.len() != expected_len {
                errors.push(err(format!(
                    "patch[{idx}] layer '{}' length {} does not match {}x{} ({expected_len} tiles)",
                    layer.name,
                    layer.tiles.len(),
                    usize::from(patch.width) * geom.cell_tiles,
                    usize::from(patch.height) * geom.cell_tiles,
                )));
            }
        }
    }
    errors
}

/// Validates `map.tile_copy`, returning the first [`ContentError`] if invalid.
pub(crate) fn validate_map_tile_copy(map: &MapDef) -> Result<(), ContentError> {
    match collect_map_tile_copy_errors(map).into_iter().next() {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Validates every [`AppliedTileCopy`] recorded inside `save` against `db.maps[&save.map_id]`.
pub(super) fn validate_saved_tile_copies(save: &SaveData, map: &MapDef) -> Result<(), SimError> {
    if save.map_tile_copies.len() > MAX_SAVED_TILE_COPIES {
        return Err(SimError::InvalidTileCopy {
            map: save.map_id.clone(),
            reason: format!(
                "save records {} tile copies, exceeding limit {MAX_SAVED_TILE_COPIES}",
                save.map_tile_copies.len()
            ),
        });
    }
    if !save.map_tile_copies.is_empty() {
        validate_map_tile_copy(map).map_err(|error| SimError::InvalidTileCopy {
            map: save.map_id.clone(),
            reason: error.to_string(),
        })?;
    }
    for (idx, op) in save.map_tile_copies.iter().enumerate() {
        if let Err(reason) = validate_tile_copy_op_for_map(map, op) {
            return Err(SimError::InvalidTileCopy {
                map: save.map_id.clone(),
                reason: format!("saved map_tile_copies[{idx}]: {reason}"),
            });
        }
    }
    Ok(())
}

/// Lazily allocated backing canvas holding writable off-screen and visible map planes.
#[derive(Debug, Clone)]
pub(super) struct RuntimeTileCanvas {
    geom: CanvasGeometry,
    layer_indices: [Option<usize>; 3],
    layers: [Option<Vec<TileCell>>; 3],
    collision: Vec<bool>,
}

impl RuntimeTileCanvas {
    fn from_map(map: &MapDef) -> Option<Self> {
        validate_map_tile_copy(map).ok()?;
        let geom = checked_canvas_geometry(map).ok()?;
        let map_w = usize::from(map.width);
        let map_h = usize::from(map.height);
        let layer_indices = geom.layer_indices;
        let mut layers =
            layer_indices.map(|layer| layer.map(|_| vec![TileCell::default(); geom.total_tiles]));
        let mut collision = vec![false; geom.total_tiles];

        // 1. Stamp sparse off-screen patches first.
        if let Some(cfg) = &map.tile_copy {
            for patch in &cfg.patches {
                let px = usize::from(patch.x).checked_mul(geom.cell_tiles)?;
                let py = usize::from(patch.y).checked_mul(geom.cell_tiles)?;
                let pw = usize::from(patch.width).checked_mul(geom.cell_tiles)?;
                let ph = usize::from(patch.height).checked_mul(geom.cell_tiles)?;
                if px.checked_add(pw)? > geom.canvas_tiles_w
                    || py.checked_add(ph)? > geom.canvas_tiles_h
                {
                    return None;
                }
                for patch_layer in &patch.layers {
                    if let Some(slot) = layer_slot(&patch_layer.name)
                        && let Some(dst_plane) = layers[slot].as_mut()
                        && patch_layer.tiles.len() == pw.checked_mul(ph)?
                    {
                        for ry in 0..ph {
                            let src_row = ry * pw;
                            let dst_row = (py + ry) * geom.canvas_tiles_w + px;
                            dst_plane[dst_row..dst_row + pw]
                                .copy_from_slice(&patch_layer.tiles[src_row..src_row + pw]);
                        }
                    }
                }
                if !patch.collision.is_empty() && patch.collision.len() == pw.checked_mul(ph)? {
                    for ry in 0..ph {
                        let src_row = ry * pw;
                        let dst_row = (py + ry) * geom.canvas_tiles_w + px;
                        collision[dst_row..dst_row + pw]
                            .copy_from_slice(&patch.collision[src_row..src_row + pw]);
                    }
                }
            }
        }

        // 2. Stamp the live visible map over the crop region so direct mod edits stay authoritative.
        for (slot, maybe_idx) in layer_indices.iter().enumerate() {
            if let (Some(map_idx), Some(dst_plane)) = (*maybe_idx, layers[slot].as_mut()) {
                let src_tiles = &map.layers[map_idx].tiles;
                for ry in 0..map_h {
                    let src_row = ry * map_w;
                    let dst_row = (geom.crop_tile_y + ry) * geom.canvas_tiles_w + geom.crop_tile_x;
                    dst_plane[dst_row..dst_row + map_w]
                        .copy_from_slice(&src_tiles[src_row..src_row + map_w]);
                }
            }
        }
        for ry in 0..map_h {
            let src_row = ry * map_w;
            let dst_row = (geom.crop_tile_y + ry) * geom.canvas_tiles_w + geom.crop_tile_x;
            collision[dst_row..dst_row + map_w]
                .copy_from_slice(&map.collision[src_row..src_row + map_w]);
        }

        Some(Self {
            geom,
            layer_indices,
            layers,
            collision,
        })
    }

    /// Executes an in-place row-major top-to-bottom, left-to-right rectangular copy
    /// matching SNES `MVN` overlap semantics (`cy = 0..height`, `cx = 0..width`).
    fn copy_rect_in_place(&mut self, op: AppliedTileCopy) {
        let ct = self.geom.cell_tiles;
        let stride = self.geom.canvas_tiles_w;
        let sx0 = usize::from(op.src_x);
        let sy0 = usize::from(op.src_y);
        let dx0 = usize::from(op.dst_x);
        let dy0 = usize::from(op.dst_y);
        let w = usize::from(op.width);
        let h = usize::from(op.height);

        for (slot, &bit) in LAYER_MASK_BITS.iter().enumerate() {
            if (op.mask & bit) != 0
                && let Some(plane) = self.layers[slot].as_mut()
            {
                copy_plane_in_place(plane, stride, ct, sx0, sy0, dx0, dy0, w, h);
            }
        }
        if (op.mask & TILE_COPY_MASK_COLLISION) != 0 {
            copy_plane_in_place(&mut self.collision, stride, ct, sx0, sy0, dx0, dy0, w, h);
        }
    }

    /// Returns the tile-space intersection of `op`'s destination rect with the visible map crop,
    /// as `(ix0, iy0, ix1, iy1)` in backing-canvas tile coordinates, or `None` when completely off-screen.
    fn visible_dst_intersection(
        &self,
        op: AppliedTileCopy,
        map_w: usize,
        map_h: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        let ct = self.geom.cell_tiles;
        let dst_x0 = usize::from(op.dst_x) * ct;
        let dst_y0 = usize::from(op.dst_y) * ct;
        let dst_x1 = dst_x0 + usize::from(op.width) * ct;
        let dst_y1 = dst_y0 + usize::from(op.height) * ct;

        let vis_x0 = self.geom.crop_tile_x;
        let vis_y0 = self.geom.crop_tile_y;
        let vis_x1 = vis_x0 + map_w;
        let vis_y1 = vis_y0 + map_h;

        let ix0 = dst_x0.max(vis_x0);
        let iy0 = dst_y0.max(vis_y0);
        let ix1 = dst_x1.min(vis_x1);
        let iy1 = dst_y1.min(vis_y1);
        (ix0 < ix1 && iy0 < iy1).then_some((ix0, iy0, ix1, iy1))
    }

    /// Projects the visible crop intersection of `op` back into `active_map`.
    /// Returns `true` iff at least one visible layer [`TileCell`] changed value.
    fn project_visible(
        &self,
        op: AppliedTileCopy,
        ix0: usize,
        iy0: usize,
        ix1: usize,
        iy1: usize,
        active_map: &mut MapDef,
    ) -> bool {
        let map_w = usize::from(active_map.width);
        let stride = self.geom.canvas_tiles_w;
        let crop_x = self.geom.crop_tile_x;
        let crop_y = self.geom.crop_tile_y;
        let span_w = ix1 - ix0;
        let mut visual_changed = false;

        for (slot, &bit) in LAYER_MASK_BITS.iter().enumerate() {
            if (op.mask & bit) != 0
                && let (Some(map_idx), Some(src_plane)) =
                    (self.layer_indices[slot], self.layers[slot].as_ref())
            {
                let dst_tiles = &mut active_map.layers[map_idx].tiles;
                for cy in iy0..iy1 {
                    let src_start = cy * stride + ix0;
                    let dst_start = (cy - crop_y) * map_w + (ix0 - crop_x);
                    let src_slice = &src_plane[src_start..src_start + span_w];
                    let dst_slice = &mut dst_tiles[dst_start..dst_start + span_w];
                    if dst_slice != src_slice {
                        dst_slice.copy_from_slice(src_slice);
                        visual_changed = true;
                    }
                }
            }
        }
        if (op.mask & TILE_COPY_MASK_COLLISION) != 0 {
            for cy in iy0..iy1 {
                let src_start = cy * stride + ix0;
                let dst_start = (cy - crop_y) * map_w + (ix0 - crop_x);
                active_map.collision[dst_start..dst_start + span_w]
                    .copy_from_slice(&self.collision[src_start..src_start + span_w]);
            }
        }

        visual_changed
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_plane_in_place<T: Copy>(
    plane: &mut [T],
    stride: usize,
    cell_tiles: usize,
    sx0: usize,
    sy0: usize,
    dx0: usize,
    dy0: usize,
    width: usize,
    height: usize,
) {
    for cy in 0..height {
        let st_y0 = (sy0 + cy) * cell_tiles;
        let dt_y0 = (dy0 + cy) * cell_tiles;
        for cx in 0..width {
            let st_x0 = (sx0 + cx) * cell_tiles;
            let dt_x0 = (dx0 + cx) * cell_tiles;
            for ty in 0..cell_tiles {
                let s_row = (st_y0 + ty) * stride + st_x0;
                let d_row = (dt_y0 + ty) * stride + dt_x0;
                for tx in 0..cell_tiles {
                    plane[d_row + tx] = plane[s_row + tx];
                }
            }
        }
    }
}

type CellRect = (u16, u16, u16, u16);

const fn src_rect(op: AppliedTileCopy) -> CellRect {
    (op.src_x, op.src_y, op.width, op.height)
}

const fn dst_rect(op: AppliedTileCopy) -> CellRect {
    (op.dst_x, op.dst_y, op.width, op.height)
}

const fn rects_disjoint(a: CellRect, b: CellRect) -> bool {
    let ax1 = a.0 as u32 + a.2 as u32;
    let ay1 = a.1 as u32 + a.3 as u32;
    let bx1 = b.0 as u32 + b.2 as u32;
    let by1 = b.1 as u32 + b.3 as u32;
    ax1 <= b.0 as u32 || bx1 <= a.0 as u32 || ay1 <= b.1 as u32 || by1 <= a.1 as u32
}

const fn rect_contains(outer: CellRect, inner: CellRect) -> bool {
    let ox1 = outer.0 as u32 + outer.2 as u32;
    let oy1 = outer.1 as u32 + outer.3 as u32;
    let ix1 = inner.0 as u32 + inner.2 as u32;
    let iy1 = inner.1 as u32 + inner.3 as u32;
    outer.0 <= inner.0 && outer.1 <= inner.1 && ix1 <= ox1 && iy1 <= oy1
}

/// A replaced write can be dropped if no surviving operation reads it.
/// Walk backwards so each test ignores readers already proven dead. Treat
/// partial overwrites and overlapping in-place reads conservatively.
fn find_dead_copy_indices(log: &[AppliedTileCopy], next: AppliedTileCopy) -> Vec<usize> {
    let mut dead = [false; MAX_SAVED_TILE_COPIES];
    let mut indices = Vec::new();
    for (index, &prev) in log.iter().enumerate().rev() {
        let dst = dst_rect(prev);
        if prev.mask & !next.mask != 0
            || !rect_contains(dst_rect(next), dst)
            || !rects_disjoint(src_rect(next), dst)
        {
            continue;
        }
        let read = log.iter().enumerate().skip(index + 1).any(|(i, &later)| {
            !dead[i] && (later.mask & prev.mask) != 0 && !rects_disjoint(src_rect(later), dst)
        });
        if !read {
            dead[index] = true;
            indices.push(index);
        }
    }
    indices
}

/// Provenance of [`WorldSim::map_tile_copies`] on the active map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TileCopyProvenance {
    /// Every active edit on this map visit (if any) originated strictly from the
    /// map's synchronous `init` handler, so hot reload re-evaluates `init` when
    /// the map's `init` program or progression gates change and preserves the
    /// active init edits when they remain unchanged and valid.
    InitOnly,
    /// At least one active edit originated outside synchronous `init` (`new_game`,
    /// an interactive handler, a post-yield script op, or a replayed save whose
    /// effective `map_tile_copies` differed from `init`), so hot reload preserves
    /// the active edit log when it remains valid for the remounted map.
    IncludesNonInit,
}

impl WorldSim {
    /// Monotonic revision counter bumped whenever visible layer tiles on the active map change
    /// via `copy_tiles` or reset from a modified map back to pristine base tiles.
    #[must_use]
    pub fn map_tile_revision(&self) -> u64 {
        self.map_tile_revision
    }

    /// Compacted sequence of `copy_tiles` operations applied since entering the current map.
    #[must_use]
    pub fn map_tile_copies(&self) -> &[AppliedTileCopy] {
        &self.map_tile_copies
    }

    pub(super) fn reset_active_map_tiles(&mut self) {
        if self.active_map.take().is_some() {
            self.map_tile_revision = self.map_tile_revision.wrapping_add(1);
        }
        self.active_tile_canvas = None;
        self.map_tile_copies.clear();
        self.map_tile_copy_provenance = TileCopyProvenance::InitOnly;
    }

    /// Validates and executes one rectangular `copy_tiles` edit on the active map.
    ///
    /// Returns `false` (leaving all tile, collision, and replay-log state untouched) if `op`
    /// fails bounds/mask checks, the map's backing canvas exceeds allocation bounds, or the
    /// compacted replay log would exceed [`MAX_SAVED_TILE_COPIES`].
    pub(super) fn apply_tile_copy(&mut self, op: AppliedTileCopy) -> bool {
        let base_map = self.current_map();
        if validate_tile_copy_op_for_map(base_map, &op).is_err() {
            return false;
        }
        // In-place row-major copy onto identical coordinates is an exact no-op.
        if op.is_noop() {
            return true;
        }

        let dead_indices = find_dead_copy_indices(&self.map_tile_copies, op);
        let next_log_len = self.map_tile_copies.len() - dead_indices.len() + 1;
        if next_log_len > MAX_SAVED_TILE_COPIES {
            return false;
        }

        if self.active_tile_canvas.is_none() {
            let Some(canvas) = RuntimeTileCanvas::from_map(self.current_map()) else {
                return false;
            };
            self.active_tile_canvas = Some(canvas);
        }

        let map_w = usize::from(self.current_map().width);
        let map_h = usize::from(self.current_map().height);
        let canvas = self
            .active_tile_canvas
            .as_mut()
            .expect("active tile canvas initialized above");
        canvas.copy_rect_in_place(op);

        if let Some((ix0, iy0, ix1, iy1)) = canvas.visible_dst_intersection(op, map_w, map_h) {
            let base = &self.db.maps[&self.map_id];
            let active_map = self
                .active_map
                .get_or_insert_with(|| Box::new(base.clone()));
            if canvas.project_visible(op, ix0, iy0, ix1, iy1, active_map) {
                self.map_tile_revision = self.map_tile_revision.wrapping_add(1);
            }
        }

        for idx in dead_indices {
            self.map_tile_copies.remove(idx);
        }
        self.map_tile_copies.push(op);
        if !self.in_init_drain {
            self.map_tile_copy_provenance = TileCopyProvenance::IncludesNonInit;
        }
        true
    }
}

mod reload;
pub use reload::{HotReloadRestore, HotReloadSnapshot, HotReloadTileEditPolicy};

#[cfg(test)]
mod tests;
