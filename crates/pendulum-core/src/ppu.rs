use std::collections::BTreeMap;

use pendulum_schema::{BlendMode, MapDef, MapLayer, PaletteDef, Rgba8, SpriteAnimDef, SpriteFrame};

/// Decoded 8-bit indexed pixel sheet (SNES tileset or sprite sheet) before palette lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedTileSheet {
    pub width: u32,
    pub height: u32,
    pub indices: Vec<u8>,
    pub bpp: u8,
    pub fallback_palette: Vec<Rgba8>,
}

impl IndexedTileSheet {
    /// Looks up the palette color index within a 1-based tile ID, supporting H/V flips.
    pub fn pixel_index(
        &self,
        tile_id_1based: u16,
        tile_size: u16,
        local_x: u16,
        local_y: u16,
        flip_x: bool,
        flip_y: bool,
    ) -> u8 {
        if tile_id_1based == 0
            || tile_size == 0
            || self.width == 0
            || self.height == 0
            || local_x >= tile_size
            || local_y >= tile_size
        {
            return 0;
        }
        let tile_px = u32::from(tile_size);
        let tiles_per_row = self.width / tile_px;
        if tiles_per_row == 0 {
            return 0;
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
            return 0;
        }

        self.indices
            .get((px_y * self.width + px_x) as usize)
            .copied()
            .unwrap_or(0)
    }
}

/// One composited RGBA plane ready to upload as a sprite layer in the client.
#[derive(Debug, Clone, PartialEq)]
pub struct PpuPlaneBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub z: f32,
    pub parallax_x: f32,
    pub parallax_y: f32,
    pub high_priority: bool,
}

/// Evaluates `palette.colors` with every valid `PaletteCycle` rotated for simulation `tick`.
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
    colors
}

/// Stable hash signature of all active palette cycle offsets at `tick` (`0` when no active cycles).
pub fn palette_cycle_signature(palette: Option<&PaletteDef>, tick: u64) -> u64 {
    let Some(palette) = palette else {
        return 0;
    };
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut active_count = 0usize;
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
            for byte in (idx as u64).to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            for byte in step.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    if active_count == 0 { 0 } else { hash.max(1) }
}

/// Composites one source pixel onto `dst` using SNES-semantic [`BlendMode`] math.
pub fn blend_pixel(dst: Rgba8, src: Rgba8, mode: BlendMode, opacity: f32) -> Rgba8 {
    let alpha = ((f32::from(src.a) / 255.0) * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return dst;
    }

    if dst.a == 0 {
        return match mode {
            BlendMode::Normal | BlendMode::Additive => Rgba8 {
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

    let blend_channel = |dc: u8, sc: u8| -> u8 {
        match mode {
            BlendMode::Normal => (f32::from(dc) * (1.0 - alpha) + f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::Additive => (f32::from(dc) + f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
            BlendMode::Subtractive => (f32::from(dc) - f32::from(sc) * alpha)
                .round()
                .clamp(0.0, 255.0) as u8,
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
        BlendMode::Additive | BlendMode::Subtractive => dst_a.max(alpha),
        BlendMode::AlphaHalf => dst_a.max(alpha * 0.5),
    };

    Rgba8 {
        r: blend_channel(dst.r, src.r),
        g: blend_channel(dst.g, src.g),
        b: blend_channel(dst.b, src.b),
        a: (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    }
}

/// Rasterizes all map background layers into priority-split, color-math-composited RGBA planes.
pub fn rasterize_map_planes(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    tick: u64,
    tilesets: &BTreeMap<String, IndexedTileSheet>,
) -> Vec<PpuPlaneBuffer> {
    let tile_px = u32::from(map.tile_size);
    let width = u32::from(map.width) * tile_px;
    let height = u32::from(map.height) * tile_px;
    if width == 0 || height == 0 {
        return Vec::new();
    }

    let pixel_count = (width * height) as usize;
    let cycled_palette = palette.map(|p| eval_cycled_palette(p, tick));
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    let mut ordered_layers: Vec<(usize, &MapLayer)> = map.layers.iter().enumerate().collect();
    ordered_layers.sort_by_key(|(idx, layer)| (layer.z_order, *idx));

    let mut pending_base: Option<(Vec<Rgba8>, Vec<Rgba8>)> = None;
    let mut low_planes: Vec<(f32, f32, Vec<Rgba8>)> = Vec::new();
    let mut high_planes: Vec<(f32, f32, Vec<Rgba8>)> = Vec::new();

    let flush_run = |run: (Vec<Rgba8>, Vec<Rgba8>),
                     parallax_x: f32,
                     parallax_y: f32,
                     low_out: &mut Vec<(f32, f32, Vec<Rgba8>)>,
                     high_out: &mut Vec<(f32, f32, Vec<Rgba8>)>| {
        let (low, high) = run;
        if has_visible_pixels(&low) {
            low_out.push((parallax_x, parallax_y, low));
        }
        if has_visible_pixels(&high) {
            high_out.push((parallax_x, parallax_y, high));
        }
    };

    for (_orig_idx, layer) in ordered_layers {
        let is_parallax = (layer.parallax_x - 1.0).abs() > f32::EPSILON
            || (layer.parallax_y - 1.0).abs() > f32::EPSILON;

        if is_parallax {
            if let Some(run) = pending_base.take() {
                flush_run(run, 1.0, 1.0, &mut low_planes, &mut high_planes);
            }
            let mut p_low = vec![transparent; pixel_count];
            let mut p_high = vec![transparent; pixel_count];
            rasterize_layer_into(
                map,
                layer,
                cycled_palette.as_deref(),
                tilesets,
                &mut p_low,
                &mut p_high,
            );
            flush_run(
                (p_low, p_high),
                layer.parallax_x,
                layer.parallax_y,
                &mut low_planes,
                &mut high_planes,
            );
        } else {
            let (b_low, b_high) = pending_base.get_or_insert_with(|| {
                (
                    vec![transparent; pixel_count],
                    vec![transparent; pixel_count],
                )
            });
            rasterize_layer_into(
                map,
                layer,
                cycled_palette.as_deref(),
                tilesets,
                b_low,
                b_high,
            );
        }
    }

    if let Some(run) = pending_base.take() {
        flush_run(run, 1.0, 1.0, &mut low_planes, &mut high_planes);
    }

    let low_step = (10.0 / (low_planes.len().max(1) as f32)).min(1.0);
    let high_step = (5.0 / (high_planes.len().max(1) as f32)).min(0.5);

    let mut planes = Vec::with_capacity(low_planes.len() + high_planes.len());
    for (i, (parallax_x, parallax_y, buf)) in low_planes.into_iter().enumerate() {
        planes.push(PpuPlaneBuffer {
            width,
            height,
            pixels: pack_rgba(&buf),
            z: i as f32 * low_step,
            parallax_x,
            parallax_y,
            high_priority: false,
        });
    }
    for (i, (parallax_x, parallax_y, buf)) in high_planes.into_iter().enumerate() {
        planes.push(PpuPlaneBuffer {
            width,
            height,
            pixels: pack_rgba(&buf),
            z: 15.0 + i as f32 * high_step,
            parallax_x,
            parallax_y,
            high_priority: true,
        });
    }
    planes
}

fn rasterize_layer_into(
    map: &MapDef,
    layer: &MapLayer,
    cycled_palette: Option<&[Rgba8]>,
    tilesets: &BTreeMap<String, IndexedTileSheet>,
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

    let map_w = usize::from(map.width);
    let tile_px = usize::from(map.tile_size);
    let canvas_w = map_w * tile_px;

    for ty in 0..map.height {
        for tx in 0..map.width {
            let cell_idx = usize::from(ty) * map_w + usize::from(tx);
            let Some(cell) = layer.tiles.get(cell_idx) else {
                continue;
            };
            if cell.tile == 0 {
                continue;
            }
            let target_buf: &mut [Rgba8] = if cell.high_priority {
                high_buf
            } else {
                low_buf
            };

            match sheet {
                Some(ts) => {
                    let stride = if ts.bpp == 2 { 4usize } else { 16usize };
                    for ly in 0..map.tile_size {
                        for lx in 0..map.tile_size {
                            let color_idx = ts.pixel_index(
                                cell.tile,
                                map.tile_size,
                                lx,
                                ly,
                                cell.flip_x,
                                cell.flip_y,
                            );
                            if color_idx == 0 {
                                continue;
                            }
                            let pal_idx =
                                usize::from(cell.palette) * stride + usize::from(color_idx);
                            let src = cycled_palette
                                .and_then(|c| c.get(pal_idx))
                                .copied()
                                .or_else(|| {
                                    ts.fallback_palette.get(usize::from(color_idx)).copied()
                                });
                            let Some(src) = src else {
                                continue;
                            };
                            if src.a == 0 {
                                continue;
                            }
                            let dst_x = usize::from(tx) * tile_px + usize::from(lx);
                            let dst_y = usize::from(ty) * tile_px + usize::from(ly);
                            let dst_idx = dst_y * canvas_w + dst_x;
                            target_buf[dst_idx] =
                                blend_pixel(target_buf[dst_idx], src, layer.blend, layer.opacity);
                        }
                    }
                }
                None => {
                    let Some(src) = cycled_palette
                        .and_then(|c| c.get(usize::from(cell.tile)))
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
                                blend_pixel(target_buf[dst_idx], src, layer.blend, layer.opacity);
                        }
                    }
                }
            }
        }
    }
}

fn has_visible_pixels(buf: &[Rgba8]) -> bool {
    buf.iter().any(|c| c.a > 0)
}

fn pack_rgba(buf: &[Rgba8]) -> Vec<u8> {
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

/// Converts an indexed sprite sheet to RGBA8 using the referenced [`PaletteDef`] or sheet fallback.
pub fn rasterize_sprite_sheet_rgba(
    sheet: &IndexedTileSheet,
    palette: Option<&PaletteDef>,
    tick: u64,
) -> Vec<u8> {
    let cycled = palette.map(|p| eval_cycled_palette(p, tick));
    let mut out = Vec::with_capacity(sheet.indices.len() * 4);
    for &idx in &sheet.indices {
        if idx == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let color = cycled
            .as_deref()
            .and_then(|c| c.get(usize::from(idx)))
            .copied()
            .or_else(|| sheet.fallback_palette.get(usize::from(idx)).copied())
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

/// Renders an authentic SNES-style concentric time-portal distortion RGBA8 overlay buffer.
pub fn render_portal_distortion_rgba(width: u32, height: u32, progress: f32, tick: u64) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let p = progress.clamp(0.0, 1.0);
    let t = tick as f32;
    let w = width as f32;
    let h = height as f32;
    let max_radius = 0.15 + p * 1.45;
    let core_glow = (p * std::f32::consts::PI).sin().max(0.25 * p);

    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let ny = ((y as f32 + 0.5) / h) * 2.0 - 1.0;
        for x in 0..width {
            let nx = ((x as f32 + 0.5) / w) * 2.0 - 1.0;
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

    use pendulum_schema::{PaletteCycle, SpriteClip, TileCell};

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
        };
        let rev5 = eval_cycled_palette(&reverse_pal, 5);
        assert_eq!(rev5[1].r, 20);
        assert_eq!(rev5[2].r, 30);
        assert_eq!(rev5[3].r, 10);

        let no_cycles = PaletteDef {
            id: "static".to_string(),
            colors: pal.colors,
            cycles: Vec::new(),
        };
        assert_eq!(palette_cycle_signature(Some(&no_cycles), 42), 0);
        assert_eq!(palette_cycle_signature(None, 42), 0);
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
        assert_eq!(half, rgba(90, 160, 120, 255));
    }

    #[test]
    fn rasterizes_textured_4bpp_and_2bpp_layers_with_flips_and_priority_split() {
        // Build two 8x8 tile sheets side by side (16x8 = 2 tiles wide).
        // 4bpp sheet: tile 1 (left 8x8) has index 2 at top-left (0,0), tile 2 (right 8x8) is empty.
        let mut l12_indices = vec![0u8; 16 * 8];
        l12_indices[0] = 2;
        l12_indices[8] = 3; // top-left of 2nd tile (tile_id_1based = 2)
        let l12_sheet = IndexedTileSheet {
            width: 16,
            height: 8,
            indices: l12_indices,
            bpp: 4,
            fallback_palette: Vec::new(),
        };

        // 2bpp sheet: tile 1 has index 1 across whole 8x8.
        let l3_indices = vec![1u8; 8 * 8];
        let l3_sheet = IndexedTileSheet {
            width: 8,
            height: 8,
            indices: l3_indices,
            bpp: 2,
            fallback_palette: Vec::new(),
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
        };

        let map = MapDef {
            id: "ppu_test".to_string(),
            name: "PPU Test".to_string(),
            width: 2,
            height: 1,
            tile_size: 8,
            tileset: Some("ts_4bpp".to_string()),
            palette: Some("test_pal".to_string()),
            music: None,
            script: None,
            layers: vec![
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 0,
                    tileset: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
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
                    blend: BlendMode::Additive,
                    opacity: 1.0,
                    parallax_x: 0.5,
                    parallax_y: 1.0,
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

        // Plane 1: parallax low priority from bg3_fog.
        let p_fog = &planes[1];
        assert_eq!(p_fog.parallax_x, 0.5);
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
            sheet: "assets/sprites/pc_0.png".to_string(),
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
            tileset: None,
            palette: Some("pal".to_string()),
            music: None,
            script: None,
            layers: vec![
                MapLayer {
                    name: "bg_sky".to_string(),
                    z_order: 0,
                    tileset: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 0.5,
                    parallax_y: 1.0,
                    tiles: vec![make_cell(1, false), make_cell(1, true)],
                },
                MapLayer {
                    name: "bg_ground".to_string(),
                    z_order: 10,
                    tileset: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    tiles: vec![make_cell(2, false), make_cell(2, true)],
                },
                MapLayer {
                    name: "fg_clouds".to_string(),
                    z_order: 20,
                    tileset: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.25,
                    parallax_y: 1.0,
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
}
