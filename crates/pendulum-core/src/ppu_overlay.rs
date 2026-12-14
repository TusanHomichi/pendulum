use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    BlendMode, LayerDriftClock, LayerOverlaySpec, LayerScrollOrigin, MapDef, MapLayer, PaletteDef,
    Rgba8,
};

use crate::ppu::{
    IndexedPixelSample, PpuPlaneFormat, TileSheet, TileSheetData, blend_pixel, eval_cycled_palette,
    has_visible_pixels, pack_rgba, resolve_animated_tile,
};
use crate::vfs::ContentError;

/// Priority lane assignment for a rasterized independent-grid overlay surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayPriorityLane {
    /// Behind `BG1(lo)`/`BG2(lo)` and `OBJ` (SNES Mode 1 `BGMODE` bit 3 `BG3(lo)`).
    BehindLowBg,
    /// Standard low-priority lane (above `BG1(lo)`/`BG2(lo)`, behind `OBJ`).
    LowBg,
    /// Standard high-priority lane (above `OBJ`, alongside high-priority BG).
    HighBg,
    /// Above both high-priority BG and all `OBJ` sprites (SNES Mode 1 `BGMODE` bit 3 `BG3(hi)`).
    AboveObjAndHighBg,
}

/// One priority-split rasterized overlay plane (`width_tiles * tile_size` x `height_tiles * tile_size`).
#[derive(Debug, Clone, PartialEq)]
pub struct PpuOverlayPlane {
    pub layer_name: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub format: PpuPlaneFormat,
    pub lane: OverlayPriorityLane,
    pub blend: BlendMode,
    pub opacity: f32,
    pub spec: LayerOverlaySpec,
}

/// Evaluates deterministic per-active-tick overlay drift in pixels after `active_ticks`.
#[must_use]
pub fn eval_layer_drift_px(drift: LayerDriftClock, active_ticks: u64) -> (i64, i64) {
    match drift {
        LayerDriftClock::IntervalStep {
            step_x_px,
            period_x_ticks,
            step_y_px,
            period_y_ticks,
        } => {
            let dx = if period_x_ticks == 0 {
                0
            } else {
                (i128::from(active_ticks / u64::from(period_x_ticks)) * i128::from(step_x_px))
                    as i64
            };
            let dy = if period_y_ticks == 0 {
                0
            } else {
                (i128::from(active_ticks / u64::from(period_y_ticks)) * i128::from(step_y_px))
                    as i64
            };
            (dx, dy)
        }
        LayerDriftClock::FixedPoint16_16 {
            vel_x_subpx,
            vel_y_subpx,
        } => {
            // Exact match to Bank $C2:0F38: unsigned 16-bit fractional accumulator starting at 0
            // with carry into the signed integer scroll register.
            let t = i128::from(active_ticks);
            let dx = (t * i128::from(vel_x_subpx)).div_euclid(65_536) as i64;
            let dy = (t * i128::from(vel_y_subpx)).div_euclid(65_536) as i64;
            (dx, dy)
        }
    }
}

/// Evaluates the pixel scroll offset `(scroll_x_px, scroll_y_px)` for an overlay layer.
#[must_use]
pub fn eval_overlay_scroll_px(
    spec: &LayerOverlaySpec,
    tile_size: u16,
    cam_tl: (i32, i32),
    cam_delta_accum: (i32, i32),
    map_tick: u64,
    sim_tick: u64,
) -> (i32, i32) {
    let active_ticks = if spec.reset_on_map_enter {
        map_tick
    } else {
        sim_tick
    };
    let (base_x, base_y) = match spec.scroll_origin {
        LayerScrollOrigin::World => (i64::from(cam_tl.0), i64::from(cam_tl.1)),
        LayerScrollOrigin::MapEntryCamera => {
            (i64::from(cam_delta_accum.0), i64::from(cam_delta_accum.1))
        }
    };
    let (drift_x, drift_y) = spec
        .drift
        .map_or((0, 0), |drift| eval_layer_drift_px(drift, active_ticks));
    let raw_x = base_x + drift_x;
    let raw_y = base_y + drift_y;
    if !spec.wrap {
        return (raw_x as i32, raw_y as i32);
    }
    let tile_px = i64::from(tile_size.max(1));
    let width_px = i64::from(spec.width_tiles) * tile_px;
    let height_px = i64::from(spec.height_tiles) * tile_px;
    let wrapped_x = if width_px > 0 {
        raw_x.rem_euclid(width_px) as i32
    } else {
        0
    };
    let wrapped_y = if height_px > 0 {
        raw_y.rem_euclid(height_px) as i32
    } else {
        0
    };
    (wrapped_x, wrapped_y)
}

/// Collects every tileset ID referenced by `map` and its layers together with its declared bit depth
/// (`layer.tileset_bpp`, defaulting to `4` when omitted).
#[must_use]
pub fn map_tileset_bpps(map: &MapDef) -> BTreeMap<String, u8> {
    let mut bpps = BTreeMap::new();
    let mut has_4bpp = BTreeSet::new();
    if let Some(id) = &map.tileset {
        bpps.insert(id.clone(), 4);
    }
    for layer in &map.layers {
        if let Some(id) = layer.tileset.as_deref().or(map.tileset.as_deref()) {
            let layer_bpp = layer.tileset_bpp.unwrap_or(4);
            if layer_bpp == 4 {
                has_4bpp.insert(id.to_string());
                bpps.insert(id.to_string(), 4);
            } else if !has_4bpp.contains(id) {
                bpps.insert(id.to_string(), layer_bpp);
            }
        }
    }
    bpps
}

/// Returns the expected cell count (`layer.tiles.len()`) for `layer` on `map`.
#[must_use]
pub(crate) fn expected_layer_tile_count(map: &MapDef, layer: &MapLayer) -> usize {
    match &layer.overlay {
        Some(spec) => usize::from(spec.width_tiles).saturating_mul(usize::from(spec.height_tiles)),
        None => usize::from(map.width).saturating_mul(usize::from(map.height)),
    }
}

/// Validates `tileset_bpp` and `overlay` metadata on every layer of `map`.
pub(crate) fn collect_map_layer_config_errors(map: &MapDef) -> Vec<ContentError> {
    let mut errors = Vec::new();
    for layer in &map.layers {
        if let Some(bpp) = layer.tileset_bpp
            && !matches!(bpp, 2 | 4)
        {
            errors.push(ContentError::InvalidLayerOverlay {
                map: map.id.clone(),
                layer: layer.name.clone(),
                reason: format!("tileset_bpp {bpp} must be 2 or 4"),
            });
        }
        if let Some(spec) = &layer.overlay {
            if spec.width_tiles == 0 || spec.height_tiles == 0 {
                errors.push(ContentError::InvalidLayerOverlay {
                    map: map.id.clone(),
                    layer: layer.name.clone(),
                    reason: format!(
                        "overlay dimensions ({}x{}) must both be >= 1",
                        spec.width_tiles, spec.height_tiles
                    ),
                });
                continue;
            }
            let expected =
                usize::from(spec.width_tiles).saturating_mul(usize::from(spec.height_tiles));
            if layer.tiles.len() != expected {
                errors.push(ContentError::InvalidLayerOverlay {
                    map: map.id.clone(),
                    layer: layer.name.clone(),
                    reason: format!(
                        "overlay tile count {} does not match {}x{} ({expected})",
                        layer.tiles.len(),
                        spec.width_tiles,
                        spec.height_tiles
                    ),
                });
            }
        }
    }
    errors
}

/// Validates `tileset_bpp` and `overlay` metadata on every layer of `map`, returning the first error.
pub(crate) fn validate_map_layer_configs(map: &MapDef) -> Result<(), ContentError> {
    match collect_map_layer_config_errors(map).into_iter().next() {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Rasterizes all overlay layers (`layer.overlay.is_some()`) into priority-split CPU RGBA8 planes.
pub fn rasterize_overlay_planes_with_clocks(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    palette_tick: u64,
    tile_anim_tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> Vec<PpuOverlayPlane> {
    rasterize_overlay_planes_inner(map, palette, palette_tick, tile_anim_tick, tilesets, false)
}

/// Rasterizes all overlay layers (`layer.overlay.is_some()`) for the GPU, preserving
/// `IndexedPalette8` textures so palette animations update without re-rasterizing.
pub fn rasterize_overlay_planes_for_gpu_with_clocks(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    palette_tick: u64,
    tile_anim_tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> Vec<PpuOverlayPlane> {
    rasterize_overlay_planes_inner(map, palette, palette_tick, tile_anim_tick, tilesets, true)
}

fn rasterize_overlay_planes_inner(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    palette_tick: u64,
    tile_anim_tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
    prefer_indexed: bool,
) -> Vec<PpuOverlayPlane> {
    if map.tile_size == 0 {
        return Vec::new();
    }
    let cycled_palette = palette.map(|p| eval_cycled_palette(p, palette_tick));
    let mut ordered: Vec<(usize, &MapLayer)> = map
        .layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| layer.overlay.is_some())
        .collect();
    ordered.sort_by_key(|(idx, layer)| (layer.z_order, *idx));

    let mut out = Vec::new();
    for (_, layer) in ordered {
        let Some(spec) = &layer.overlay else {
            continue;
        };
        if spec.width_tiles == 0 || spec.height_tiles == 0 || layer.opacity <= 0.0 {
            continue;
        }
        let tileset_id = layer.tileset.as_deref().or(map.tileset.as_deref());
        let sheet = match tileset_id {
            Some(id) => match tilesets.get(id) {
                Some(s) => Some(s),
                None => continue,
            },
            None => None,
        };

        let tile_px = u32::from(map.tile_size);
        let width = u32::from(spec.width_tiles) * tile_px;
        let height = u32::from(spec.height_tiles) * tile_px;
        let (low_lane, high_lane) = if spec.high_priority_over_obj {
            (
                OverlayPriorityLane::BehindLowBg,
                OverlayPriorityLane::AboveObjAndHighBg,
            )
        } else {
            (OverlayPriorityLane::LowBg, OverlayPriorityLane::HighBg)
        };

        if prefer_indexed
            && let Some(pal) = palette
            && let Some((low_idx, low_vis, high_idx, high_vis)) = try_rasterize_indexed_overlay(
                map,
                layer,
                spec,
                sheet,
                tile_anim_tick,
                pal.colors.len(),
            )
        {
            if low_vis {
                out.push(PpuOverlayPlane {
                    layer_name: layer.name.clone(),
                    width,
                    height,
                    pixels: low_idx,
                    format: PpuPlaneFormat::IndexedPalette8,
                    lane: low_lane,
                    blend: layer.blend,
                    opacity: layer.opacity.clamp(0.0, 1.0),
                    spec: spec.clone(),
                });
            }
            if high_vis {
                out.push(PpuOverlayPlane {
                    layer_name: layer.name.clone(),
                    width,
                    height,
                    pixels: high_idx,
                    format: PpuPlaneFormat::IndexedPalette8,
                    lane: high_lane,
                    blend: layer.blend,
                    opacity: layer.opacity.clamp(0.0, 1.0),
                    spec: spec.clone(),
                });
            }
            continue;
        }

        let (low_rgba, high_rgba) = rasterize_rgba_overlay(
            map,
            layer,
            spec,
            sheet,
            tile_anim_tick,
            cycled_palette.as_deref(),
        );
        if has_visible_pixels(&low_rgba) {
            out.push(PpuOverlayPlane {
                layer_name: layer.name.clone(),
                width,
                height,
                pixels: pack_rgba(&low_rgba),
                format: PpuPlaneFormat::Rgba8Srgb,
                lane: low_lane,
                blend: layer.blend,
                opacity: layer.opacity.clamp(0.0, 1.0),
                spec: spec.clone(),
            });
        }
        if has_visible_pixels(&high_rgba) {
            out.push(PpuOverlayPlane {
                layer_name: layer.name.clone(),
                width,
                height,
                pixels: pack_rgba(&high_rgba),
                format: PpuPlaneFormat::Rgba8Srgb,
                lane: high_lane,
                blend: layer.blend,
                opacity: layer.opacity.clamp(0.0, 1.0),
                spec: spec.clone(),
            });
        }
    }
    out
}

fn try_rasterize_indexed_overlay(
    map: &MapDef,
    layer: &MapLayer,
    spec: &LayerOverlaySpec,
    sheet: Option<&TileSheet>,
    tick: u64,
    palette_len: usize,
) -> Option<(Vec<u8>, bool, Vec<u8>, bool)> {
    if palette_len == 0 || matches!(sheet.map(|s| &s.data), Some(TileSheetData::Rgba(_))) {
        return None;
    }
    let grid_w = usize::from(spec.width_tiles);
    let tile_px = usize::from(map.tile_size);
    let canvas_w = grid_w * tile_px;
    let byte_len = canvas_w * usize::from(spec.height_tiles) * tile_px * 4;
    let mut low_buf = vec![0u8; byte_len];
    let mut high_buf = vec![0u8; byte_len];
    let mut low_vis = false;
    let mut high_vis = false;
    let pal_limit = palette_len.min(256);

    for ty in 0..spec.height_tiles {
        for tx in 0..spec.width_tiles {
            let cell_idx = usize::from(ty) * grid_w + usize::from(tx);
            let Some(cell) = layer.tiles.get(cell_idx) else {
                continue;
            };
            let tile_id = resolve_animated_tile(map, layer.tileset.as_deref(), cell.tile, tick);
            if tile_id == 0 {
                continue;
            }
            let (dst_buf, vis_flag) = if cell.high_priority {
                (&mut high_buf, &mut high_vis)
            } else {
                (&mut low_buf, &mut low_vis)
            };

            match sheet {
                Some(ts) => {
                    for ly in 0..map.tile_size {
                        for lx in 0..map.tile_size {
                            let pal_idx = match ts.sample_indexed_tile_pixel_with_bpp(
                                tile_id,
                                map.tile_size,
                                lx,
                                ly,
                                cell.flip_x,
                                cell.flip_y,
                                cell.palette,
                                pal_limit,
                                Some(layer.tileset_bpp.unwrap_or(4)),
                            ) {
                                IndexedPixelSample::Transparent => continue,
                                IndexedPixelSample::Index(idx) => idx,
                                IndexedPixelSample::NeedsFallback => return None,
                            };
                            let dst_x = usize::from(tx) * tile_px + usize::from(lx);
                            let dst_y = usize::from(ty) * tile_px + usize::from(ly);
                            let off = (dst_y * canvas_w + dst_x) * 4;
                            dst_buf[off] = pal_idx;
                            dst_buf[off + 3] = 255;
                            *vis_flag = true;
                        }
                    }
                }
                None => {
                    let tile_usize = usize::from(tile_id);
                    if tile_usize >= palette_len {
                        continue;
                    }
                    if tile_usize >= 256 {
                        return None;
                    }
                    let pal_idx = tile_usize as u8;
                    let base_x = usize::from(tx) * tile_px;
                    let base_y = usize::from(ty) * tile_px;
                    for ly in 0..tile_px {
                        let row = (base_y + ly) * canvas_w + base_x;
                        for lx in 0..tile_px {
                            let off = (row + lx) * 4;
                            dst_buf[off] = pal_idx;
                            dst_buf[off + 3] = 255;
                            *vis_flag = true;
                        }
                    }
                }
            }
        }
    }

    Some((low_buf, low_vis, high_buf, high_vis))
}

fn rasterize_rgba_overlay(
    map: &MapDef,
    layer: &MapLayer,
    spec: &LayerOverlaySpec,
    sheet: Option<&TileSheet>,
    tick: u64,
    cycled_palette: Option<&[Rgba8]>,
) -> (Vec<Rgba8>, Vec<Rgba8>) {
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    let grid_w = usize::from(spec.width_tiles);
    let tile_px = usize::from(map.tile_size);
    let canvas_w = grid_w * tile_px;
    let pixel_count = canvas_w * usize::from(spec.height_tiles) * tile_px;
    let mut low_buf = vec![transparent; pixel_count];
    let mut high_buf = vec![transparent; pixel_count];

    for ty in 0..spec.height_tiles {
        for tx in 0..spec.width_tiles {
            let cell_idx = usize::from(ty) * grid_w + usize::from(tx);
            let Some(cell) = layer.tiles.get(cell_idx) else {
                continue;
            };
            let tile_id = resolve_animated_tile(map, layer.tileset.as_deref(), cell.tile, tick);
            if tile_id == 0 {
                continue;
            }
            let target_buf = if cell.high_priority {
                &mut high_buf
            } else {
                &mut low_buf
            };

            match sheet {
                Some(ts) => {
                    for ly in 0..map.tile_size {
                        for lx in 0..map.tile_size {
                            let Some(src) = ts.sample_tile_pixel_with_bpp(
                                tile_id,
                                map.tile_size,
                                lx,
                                ly,
                                cell.flip_x,
                                cell.flip_y,
                                cell.palette,
                                cycled_palette,
                                Some(layer.tileset_bpp.unwrap_or(4)),
                            ) else {
                                continue;
                            };
                            let dst_x = usize::from(tx) * tile_px + usize::from(lx);
                            let dst_y = usize::from(ty) * tile_px + usize::from(ly);
                            target_buf[dst_y * canvas_w + dst_x] = src;
                        }
                    }
                }
                None => {
                    let Some(src) = cycled_palette
                        .and_then(|c| c.get(usize::from(tile_id)))
                        .copied()
                    else {
                        continue;
                    };
                    if src.a == 0 {
                        continue;
                    }
                    let base_x = usize::from(tx) * tile_px;
                    let base_y = usize::from(ty) * tile_px;
                    for ly in 0..tile_px {
                        let row = (base_y + ly) * canvas_w + base_x;
                        for lx in 0..tile_px {
                            target_buf[row + lx] = src;
                        }
                    }
                }
            }
        }
    }

    (low_buf, high_buf)
}

/// Composites one wrapping/scrolling overlay plane onto an `out_w x out_h` RGBA8 framebuffer
/// using exact SNES scroll + vertical scanline offset (`+1` for 2D PPU) and [`blend_pixel`].
pub fn composite_overlay_plane_rgba(
    dst_rgba: &mut [u8],
    out_w: u32,
    out_h: u32,
    plane: &PpuOverlayPlane,
    palette: Option<&[Rgba8]>,
    scroll_px: (i32, i32),
    scanline_offset_px: i32,
) {
    if out_w == 0 || out_h == 0 || plane.width == 0 || plane.height == 0 {
        return;
    }
    let expected = (out_w as usize)
        .saturating_mul(out_h as usize)
        .saturating_mul(4);
    if dst_rgba.len() < expected {
        return;
    }
    let ov_w = plane.width as i32;
    let ov_h = plane.height as i32;

    for y in 0..out_h {
        let sy = scroll_px.1 + scanline_offset_px + y as i32;
        let oy = if plane.spec.wrap {
            sy.rem_euclid(ov_h) as usize
        } else if (0..ov_h).contains(&sy) {
            sy as usize
        } else {
            continue;
        };
        for x in 0..out_w {
            let sx = scroll_px.0 + x as i32;
            let ox = if plane.spec.wrap {
                sx.rem_euclid(ov_w) as usize
            } else if (0..ov_w).contains(&sx) {
                sx as usize
            } else {
                continue;
            };
            let src_off = (oy * plane.width as usize + ox) * 4;
            let Some(src_px) = plane.pixels.get(src_off..src_off + 4) else {
                continue;
            };
            if src_px[3] == 0 {
                continue;
            }
            let src = match plane.format {
                PpuPlaneFormat::Rgba8Srgb => Rgba8 {
                    r: src_px[0],
                    g: src_px[1],
                    b: src_px[2],
                    a: src_px[3],
                },
                PpuPlaneFormat::IndexedPalette8 => {
                    let Some(color) = palette.and_then(|p| p.get(usize::from(src_px[0]))).copied()
                    else {
                        continue;
                    };
                    if color.a == 0 {
                        continue;
                    }
                    let a = ((u16::from(color.a) * u16::from(src_px[3]) + 127) / 255) as u8;
                    Rgba8 { a, ..color }
                }
            };
            let dst_off = ((y * out_w + x) * 4) as usize;
            let dst = Rgba8 {
                r: dst_rgba[dst_off],
                g: dst_rgba[dst_off + 1],
                b: dst_rgba[dst_off + 2],
                a: dst_rgba[dst_off + 3],
            };
            let blended = blend_pixel(dst, src, plane.blend, plane.opacity);
            dst_rgba[dst_off] = blended.r;
            dst_rgba[dst_off + 1] = blended.g;
            dst_rgba[dst_off + 2] = blended.b;
            dst_rgba[dst_off + 3] = blended.a;
        }
    }
}
