use std::collections::BTreeMap;

use pendulum_schema::{BlendMode, MapDef, MapLayer, PaletteDef, Rgba8};

use crate::ppu::{
    IndexedPixelSample, PpuPlaneBuffer, PpuPlaneFormat, TileSheet, TileSheetData, blend_pixel,
    eval_cycled_palette, has_visible_pixels, pack_rgba, rasterize_layer_into,
    rasterize_map_planes_with_clocks, resolve_animated_tile,
};

/// Rasterizes map background layers for the GPU, keeping indexed-palette layers as 8-bit LUT indices.
pub fn rasterize_map_planes_for_gpu(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> Vec<PpuPlaneBuffer> {
    rasterize_map_planes_for_gpu_with_clocks(map, palette, tick, tick, tilesets)
}

/// Rasterizes map background layers for the GPU using separate `palette_tick` and `tile_anim_tick` clocks.
pub fn rasterize_map_planes_for_gpu_with_clocks(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    palette_tick: u64,
    tile_anim_tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> Vec<PpuPlaneBuffer> {
    let tile_px = u32::from(map.tile_size);
    let width = u32::from(map.width) * tile_px;
    let height = u32::from(map.height) * tile_px;
    if width == 0 || height == 0 {
        return Vec::new();
    }

    let Some(pal) = palette else {
        return rasterize_map_planes_with_clocks(map, None, palette_tick, tile_anim_tick, tilesets);
    };
    let cycled_palette = eval_cycled_palette(pal, palette_tick);
    let pal_all_opaque = palette_non_zero_indices_always_opaque(pal);

    let mut ordered_layers: Vec<(usize, &MapLayer)> = map
        .layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| layer.overlay.is_none())
        .collect();
    ordered_layers.sort_by_key(|(idx, layer)| (layer.z_order, *idx));

    let mut low_lane = GpuLaneBuilder::new(width, height, false);
    let mut high_lane = GpuLaneBuilder::new(width, height, true);

    for (_, layer) in ordered_layers {
        let eff_alpha = layer.opacity.clamp(0.0, 1.0)
            * if layer.blend == BlendMode::AlphaHalf {
                0.5
            } else {
                1.0
            };
        if eff_alpha <= 0.0 {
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
        let is_parallax = (layer.parallax_x - 1.0).abs() > f32::EPSILON
            || (layer.parallax_y - 1.0).abs() > f32::EPSILON;
        let gpu_blend = match layer.blend {
            BlendMode::Additive | BlendMode::Additive5Bit => layer.blend,
            BlendMode::Subtractive => BlendMode::Subtractive,
            BlendMode::Normal | BlendMode::AlphaHalf => BlendMode::Normal,
        };

        let add_5bit =
            !is_parallax && layer.opacity >= 1.0 && layer.blend == BlendMode::Additive5Bit;
        if let Some((low_idx, low_has, high_idx, high_has)) = try_rasterize_indexed_layer(
            map,
            layer,
            sheet,
            tile_anim_tick,
            pal.colors.len(),
            eff_alpha,
        ) {
            let can_merge = !is_parallax
                && layer.blend == BlendMode::Normal
                && layer.opacity >= 1.0
                && pal_all_opaque;
            low_lane.push_indexed(
                low_idx,
                low_has,
                layer.parallax_x,
                layer.parallax_y,
                gpu_blend,
                can_merge,
            );
            if add_5bit && low_has {
                low_lane.resolve_addition(&cycled_palette);
            }
            high_lane.push_indexed(
                high_idx,
                high_has,
                layer.parallax_x,
                layer.parallax_y,
                gpu_blend,
                can_merge,
            );
            continue;
        }

        let transparent = Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        let gpu_color_math = gpu_blend != BlendMode::Normal;
        if !is_parallax && !gpu_color_math {
            let (low_buf, high_buf) = (low_lane.begin_rgba(), high_lane.begin_rgba());
            rasterize_layer_into(
                map,
                layer,
                tile_anim_tick,
                Some(&cycled_palette),
                tilesets,
                None,
                None,
                low_buf,
                high_buf,
            );
            continue;
        }

        low_lane.flush();
        high_lane.flush();
        let pixel_count = (width * height) as usize;
        let mut p_low = vec![transparent; pixel_count];
        let mut p_high = vec![transparent; pixel_count];
        let raster_blend = if gpu_color_math {
            BlendMode::Normal
        } else {
            layer.blend
        };
        rasterize_layer_into(
            map,
            layer,
            tile_anim_tick,
            Some(&cycled_palette),
            tilesets,
            Some(raster_blend),
            None,
            &mut p_low,
            &mut p_high,
        );
        if has_visible_pixels(&p_low) {
            low_lane.push_rgba_standalone(p_low, layer.parallax_x, layer.parallax_y, gpu_blend);
            if add_5bit {
                low_lane.resolve_addition(&cycled_palette);
            }
        }
        if has_visible_pixels(&p_high) {
            high_lane.push_rgba_standalone(p_high, layer.parallax_x, layer.parallax_y, gpu_blend);
        }
    }

    let mut planes = low_lane.finish(0.0, 10.0, 1.0);
    planes.extend(high_lane.finish(15.0, 5.0, 0.5));
    planes
}

enum PendingGpuPlane {
    None,
    Rgba(Vec<Rgba8>),
    Indexed(Vec<u8>),
}

struct GpuLaneBuilder {
    width: u32,
    height: u32,
    pixel_count: usize,
    high_priority: bool,
    pending: PendingGpuPlane,
    ready: Vec<(f32, f32, BlendMode, PpuPlaneFormat, Vec<u8>)>,
}

impl GpuLaneBuilder {
    fn new(width: u32, height: u32, high_priority: bool) -> Self {
        Self {
            width,
            height,
            pixel_count: (width as usize).saturating_mul(height as usize),
            high_priority,
            pending: PendingGpuPlane::None,
            ready: Vec::new(),
        }
    }

    fn flush(&mut self) {
        match std::mem::replace(&mut self.pending, PendingGpuPlane::None) {
            PendingGpuPlane::None => {}
            PendingGpuPlane::Rgba(buf) => {
                if has_visible_pixels(&buf) {
                    self.ready.push((
                        1.0,
                        1.0,
                        BlendMode::Normal,
                        PpuPlaneFormat::Rgba8Srgb,
                        pack_rgba(&buf),
                    ));
                }
            }
            PendingGpuPlane::Indexed(buf) => {
                if has_visible_indexed_pixels(&buf) {
                    self.ready.push((
                        1.0,
                        1.0,
                        BlendMode::Normal,
                        PpuPlaneFormat::IndexedPalette8,
                        buf,
                    ));
                }
            }
        }
    }

    fn begin_rgba(&mut self) -> &mut Vec<Rgba8> {
        if !matches!(self.pending, PendingGpuPlane::Rgba(_)) {
            self.flush();
            self.pending = PendingGpuPlane::Rgba(vec![
                Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                };
                self.pixel_count
            ]);
        }
        match &mut self.pending {
            PendingGpuPlane::Rgba(buf) => buf,
            _ => unreachable!(),
        }
    }

    fn push_rgba_standalone(
        &mut self,
        buf: Vec<Rgba8>,
        parallax_x: f32,
        parallax_y: f32,
        blend: BlendMode,
    ) {
        self.flush();
        self.ready.push((
            parallax_x,
            parallax_y,
            blend,
            PpuPlaneFormat::Rgba8Srgb,
            pack_rgba(&buf),
        ));
    }

    fn push_indexed(
        &mut self,
        buf: Vec<u8>,
        has_visible: bool,
        parallax_x: f32,
        parallax_y: f32,
        blend: BlendMode,
        can_merge: bool,
    ) {
        if !has_visible {
            return;
        }
        if can_merge {
            match &mut self.pending {
                PendingGpuPlane::Indexed(dst) => {
                    for (dst_px, src_px) in dst
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(buf.as_chunks::<4>().0.iter())
                    {
                        if src_px[3] > 0 {
                            *dst_px = *src_px;
                        }
                    }
                    return;
                }
                PendingGpuPlane::Rgba(_) => self.flush(),
                PendingGpuPlane::None => {}
            }
            self.pending = PendingGpuPlane::Indexed(buf);
        } else {
            self.flush();
            self.ready.push((
                parallax_x,
                parallax_y,
                blend,
                PpuPlaneFormat::IndexedPalette8,
                buf,
            ));
        }
    }

    /// Full-strength addition needs both opaque operands in palette space before
    /// the client linearizes the texture. A color-math plane always flushes
    /// pending normal layers, so this consumes the same planes as the GPU.
    /// Keep parallax, earlier GPU effects and all above-actor layers independent.
    fn resolve_addition(&mut self, palette: &[Rgba8]) {
        let Some((add, behind)) = self.ready.split_last() else {
            return;
        };
        debug_assert_eq!(add.2, BlendMode::Additive5Bit);
        debug_assert!(!self.high_priority && matches!(self.pending, PendingGpuPlane::None));
        if behind.is_empty()
            || behind.iter().any(|(x, y, blend, _, _)| {
                (*x - 1.0).abs() > f32::EPSILON
                    || (*y - 1.0).abs() > f32::EPSILON
                    || *blend != BlendMode::Normal
            })
        {
            return;
        }
        let mut composed = vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0
            };
            self.pixel_count
        ];
        for (_, _, mode, format, bytes) in self.ready.drain(..) {
            for (dst, &[r, g, b, a]) in composed.iter_mut().zip(bytes.as_chunks::<4>().0) {
                if a == 0 {
                    continue;
                }
                let src = match format {
                    PpuPlaneFormat::Rgba8Srgb => Rgba8 { r, g, b, a },
                    PpuPlaneFormat::IndexedPalette8 => {
                        // The red component selects the LUT entry. Layer opacity
                        // is already in the fourth component, as in the shader.
                        let color = palette[usize::from(r)];
                        let a = ((u16::from(color.a) * u16::from(a) + 127) / 255) as u8;
                        Rgba8 { a, ..color }
                    }
                };
                *dst = blend_pixel(*dst, src, mode, 1.0);
            }
        }
        self.pending = PendingGpuPlane::Rgba(composed);
    }

    fn finish(mut self, z_base: f32, z_span: f32, max_step: f32) -> Vec<PpuPlaneBuffer> {
        self.flush();
        if self.ready.is_empty() {
            return Vec::new();
        }
        let step = (z_span / (self.ready.len().max(1) as f32)).min(max_step);
        let width = self.width;
        let height = self.height;
        let high_priority = self.high_priority;
        self.ready
            .into_iter()
            .enumerate()
            .map(
                |(i, (parallax_x, parallax_y, blend, format, pixels))| PpuPlaneBuffer {
                    width,
                    height,
                    pixels,
                    format,
                    z: z_base + i as f32 * step,
                    parallax_x,
                    parallax_y,
                    high_priority,
                    blend,
                },
            )
            .collect()
    }
}

fn palette_non_zero_indices_always_opaque(pal: &PaletteDef) -> bool {
    if pal.colors.iter().skip(1).any(|c| c.a < 255) {
        return false;
    }
    if pal.keyframes.iter().any(|anim| {
        anim.interval_ticks > 0
            && anim.frames.iter().any(|frame| {
                frame
                    .iter()
                    .enumerate()
                    .any(|(offset, c)| usize::from(anim.start_index) + offset > 0 && c.a < 255)
            })
    }) {
        return false;
    }
    let index_zero_translucent = pal.colors.first().is_some_and(|c| c.a < 255);
    !(index_zero_translucent
        && pal.cycles.iter().any(|cycle| {
            cycle.interval_ticks > 0
                && cycle.start_index == 0
                && cycle.end_index > 0
                && usize::from(cycle.end_index) < pal.colors.len()
        }))
}

fn has_visible_indexed_pixels(buf: &[u8]) -> bool {
    buf.as_chunks::<4>().0.iter().any(|px| px[3] > 0)
}

fn try_rasterize_indexed_layer(
    map: &MapDef,
    layer: &MapLayer,
    sheet: Option<&TileSheet>,
    tick: u64,
    palette_len: usize,
    eff_alpha: f32,
) -> Option<(Vec<u8>, bool, Vec<u8>, bool)> {
    if palette_len == 0 || matches!(sheet.map(|s| &s.data), Some(TileSheetData::Rgba(_))) {
        return None;
    }
    let alpha_byte = (eff_alpha * 255.0).round().clamp(1.0, 255.0) as u8;
    let map_w = usize::from(map.width);
    let tile_px = usize::from(map.tile_size);
    let canvas_w = map_w * tile_px;
    let byte_len = canvas_w * usize::from(map.height) * tile_px * 4;
    let mut low_buf = vec![0u8; byte_len];
    let mut high_buf = vec![0u8; byte_len];
    let mut low_visible = false;
    let mut high_visible = false;
    let pal_limit = palette_len.min(256);

    for ty in 0..map.height {
        for tx in 0..map.width {
            let cell_idx = usize::from(ty) * map_w + usize::from(tx);
            let Some(cell) = layer.tiles.get(cell_idx) else {
                continue;
            };
            let tile_id = resolve_animated_tile(map, layer.tileset.as_deref(), cell.tile, tick);
            if tile_id == 0 {
                continue;
            }
            let (dst_buf, vis_flag) = if cell.high_priority {
                (&mut high_buf, &mut high_visible)
            } else {
                (&mut low_buf, &mut low_visible)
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
                            dst_buf[off + 3] = alpha_byte;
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
                            dst_buf[off + 3] = alpha_byte;
                            *vis_flag = true;
                        }
                    }
                }
            }
        }
    }

    Some((low_buf, low_visible, high_buf, high_visible))
}
