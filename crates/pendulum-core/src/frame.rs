//! Deterministic GPU-free 256×224 RGB24 software frame compositor for headless verification.

use std::collections::BTreeMap;
use std::sync::Arc;

use pendulum_schema::{BlendMode, MapDef, PaletteDef, Rgba8};

use crate::mode7::{
    MODE7_CRAFT_SCREEN_V, composite_mode7_ground_rgba_with_clocks, mode7_project_world,
    rasterize_mode7_frame,
};
use crate::ppu::{
    PpuPlaneBuffer, PpuPlaneFormat, TileSheet, blend_pixel, eval_cycled_palette,
    palette_cycle_signature, rasterize_sprite_sheet_rgba, render_portal_distortion_rgba,
    tile_animation_signature,
};
use crate::ppu_actor::{
    DEFAULT_ACTOR_SPRITE_PRIORITY, actor_draws_above_high_bg, actor_priority_band,
    apply_actor_palette_override, effective_actor_tint, resolve_actor_sprite_frame,
};
use crate::ppu_gpu::rasterize_map_planes_for_gpu_with_clocks;
use crate::ppu_overlay::{
    OverlayPriorityLane, PpuOverlayPlane, composite_overlay_plane_rgba, map_tileset_bpps,
    rasterize_overlay_planes_with_clocks,
};
use crate::ppu_png::decode_tile_sheet_png;
use crate::sim::types::SUBPIXELS_PER_PIXEL;
use crate::sim::{Direction, WorldSim};
use crate::vfs::ContentStack;
use crate::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH, resolve_bottom_blank_rows};

/// Logical SNES frame width rendered by [`SoftwareFrameCompositor`].
pub const FRAME_WIDTH: usize = SNES_LOGICAL_WIDTH as usize;
/// Logical SNES frame height rendered by [`SoftwareFrameCompositor`].
pub const FRAME_HEIGHT: usize = SNES_LOGICAL_HEIGHT as usize;
/// Tightly packed RGB24 byte length (`256 * 224 * 3`).
pub const FRAME_RGB24_LEN: usize = FRAME_WIDTH * FRAME_HEIGHT * 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlaneCacheKey {
    map_id: String,
    tile_revision: u64,
    palette_sig: u64,
    tile_anim_sig: u64,
}

#[derive(Debug, Clone)]
struct CachedPlanes {
    key: PlaneCacheKey,
    palette_independent: bool,
    planes: Vec<PpuPlaneBuffer>,
    overlays: Vec<PpuOverlayPlane>,
}

#[derive(Debug, Clone)]
struct CachedMode7Ground {
    key: PlaneCacheKey,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
struct DrawSprite {
    sprite_id: String,
    x_px: i32,
    y_px: i32,
    facing: Direction,
    moving: bool,
    tint: [u8; 4],
    fallback_color: [u8; 3],
    anim_override: Option<u8>,
    anim_looping: bool,
    pose_override: Option<u8>,
    priority: u8,
    palette_override: Option<u8>,
}

/// GPU-free 256×224 RGB24 software renderer mirroring Pendulum's PPU and Mode 7 pipeline.
///
/// Caches decoded tile/sprite sheets and rasterized map planes across ticks so headless
/// lockstep and multi-chapter playthrough verification can render thousands of frames quickly.
#[derive(Debug, Default)]
pub struct SoftwareFrameCompositor {
    stack: Option<Arc<ContentStack>>,
    tilesets: BTreeMap<String, TileSheet>,
    missing_sheets: BTreeMap<String, ()>,
    strict_assets: bool,
    asset_errors: Vec<String>,
    cached_planes: Option<CachedPlanes>,
    cached_mode7: Option<CachedMode7Ground>,
    scratch_rgba: Vec<u8>,
}

impl SoftwareFrameCompositor {
    /// Creates a compositor that lazily decodes tileset and sprite PNGs from `stack`.
    #[must_use]
    pub fn new(stack: ContentStack) -> Self {
        Self::with_shared_stack(Arc::new(stack))
    }

    /// Creates a compositor sharing an already-mounted [`ContentStack`] across instances.
    #[must_use]
    pub fn with_shared_stack(stack: Arc<ContentStack>) -> Self {
        Self {
            stack: Some(stack),
            ..Self::default()
        }
    }

    /// Enables or disables strict asset checking (recording errors whenever a referenced
    /// tileset or sprite sheet fails to resolve or decode instead of silently substituting).
    #[must_use]
    pub fn with_strict_assets(mut self, strict: bool) -> Self {
        self.strict_assets = strict;
        self
    }

    /// Returns any asset resolution/decode errors recorded in strict mode so far.
    #[must_use]
    pub fn asset_errors(&self) -> &[String] {
        &self.asset_errors
    }

    /// Drains and returns any recorded strict-mode asset errors.
    pub fn take_asset_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.asset_errors)
    }

    /// Renders a 256×224 RGB24 frame and returns `Err(errors)` if strict asset checking
    /// recorded any missing or corrupt tileset/sprite sheets.
    pub fn render_rgb24_checked(&mut self, sim: &WorldSim) -> Result<Vec<u8>, Vec<String>> {
        self.asset_errors.clear();
        let frame = self.render_rgb24(sim);
        if self.asset_errors.is_empty() {
            Ok(frame)
        } else {
            Err(std::mem::take(&mut self.asset_errors))
        }
    }

    /// Creates a compositor backed solely by pre-loaded in-memory [`TileSheet`]s.
    #[must_use]
    pub fn from_tilesets(tilesets: BTreeMap<String, TileSheet>) -> Self {
        Self {
            tilesets,
            ..Self::default()
        }
    }

    /// Renders the current [`WorldSim`] frame into a newly allocated 256×224 RGB24 buffer.
    #[must_use]
    pub fn render_rgb24(&mut self, sim: &WorldSim) -> Vec<u8> {
        let mut out = vec![0u8; FRAME_RGB24_LEN];
        self.render_rgb24_into(sim, &mut out);
        out
    }

    /// Renders the current [`WorldSim`] frame as tightly packed 256×224 RGB24 into `out`.
    pub fn render_rgb24_into(&mut self, sim: &WorldSim, out: &mut Vec<u8>) {
        self.scratch_rgba.resize(FRAME_WIDTH * FRAME_HEIGHT * 4, 0);

        let suppress_blanking = if let Some((mode7_map, cam, cfg)) = sim.active_mode7_view(1.0) {
            let map_clone = mode7_map.clone();
            let palette = map_clone
                .palette
                .as_deref()
                .and_then(|id| sim.db().palettes.get(id));
            self.ensure_mode7_ground(sim, &map_clone, palette);
            let cached = self
                .cached_mode7
                .as_ref()
                .expect("mode7 ground cached above");
            let gw = cached.width;
            let gh = cached.height;
            let rendered = rasterize_mode7_frame(
                &cached.rgba,
                gw,
                gh,
                SNES_LOGICAL_WIDTH,
                SNES_LOGICAL_HEIGHT,
                &cam,
                cfg,
            );
            self.scratch_rgba.copy_from_slice(&rendered);

            // Draw Mode 7 player vehicle marker at canonical screen horizon slot.
            let craft_x = (FRAME_WIDTH / 2) as i32;
            let craft_y = (MODE7_CRAFT_SCREEN_V * FRAME_HEIGHT as f32).round() as i32;
            draw_filled_rect_rgba(
                &mut self.scratch_rgba,
                craft_x - 6,
                craft_y - 4,
                12,
                8,
                [235, 195, 70, 255],
            );

            // Project rival craft during Mode 7 races.
            if let Some(race) = sim.active_mode7_race() {
                let aspect = FRAME_WIDTH as f32 / FRAME_HEIGHT as f32;
                let (rx, ry) = race.rival_world_pos_px(1.0, gh as f32, cfg.wrap_edges);
                if let Some((u, v, _)) =
                    mode7_project_world(rx, ry, aspect, &cam, cfg, gw as f32, gh as f32)
                {
                    let sx = (u * FRAME_WIDTH as f32).round() as i32;
                    let sy = (v * FRAME_HEIGHT as f32).round() as i32;
                    draw_filled_rect_rgba(
                        &mut self.scratch_rgba,
                        sx - 5,
                        sy - 4,
                        10,
                        8,
                        [225, 75, 90, 255],
                    );
                }
            }
            true
        } else {
            self.render_2d_scene(sim);
            sim.active_ending().is_some()
        };

        // Screen portal distortion & fade effects.
        let effect = sim.screen_effect();
        if let Some(progress) = effect.portal_progress() {
            let portal = render_portal_distortion_rgba(
                SNES_LOGICAL_WIDTH,
                SNES_LOGICAL_HEIGHT,
                progress,
                sim.tick_count(),
            );
            for (dst, src) in self
                .scratch_rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(portal.as_chunks::<4>().0.iter())
            {
                if src[3] == 0 {
                    continue;
                }
                let blended = blend_pixel(
                    Rgba8 {
                        r: dst[0],
                        g: dst[1],
                        b: dst[2],
                        a: dst[3],
                    },
                    Rgba8 {
                        r: src[0],
                        g: src[1],
                        b: src[2],
                        a: src[3],
                    },
                    BlendMode::Normal,
                    1.0,
                );
                dst[0] = blended.r;
                dst[1] = blended.g;
                dst[2] = blended.b;
                dst[3] = 255;
            }
        }

        if effect.fade_alpha > 0.0 {
            let alpha = effect.fade_alpha.clamp(0.0, 1.0);
            let inv = 1.0 - alpha;
            let [fr, fg, fb] = effect.fade_color;
            for px in self.scratch_rgba.as_chunks_mut::<4>().0 {
                px[0] = (f32::from(px[0]) * inv + f32::from(fr) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                px[1] = (f32::from(px[1]) * inv + f32::from(fg) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                px[2] = (f32::from(px[2]) * inv + f32::from(fb) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }

        let blank_rows = usize::from(resolve_bottom_blank_rows(
            sim.current_map().bottom_blank_rows,
            suppress_blanking,
        ));
        if blank_rows > 0 {
            let start_row = FRAME_HEIGHT.saturating_sub(blank_rows);
            let start_byte = start_row * FRAME_WIDTH * 4;
            for px in self.scratch_rgba[start_byte..].as_chunks_mut::<4>().0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }

        out.clear();
        out.reserve(FRAME_RGB24_LEN);
        for px in self.scratch_rgba.as_chunks::<4>().0 {
            out.push(px[0]);
            out.push(px[1]);
            out.push(px[2]);
        }
    }

    fn render_2d_scene(&mut self, sim: &WorldSim) {
        let map = sim.current_map();
        let palette = map
            .palette
            .as_deref()
            .and_then(|id| sim.db().palettes.get(id));
        let pal_tick = sim.palette_tick_for(palette);
        let cycled = palette.map(|p| eval_cycled_palette(p, pal_tick));

        let backdrop = cycled
            .as_deref()
            .and_then(|c| c.first().copied())
            .filter(|c| c.a > 0)
            .unwrap_or(Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            });
        for px in self.scratch_rgba.as_chunks_mut::<4>().0 {
            px[0] = backdrop.r;
            px[1] = backdrop.g;
            px[2] = backdrop.b;
            px[3] = 255;
        }

        let map_w_px = i32::from(map.width) * i32::from(map.tile_size);
        let map_h_px = i32::from(map.height) * i32::from(map.tile_size);
        let (cam_x, cam_y) = sim.logical_camera_top_left_px();
        let effect = sim.screen_effect();
        let shake_x = effect.shake_offset_x_px.round() as i32;
        let shake_y = effect.shake_offset_y_px.round() as i32;
        // Center maps smaller than the 256x224 logical frame.
        let origin_x = if map_w_px < FRAME_WIDTH as i32 {
            (FRAME_WIDTH as i32 - map_w_px) / 2
        } else {
            -cam_x
        } + shake_x;
        let origin_y = if map_h_px < FRAME_HEIGHT as i32 {
            (FRAME_HEIGHT as i32 - map_h_px) / 2
        } else {
            -cam_y
        } + shake_y;

        self.ensure_2d_planes(sim, map, palette);

        // 1. Behind-low-BG overlays (BG3 lo).
        if let Some(cached) = self.cached_planes.as_ref() {
            for overlay in &cached.overlays {
                if overlay.lane == OverlayPriorityLane::BehindLowBg {
                    let scroll = sim.overlay_scroll_px(&overlay.spec);
                    composite_overlay_plane_rgba(
                        &mut self.scratch_rgba,
                        SNES_LOGICAL_WIDTH,
                        SNES_LOGICAL_HEIGHT,
                        overlay,
                        cycled.as_deref(),
                        scroll,
                        1,
                    );
                }
            }

            // 2. Low-priority map planes.
            for plane in &cached.planes {
                if !plane.high_priority {
                    composite_map_plane(
                        &mut self.scratch_rgba,
                        plane,
                        cycled.as_deref(),
                        origin_x,
                        origin_y,
                        cam_x,
                        cam_y,
                        map_w_px,
                        map_h_px,
                    );
                }
            }

            // 3. Low-BG overlays.
            for overlay in &cached.overlays {
                if overlay.lane == OverlayPriorityLane::LowBg {
                    let scroll = sim.overlay_scroll_px(&overlay.spec);
                    composite_overlay_plane_rgba(
                        &mut self.scratch_rgba,
                        SNES_LOGICAL_WIDTH,
                        SNES_LOGICAL_HEIGHT,
                        overlay,
                        cycled.as_deref(),
                        scroll,
                        1,
                    );
                }
            }
        }

        // 4. Y-sorted OBJ sprites with SNES OAM priority 0..=2 (behind high-priority BG).
        let sprites = collect_scene_sprites(sim);
        for sprite in sprites
            .iter()
            .filter(|s| !actor_draws_above_high_bg(s.priority))
        {
            self.blit_sprite(sim, sprite, origin_x, origin_y);
        }

        // 5. High-priority map planes and HighBg overlays.
        if let Some(cached) = self.cached_planes.as_ref() {
            for plane in &cached.planes {
                if plane.high_priority {
                    composite_map_plane(
                        &mut self.scratch_rgba,
                        plane,
                        cycled.as_deref(),
                        origin_x,
                        origin_y,
                        cam_x,
                        cam_y,
                        map_w_px,
                        map_h_px,
                    );
                }
            }

            for overlay in &cached.overlays {
                if overlay.lane == OverlayPriorityLane::HighBg {
                    let scroll = sim.overlay_scroll_px(&overlay.spec);
                    composite_overlay_plane_rgba(
                        &mut self.scratch_rgba,
                        SNES_LOGICAL_WIDTH,
                        SNES_LOGICAL_HEIGHT,
                        overlay,
                        cycled.as_deref(),
                        scroll,
                        1,
                    );
                }
            }
        }

        // 5b. High-priority OBJ sprites (SNES OAM priority 3, e.g. 0x33/0x37/0x3B) draw above
        // high-priority BG1/BG2 planes and HighBg overlays.
        for sprite in sprites
            .iter()
            .filter(|s| actor_draws_above_high_bg(s.priority))
        {
            self.blit_sprite(sim, sprite, origin_x, origin_y);
        }

        // 6. Above-OBJ / above-high-BG overlays (SNES Mode 1 BG3 hi).
        if let Some(cached) = self.cached_planes.as_ref() {
            for overlay in &cached.overlays {
                if overlay.lane == OverlayPriorityLane::AboveObjAndHighBg {
                    let scroll = sim.overlay_scroll_px(&overlay.spec);
                    composite_overlay_plane_rgba(
                        &mut self.scratch_rgba,
                        SNES_LOGICAL_WIDTH,
                        SNES_LOGICAL_HEIGHT,
                        overlay,
                        cycled.as_deref(),
                        scroll,
                        1,
                    );
                }
            }
        }
    }

    fn ensure_map_tilesets(&mut self, map: &MapDef) {
        let Some(stack) = self.stack.as_ref() else {
            return;
        };
        for (id, bpp) in map_tileset_bpps(map) {
            if self.tilesets.contains_key(&id) || self.missing_sheets.contains_key(&id) {
                if self.strict_assets && self.missing_sheets.contains_key(&id) {
                    let msg = format!("map '{}' references missing/corrupt tileset '{id}'", map.id);
                    if !self.asset_errors.contains(&msg) {
                        self.asset_errors.push(msg);
                    }
                }
                continue;
            }
            let path = stack
                .resolve_file(format!("tilesets/{id}.png"))
                .or_else(|| stack.resolve_file(&id));
            match path {
                Some(p) => match decode_tile_sheet_png(p.as_path(), bpp) {
                    Ok(sheet) => {
                        self.tilesets.insert(id, sheet);
                    }
                    Err(err) => {
                        if self.strict_assets {
                            self.asset_errors.push(format!(
                                "map '{}' failed to decode tileset '{id}': {err}",
                                map.id
                            ));
                        }
                        self.missing_sheets.insert(id, ());
                    }
                },
                None => {
                    if self.strict_assets {
                        self.asset_errors.push(format!(
                            "map '{}' references missing tileset '{id}'",
                            map.id
                        ));
                    }
                    self.missing_sheets.insert(id, ());
                }
            }
        }
    }

    fn ensure_sprite_sheet(&mut self, sheet_path: &str) -> Option<&TileSheet> {
        if !self.tilesets.contains_key(sheet_path) && !self.missing_sheets.contains_key(sheet_path)
        {
            if let Some(stack) = self.stack.as_ref() {
                let resolved = stack
                    .resolve_file(sheet_path)
                    .or_else(|| stack.resolve_file(format!("{sheet_path}.png")))
                    .or_else(|| stack.resolve_file(format!("sprites/{sheet_path}.png")));
                match resolved {
                    Some(path) => match decode_tile_sheet_png(&path, 4) {
                        Ok(sheet) => {
                            self.tilesets.insert(sheet_path.to_string(), sheet);
                        }
                        Err(err) => {
                            if self.strict_assets {
                                self.asset_errors.push(format!(
                                    "failed to decode sprite sheet '{sheet_path}': {err}"
                                ));
                            }
                            self.missing_sheets.insert(sheet_path.to_string(), ());
                        }
                    },
                    None => {
                        if self.strict_assets {
                            self.asset_errors
                                .push(format!("missing sprite sheet '{sheet_path}'"));
                        }
                        self.missing_sheets.insert(sheet_path.to_string(), ());
                    }
                }
            } else {
                self.missing_sheets.insert(sheet_path.to_string(), ());
            }
        } else if self.strict_assets && self.missing_sheets.contains_key(sheet_path) {
            let msg = format!("missing/corrupt sprite sheet '{sheet_path}'");
            if !self.asset_errors.contains(&msg) {
                self.asset_errors.push(msg);
            }
        }
        self.tilesets.get(sheet_path)
    }

    fn ensure_2d_planes(&mut self, sim: &WorldSim, map: &MapDef, palette: Option<&PaletteDef>) {
        let pal_tick = sim.palette_tick_for(palette);
        let anim_tick = sim.tick_count();
        let key = PlaneCacheKey {
            map_id: map.id.clone(),
            tile_revision: sim.map_tile_revision(),
            palette_sig: palette_cycle_signature(palette, pal_tick),
            tile_anim_sig: tile_animation_signature(map, anim_tick),
        };
        if let Some(cached) = self.cached_planes.as_ref()
            && cached.key.map_id == key.map_id
            && cached.key.tile_revision == key.tile_revision
            && cached.key.tile_anim_sig == key.tile_anim_sig
            && (cached.palette_independent || cached.key.palette_sig == key.palette_sig)
        {
            return;
        }
        self.ensure_map_tilesets(map);
        let planes = rasterize_map_planes_for_gpu_with_clocks(
            map,
            palette,
            pal_tick,
            anim_tick,
            &self.tilesets,
        );
        let overlays =
            rasterize_overlay_planes_with_clocks(map, palette, pal_tick, anim_tick, &self.tilesets);
        let palette_independent = !planes.is_empty()
            && planes
                .iter()
                .all(|p| p.format == PpuPlaneFormat::IndexedPalette8)
            && overlays
                .iter()
                .all(|o| o.format == PpuPlaneFormat::IndexedPalette8);
        self.cached_planes = Some(CachedPlanes {
            key,
            palette_independent,
            planes,
            overlays,
        });
    }

    fn ensure_mode7_ground(&mut self, sim: &WorldSim, map: &MapDef, palette: Option<&PaletteDef>) {
        let pal_tick = sim.palette_tick_for(palette);
        let anim_tick = sim.tick_count();
        let key = PlaneCacheKey {
            map_id: map.id.clone(),
            tile_revision: sim.map_tile_revision(),
            palette_sig: palette_cycle_signature(palette, pal_tick),
            tile_anim_sig: tile_animation_signature(map, anim_tick),
        };
        if self.cached_mode7.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        self.ensure_map_tilesets(map);
        let (width, height, rgba) = composite_mode7_ground_rgba_with_clocks(
            map,
            palette,
            pal_tick,
            anim_tick,
            &self.tilesets,
        );
        self.cached_mode7 = Some(CachedMode7Ground {
            key,
            width,
            height,
            rgba,
        });
    }

    fn blit_sprite(&mut self, sim: &WorldSim, sprite: &DrawSprite, origin_x: i32, origin_y: i32) {
        if let Some(anim) = sim.db().sprite_anims.get(&sprite.sprite_id)
            && let Some(frame) = resolve_actor_sprite_frame(
                anim,
                sprite.facing,
                sprite.moving,
                sprite.anim_override,
                sprite.anim_looping,
                sprite.pose_override,
                sim.tick_count(),
            )
        {
            let sheet_path = anim.sheet.clone();
            let base_pal = anim
                .palette
                .as_deref()
                .and_then(|id| sim.db().palettes.get(id));
            let pal_tick = sim.palette_tick_for(base_pal);
            let override_pal =
                apply_actor_palette_override(base_pal, sprite.palette_override, pal_tick);
            let effective_pal = override_pal.as_ref().or(base_pal);
            let eff_tint = if override_pal.is_some() {
                sprite.tint
            } else {
                effective_actor_tint(sprite.tint, sprite.palette_override)
            };
            if let Some(sheet) = self.ensure_sprite_sheet(&sheet_path).cloned() {
                let sheet_rgba = rasterize_sprite_sheet_rgba(&sheet, effective_pal, pal_tick);
                let fw = i32::from(frame.width);
                let fh = i32::from(frame.height);
                let dst_x0 = origin_x + sprite.x_px - fw / 2 + i32::from(frame.offset_x);
                let dst_y0 = origin_y + sprite.y_px - fh / 2 + i32::from(frame.offset_y);
                for ly in 0..fh {
                    let dy = dst_y0 + ly;
                    if !(0..FRAME_HEIGHT as i32).contains(&dy) {
                        continue;
                    }
                    let sy = i32::from(frame.y) + if frame.flip_y { fh - 1 - ly } else { ly };
                    if !(0..sheet.height as i32).contains(&sy) {
                        continue;
                    }
                    for lx in 0..fw {
                        let dx = dst_x0 + lx;
                        if !(0..FRAME_WIDTH as i32).contains(&dx) {
                            continue;
                        }
                        let sx = i32::from(frame.x) + if frame.flip_x { fw - 1 - lx } else { lx };
                        if !(0..sheet.width as i32).contains(&sx) {
                            continue;
                        }
                        let soff = ((sy as usize) * (sheet.width as usize) + (sx as usize)) * 4;
                        let sa = sheet_rgba[soff + 3];
                        if sa == 0 {
                            continue;
                        }
                        let r =
                            ((u16::from(sheet_rgba[soff]) * u16::from(eff_tint[0])) / 255) as u8;
                        let g = ((u16::from(sheet_rgba[soff + 1]) * u16::from(eff_tint[1])) / 255)
                            as u8;
                        let b = ((u16::from(sheet_rgba[soff + 2]) * u16::from(eff_tint[2])) / 255)
                            as u8;
                        let a = ((u16::from(sa) * u16::from(eff_tint[3])) / 255) as u8;
                        blend_rgba_pixel(
                            &mut self.scratch_rgba,
                            dx as usize,
                            dy as usize,
                            [r, g, b, a],
                        );
                    }
                }
                return;
            }
        }

        // Deterministic fallback silhouette when a pack/test omits sprite PNG sheets.
        let eff_tint = effective_actor_tint(sprite.tint, sprite.palette_override);
        if eff_tint[3] == 0 {
            return;
        }
        let sx = origin_x + sprite.x_px;
        let sy = origin_y + sprite.y_px;
        draw_filled_rect_rgba(
            &mut self.scratch_rgba,
            sx - 5,
            sy - 7,
            10,
            14,
            [
                ((u16::from(sprite.fallback_color[0]) * u16::from(eff_tint[0])) / 255) as u8,
                ((u16::from(sprite.fallback_color[1]) * u16::from(eff_tint[1])) / 255) as u8,
                ((u16::from(sprite.fallback_color[2]) * u16::from(eff_tint[2])) / 255) as u8,
                eff_tint[3],
            ],
        );
    }
}

fn collect_scene_sprites(sim: &WorldSim) -> Vec<DrawSprite> {
    let mut sprites = Vec::new();
    if let Some(battle) = sim.active_battle() {
        for ally in &battle.party {
            if !ally.is_alive() {
                continue;
            }
            sprites.push(DrawSprite {
                sprite_id: ally.sprite.clone(),
                x_px: ally.x_subpx / SUBPIXELS_PER_PIXEL,
                y_px: ally.y_subpx / SUBPIXELS_PER_PIXEL,
                facing: Direction::Right,
                moving: false,
                tint: ally.tint,
                fallback_color: [80, 180, 255],
                anim_override: None,
                anim_looping: true,
                pose_override: None,
                priority: DEFAULT_ACTOR_SPRITE_PRIORITY,
                palette_override: None,
            });
        }
        for enemy in &battle.enemies {
            if !enemy.is_alive() {
                continue;
            }
            sprites.push(DrawSprite {
                sprite_id: enemy.sprite.clone(),
                x_px: enemy.x_subpx / SUBPIXELS_PER_PIXEL,
                y_px: enemy.y_subpx / SUBPIXELS_PER_PIXEL,
                facing: Direction::Left,
                moving: false,
                tint: enemy.tint,
                fallback_color: [230, 85, 85],
                anim_override: None,
                anim_looping: true,
                pose_override: None,
                priority: DEFAULT_ACTOR_SPRITE_PRIORITY,
                palette_override: None,
            });
        }
    } else {
        for actor in sim.actors() {
            if !actor.visible {
                continue;
            }
            let (ax, ay) = actor.pos_px();
            let moving = actor.pos_px() != actor.pos_interpolated_px(0.0);
            sprites.push(DrawSprite {
                sprite_id: actor.sprite.clone(),
                x_px: ax.round() as i32,
                y_px: ay.round() as i32,
                facing: actor.facing,
                moving,
                tint: actor.tint,
                fallback_color: [195, 165, 95],
                anim_override: actor.anim_override,
                anim_looping: actor.anim_looping,
                pose_override: actor.pose_override,
                priority: actor.sprite_priority,
                palette_override: actor.palette_override,
            });
        }
        for follower in sim.followers() {
            let (fx, fy) = follower.pos_px();
            sprites.push(DrawSprite {
                sprite_id: follower.sprite.clone(),
                x_px: fx.round() as i32,
                y_px: fy.round() as i32,
                facing: follower.facing,
                moving: follower.pos_px() != follower.pos_interpolated_px(0.0),
                tint: [255, 255, 255, 255],
                fallback_color: [110, 215, 160],
                anim_override: None,
                anim_looping: true,
                pose_override: None,
                priority: DEFAULT_ACTOR_SPRITE_PRIORITY,
                palette_override: None,
            });
        }
        let leader_sprite = sim
            .party()
            .first()
            .and_then(|id| sim.db().characters.get(id))
            .map(|c| c.sprite.clone())
            .unwrap_or_else(|| "sprites/hero".to_string());
        let (px, py) = sim.player_pos_px();
        sprites.push(DrawSprite {
            sprite_id: leader_sprite,
            x_px: px.round() as i32,
            y_px: py.round() as i32,
            facing: sim.facing(),
            moving: sim.player_pos_px() != sim.player_pos_interpolated_px(0.0),
            tint: [255, 255, 255, 255],
            fallback_color: [75, 155, 245],
            anim_override: None,
            anim_looping: true,
            pose_override: None,
            priority: DEFAULT_ACTOR_SPRITE_PRIORITY,
            palette_override: None,
        });
    }
    sprites.sort_by_key(|s| (actor_priority_band(s.priority), s.y_px));
    sprites
}

#[allow(clippy::too_many_arguments)]
fn composite_map_plane(
    dst_rgba: &mut [u8],
    plane: &PpuPlaneBuffer,
    palette: Option<&[Rgba8]>,
    origin_x: i32,
    origin_y: i32,
    cam_x: i32,
    cam_y: i32,
    map_w_px: i32,
    map_h_px: i32,
) {
    if plane.width == 0 || plane.height == 0 {
        return;
    }
    let pw = plane.width as i32;
    let ph = plane.height as i32;
    let px_shift_x = if map_w_px >= FRAME_WIDTH as i32 {
        -((cam_x as f32 * plane.parallax_x).round() as i32)
    } else {
        origin_x
    };
    let px_shift_y = if map_h_px >= FRAME_HEIGHT as i32 {
        -((cam_y as f32 * plane.parallax_y).round() as i32)
    } else {
        origin_y
    };
    let shift_x = if (plane.parallax_x - 1.0).abs() <= f32::EPSILON {
        origin_x
    } else {
        px_shift_x
    };
    let shift_y = if (plane.parallax_y - 1.0).abs() <= f32::EPSILON {
        origin_y
    } else {
        px_shift_y
    };

    for y in 0..FRAME_HEIGHT as i32 {
        let sy = y - shift_y;
        if !(0..ph).contains(&sy) {
            continue;
        }
        let src_row = (sy as usize) * (plane.width as usize) * 4;
        let dst_row = (y as usize) * FRAME_WIDTH * 4;
        for x in 0..FRAME_WIDTH as i32 {
            let sx = x - shift_x;
            if !(0..pw).contains(&sx) {
                continue;
            }
            let soff = src_row + (sx as usize) * 4;
            let sa = plane.pixels[soff + 3];
            if sa == 0 {
                continue;
            }
            let src = match plane.format {
                PpuPlaneFormat::Rgba8Srgb => Rgba8 {
                    r: plane.pixels[soff],
                    g: plane.pixels[soff + 1],
                    b: plane.pixels[soff + 2],
                    a: sa,
                },
                PpuPlaneFormat::IndexedPalette8 => {
                    let Some(color) = palette
                        .and_then(|p| p.get(usize::from(plane.pixels[soff])))
                        .copied()
                    else {
                        continue;
                    };
                    if color.a == 0 {
                        continue;
                    }
                    let a = if sa == 255 {
                        color.a
                    } else {
                        ((u16::from(color.a) * u16::from(sa) + 127) / 255) as u8
                    };
                    Rgba8 { a, ..color }
                }
            };
            let doff = dst_row + (x as usize) * 4;
            if plane.blend == BlendMode::Normal && src.a == 255 {
                dst_rgba[doff] = src.r;
                dst_rgba[doff + 1] = src.g;
                dst_rgba[doff + 2] = src.b;
                dst_rgba[doff + 3] = 255;
                continue;
            }
            let dst = Rgba8 {
                r: dst_rgba[doff],
                g: dst_rgba[doff + 1],
                b: dst_rgba[doff + 2],
                a: dst_rgba[doff + 3],
            };
            let blended = blend_pixel(dst, src, plane.blend, 1.0);
            dst_rgba[doff] = blended.r;
            dst_rgba[doff + 1] = blended.g;
            dst_rgba[doff + 2] = blended.b;
            dst_rgba[doff + 3] = 255;
        }
    }
}

fn blend_rgba_pixel(dst_rgba: &mut [u8], x: usize, y: usize, src: [u8; 4]) {
    if src[3] == 0 {
        return;
    }
    let off = (y * FRAME_WIDTH + x) * 4;
    if src[3] == 255 {
        dst_rgba[off..off + 3].copy_from_slice(&src[..3]);
        dst_rgba[off + 3] = 255;
        return;
    }
    let a = f32::from(src[3]) / 255.0;
    let inv = 1.0 - a;
    dst_rgba[off] = (f32::from(dst_rgba[off]) * inv + f32::from(src[0]) * a).round() as u8;
    dst_rgba[off + 1] = (f32::from(dst_rgba[off + 1]) * inv + f32::from(src[1]) * a).round() as u8;
    dst_rgba[off + 2] = (f32::from(dst_rgba[off + 2]) * inv + f32::from(src[2]) * a).round() as u8;
    dst_rgba[off + 3] = 255;
}

fn draw_filled_rect_rgba(dst_rgba: &mut [u8], x0: i32, y0: i32, w: i32, h: i32, color: [u8; 4]) {
    let min_x = x0.max(0);
    let min_y = y0.max(0);
    let max_x = (x0 + w).min(FRAME_WIDTH as i32);
    let max_y = (y0 + h).min(FRAME_HEIGHT as i32);
    for y in min_y..max_y {
        for x in min_x..max_x {
            blend_rgba_pixel(dst_rgba, x as usize, y as usize, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::sim::InputFrame;

    use super::*;

    fn sandbox_stack_and_sim() -> (ContentStack, WorldSim) {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let sim = WorldSim::new(db).expect("boot sandbox sim");
        (stack, sim)
    }

    #[test]
    fn sandbox_indoor_and_mode7_render_nonblack_deterministic_rgb24() {
        let (stack, mut sim) = sandbox_stack_and_sim();
        let mut comp = SoftwareFrameCompositor::new(stack);

        let indoor = comp.render_rgb24(&sim);
        assert_eq!(indoor.len(), FRAME_RGB24_LEN);
        assert!(
            indoor.iter().any(|&b| b != 0),
            "indoor sandbox frame must contain non-black pixels"
        );

        // Move and confirm pixel output changes cleanly.
        for _ in 0..12 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        let moved = comp.render_rgb24(&sim);
        assert_eq!(moved.len(), FRAME_RGB24_LEN);
        assert_ne!(
            indoor, moved,
            "walking across map must alter rendered frame"
        );

        // Enter clockwork_overworld and board vehicle for Mode 7 flight.
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter sandbox overworld");
        let overworld_foot = comp.render_rgb24(&sim);
        assert!(overworld_foot.iter().any(|&b| b != 0));
        // Walk near docked craft or board via takeoff when docked.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..15 {
            sim.tick(InputFrame::default());
        }
        let overworld_after = comp.render_rgb24(&sim);
        assert_eq!(overworld_after.len(), FRAME_RGB24_LEN);
        assert!(overworld_after.iter().any(|&b| b != 0));
    }

    #[test]
    fn fresh_boot_replay_produces_byte_identical_rgb24_frames() {
        let (stack_a, mut sim_a) = sandbox_stack_and_sim();
        let (stack_b, mut sim_b) = sandbox_stack_and_sim();
        let mut comp_a = SoftwareFrameCompositor::new(stack_a);
        let mut comp_b = SoftwareFrameCompositor::new(stack_b);

        let inputs = [
            InputFrame {
                move_y: -1,
                ..InputFrame::default()
            },
            InputFrame {
                move_x: 1,
                ..InputFrame::default()
            },
            InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            },
            InputFrame::default(),
        ];

        for tick in 0..40 {
            let input = inputs[tick % inputs.len()];
            sim_a.tick(input);
            sim_b.tick(input);
            let fa = comp_a.render_rgb24(&sim_a);
            let fb = comp_b.render_rgb24(&sim_b);
            assert_eq!(fa, fb, "frame divergence at tick {tick}");
        }
    }

    #[test]
    fn bottom_blank_rows_blanks_exact_trailing_scanlines() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let mut db = stack.load_database().expect("load sandbox db");
        db.maps
            .get_mut("clockwork_square")
            .expect("clockwork_square")
            .bottom_blank_rows = 16;
        let sim = WorldSim::new(db).expect("boot sim");
        let mut comp = SoftwareFrameCompositor::new(stack);
        let frame = comp.render_rgb24(&sim);

        let blank_start = (FRAME_HEIGHT - 16) * FRAME_WIDTH * 3;
        assert!(
            frame[blank_start..].iter().all(|&b| b == 0),
            "bottom 16 scanlines must be pure black"
        );
        assert!(
            frame[..blank_start].iter().any(|&b| b != 0),
            "visible scanlines above blanked region must be non-black"
        );
    }

    #[test]
    fn transparent_trigger_actor_draws_nothing_until_set_actor_sprite_runs() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let base_db = stack.load_database().expect("load sandbox db");

        let baseline_sim = WorldSim::new(base_db.clone()).expect("boot baseline");
        let mut comp_base = SoftwareFrameCompositor::from_tilesets(BTreeMap::new());
        let baseline_rgb = comp_base.render_rgb24(&baseline_sim);

        let mut db_with_trigger = base_db;
        db_with_trigger
            .maps
            .get_mut("clockwork_square")
            .expect("clockwork_square")
            .actors
            .push(pendulum_schema::ActorSpawn {
                id: "invisible_trigger".to_string(),
                name: "Invisible Trigger".to_string(),
                sprite: "trigger".to_string(),
                tile_x: 3,
                tile_y: 3,
                solid: false,
                tint: [0, 0, 0, 0],
            });
        let sim_trig = WorldSim::new(db_with_trigger).expect("boot with trigger");
        let mut comp_trig = SoftwareFrameCompositor::from_tilesets(BTreeMap::new());
        let trig_rgb = comp_trig.render_rgb24(&sim_trig);

        assert_eq!(
            baseline_rgb, trig_rgb,
            "zero-alpha trigger actor must not alter any rendered pixel"
        );
    }

    #[test]
    fn strict_compositor_reports_missing_and_corrupt_sheets() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let mut db = stack.load_database().expect("load sandbox db");
        let map = db
            .maps
            .get_mut("clockwork_square")
            .expect("clockwork_square");
        map.tileset = Some("nonexistent_tileset".to_string());
        if let Some(layer) = map.layers.first_mut() {
            layer.tileset = Some("nonexistent_tileset".to_string());
        }
        let sim = WorldSim::new(db).expect("boot sim");

        let mut lenient = SoftwareFrameCompositor::with_shared_stack(Arc::new(
            ContentStack::mount([&pack]).expect("mount lenient"),
        ));
        let _ = lenient.render_rgb24(&sim);
        assert!(lenient.asset_errors().is_empty());

        let mut strict =
            SoftwareFrameCompositor::with_shared_stack(Arc::new(stack)).with_strict_assets(true);
        let err = strict
            .render_rgb24_checked(&sim)
            .expect_err("strict compositor must fail when a referenced tileset is missing");
        assert!(
            err.iter().any(|e| e.contains("nonexistent_tileset")),
            "unexpected asset errors: {err:?}"
        );
    }

    #[test]
    fn actor_palette_and_priority_change_rendered_pixels() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = Arc::new(ContentStack::mount([&pack]).expect("mount sandbox"));
        let mut db = stack.load_database().expect("load sandbox db");
        let map = db
            .maps
            .get_mut("clockwork_square")
            .expect("clockwork_square");
        let spawn = map.spawns[0].clone();
        // Place two overlapping actors directly north of the player's default spawn so
        // facing up and pressing Confirm activates `actor_a` through normal input.
        let ax = spawn.tile_x;
        let ay = spawn.tile_y.saturating_sub(1);
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "actor_a".to_string(),
            name: "Actor A".to_string(),
            sprite: "missing_fallback_a".to_string(),
            tile_x: ax,
            tile_y: ay,
            solid: true,
            tint: [255, 60, 60, 255],
        });
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "actor_b".to_string(),
            name: "Actor B".to_string(),
            sprite: "missing_fallback_b".to_string(),
            tile_x: ax,
            tile_y: ay,
            solid: false,
            tint: [60, 60, 255, 255],
        });
        map.script = Some("prio_pal_test".to_string());
        db.scripts.insert(
            "prio_pal_test".to_string(),
            crate::script::ScriptProgram::parse(
                r#"handler init("clockwork_square") {
  face_player("up")
  set_actor_priority("actor_a", 34)
  set_actor_priority("actor_b", 51)
}
handler activate("actor_a") {
  set_actor_priority("actor_a", 59)
  set_actor_palette("actor_a", 2)
}
"#,
            )
            .expect("parse script"),
        );

        let mut sim = WorldSim::new(db).expect("boot sim");
        sim.tick(InputFrame::default());
        let mut comp = SoftwareFrameCompositor::with_shared_stack(stack);
        let before = comp.render_rgb24(&sim);

        // Activate `actor_a` via normal player Confirm input; `actor_a` now draws over
        // `actor_b` with palette slot 2 tinting, visibly altering rendered RGB24 pixels.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame::default());
        let after = comp.render_rgb24(&sim);
        assert_ne!(
            before, after,
            "set_actor_priority and set_actor_palette must visibly change rendered pixels"
        );
    }

    #[test]
    fn oam_priority_three_actor_draws_above_high_priority_bg_while_normal_draws_behind() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = Arc::new(ContentStack::mount([&pack]).expect("mount sandbox"));
        let mut db = stack.load_database().expect("load sandbox");

        // Place a bright red fallback actor directly under a high-priority (priority=true)
        // foreground tile on the entry map so BG1-high occludes normal sprites (OAM prio 2)
        // but OAM priority 3 (`0x33` = 51) draws cleanly in front of that tile.
        let map = db.maps.get_mut("clockwork_square").expect("entry map");
        let (ax, ay) = (6u16, 6u16);
        let tile_idx = usize::from(ay) * usize::from(map.width) + usize::from(ax);
        let base_tile = map
            .layers
            .first()
            .and_then(|l| l.tiles.iter().find(|t| t.tile > 0).copied())
            .expect("non-empty tile");
        let high_tile = pendulum_schema::TileCell {
            high_priority: true,
            ..base_tile
        };
        let mut high_tiles = vec![
            pendulum_schema::TileCell::default();
            usize::from(map.width) * usize::from(map.height)
        ];
        high_tiles[tile_idx] = high_tile;
        map.layers.push(pendulum_schema::MapLayer {
            name: "test_high_canopy".to_string(),
            z_order: 20,
            parallax_x: 1.0,
            parallax_y: 1.0,
            blend: BlendMode::Normal,
            opacity: 1.0,
            tileset: map.layers[0].tileset.clone(),
            tileset_bpp: map.layers[0].tileset_bpp,
            tiles: high_tiles,
            overlay: None,
        });
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "canopy_actor".to_string(),
            name: "Canopy Actor".to_string(),
            sprite: "missing_fallback_red".to_string(),
            tile_x: ax,
            tile_y: ay,
            solid: false,
            tint: [255, 0, 0, 255],
        });
        map.script = Some("prio3_bg_test".to_string());
        db.scripts.insert(
            "prio3_bg_test".to_string(),
            crate::script::ScriptProgram::parse(
                r#"handler init("clockwork_square") {
  camera_scroll(0, 0, 0)
  set_actor_priority("canopy_actor", 34)
}
handler activate("canopy_actor") {
  set_actor_priority("canopy_actor", 51)
}
"#,
            )
            .expect("parse script"),
        );

        let mut sim = WorldSim::new(db).expect("boot sim");
        sim.tick(InputFrame::default());
        let mut comp = SoftwareFrameCompositor::with_shared_stack(stack);
        let tile_px = usize::from(sim.current_map().tile_size);
        let sample_x = usize::from(ax) * tile_px + tile_px / 2;
        let sample_y = usize::from(ay) * tile_px + tile_px / 2;
        let px_off = (sample_y * FRAME_WIDTH + sample_x) * 3;

        let under_bg = comp.render_rgb24(&sim);
        let rgb_under = [under_bg[px_off], under_bg[px_off + 1], under_bg[px_off + 2]];

        // Raise actor to OAM priority 3 (`0x33` = 51): now draws above the high-priority tile.
        sim.actors
            .iter_mut()
            .find(|a| a.id == "canopy_actor")
            .unwrap()
            .sprite_priority = 0x33;
        let above_bg = comp.render_rgb24(&sim);
        let rgb_above = [above_bg[px_off], above_bg[px_off + 1], above_bg[px_off + 2]];

        assert_ne!(
            rgb_under, rgb_above,
            "OAM priority 3 (0x33) must render above high-priority BG tiles whereas OAM priority 2 (0x22) renders behind"
        );
        assert_eq!(
            rgb_above,
            [195, 0, 0],
            "expected actor's red fallback silhouette on top of high-priority BG"
        );
    }
}
