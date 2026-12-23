use std::collections::BTreeMap;

use pendulum_schema::{BlendMode, MapDef, MapLayer, PaletteDef, Rgba8, SpriteAnimDef, SpriteFrame};

/// Decoded pixel sheet data (SNES indexed tiles/sprites or direct RGBA mod art).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileSheetData {
    Indexed {
        indices: Vec<u8>,
        bpp: u8,
        fallback_palette: Vec<Rgba8>,
    },
    Rgba(Vec<Rgba8>),
}

/// Decoded tile or sprite sheet stored in indexed or RGBA pixel layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileSheet {
    pub width: u32,
    pub height: u32,
    pub data: TileSheetData,
}

impl TileSheet {
    /// Looks up the pixel color within a 1-based tile ID, supporting H/V flips and palette indexing.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_tile_pixel(
        &self,
        tile_id_1based: u16,
        tile_size: u16,
        local_x: u16,
        local_y: u16,
        flip_x: bool,
        flip_y: bool,
        sub_palette: u8,
        cycled_palette: Option<&[Rgba8]>,
    ) -> Option<Rgba8> {
        self.sample_tile_pixel_with_bpp(
            tile_id_1based,
            tile_size,
            local_x,
            local_y,
            flip_x,
            flip_y,
            sub_palette,
            cycled_palette,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_tile_pixel_with_bpp(
        &self,
        tile_id_1based: u16,
        tile_size: u16,
        local_x: u16,
        local_y: u16,
        flip_x: bool,
        flip_y: bool,
        sub_palette: u8,
        cycled_palette: Option<&[Rgba8]>,
        bpp_override: Option<u8>,
    ) -> Option<Rgba8> {
        if tile_id_1based == 0
            || tile_size == 0
            || self.width == 0
            || self.height == 0
            || local_x >= tile_size
            || local_y >= tile_size
        {
            return None;
        }
        let tile_px = u32::from(tile_size);
        let tiles_per_row = self.width / tile_px;
        if tiles_per_row == 0 {
            return None;
        }
        let tile_idx = u32::from(tile_id_1based - 1);
        let tile_col = tile_idx % tiles_per_row;
        let tile_row = tile_idx / tiles_per_row;

        let sx = if flip_x {
            tile_size - 1 - local_x
        } else {
            local_x
        };
        let sy = if flip_y {
            tile_size - 1 - local_y
        } else {
            local_y
        };

        let px_x = tile_col * tile_px + u32::from(sx);
        let px_y = tile_row * tile_px + u32::from(sy);
        if px_x >= self.width || px_y >= self.height {
            return None;
        }
        let offset = (px_y * self.width + px_x) as usize;

        match &self.data {
            TileSheetData::Indexed {
                indices,
                bpp,
                fallback_palette,
            } => {
                let color_idx = indices.get(offset).copied().unwrap_or(0);
                if color_idx == 0 {
                    return None;
                }
                let effective_bpp = bpp_override.unwrap_or(*bpp);
                let stride = if effective_bpp == 2 { 4usize } else { 16usize };
                let pal_idx = usize::from(sub_palette) * stride + usize::from(color_idx);
                cycled_palette
                    .and_then(|c| c.get(pal_idx))
                    .copied()
                    .or_else(|| fallback_palette.get(usize::from(color_idx)).copied())
                    .filter(|c| c.a > 0)
            }
            TileSheetData::Rgba(pixels) => pixels.get(offset).copied().filter(|c| c.a > 0),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_indexed_tile_pixel_with_bpp(
        &self,
        tile_id_1based: u16,
        tile_size: u16,
        local_x: u16,
        local_y: u16,
        flip_x: bool,
        flip_y: bool,
        sub_palette: u8,
        palette_len: usize,
        bpp_override: Option<u8>,
    ) -> IndexedPixelSample {
        if tile_id_1based == 0
            || tile_size == 0
            || self.width == 0
            || self.height == 0
            || local_x >= tile_size
            || local_y >= tile_size
        {
            return IndexedPixelSample::Transparent;
        }
        let tile_px = u32::from(tile_size);
        let tiles_per_row = self.width / tile_px;
        if tiles_per_row == 0 {
            return IndexedPixelSample::Transparent;
        }
        let tile_idx = u32::from(tile_id_1based - 1);
        let tile_col = tile_idx % tiles_per_row;
        let tile_row = tile_idx / tiles_per_row;
        let sx = if flip_x {
            tile_size - 1 - local_x
        } else {
            local_x
        };
        let sy = if flip_y {
            tile_size - 1 - local_y
        } else {
            local_y
        };
        let px_x = tile_col * tile_px + u32::from(sx);
        let px_y = tile_row * tile_px + u32::from(sy);
        if px_x >= self.width || px_y >= self.height {
            return IndexedPixelSample::Transparent;
        }
        let offset = (px_y * self.width + px_x) as usize;
        match &self.data {
            TileSheetData::Indexed { indices, bpp, .. } => {
                let color_idx = indices.get(offset).copied().unwrap_or(0);
                if color_idx == 0 {
                    return IndexedPixelSample::Transparent;
                }
                let effective_bpp = bpp_override.unwrap_or(*bpp);
                let stride = if effective_bpp == 2 { 4usize } else { 16usize };
                let pal_idx = usize::from(sub_palette) * stride + usize::from(color_idx);
                if pal_idx < palette_len.min(256) {
                    IndexedPixelSample::Index(pal_idx as u8)
                } else {
                    IndexedPixelSample::NeedsFallback
                }
            }
            TileSheetData::Rgba(_) => IndexedPixelSample::NeedsFallback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexedPixelSample {
    Transparent,
    Index(u8),
    NeedsFallback,
}

/// GPU upload pixel encoding for a rasterized [`PpuPlaneBuffer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PpuPlaneFormat {
    /// Direct sRGB RGBA8 texels.
    #[default]
    Rgba8Srgb,
    /// Linear RGBA8 where `R = palette_index (0..=255)` and `A = layer opacity`.
    IndexedPalette8,
}

/// One composited plane ready to upload as a sprite or GPU color-math mesh layer.
#[derive(Debug, Clone, PartialEq)]
pub struct PpuPlaneBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub format: PpuPlaneFormat,
    pub z: f32,
    pub parallax_x: f32,
    pub parallax_y: f32,
    pub high_priority: bool,
    pub blend: BlendMode,
}

// Keep cache invalidation and color sampling on the same frame, including
// the interval before the first copy. Take the remainder before narrowing
// the clock so a long tape plays identically on 32- and 64-bit hosts.
fn keyframe_at(anim: &pendulum_schema::PaletteKeyframeAnim, tick: u64) -> Option<usize> {
    let elapsed = tick.checked_sub(u64::from(anim.initial_delay_ticks))?;
    let frame = elapsed.checked_div(u64::from(anim.interval_ticks))?;
    Some(frame.checked_rem(anim.frames.len() as u64)? as usize)
}

/// Evaluates `palette.colors` with every valid `PaletteCycle` and `PaletteKeyframeAnim` for `tick`.
pub fn eval_cycled_palette(palette: &PaletteDef, tick: u64) -> Vec<Rgba8> {
    let mut colors = palette.colors.clone();
    for cycle in &palette.cycles {
        if cycle.interval_ticks == 0 {
            continue;
        }
        let start = usize::from(cycle.start_index);
        let end = usize::from(cycle.end_index);
        if start < end && end < colors.len() {
            let slice = &mut colors[start..=end];
            let step = ((tick / u64::from(cycle.interval_ticks)) as usize) % slice.len();
            if step > 0 {
                if cycle.reverse {
                    slice.rotate_left(step);
                } else {
                    slice.rotate_right(step);
                }
            }
        }
    }
    for anim in &palette.keyframes {
        let start = usize::from(anim.start_index);
        if start >= colors.len() {
            continue;
        }
        let Some(frame_idx) = keyframe_at(anim, tick) else {
            continue;
        };
        let frame = &anim.frames[frame_idx];
        let count = frame.len().min(colors.len() - start);
        colors[start..start + count].copy_from_slice(&frame[..count]);
    }
    colors
}

/// Stable hash signature of all active palette cycle and keyframe offsets at `tick` (`0` when static).
pub fn palette_cycle_signature(palette: Option<&PaletteDef>, tick: u64) -> u64 {
    let Some(palette) = palette else {
        return 0;
    };
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut active_count = 0usize;
    let mut mix = |val: u64| {
        for byte in val.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for (idx, cycle) in palette.cycles.iter().enumerate() {
        if cycle.interval_ticks == 0 {
            continue;
        }
        let start = usize::from(cycle.start_index);
        let end = usize::from(cycle.end_index);
        if start < end && end < palette.colors.len() {
            active_count += 1;
            let len = (end - start + 1) as u64;
            let step = (tick / u64::from(cycle.interval_ticks)) % len;
            mix(1);
            mix(idx as u64);
            mix(step);
        }
    }
    for (idx, anim) in palette.keyframes.iter().enumerate() {
        if anim.interval_ticks == 0
            || anim.frames.is_empty()
            || usize::from(anim.start_index) >= palette.colors.len()
        {
            continue;
        }
        active_count += 1;
        mix(2);
        mix(idx as u64);
        // Reserve zero for a static palette and give the initial delay a
        // different signature from the first frame even if their colors match.
        mix(keyframe_at(anim, tick).map_or(u64::MAX, |frame| frame as u64));
    }
    if active_count == 0 { 0 } else { hash.max(1) }
}

/// Resolves an animated 1-based tile ID for `layer_tileset` at simulation `tick`.
pub fn resolve_animated_tile(
    map: &MapDef,
    layer_tileset: Option<&str>,
    tile_id: u16,
    tick: u64,
) -> u16 {
    if tile_id == 0 || map.tile_animations.is_empty() {
        return tile_id;
    }
    let layer_ts = layer_tileset.or(map.tileset.as_deref());
    let Some(anim) = map.tile_animations.iter().find(|a| {
        a.tile_id == tile_id
            && a.tileset.as_deref().or(map.tileset.as_deref()) == layer_ts
            && !a.frames.is_empty()
    }) else {
        return tile_id;
    };
    let total_ticks: u64 = anim
        .frames
        .iter()
        .map(|f| u64::from(f.duration_ticks.max(1)))
        .sum();
    if total_ticks == 0 {
        return tile_id;
    }
    let mut elapsed = tick % total_ticks;
    for frame in &anim.frames {
        let dur = u64::from(frame.duration_ticks.max(1));
        if elapsed < dur {
            return frame.tile;
        }
        elapsed -= dur;
    }
    anim.frames.last().map_or(tile_id, |f| f.tile)
}

/// Stable hash signature of all active background tile animations at `tick` (`0` when none).
pub fn tile_animation_signature(map: &MapDef, tick: u64) -> u64 {
    if map.tile_animations.is_empty() {
        return 0;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut active_count = 0usize;
    for (anim_idx, anim) in map.tile_animations.iter().enumerate() {
        if anim.tile_id == 0 || anim.frames.is_empty() {
            continue;
        }
        let total_ticks: u64 = anim
            .frames
            .iter()
            .map(|f| u64::from(f.duration_ticks.max(1)))
            .sum();
        if total_ticks == 0 {
            continue;
        }
        active_count += 1;
        let mut elapsed = tick % total_ticks;
        let mut frame_idx = anim.frames.len() - 1;
        for (i, frame) in anim.frames.iter().enumerate() {
            let dur = u64::from(frame.duration_ticks.max(1));
            if elapsed < dur {
                frame_idx = i;
                break;
            }
            elapsed -= dur;
        }
        for byte in (anim_idx as u64).to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        for byte in (frame_idx as u64).to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    if active_count == 0 { 0 } else { hash.max(1) }
}

/// Quantize an 8-bit color channel (`0..=255`) to the nearest 5-bit level (`0..=31`).
pub const fn u8_to_rgb5(c8: u8) -> u16 {
    (c8 as u16 * 31 + 127) / 255
}

/// Clamped 5-bit per-channel addition mapped back to the nearest 8-bit display level.
const fn add_clamped_rgb5(dc: u8, sc: u8) -> u8 {
    let sum = u8_to_rgb5(dc) + u8_to_rgb5(sc);
    Rgba8::expand_channel_5bit(if sum > 31 { 31 } else { sum })
}

/// Exact 5-bit per-channel half-addition (`(d5 + s5) >> 1`) mapped back to 8-bit display level.
pub const fn half_add_rgb5(dc: u8, sc: u8) -> u8 {
    let avg = (u8_to_rgb5(dc) + u8_to_rgb5(sc)) >> 1;
    Rgba8::expand_channel_5bit(avg)
}

/// Composites one source pixel onto `dst` using SNES-semantic [`BlendMode`] math.
#[inline]
pub fn blend_pixel(dst: Rgba8, src: Rgba8, mode: BlendMode, opacity: f32) -> Rgba8 {
    if src.a == 0 || opacity <= 0.0 {
        return dst;
    }

    if src.a == 255 && opacity >= 1.0 {
        if dst.a == 0 {
            return match mode {
                BlendMode::Normal | BlendMode::Additive | BlendMode::Additive5Bit => src,
                BlendMode::Subtractive => Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                },
                BlendMode::AlphaHalf => Rgba8 { a: 128, ..src },
            };
        }
        return match mode {
            BlendMode::Normal => src,
            BlendMode::Additive => Rgba8 {
                r: dst.r.saturating_add(src.r),
                g: dst.g.saturating_add(src.g),
                b: dst.b.saturating_add(src.b),
                a: 255,
            },
            BlendMode::Subtractive => Rgba8 {
                r: dst.r.saturating_sub(src.r),
                g: dst.g.saturating_sub(src.g),
                b: dst.b.saturating_sub(src.b),
                a: 255,
            },
            BlendMode::Additive5Bit if dst.a == 255 => Rgba8 {
                r: add_clamped_rgb5(dst.r, src.r),
                g: add_clamped_rgb5(dst.g, src.g),
                b: add_clamped_rgb5(dst.b, src.b),
                a: 255,
            },
            BlendMode::AlphaHalf if dst.a == 255 => Rgba8 {
                r: half_add_rgb5(dst.r, src.r),
                g: half_add_rgb5(dst.g, src.g),
                b: half_add_rgb5(dst.b, src.b),
                a: 255,
            },
            _ => blend_pixel_translucent(dst, src, mode, 1.0),
        };
    }

    blend_pixel_translucent(dst, src, mode, opacity)
}

fn blend_pixel_translucent(dst: Rgba8, src: Rgba8, mode: BlendMode, opacity: f32) -> Rgba8 {
    let alpha = ((f32::from(src.a) / 255.0) * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return dst;
    }

    if dst.a == 0 {
        return match mode {
            BlendMode::Normal | BlendMode::Additive | BlendMode::Additive5Bit => Rgba8 {
                r: src.r,
                g: src.g,
                b: src.b,
                a: (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
            },
            BlendMode::Subtractive => Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
            },
            BlendMode::AlphaHalf => Rgba8 {
                r: src.r,
                g: src.g,
                b: src.b,
                a: (alpha * 0.5 * 255.0).round().clamp(0.0, 255.0) as u8,
            },
        };
    }

    let exact_opaque_5bit = matches!(mode, BlendMode::Additive5Bit | BlendMode::AlphaHalf)
        && dst.a == 255
        && src.a == 255
        && opacity >= 1.0;

    let blend_channel = |dc: u8, sc: u8| -> u8 {
        match mode {
            BlendMode::Normal => (f32::from(dc) * (1.0 - alpha) + f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::Additive => (f32::from(dc) + f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::Additive5Bit if exact_opaque_5bit => add_clamped_rgb5(dc, sc),
            BlendMode::Additive5Bit => (f32::from(dc) + f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::Subtractive => (f32::from(dc) - f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::AlphaHalf if exact_opaque_5bit => half_add_rgb5(dc, sc),
            BlendMode::AlphaHalf => {
                let half_alpha = alpha * 0.5;
                (f32::from(dc) * (1.0 - half_alpha) + f32::from(sc) * half_alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8
            }
        }
    };

    let dst_a = f32::from(dst.a) / 255.0;
    let out_a = match mode {
        BlendMode::Normal => alpha + dst_a * (1.0 - alpha),
        BlendMode::Additive | BlendMode::Additive5Bit | BlendMode::Subtractive => dst_a.max(alpha),
        BlendMode::AlphaHalf => dst_a.max(alpha * 0.5),
    };

    Rgba8 {
        r: blend_channel(dst.r, src.r),
        g: blend_channel(dst.g, src.g),
        b: blend_channel(dst.b, src.b),
        a: (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    }
}

/// Rasterizes map background layers into priority-split, color-math-composited RGBA planes for a shared `tick`.
pub fn rasterize_map_planes(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> Vec<PpuPlaneBuffer> {
    rasterize_map_planes_with_clocks(map, palette, tick, tick, tilesets)
}

/// Rasterizes map background layers using separate `palette_tick` and `tile_anim_tick` clocks.
pub fn rasterize_map_planes_with_clocks(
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

    let pixel_count = (width * height) as usize;
    let cycled_palette = palette.map(|p| eval_cycled_palette(p, palette_tick));
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    let mut ordered_layers: Vec<(usize, &MapLayer)> = map
        .layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| layer.overlay.is_none())
        .collect();
    ordered_layers.sort_by_key(|(idx, layer)| (layer.z_order, *idx));

    let mut pending_base_low: Option<Vec<Rgba8>> = None;
    let mut pending_base_high: Option<Vec<Rgba8>> = None;
    let mut low_planes: Vec<(f32, f32, BlendMode, Vec<Rgba8>)> = Vec::new();
    let mut high_planes: Vec<(f32, f32, BlendMode, Vec<Rgba8>)> = Vec::new();

    for (_orig_idx, layer) in ordered_layers {
        let is_parallax = (layer.parallax_x - 1.0).abs() > f32::EPSILON
            || (layer.parallax_y - 1.0).abs() > f32::EPSILON;
        let gpu_color_math = matches!(
            layer.blend,
            BlendMode::Additive | BlendMode::Additive5Bit | BlendMode::Subtractive
        );

        if is_parallax {
            if let Some(low) = pending_base_low.take()
                && has_visible_pixels(&low)
            {
                low_planes.push((1.0, 1.0, BlendMode::Normal, low));
            }
            if let Some(high) = pending_base_high.take()
                && has_visible_pixels(&high)
            {
                high_planes.push((1.0, 1.0, BlendMode::Normal, high));
            }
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
                cycled_palette.as_deref(),
                tilesets,
                Some(raster_blend),
                None,
                &mut p_low,
                &mut p_high,
            );
            let emitted_blend = if gpu_color_math {
                layer.blend
            } else {
                BlendMode::Normal
            };
            if has_visible_pixels(&p_low) {
                low_planes.push((layer.parallax_x, layer.parallax_y, emitted_blend, p_low));
            }
            if has_visible_pixels(&p_high) {
                high_planes.push((layer.parallax_x, layer.parallax_y, emitted_blend, p_high));
            }
            continue;
        }

        if !gpu_color_math {
            let low = pending_base_low.get_or_insert_with(|| vec![transparent; pixel_count]);
            let high = pending_base_high.get_or_insert_with(|| vec![transparent; pixel_count]);
            rasterize_layer_into(
                map,
                layer,
                tile_anim_tick,
                cycled_palette.as_deref(),
                tilesets,
                None,
                None,
                low,
                high,
            );
            continue;
        }

        // Low-priority non-parallax additive/subtractive layer: software-composite when an opaque
        // base plane directly precedes it and no earlier parallax plane sits behind it; otherwise emit
        // a dedicated GPU color-math plane so it blends with the rendered destination.
        let can_soft_blend_low = low_planes.is_empty()
            && pending_base_low
                .as_ref()
                .is_some_and(|b| has_visible_pixels(b));
        if can_soft_blend_low {
            if let Some(low) = pending_base_low.as_mut() {
                let mut scratch_high = Vec::new();
                rasterize_layer_into(
                    map,
                    layer,
                    tile_anim_tick,
                    cycled_palette.as_deref(),
                    tilesets,
                    Some(layer.blend),
                    Some(false),
                    low,
                    &mut scratch_high,
                );
            }
        } else {
            if let Some(low) = pending_base_low.take()
                && has_visible_pixels(&low)
            {
                low_planes.push((1.0, 1.0, BlendMode::Normal, low));
            }
            let mut gpu_low = vec![transparent; pixel_count];
            let mut scratch_high = Vec::new();
            rasterize_layer_into(
                map,
                layer,
                tile_anim_tick,
                cycled_palette.as_deref(),
                tilesets,
                Some(BlendMode::Normal),
                Some(false),
                &mut gpu_low,
                &mut scratch_high,
            );
            if has_visible_pixels(&gpu_low) {
                low_planes.push((1.0, 1.0, layer.blend, gpu_low));
            }
        }

        // High-priority additive/subtractive overhangs sit above actors, so preserve GPU blend.
        let mut scratch_low = Vec::new();
        let mut gpu_high = vec![transparent; pixel_count];
        rasterize_layer_into(
            map,
            layer,
            tile_anim_tick,
            cycled_palette.as_deref(),
            tilesets,
            Some(BlendMode::Normal),
            Some(true),
            &mut scratch_low,
            &mut gpu_high,
        );
        if has_visible_pixels(&gpu_high) {
            if let Some(high) = pending_base_high.take()
                && has_visible_pixels(&high)
            {
                high_planes.push((1.0, 1.0, BlendMode::Normal, high));
            }
            high_planes.push((1.0, 1.0, layer.blend, gpu_high));
        }
    }

    if let Some(low) = pending_base_low.take()
        && has_visible_pixels(&low)
    {
        low_planes.push((1.0, 1.0, BlendMode::Normal, low));
    }
    if let Some(high) = pending_base_high.take()
        && has_visible_pixels(&high)
    {
        high_planes.push((1.0, 1.0, BlendMode::Normal, high));
    }

    let low_step = (10.0 / (low_planes.len().max(1) as f32)).min(1.0);
    let high_step = (5.0 / (high_planes.len().max(1) as f32)).min(0.5);

    let mut planes = Vec::with_capacity(low_planes.len() + high_planes.len());
    for (i, (parallax_x, parallax_y, blend, buf)) in low_planes.into_iter().enumerate() {
        planes.push(PpuPlaneBuffer {
            width,
            height,
            pixels: pack_rgba(&buf),
            format: PpuPlaneFormat::Rgba8Srgb,
            z: i as f32 * low_step,
            parallax_x,
            parallax_y,
            high_priority: false,
            blend,
        });
    }
    for (i, (parallax_x, parallax_y, blend, buf)) in high_planes.into_iter().enumerate() {
        planes.push(PpuPlaneBuffer {
            width,
            height,
            pixels: pack_rgba(&buf),
            format: PpuPlaneFormat::Rgba8Srgb,
            z: 15.0 + i as f32 * high_step,
            parallax_x,
            parallax_y,
            high_priority: true,
            blend,
        });
    }
    planes
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_layer_into(
    map: &MapDef,
    layer: &MapLayer,
    tick: u64,
    cycled_palette: Option<&[Rgba8]>,
    tilesets: &BTreeMap<String, TileSheet>,
    blend_override: Option<BlendMode>,
    priority_filter: Option<bool>,
    low_buf: &mut [Rgba8],
    high_buf: &mut [Rgba8],
) {
    let tileset_id = layer.tileset.as_deref().or(map.tileset.as_deref());
    let sheet = match tileset_id {
        Some(id) => match tilesets.get(id) {
            Some(s) => Some(s),
            None => return,
        },
        None => None,
    };

    let blend = blend_override.unwrap_or(layer.blend);
    let map_w = usize::from(map.width);
    let tile_px = usize::from(map.tile_size);
    let canvas_w = map_w * tile_px;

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
            if let Some(want_high) = priority_filter
                && cell.high_priority != want_high
            {
                continue;
            }
            let target_buf: &mut [Rgba8] = if cell.high_priority {
                high_buf
            } else {
                low_buf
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
                            let dst_idx = dst_y * canvas_w + dst_x;
                            target_buf[dst_idx] =
                                blend_pixel(target_buf[dst_idx], src, blend, layer.opacity);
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
                            let dst_idx = row + lx;
                            target_buf[dst_idx] =
                                blend_pixel(target_buf[dst_idx], src, blend, layer.opacity);
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn has_visible_pixels(buf: &[Rgba8]) -> bool {
    buf.iter().any(|c| c.a > 0)
}

pub(crate) fn pack_rgba(buf: &[Rgba8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for c in buf {
        out.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }
    out
}

/// Resolves the active [`SpriteFrame`] for `clip_name` (or `idle_down` fallback) at `tick`.
pub fn resolve_sprite_frame(
    anim: &SpriteAnimDef,
    clip_name: &str,
    tick: u64,
) -> Option<SpriteFrame> {
    let clip = anim
        .clips
        .get(clip_name)
        .or_else(|| anim.clips.get("idle_down"))
        .or_else(|| anim.clips.values().next())?;
    if clip.frames.is_empty() {
        return None;
    }

    let total_ticks: u64 = clip
        .frames
        .iter()
        .map(|f| u64::from(f.duration_ticks.max(1)))
        .sum();
    if total_ticks == 0 {
        return clip.frames.first().copied();
    }

    if !clip.looping && tick >= total_ticks {
        return clip.frames.last().copied();
    }

    let mut elapsed = if clip.looping {
        tick % total_ticks
    } else {
        tick
    };
    for frame in &clip.frames {
        let dur = u64::from(frame.duration_ticks.max(1));
        if elapsed < dur {
            return Some(*frame);
        }
        elapsed -= dur;
    }
    clip.frames.last().copied()
}

/// Converts an indexed or RGBA sprite sheet to RGBA8 using the referenced [`PaletteDef`] or sheet fallback.
pub fn rasterize_sprite_sheet_rgba(
    sheet: &TileSheet,
    palette: Option<&PaletteDef>,
    tick: u64,
) -> Vec<u8> {
    match &sheet.data {
        TileSheetData::Indexed {
            indices,
            fallback_palette,
            ..
        } => {
            let cycled = palette.map(|p| eval_cycled_palette(p, tick));
            let mut out = Vec::with_capacity(indices.len() * 4);
            for &idx in indices {
                if idx == 0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let color = cycled
                    .as_deref()
                    .and_then(|c| c.get(usize::from(idx)))
                    .copied()
                    .or_else(|| fallback_palette.get(usize::from(idx)).copied())
                    .unwrap_or(Rgba8 {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 0,
                    });
                out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
            }
            out
        }
        TileSheetData::Rgba(pixels) => pack_rgba(pixels),
    }
}

/// Renders an authentic SNES-style concentric time-portal distortion RGBA8 overlay buffer.
pub fn render_portal_distortion_rgba(width: u32, height: u32, progress: f32, tick: u64) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let p = progress.clamp(0.0, 1.0);
    let t = tick as f32;
    let w = width as f32;
    let h = height as f32;
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    let scale = half_w.max(half_h);
    let max_radius = 0.15 + p * 1.45;
    let core_glow = (p * std::f32::consts::PI).sin().max(0.25 * p);

    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let ny = (y as f32 + 0.5 - half_h) / scale;
        for x in 0..width {
            let nx = (x as f32 + 0.5 - half_w) / scale;
            let r = (nx * nx + ny * ny).sqrt();
            if r > max_radius {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let theta = ny.atan2(nx);
            let wave = (r * 16.0 - t * 0.25 + theta * 2.0).sin() * 0.5 + 0.5;
            let ripple = (r * 24.0 - t * 0.35 - theta * 3.0).cos() * 0.5 + 0.5;
            let falloff = (1.0 - (r / max_radius).clamp(0.0, 1.0)).powf(0.65);

            let red = (70.0 * ripple * p + 40.0 * wave * core_glow)
                .round()
                .clamp(0.0, 255.0) as u8;
            let green = (110.0 * wave + 120.0 * ripple * core_glow)
                .round()
                .clamp(0.0, 255.0) as u8;
            let blue = (165.0 + 90.0 * wave).round().clamp(0.0, 255.0) as u8;
            let alpha = (falloff * (0.35 + 0.55 * core_glow) * (0.45 + 0.55 * wave) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_schema::{MapKind, PaletteCycle, SpriteClip, TileCell};

    use crate::vfs::ContentStack;

    use super::*;

    fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba8 {
        Rgba8 { r, g, b, a }
    }

    #[test]
    fn palette_cycling_rotates_forward_reverse_and_tracks_signature() {
        let pal = PaletteDef {
            id: "cycle_test".to_string(),
            colors: vec![
                rgba(0, 0, 0, 0),
                rgba(10, 0, 0, 255),
                rgba(20, 0, 0, 255),
                rgba(30, 0, 0, 255),
                rgba(40, 0, 0, 255),
            ],
            cycles: vec![
                PaletteCycle {
                    start_index: 1,
                    end_index: 3,
                    interval_ticks: 5,
                    reverse: false,
                },
                PaletteCycle {
                    start_index: 3,
                    end_index: 4,
                    interval_ticks: 0, // Disabled/invalid interval is ignored
                    reverse: true,
                },
            ],
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let at0 = eval_cycled_palette(&pal, 0);
        assert_eq!(at0[1].r, 10);
        assert_eq!(at0[2].r, 20);
        assert_eq!(at0[3].r, 30);

        // rotate_right(1) shifts indices 1..=3 forward: [30, 10, 20]
        let at5 = eval_cycled_palette(&pal, 5);
        assert_eq!(at5[1].r, 30);
        assert_eq!(at5[2].r, 10);
        assert_eq!(at5[3].r, 20);
        assert_ne!(
            palette_cycle_signature(Some(&pal), 0),
            palette_cycle_signature(Some(&pal), 5)
        );
        assert_eq!(
            palette_cycle_signature(Some(&pal), 5),
            palette_cycle_signature(Some(&pal), 9)
        );

        let reverse_pal = PaletteDef {
            id: "rev".to_string(),
            colors: pal.colors.clone(),
            cycles: vec![PaletteCycle {
                start_index: 1,
                end_index: 3,
                interval_ticks: 5,
                reverse: true,
            }],
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        let rev5 = eval_cycled_palette(&reverse_pal, 5);
        assert_eq!(rev5[1].r, 20);
        assert_eq!(rev5[2].r, 30);
        assert_eq!(rev5[3].r, 10);

        let no_cycles = PaletteDef {
            id: "static".to_string(),
            colors: pal.colors.clone(),
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        assert_eq!(palette_cycle_signature(Some(&no_cycles), 42), 0);
        assert_eq!(palette_cycle_signature(None, 42), 0);

        // Keyframe palette animation replaces color ranges and advances signature per interval.
        let kf_pal = PaletteDef {
            id: "kf".to_string(),
            colors: pal.colors,
            cycles: Vec::new(),
            keyframes: vec![pendulum_schema::PaletteKeyframeAnim {
                start_index: 2,
                interval_ticks: 8,
                initial_delay_ticks: 0,
                frames: vec![
                    vec![rgba(100, 10, 10, 255), rgba(110, 20, 20, 255)],
                    vec![rgba(200, 30, 30, 255), rgba(210, 40, 40, 255)],
                ],
            }],
            reset_on_map_enter: false,
        };
        let kf0 = eval_cycled_palette(&kf_pal, 0);
        let kf8 = eval_cycled_palette(&kf_pal, 8);
        let kf16 = eval_cycled_palette(&kf_pal, 16);
        assert_eq!(kf0[2], rgba(100, 10, 10, 255));
        assert_eq!(kf0[3], rgba(110, 20, 20, 255));
        assert_eq!(kf8[2], rgba(200, 30, 30, 255));
        assert_eq!(kf8[3], rgba(210, 40, 40, 255));
        assert_eq!(kf16[2], kf0[2]);
        assert_ne!(
            palette_cycle_signature(Some(&kf_pal), 0),
            palette_cycle_signature(Some(&kf_pal), 8)
        );
        assert_eq!(
            palette_cycle_signature(Some(&kf_pal), 0),
            palette_cycle_signature(Some(&kf_pal), 16)
        );
    }

    #[test]
    fn keyframe_initial_delay_holds_base_palette_then_advances_on_schedule() {
        let base = rgba(12, 24, 36, 255);
        let f0 = rgba(40, 80, 120, 255);
        let f1 = rgba(80, 120, 160, 255);
        let f2 = rgba(120, 160, 200, 255);
        let f3 = rgba(160, 200, 240, 255);

        let mut pal = PaletteDef {
            id: "delayed_kf".to_string(),
            colors: vec![rgba(0, 0, 0, 0), base],
            cycles: Vec::new(),
            keyframes: vec![pendulum_schema::PaletteKeyframeAnim {
                start_index: 1,
                interval_ticks: 10,
                initial_delay_ticks: 10,
                frames: vec![vec![f0], vec![f1], vec![f2], vec![f3]],
            }],
            reset_on_map_enter: true,
        };

        // Pre-delay ticks keep the base palette intact while exposing a non-zero pre-delay signature.
        assert_eq!(eval_cycled_palette(&pal, 0)[1], base);
        assert_eq!(eval_cycled_palette(&pal, 9)[1], base);
        assert_ne!(palette_cycle_signature(Some(&pal), 0), 0);
        assert_eq!(
            palette_cycle_signature(Some(&pal), 0),
            palette_cycle_signature(Some(&pal), 9)
        );

        // Crossing `initial_delay_ticks` (9 -> 10) activates frame 0 and invalidates the signature.
        assert_eq!(eval_cycled_palette(&pal, 10)[1], f0);
        assert_eq!(eval_cycled_palette(&pal, 19)[1], f0);
        assert_eq!(eval_cycled_palette(&pal, 20)[1], f1);
        assert_eq!(eval_cycled_palette(&pal, 30)[1], f2);
        assert_eq!(eval_cycled_palette(&pal, 40)[1], f3);
        assert_eq!(eval_cycled_palette(&pal, 56)[1], f0);
        assert_eq!(eval_cycled_palette(&pal, 98)[1], f0);
        assert_eq!(eval_cycled_palette(&pal, 123)[1], f3);
        assert_eq!(eval_cycled_palette(&pal, 165)[1], f3);

        assert_ne!(
            palette_cycle_signature(Some(&pal), 9),
            palette_cycle_signature(Some(&pal), 10)
        );
        assert_eq!(
            palette_cycle_signature(Some(&pal), 10),
            palette_cycle_signature(Some(&pal), 19)
        );
        assert_ne!(
            palette_cycle_signature(Some(&pal), 19),
            palette_cycle_signature(Some(&pal), 20)
        );
        assert_eq!(
            palette_cycle_signature(Some(&pal), 56),
            palette_cycle_signature(Some(&pal), 98)
        );
        assert_eq!(
            palette_cycle_signature(Some(&pal), 123),
            palette_cycle_signature(Some(&pal), 165)
        );

        // Mutation check: removing `initial_delay_ticks` shifts ticks 9, 56, and 123 to different frames.
        pal.keyframes[0].initial_delay_ticks = 0;
        assert_eq!(eval_cycled_palette(&pal, 9)[1], f0);
        assert_eq!(eval_cycled_palette(&pal, 56)[1], f1);
        assert_eq!(eval_cycled_palette(&pal, 123)[1], f0);
    }

    #[test]
    fn color_math_blending_matches_normal_additive_subtractive_and_alpha_half() {
        let dst = rgba(100, 120, 140, 255);
        let src = rgba(80, 200, 100, 255);

        let norm = blend_pixel(dst, src, BlendMode::Normal, 0.5);
        assert_eq!(norm, rgba(90, 160, 120, 255));

        let add = blend_pixel(dst, src, BlendMode::Additive, 1.0);
        assert_eq!(add, rgba(180, 255, 240, 255));

        let sub = blend_pixel(dst, src, BlendMode::Subtractive, 1.0);
        assert_eq!(sub, rgba(20, 0, 40, 255));

        let half = blend_pixel(dst, src, BlendMode::AlphaHalf, 1.0);
        // Exact 5-bit SNES color math: RGB5(12, 15, 17) + RGB5(10, 24, 12) >> 1 = RGB5(11, 19, 14)
        // -> (90, 156, 115).
        assert_eq!(half, rgba(90, 156, 115, 255));
    }

    #[test]
    fn rasterizes_textured_4bpp_and_2bpp_layers_with_flips_and_priority_split() {
        // Build two 8x8 tile sheets side by side (16x8 = 2 tiles wide).
        // 4bpp sheet: tile 1 (left 8x8) has index 2 at top-left (0,0), tile 2 (right 8x8) is empty.
        let mut l12_indices = vec![0u8; 16 * 8];
        l12_indices[0] = 2;
        l12_indices[8] = 3; // top-left of 2nd tile (tile_id_1based = 2)
        let l12_sheet = TileSheet {
            width: 16,
            height: 8,
            data: TileSheetData::Indexed {
                indices: l12_indices,
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        };

        // 2bpp sheet: tile 1 has index 1 across whole 8x8.
        let l3_indices = vec![1u8; 8 * 8];
        let l3_sheet = TileSheet {
            width: 8,
            height: 8,
            data: TileSheetData::Indexed {
                indices: l3_indices,
                bpp: 2,
                fallback_palette: Vec::new(),
            },
        };

        let mut tilesets = BTreeMap::new();
        tilesets.insert("ts_4bpp".to_string(), l12_sheet);
        tilesets.insert("ts_2bpp".to_string(), l3_sheet);

        // Palette: 32 colors.
        // Sub-palette 1 for 4bpp => offset 16. color 2 = red (200,10,10). color 3 = green (10,200,10).
        // Sub-palette 1 for 2bpp => offset 4. color 1 = (40,40,80).
        let mut colors = vec![rgba(0, 0, 0, 0); 32];
        colors[4 + 1] = rgba(40, 40, 80, 255);
        colors[16 + 2] = rgba(200, 10, 10, 255);
        colors[16 + 3] = rgba(10, 200, 10, 255);
        let pal = PaletteDef {
            id: "test_pal".to_string(),
            colors,
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let map = MapDef {
            id: "ppu_test".to_string(),
            name: "PPU Test".to_string(),
            width: 2,
            height: 1,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("ts_4bpp".to_string()),
            palette: Some("test_pal".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        // Tile 1 flipped X+Y moves (0,0) -> (7,7), low priority.
                        TileCell {
                            tile: 1,
                            palette: 1,
                            flip_x: true,
                            flip_y: true,
                            high_priority: false,
                        },
                        // Tile 2 high priority stays at (0,0) of tile col 1 -> pixel x=8, y=0.
                        TileCell {
                            tile: 2,
                            palette: 1,
                            flip_x: false,
                            flip_y: false,
                            high_priority: true,
                        },
                    ],
                },
                MapLayer {
                    name: "bg3_fog".to_string(),
                    z_order: 10,
                    tileset: Some("ts_2bpp".to_string()),
                    tileset_bpp: Some(2),
                    blend: BlendMode::Additive,
                    opacity: 1.0,
                    parallax_x: 0.5,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 1,
                            palette: 1,
                            flip_x: false,
                            flip_y: false,
                            high_priority: false,
                        },
                        TileCell::default(),
                    ],
                },
            ],
            collision: vec![false; 2],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let planes = rasterize_map_planes(&map, Some(&pal), 0, &tilesets);
        assert_eq!(planes.len(), 3);

        // Plane 0: base low priority (z = 0.0) has red pixel at (x=7, y=7).
        let base_low = &planes[0];
        assert!(!base_low.high_priority);
        assert_eq!(base_low.z, 0.0);
        let red_offset = ((7 * 16 + 7) * 4) as usize;
        assert_eq!(
            &base_low.pixels[red_offset..red_offset + 4],
            &[200, 10, 10, 255]
        );

        // Plane 1: parallax low priority from bg3_fog preserves BlendMode::Additive and source RGB.
        let p_fog = &planes[1];
        assert_eq!(p_fog.parallax_x, 0.5);
        assert_eq!(p_fog.blend, BlendMode::Additive);
        assert!(!p_fog.high_priority);
        assert_eq!(&p_fog.pixels[0..4], &[40, 40, 80, 255]);

        // Plane 2: base high priority (z = 15.0) has green pixel at (x=8, y=0).
        let base_high = &planes[2];
        assert!(base_high.high_priority);
        assert_eq!(base_high.z, 15.0);
        let green_offset = (8 * 4) as usize;
        assert_eq!(
            &base_high.pixels[green_offset..green_offset + 4],
            &[10, 200, 10, 255]
        );

        // Missing tileset never falls back to raw palette fill.
        let empty_planes = rasterize_map_planes(&map, Some(&pal), 0, &BTreeMap::new());
        assert!(empty_planes.is_empty());
    }

    #[test]
    fn rasterizes_sandbox_clockwork_square_with_high_priority_overhang_and_cycling_glow() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let map = &db.maps["clockwork_square"];
        let pal = map.palette.as_deref().and_then(|id| db.palettes.get(id));

        let planes0 = rasterize_map_planes(map, pal, 0, &BTreeMap::new());
        let planes18 = rasterize_map_planes(map, pal, 18, &BTreeMap::new());

        // clockwork_square has both low-priority base (z=0.0) and high-priority arches (z=15.0).
        assert_eq!(planes0.len(), 2);
        assert!(!planes0[0].high_priority);
        assert!(planes0[1].high_priority);

        // sandbox_courtyard cycles indices 5..=6 every 18 ticks, updating monument/fountain pixels.
        assert_ne!(planes0[0].pixels, planes18[0].pixels);
    }

    #[test]
    fn sprite_frame_resolution_handles_looping_and_clamped_clips() {
        let f1 = SpriteFrame {
            x: 0,
            y: 0,
            width: 16,
            height: 24,
            offset_x: 0,
            offset_y: 0,
            flip_x: false,
            flip_y: false,
            duration_ticks: 4,
        };
        let f2 = SpriteFrame {
            x: 16,
            y: 0,
            width: 16,
            height: 24,
            offset_x: 0,
            offset_y: 0,
            flip_x: true,
            flip_y: false,
            duration_ticks: 6,
        };

        let mut clips = BTreeMap::new();
        clips.insert(
            "idle_down".to_string(),
            SpriteClip {
                looping: true,
                frames: vec![f1, f2],
            },
        );
        clips.insert(
            "action".to_string(),
            SpriteClip {
                looping: false,
                frames: vec![f1, f2],
            },
        );

        let anim = SpriteAnimDef {
            id: "pc_0".to_string(),
            sheet: "sprites/pc_0.png".to_string(),
            palette: Some("spr_000".to_string()),
            hitbox: None,
            clips,
        };

        assert_eq!(resolve_sprite_frame(&anim, "idle_down", 0), Some(f1));
        assert_eq!(resolve_sprite_frame(&anim, "idle_down", 4), Some(f2));
        // Loops cleanly at tick 10 back to frame 0.
        assert_eq!(resolve_sprite_frame(&anim, "idle_down", 10), Some(f1));
        // Unknown clip falls back to idle_down.
        assert_eq!(resolve_sprite_frame(&anim, "missing_clip", 5), Some(f2));
        // Non-looping clip clamps to final frame once duration completes.
        assert_eq!(resolve_sprite_frame(&anim, "action", 500), Some(f2));
    }

    #[test]
    fn portal_distortion_buffer_evolves_deterministically_with_progress() {
        let early = render_portal_distortion_rgba(32, 32, 0.1, 1);
        let mid_a = render_portal_distortion_rgba(32, 32, 0.5, 10);
        let mid_b = render_portal_distortion_rgba(32, 32, 0.5, 10);
        assert_eq!(early.len(), 32 * 32 * 4);
        assert_eq!(mid_a, mid_b);
        assert_ne!(early, mid_a);
        // Corner pixel should still be transparent early in expansion (r > 0.15 + 0.1*1.45 = 0.295).
        assert_eq!(early[3], 0);
        // Center pixel has non-zero alpha at midpoint.
        let center_alpha = mid_a[((16 * 32 + 16) * 4 + 3) as usize];
        assert!(center_alpha > 0);
    }

    #[test]
    fn portal_distortion_preserves_circular_rings_in_rectangular_buffers() {
        let width = 128;
        let height = 64;
        // max_radius = 0.15 + 0.2 * 1.45 = 0.44
        let rgba = render_portal_distortion_rgba(width, height, 0.2, 5);
        let alpha_at = |x: u32, y: u32| rgba[((y * width + x) * 4 + 3) as usize];

        // At equal pixel distance (~0.383 < 0.44), both axes stay inside the ring.
        assert!(alpha_at(64 + 24, 32) > 0);
        assert!(alpha_at(64, 32 + 24) > 0);

        // Beyond max_radius (~0.477 > 0.44), both axes fall outside the ring equally.
        assert_eq!(alpha_at(64 + 30, 32), 0);
        assert_eq!(alpha_at(64, 32 + 30), 0);
    }

    #[test]
    fn preserves_layer_z_order_when_parallax_layer_precedes_non_parallax_layer() {
        let pal = PaletteDef {
            id: "pal".to_string(),
            colors: vec![
                rgba(0, 0, 0, 0),
                rgba(10, 20, 100, 255),
                rgba(40, 140, 60, 255),
                rgba(220, 220, 240, 255),
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let make_cell = |tile: u16, high_priority: bool| TileCell {
            tile,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority,
        };

        let map = MapDef {
            id: "parallax_order".to_string(),
            name: "Parallax Order".to_string(),
            width: 2,
            height: 1,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("pal".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg_sky".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 0.5,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![make_cell(1, false), make_cell(1, true)],
                },
                MapLayer {
                    name: "bg_ground".to_string(),
                    z_order: 10,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![make_cell(2, false), make_cell(2, true)],
                },
                MapLayer {
                    name: "fg_clouds".to_string(),
                    z_order: 20,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.25,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![make_cell(3, false), TileCell::default()],
                },
            ],
            collision: vec![false; 2],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let planes = rasterize_map_planes(&map, Some(&pal), 0, &BTreeMap::new());
        let low_planes: Vec<_> = planes.iter().filter(|p| !p.high_priority).collect();
        let high_planes: Vec<_> = planes.iter().filter(|p| p.high_priority).collect();

        assert_eq!(low_planes.len(), 3);
        assert_eq!(low_planes[0].parallax_x, 0.5);
        assert_eq!(low_planes[1].parallax_x, 1.0);
        assert_eq!(low_planes[2].parallax_x, 1.25);
        assert!(0.0 <= low_planes[0].z);
        assert!(low_planes[0].z < low_planes[1].z);
        assert!(low_planes[1].z < low_planes[2].z);
        assert!(low_planes[2].z < 10.0);

        assert_eq!(high_planes.len(), 2);
        assert_eq!(high_planes[0].parallax_x, 0.5);
        assert_eq!(high_planes[1].parallax_x, 1.0);
        assert!(15.0 <= high_planes[0].z);
        assert!(high_planes[0].z < high_planes[1].z);
        assert!(high_planes[1].z < 20.0);
    }

    #[test]
    fn rasterizes_rgba_tileset_with_flips_and_color_math() {
        let mut rgba_pixels = vec![rgba(0, 0, 0, 0); 16 * 8];
        rgba_pixels[0] = rgba(120, 40, 200, 255); // tile 1 pixel (0,0)
        rgba_pixels[8] = rgba(25, 190, 90, 255); // tile 2 pixel (0,0)

        let mut tilesets = BTreeMap::new();
        tilesets.insert(
            "ts_rgba".to_string(),
            TileSheet {
                width: 16,
                height: 8,
                data: TileSheetData::Rgba(rgba_pixels),
            },
        );

        let map = MapDef {
            id: "rgba_map".to_string(),
            name: "RGBA Map".to_string(),
            width: 2,
            height: 1,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("ts_rgba".to_string()),
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "base".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    TileCell {
                        tile: 1,
                        palette: 0,
                        flip_x: true,
                        flip_y: false,
                        high_priority: false,
                    },
                    TileCell {
                        tile: 2,
                        palette: 0,
                        flip_x: false,
                        flip_y: true,
                        high_priority: false,
                    },
                ],
            }],
            collision: vec![false; 2],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let planes = rasterize_map_planes(&map, None, 0, &tilesets);
        assert_eq!(planes.len(), 1);
        assert_eq!(planes[0].blend, BlendMode::Normal);
        // Tile 1 flip_x puts (0,0) at (7,0)
        let t1_off = 7 * 4;
        assert_eq!(&planes[0].pixels[t1_off..t1_off + 4], &[120, 40, 200, 255]);
        // Tile 2 flip_y puts (0,0) at (8,7)
        let t2_off = (7 * 16 + 8) * 4;
        assert_eq!(&planes[0].pixels[t2_off..t2_off + 4], &[25, 190, 90, 255]);
    }

    #[test]
    fn emits_color_math_blend_mode_and_preserves_rgb_for_parallax_additive_and_subtractive_layers()
    {
        let pal = PaletteDef {
            id: "pal".to_string(),
            colors: vec![
                rgba(0, 0, 0, 0),
                rgba(40, 80, 120, 255),
                rgba(200, 120, 40, 255),
                rgba(30, 60, 90, 255),
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        let tile = |t: u16| TileCell {
            tile: t,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority: false,
        };
        let map = MapDef {
            id: "cm_parallax".to_string(),
            name: "Color Math Parallax".to_string(),
            width: 1,
            height: 1,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("pal".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "ground".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![tile(1)],
                },
                MapLayer {
                    name: "add_haze".to_string(),
                    z_order: 5,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Additive,
                    opacity: 0.5,
                    parallax_x: 0.5,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![tile(2)],
                },
                MapLayer {
                    name: "sub_shadow".to_string(),
                    z_order: 10,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Subtractive,
                    opacity: 0.5,
                    parallax_x: 0.75,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![tile(3)],
                },
            ],
            collision: vec![false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let planes = rasterize_map_planes(&map, Some(&pal), 0, &BTreeMap::new());
        assert_eq!(planes.len(), 3);
        assert_eq!(planes[0].blend, BlendMode::Normal);
        assert_eq!(planes[1].blend, BlendMode::Additive);
        assert_eq!(&planes[1].pixels[0..4], &[200, 120, 40, 128]);
        // Subtractive layer preserves src.rgb (30,60,90) + effective alpha (128), NOT blackened (0,0,0)!
        assert_eq!(planes[2].blend, BlendMode::Subtractive);
        assert_eq!(&planes[2].pixels[0..4], &[30, 60, 90, 128]);
    }

    #[test]
    fn animated_tiles_advance_across_ticks_and_gpu_rasterizer_emits_indexed_planes() {
        use pendulum_schema::{TileAnimationDef, TileAnimationFrame};

        let pal = PaletteDef {
            id: "anim_pal".to_string(),
            colors: vec![
                rgba(0, 0, 0, 0),
                rgba(20, 40, 200, 255),
                rgba(80, 180, 240, 255),
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        let map = MapDef {
            id: "anim_map".to_string(),
            name: "Anim Map".to_string(),
            width: 1,
            height: 1,
            tile_size: 4,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("anim_pal".to_string()),
            music: None,
            script: None,
            tile_animations: vec![TileAnimationDef {
                tile_id: 1,
                tileset: None,
                frames: vec![
                    TileAnimationFrame {
                        tile: 1,
                        duration_ticks: 10,
                    },
                    TileAnimationFrame {
                        tile: 2,
                        duration_ticks: 5,
                    },
                ],
            }],
            tile_copy: None,
            layers: vec![MapLayer {
                name: "water".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![TileCell {
                    tile: 1,
                    palette: 0,
                    flip_x: false,
                    flip_y: false,
                    high_priority: false,
                }],
            }],
            collision: vec![false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        assert_eq!(resolve_animated_tile(&map, None, 1, 0), 1);
        assert_eq!(resolve_animated_tile(&map, None, 1, 9), 1);
        assert_eq!(resolve_animated_tile(&map, None, 1, 10), 2);
        assert_eq!(resolve_animated_tile(&map, None, 1, 15), 1);

        let sig0 = tile_animation_signature(&map, 0);
        let sig10 = tile_animation_signature(&map, 10);
        assert_ne!(sig0, 0);
        assert_ne!(sig0, sig10);

        let gpu0 = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 0, &BTreeMap::new());
        let gpu10 = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 10, &BTreeMap::new());
        assert_eq!(gpu0.len(), 1);
        assert_eq!(gpu0[0].width, 4);
        assert_eq!(gpu0[0].height, 4);
        assert_eq!(gpu0[0].format, PpuPlaneFormat::IndexedPalette8);
        assert_eq!(&gpu0[0].pixels[0..4], &[1, 0, 0, 255]);
        assert_eq!(&gpu10[0].pixels[0..4], &[2, 0, 0, 255]);

        let rgba0 = rasterize_map_planes(&map, Some(&pal), 0, &BTreeMap::new());
        let rgba10 = rasterize_map_planes(&map, Some(&pal), 10, &BTreeMap::new());
        assert_eq!(rgba0[0].format, PpuPlaneFormat::Rgba8Srgb);
        assert_eq!(&rgba0[0].pixels[0..4], &[20, 40, 200, 255]);
        assert_eq!(&rgba10[0].pixels[0..4], &[80, 180, 240, 255]);
    }

    #[test]
    fn gpu_rasterizer_keeps_indexed_layers_separate_when_cycle_rotates_transparent_index_zero() {
        use pendulum_schema::PaletteCycle;

        let mut pal = PaletteDef {
            id: "idx0_cycle".to_string(),
            colors: vec![
                rgba(0, 0, 0, 0),
                rgba(40, 80, 120, 255),
                rgba(200, 220, 40, 255),
            ],
            cycles: vec![PaletteCycle {
                start_index: 0,
                end_index: 2,
                interval_ticks: 6,
                reverse: false,
            }],
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let make_layer = |name: &str, z_order: i16, tile: u16| MapLayer {
            name: name.to_string(),
            z_order,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell {
                tile,
                ..TileCell::default()
            }],
        };

        let map = MapDef {
            id: "idx0_merge".to_string(),
            name: "Index 0 Cycle".to_string(),
            width: 1,
            height: 1,
            tile_size: 4,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("idx0_cycle".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![make_layer("lower", 0, 1), make_layer("upper", 10, 2)],
            collision: vec![false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let separate = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 0, &BTreeMap::new());
        assert_eq!(
            separate.len(),
            2,
            "layers must stay separate when a palette cycle can rotate transparent index 0 into upper indices"
        );
        assert_eq!(&separate[0].pixels[0..4], &[1, 0, 0, 255]);
        assert_eq!(&separate[1].pixels[0..4], &[2, 0, 0, 255]);

        // Without an index-0 cycle (and all non-zero indices opaque), normal layers still merge cleanly.
        pal.cycles.clear();
        let merged = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 0, &BTreeMap::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(&merged[0].pixels[0..4], &[2, 0, 0, 255]);
    }

    #[test]
    fn blend_pixel_opaque_fast_paths_match_general_math() {
        let samples = [
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            Rgba8 {
                r: 16,
                g: 120,
                b: 240,
                a: 128,
            },
            Rgba8 {
                r: 25,
                g: 180,
                b: 255,
                a: 255,
            },
        ];
        let src_opaque = Rgba8 {
            r: 40,
            g: 200,
            b: 90,
            a: 255,
        };
        let src_zero = Rgba8 {
            r: 40,
            g: 200,
            b: 90,
            a: 0,
        };
        for dst in samples {
            for mode in [
                BlendMode::Normal,
                BlendMode::Additive,
                BlendMode::Additive5Bit,
                BlendMode::Subtractive,
                BlendMode::AlphaHalf,
            ] {
                assert_eq!(blend_pixel(dst, src_zero, mode, 1.0), dst);
                assert_eq!(blend_pixel(dst, src_opaque, mode, 0.0), dst);
            }
            assert_eq!(
                blend_pixel(dst, src_opaque, BlendMode::Normal, 1.0),
                src_opaque
            );
        }
        assert_eq!(
            blend_pixel(samples[0], src_opaque, BlendMode::AlphaHalf, 1.0),
            Rgba8 {
                r: 40,
                g: 200,
                b: 90,
                a: 128,
            }
        );
        assert_eq!(
            blend_pixel(samples[2], src_opaque, BlendMode::Additive, 1.0),
            Rgba8 {
                r: 65,
                g: 255,
                b: 255,
                a: 255,
            }
        );
        assert_eq!(
            blend_pixel(samples[2], src_opaque, BlendMode::Subtractive, 1.0),
            Rgba8 {
                r: 0,
                g: 0,
                b: 165,
                a: 255,
            }
        );
    }

    mod color_math;
}
