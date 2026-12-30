use std::collections::BTreeMap;

use bevy::asset::embedded_asset;
use bevy::camera::ScalingMode;
use bevy::prelude::*;
use bevy::sprite_render::Material2dPlugin;
use pendulum_core::{
    CombatantSide, Direction, OverlayPriorityLane, PpuPlaneFormat, TileSheet, TileSheetData,
    map_tileset_bpps, palette_cycle_signature, rasterize_map_planes_for_gpu_with_clocks,
    rasterize_overlay_planes_for_gpu_with_clocks, rasterize_sprite_sheet_rgba,
    render_portal_distortion_rgba, resolve_sprite_frame, tile_animation_signature,
};
use pendulum_schema::{BlendMode, LayerOverlaySpec, PaletteDef, SpriteAnimDef, SpriteFrame};

use crate::hdma_render::{
    PpuPlaneHdmaUniform, build_plane_hdma_uniform, camera_logical_size, pack_hdma_scanline_scrolls,
};
pub use crate::ppu_material::rgba_to_bevy_image;
use crate::ppu_material::{
    PpuColorMathMaterial, build_palette_lut_rgba, overlay_plane_to_bevy_image,
    palette_lut_to_bevy_image, plane_buffer_to_bevy_image,
};
use crate::world::{
    ActorSprite, BattleCombatantSprite, MainCamera, PartyFollowerSprite, PlayerSprite, SimResource,
    WorldSyncSet, ppu_scanline_offset_px,
};
pub use pendulum_core::decode_tile_sheet_png;

const PORTAL_TEX_SIZE: u32 = 128;
const PORTAL_Z: f32 = 30.0;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PpuSyncSet;

#[derive(Component)]
pub(crate) struct PpuPlaneEntity {
    parallax_x: f32,
    parallax_y: f32,
    base_x: f32,
    base_y: f32,
    width: f32,
    height: f32,
    indexed_palette: bool,
    material: Handle<PpuColorMathMaterial>,
}

#[derive(Component)]
struct PortalOverlay;

struct SpawnedPpuPlane {
    entity: Entity,
    image: Handle<Image>,
    width: u32,
    height: u32,
    format: PpuPlaneFormat,
    z: f32,
    parallax_x: f32,
    parallax_y: f32,
    blend: BlendMode,
}

struct CachedSpriteTexture {
    sheet: TileSheet,
    handle: Handle<Image>,
    last_palette_sig: u64,
}

pub(crate) struct SpawnedOverlayTexture {
    pub(crate) image: Handle<Image>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: PpuPlaneFormat,
    pub(crate) lane: OverlayPriorityLane,
    pub(crate) blend: BlendMode,
    pub(crate) opacity: f32,
    pub(crate) spec: LayerOverlaySpec,
}

#[derive(Resource, Default)]
pub(crate) struct PpuRenderState {
    rendered_pack_generation: u64,
    rendered_map_id: String,
    rendered_map_tile_revision: u64,
    last_palette_sig: u64,
    last_tile_anim_sig: u64,
    pub(crate) tilesets: BTreeMap<String, TileSheet>,
    sprite_handles: BTreeMap<String, CachedSpriteTexture>,
    planes: Vec<SpawnedPpuPlane>,
    pub(crate) overlay_planes: Vec<SpawnedOverlayTexture>,
    pub(crate) overlay_revision: u64,
    pub(crate) palette_lut_image: Option<Handle<Image>>,
    portal_image: Option<Handle<Image>>,
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "ppu_color_math.wgsl");

    app.add_plugins(Material2dPlugin::<PpuColorMathMaterial>::default())
        .init_resource::<PpuRenderState>()
        .add_systems(Startup, setup_portal_overlay)
        .add_systems(
            Update,
            (
                sync_map_ppu_planes.in_set(PpuSyncSet),
                sync_parallax_planes.after(WorldSyncSet).after(PpuSyncSet),
                sync_animated_sprites.after(WorldSyncSet),
                sync_portal_distortion.after(WorldSyncSet),
            ),
        );
}

fn ensure_palette_lut_handle(
    images: &mut Assets<Image>,
    state: &mut PpuRenderState,
    palette: Option<&PaletteDef>,
    tick: u64,
    refresh_bytes: bool,
) -> Handle<Image> {
    if let Some(handle) = state.palette_lut_image.clone() {
        if refresh_bytes && let Some(mut img) = images.get_mut(&handle) {
            img.data = Some(build_palette_lut_rgba(palette, tick));
        }
        return handle;
    }
    let handle = images.add(palette_lut_to_bevy_image(build_palette_lut_rgba(
        palette, tick,
    )));
    state.palette_lut_image = Some(handle.clone());
    handle
}

fn setup_portal_overlay(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<PpuRenderState>,
) {
    let _ = ensure_palette_lut_handle(&mut images, &mut state, None, 0, true);
    let blank = vec![0u8; (PORTAL_TEX_SIZE * PORTAL_TEX_SIZE * 4) as usize];
    let handle = images.add(rgba_to_bevy_image(PORTAL_TEX_SIZE, PORTAL_TEX_SIZE, blank));
    state.portal_image = Some(handle.clone());

    commands.spawn((
        PortalOverlay,
        Sprite {
            image: handle,
            custom_size: Some(Vec2::new(256.0, 256.0)),
            ..default()
        },
        Transform::from_xyz(0.0, 0.0, PORTAL_Z),
        Visibility::Hidden,
    ));
}

#[allow(clippy::too_many_arguments)]
fn sync_map_ppu_planes(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut color_math_materials: ResMut<Assets<PpuColorMathMaterial>>,
    mut state: ResMut<PpuRenderState>,
) {
    let map = sim_res.sim.current_map();
    let map_tile_revision = sim_res.sim.map_tile_revision();
    let palette = map
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));
    let sim_tick = sim_res.sim.tick_count();
    let pal_tick = sim_res.sim.palette_tick_for(palette);
    let pal_sig = palette_cycle_signature(palette, pal_tick);
    let anim_sig = tile_animation_signature(map, sim_tick);

    let pack_changed = state.rendered_pack_generation != sim_res.pack_generation
        || state.rendered_map_id.is_empty();
    let map_changed = state.rendered_map_id != map.id;
    let tiles_changed = state.rendered_map_tile_revision != map_tile_revision;
    let palette_changed = state.last_palette_sig != pal_sig;
    let anim_changed = state.last_tile_anim_sig != anim_sig;

    if !pack_changed && !map_changed && !tiles_changed && !palette_changed && !anim_changed {
        return;
    }

    let refresh_lut =
        pack_changed || map_changed || palette_changed || state.palette_lut_image.is_none();
    let lut_handle =
        ensure_palette_lut_handle(&mut images, &mut state, palette, pal_tick, refresh_lut);

    if !pack_changed
        && !map_changed
        && !tiles_changed
        && !anim_changed
        && (!state.planes.is_empty() || !state.overlay_planes.is_empty())
        && state
            .planes
            .iter()
            .all(|p| p.format == PpuPlaneFormat::IndexedPalette8)
        && state
            .overlay_planes
            .iter()
            .all(|p| p.format == PpuPlaneFormat::IndexedPalette8)
    {
        state.last_palette_sig = pal_sig;
        state.last_tile_anim_sig = anim_sig;
        return;
    }

    if pack_changed {
        state.tilesets.clear();
        state.sprite_handles.clear();
    }

    if pack_changed || map_changed {
        for (ts_id, bpp) in map_tileset_bpps(map) {
            if state.tilesets.contains_key(&ts_id) {
                continue;
            }
            let path = sim_res
                .stack
                .resolve_file(format!("tilesets/{ts_id}.png"))
                .or_else(|| sim_res.stack.resolve_file(&ts_id));
            if let Some(path) = path {
                match decode_tile_sheet_png(&path, bpp) {
                    Ok(sheet) => {
                        state.tilesets.insert(ts_id, sheet);
                    }
                    Err(err) => {
                        warn!(
                            "failed to decode tileset '{ts_id}' from {}: {err}",
                            path.display()
                        );
                    }
                }
            }
        }
    }

    let planes =
        rasterize_map_planes_for_gpu_with_clocks(map, palette, pal_tick, sim_tick, &state.tilesets);
    let overlay_planes = rasterize_overlay_planes_for_gpu_with_clocks(
        map,
        palette,
        pal_tick,
        sim_tick,
        &state.tilesets,
    );
    let tile_px = f32::from(map.tile_size);
    let base_x = f32::from(map.width) * tile_px * 0.5;
    let base_y = f32::from(map.height) * tile_px * 0.5;

    let layout_matches = !pack_changed
        && !map_changed
        && state.planes.len() == planes.len()
        && state.planes.iter().zip(&planes).all(|(old, new)| {
            old.width == new.width
                && old.height == new.height
                && old.format == new.format
                && old.blend == new.blend
                && (old.z - new.z).abs() < f32::EPSILON
                && (old.parallax_x - new.parallax_x).abs() < f32::EPSILON
                && (old.parallax_y - new.parallax_y).abs() < f32::EPSILON
        });

    if layout_matches {
        for (spawned, plane) in state.planes.iter().zip(planes) {
            if let Some(mut img) = images.get_mut(&spawned.image) {
                img.data = Some(plane.pixels);
            }
        }
    } else {
        for spawned in state.planes.drain(..) {
            commands.entity(spawned.entity).despawn();
        }
        for plane in planes {
            let is_indexed = plane.format == PpuPlaneFormat::IndexedPalette8;
            let handle = images.add(plane_buffer_to_bevy_image(&plane));
            let plane_w = plane.width as f32;
            let plane_h = plane.height as f32;
            let mesh = meshes.add(Rectangle::new(plane_w, plane_h));
            let mut hdma = PpuPlaneHdmaUniform::default();
            hdma.camera_window.z = if is_indexed { 1.0 } else { 0.0 };
            let material = color_math_materials.add(PpuColorMathMaterial {
                texture: handle.clone(),
                hdma,
                palette_lut: lut_handle.clone(),
                blend: plane.blend,
            });
            let plane_marker = PpuPlaneEntity {
                parallax_x: plane.parallax_x,
                parallax_y: plane.parallax_y,
                base_x,
                base_y,
                width: plane_w,
                height: plane_h,
                indexed_palette: is_indexed,
                material: material.clone(),
            };
            let entity = commands
                .spawn((
                    plane_marker,
                    Mesh2d(mesh),
                    MeshMaterial2d(material),
                    Transform::from_xyz(base_x, base_y, plane.z),
                ))
                .id();
            state.planes.push(SpawnedPpuPlane {
                entity,
                image: handle,
                width: plane.width,
                height: plane.height,
                format: plane.format,
                z: plane.z,
                parallax_x: plane.parallax_x,
                parallax_y: plane.parallax_y,
                blend: plane.blend,
            });
        }
    }

    let overlay_layout_matches = !pack_changed
        && !map_changed
        && state.overlay_planes.len() == overlay_planes.len()
        && state
            .overlay_planes
            .iter()
            .zip(&overlay_planes)
            .all(|(old, new)| {
                old.width == new.width
                    && old.height == new.height
                    && old.format == new.format
                    && old.lane == new.lane
                    && old.blend == new.blend
                    && (old.opacity - new.opacity).abs() < f32::EPSILON
                    && old.spec == new.spec
            });

    if overlay_layout_matches {
        for (spawned, plane) in state.overlay_planes.iter().zip(overlay_planes) {
            if let Some(mut img) = images.get_mut(&spawned.image) {
                img.data = Some(plane.pixels);
            }
        }
    } else {
        state.overlay_planes.clear();
        for plane in overlay_planes {
            let handle = images.add(overlay_plane_to_bevy_image(&plane));
            state.overlay_planes.push(SpawnedOverlayTexture {
                image: handle,
                width: plane.width,
                height: plane.height,
                format: plane.format,
                lane: plane.lane,
                blend: plane.blend,
                opacity: plane.opacity,
                spec: plane.spec,
            });
        }
        state.overlay_revision = state.overlay_revision.wrapping_add(1);
    }

    state.rendered_pack_generation = sim_res.pack_generation;
    state.rendered_map_id = map.id.clone();
    state.rendered_map_tile_revision = map_tile_revision;
    state.last_palette_sig = pal_sig;
    state.last_tile_anim_sig = anim_sig;
}

type CameraPosQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Projection, &'static Transform),
    (With<MainCamera>, Without<PpuPlaneEntity>),
>;
type ParallaxPlaneQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static PpuPlaneEntity,
        &'static mut Transform,
        &'static mut Visibility,
    ),
    Without<MainCamera>,
>;

fn parallax_plane_xy(
    base_x: f32,
    base_y: f32,
    parallax_x: f32,
    parallax_y: f32,
    cam_x: f32,
    cam_y: f32,
) -> (f32, f32) {
    (
        base_x + (cam_x - base_x) * (1.0 - parallax_x),
        base_y + (cam_y - base_y) * (1.0 - parallax_y),
    )
}

fn sync_parallax_planes(
    sim_res: Res<SimResource>,
    mut color_math_materials: ResMut<Assets<PpuColorMathMaterial>>,
    camera_q: CameraPosQuery,
    mut planes_q: ParallaxPlaneQuery,
) {
    let hide_for_mode7 = sim_res.sim.is_mode7_active();
    let scanline_offset = ppu_scanline_offset_px(hide_for_mode7);
    let cam_info = camera_q.single().ok().map(|(proj, tf)| {
        let (_, logical_h) = camera_logical_size(proj);
        (
            tf.translation.x,
            tf.translation.y,
            // Parallax follows the world camera before scanline selection.
            // HDMA below indexes the visible row after that selection.
            tf.translation.y + scanline_offset,
            logical_h,
        )
    });
    let packed_scrolls = (!hide_for_mode7)
        .then(|| sim_res.sim.active_hdma())
        .flatten()
        .and_then(|cfg| {
            let (packed, has_scroll) = pack_hdma_scanline_scrolls(cfg, sim_res.sim.tick_count());
            has_scroll.then_some(packed)
        });

    for (plane, mut tf, mut vis) in &mut planes_q {
        *vis = if hide_for_mode7 {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        let (cam_x, cam_y, cam_y_unshifted, logical_h) =
            cam_info.unwrap_or((plane.base_x, plane.base_y, plane.base_y, 224.0));
        if (plane.parallax_x - 1.0).abs() > f32::EPSILON
            || (plane.parallax_y - 1.0).abs() > f32::EPSILON
        {
            let (px, py) = parallax_plane_xy(
                plane.base_x,
                plane.base_y,
                plane.parallax_x,
                plane.parallax_y,
                cam_x,
                cam_y_unshifted,
            );
            tf.translation.x = px;
            tf.translation.y = py;
        }
        if let Some(mut mat) = color_math_materials.get_mut(&plane.material) {
            mat.hdma = build_plane_hdma_uniform(
                plane.width,
                plane.height,
                tf.translation.y,
                cam_y,
                logical_h,
                packed_scrolls.as_ref(),
                plane.indexed_palette,
            );
        }
    }
}

type PlayerAnimQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Sprite, &'static mut Transform),
    (
        With<PlayerSprite>,
        Without<ActorSprite>,
        Without<PartyFollowerSprite>,
        Without<BattleCombatantSprite>,
    ),
>;
type ActorAnimQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static ActorSprite,
        &'static mut Sprite,
        &'static mut Transform,
    ),
    (
        Without<PlayerSprite>,
        Without<PartyFollowerSprite>,
        Without<BattleCombatantSprite>,
    ),
>;
type FollowerAnimQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static PartyFollowerSprite,
        &'static mut Sprite,
        &'static mut Transform,
    ),
    (
        Without<PlayerSprite>,
        Without<ActorSprite>,
        Without<BattleCombatantSprite>,
    ),
>;
type BattleAnimQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattleCombatantSprite,
        &'static mut Sprite,
        &'static mut Transform,
    ),
    (
        Without<PlayerSprite>,
        Without<ActorSprite>,
        Without<PartyFollowerSprite>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_animated_sprites(
    sim_res: Res<SimResource>,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<PpuRenderState>,
    mut player_q: PlayerAnimQuery,
    mut actor_q: ActorAnimQuery,
    mut follower_q: FollowerAnimQuery,
    mut battle_q: BattleAnimQuery,
) {
    let tick = sim_res.sim.tick_count();
    let db = sim_res.sim.db();

    if let Ok((mut sprite, mut transform)) = player_q.single_mut() {
        let leader_sprite = sim_res
            .sim
            .party()
            .first()
            .and_then(|id| db.characters.get(id))
            .map(|c| c.sprite.as_str())
            .unwrap_or("sprites/hero");
        let clip = clip_for_motion(
            sim_res.sim.facing(),
            sim_res.sim.player_pos_px() != sim_res.sim.player_pos_interpolated_px(0.0),
        );
        if let Some(anim) = db.sprite_anims.get(leader_sprite).cloned() {
            apply_anim_to_sprite(
                &sim_res,
                &mut images,
                &mut state.sprite_handles,
                &anim,
                &clip,
                tick,
                &mut sprite,
                &mut transform,
            );
        }
    }

    for (marker, mut sprite, mut transform) in &mut actor_q {
        if let Some(actor) = sim_res.sim.actors().iter().find(|a| a.id == marker.id) {
            transform.translation.z = pendulum_core::ACTOR_BASE_Z
                + pendulum_core::actor_priority_z_offset(actor.sprite_priority);
            if let Some(anim) = db.sprite_anims.get(&actor.sprite).cloned() {
                let moving = actor.pos_px() != actor.pos_interpolated_px(0.0);
                if let Some(handle) =
                    ensure_sprite_image(&sim_res, &mut images, &mut state.sprite_handles, &anim)
                    && let Some(frame) = pendulum_core::resolve_actor_sprite_frame(
                        &anim,
                        actor.facing,
                        moving,
                        actor.anim_override,
                        actor.anim_looping,
                        actor.pose_override,
                        tick,
                    )
                {
                    let sprite_tint = pendulum_core::effective_actor_tint(
                        [255, 255, 255, 255],
                        actor.palette_override,
                    );
                    sprite.image = handle;
                    sprite.color = Color::srgba_u8(
                        sprite_tint[0],
                        sprite_tint[1],
                        sprite_tint[2],
                        sprite_tint[3],
                    );
                    sprite.flip_x = frame.flip_x;
                    sprite.flip_y = frame.flip_y;
                    sprite.rect = Some(Rect::new(
                        f32::from(frame.x),
                        f32::from(frame.y),
                        f32::from(frame.x.saturating_add(frame.width)),
                        f32::from(frame.y.saturating_add(frame.height)),
                    ));
                    sprite.custom_size =
                        Some(Vec2::new(f32::from(frame.width), f32::from(frame.height)));
                    let offset = sprite_frame_world_offset(frame);
                    transform.translation.x += offset.x;
                    transform.translation.y += offset.y;
                }
            } else {
                let eff_tint =
                    pendulum_core::effective_actor_tint(actor.tint, actor.palette_override);
                sprite.image = Handle::default();
                sprite.rect = None;
                sprite.color = Color::srgba_u8(eff_tint[0], eff_tint[1], eff_tint[2], eff_tint[3]);
            }
        }
    }

    for (marker, mut sprite, mut transform) in &mut follower_q {
        if let Some(follower) = sim_res.sim.followers().get(marker.index)
            && let Some(anim) = db.sprite_anims.get(&follower.sprite).cloned()
        {
            let clip = clip_for_motion(
                follower.facing,
                follower.pos_px() != follower.pos_interpolated_px(0.0),
            );
            apply_anim_to_sprite(
                &sim_res,
                &mut images,
                &mut state.sprite_handles,
                &anim,
                &clip,
                tick,
                &mut sprite,
                &mut transform,
            );
        }
    }

    if let Some(battle) = sim_res.sim.active_battle() {
        for (marker, mut sprite, mut transform) in &mut battle_q {
            let combatant = match marker.side {
                CombatantSide::Party => battle.party.get(marker.index),
                CombatantSide::Enemy => battle.enemies.get(marker.index),
            };
            if let Some(c) = combatant
                && let Some(anim) = db.sprite_anims.get(&c.sprite).cloned()
            {
                let moving = c.pos_px() != c.pos_interpolated_px(0.0);
                let dir = match marker.side {
                    CombatantSide::Party => Direction::Right,
                    CombatantSide::Enemy => Direction::Left,
                };
                let clip = clip_for_motion(dir, moving);
                apply_anim_to_sprite(
                    &sim_res,
                    &mut images,
                    &mut state.sprite_handles,
                    &anim,
                    &clip,
                    tick,
                    &mut sprite,
                    &mut transform,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_anim_to_sprite(
    sim_res: &SimResource,
    images: &mut Assets<Image>,
    sprite_handles: &mut BTreeMap<String, CachedSpriteTexture>,
    anim: &SpriteAnimDef,
    clip_name: &str,
    tick: u64,
    sprite: &mut Sprite,
    transform: &mut Transform,
) {
    let Some(handle) = ensure_sprite_image(sim_res, images, sprite_handles, anim) else {
        return;
    };
    let Some(frame) = resolve_sprite_frame(anim, clip_name, tick) else {
        return;
    };

    sprite.image = handle;
    sprite.color = Color::WHITE;
    sprite.flip_x = frame.flip_x;
    sprite.flip_y = frame.flip_y;
    sprite.rect = Some(Rect::new(
        f32::from(frame.x),
        f32::from(frame.y),
        f32::from(frame.x.saturating_add(frame.width)),
        f32::from(frame.y.saturating_add(frame.height)),
    ));
    sprite.custom_size = Some(Vec2::new(f32::from(frame.width), f32::from(frame.height)));

    let offset = sprite_frame_world_offset(frame);
    transform.translation.x += offset.x;
    transform.translation.y += offset.y;
}

fn sprite_frame_world_offset(frame: SpriteFrame) -> Vec2 {
    Vec2::new(f32::from(frame.offset_x), -f32::from(frame.offset_y))
}

fn refresh_cached_sprite_texture(
    cached: &mut CachedSpriteTexture,
    palette: Option<&PaletteDef>,
    tick: u64,
    images: &mut Assets<Image>,
) -> bool {
    if matches!(cached.sheet.data, TileSheetData::Rgba(_)) {
        return false;
    }
    let sig = palette_cycle_signature(palette, tick);
    if cached.last_palette_sig == sig {
        return false;
    }
    if let Some(mut img) = images.get_mut(&cached.handle) {
        img.data = Some(rasterize_sprite_sheet_rgba(&cached.sheet, palette, tick));
    }
    cached.last_palette_sig = sig;
    true
}

fn ensure_sprite_image(
    sim_res: &SimResource,
    images: &mut Assets<Image>,
    sprite_handles: &mut BTreeMap<String, CachedSpriteTexture>,
    anim: &SpriteAnimDef,
) -> Option<Handle<Image>> {
    let palette = anim
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));
    let pal_tick = sim_res.sim.palette_tick_for(palette);

    if let Some(cached) = sprite_handles.get_mut(&anim.id) {
        refresh_cached_sprite_texture(cached, palette, pal_tick, images);
        return Some(cached.handle.clone());
    }

    let path = sim_res.stack.resolve_file(&anim.sheet)?;
    let sheet = decode_tile_sheet_png(&path, 4).ok()?;
    let rgba = rasterize_sprite_sheet_rgba(&sheet, palette, pal_tick);
    let handle = images.add(rgba_to_bevy_image(sheet.width, sheet.height, rgba));
    let last_palette_sig = palette_cycle_signature(palette, pal_tick);
    sprite_handles.insert(
        anim.id.clone(),
        CachedSpriteTexture {
            sheet,
            handle: handle.clone(),
            last_palette_sig,
        },
    );
    Some(handle)
}

fn clip_for_motion(facing: Direction, moving: bool) -> String {
    let prefix = if moving { "walk" } else { "idle" };
    let dir = match facing {
        Direction::Up => "up",
        Direction::Down => "down",
        Direction::Left => "left",
        Direction::Right => "right",
    };
    format!("{prefix}_{dir}")
}

type PortalCameraQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Camera, &'static Projection, &'static Transform),
    (With<MainCamera>, Without<PortalOverlay>),
>;
type PortalSpriteQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut Sprite,
        &'static mut Visibility,
    ),
    (With<PortalOverlay>, Without<MainCamera>),
>;

fn portal_quad_world_size(
    logical_w: f32,
    logical_h: f32,
    viewport_phys_w: u32,
    viewport_phys_h: u32,
) -> Vec2 {
    let vp_w = viewport_phys_w.max(1) as f32;
    let vp_h = viewport_phys_h.max(1) as f32;
    let cover = vp_w.max(vp_h);
    Vec2::new(logical_w * (cover / vp_w), logical_h * (cover / vp_h))
}

fn sync_portal_distortion(
    sim_res: Res<SimResource>,
    state: Res<PpuRenderState>,
    mut images: ResMut<Assets<Image>>,
    camera_q: PortalCameraQuery,
    mut overlay_q: PortalSpriteQuery,
) {
    let Some(progress) = sim_res.sim.screen_effect().portal_progress() else {
        for (_, _, mut vis) in &mut overlay_q {
            *vis = Visibility::Hidden;
        }
        return;
    };

    let Ok((camera, projection, cam_tf)) = camera_q.single() else {
        return;
    };

    if let Some(handle) = &state.portal_image
        && let Some(mut img) = images.get_mut(handle)
    {
        img.data = Some(render_portal_distortion_rgba(
            PORTAL_TEX_SIZE,
            PORTAL_TEX_SIZE,
            progress,
            sim_res.sim.tick_count(),
        ));
    }

    let (logical_w, logical_h) = match projection {
        Projection::Orthographic(ortho) => match ortho.scaling_mode {
            ScalingMode::Fixed { width, height } => (width.max(1.0), height.max(1.0)),
            _ => (ortho.area.width().max(1.0), ortho.area.height().max(1.0)),
        },
        _ => (256.0, 224.0),
    };
    let (vp_w, vp_h) = camera
        .viewport
        .as_ref()
        .map(|vp| (vp.physical_size.x, vp.physical_size.y))
        .or_else(|| camera.physical_viewport_size().map(|s| (s.x, s.y)))
        .unwrap_or((
            logical_w.round().max(1.0) as u32,
            logical_h.round().max(1.0) as u32,
        ));
    let quad_size = portal_quad_world_size(logical_w, logical_h, vp_w, vp_h);

    for (mut tf, mut sprite, mut vis) in &mut overlay_q {
        tf.translation = Vec3::new(cam_tf.translation.x, cam_tf.translation.y, PORTAL_Z);
        sprite.custom_size = Some(quad_size);
        *vis = Visibility::Visible;
    }
}

#[cfg(test)]
mod tests {
    use pendulum_schema::Rgba8;

    use super::*;

    #[test]
    fn sprite_frame_offset_converts_snes_top_down_y_to_bevy_world_up() {
        let frame = SpriteFrame {
            x: 0,
            y: 0,
            width: 16,
            height: 24,
            offset_x: -8,
            offset_y: -16,
            flip_x: false,
            flip_y: false,
            duration_ticks: 5,
        };
        assert_eq!(sprite_frame_world_offset(frame), Vec2::new(-8.0, 16.0));
    }

    #[test]
    fn refreshes_cached_sprite_texture_when_palette_cycle_advances() {
        use pendulum_schema::PaletteCycle;

        let pal = PaletteDef {
            id: "spr_cycle".to_string(),
            colors: vec![
                Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                Rgba8 {
                    r: 10,
                    g: 20,
                    b: 30,
                    a: 255,
                },
                Rgba8 {
                    r: 200,
                    g: 40,
                    b: 50,
                    a: 255,
                },
            ],
            cycles: vec![PaletteCycle {
                start_index: 1,
                end_index: 2,
                interval_ticks: 6,
                reverse: false,
            }],
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };

        let sheet = TileSheet {
            width: 1,
            height: 1,
            data: TileSheetData::Indexed {
                indices: vec![1],
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        };

        let mut images = Assets::<Image>::default();
        let initial_rgba = rasterize_sprite_sheet_rgba(&sheet, Some(&pal), 0);
        let handle = images.add(rgba_to_bevy_image(1, 1, initial_rgba));
        let mut cached = CachedSpriteTexture {
            sheet,
            handle: handle.clone(),
            last_palette_sig: palette_cycle_signature(Some(&pal), 0),
        };

        // Unchanged cycle step -> no re-rasterization.
        assert!(!refresh_cached_sprite_texture(
            &mut cached,
            Some(&pal),
            5,
            &mut images
        ));
        assert_eq!(
            images.get(&handle).expect("img").data.as_deref(),
            Some(&[10u8, 20, 30, 255][..])
        );

        // Advancing onto tick 6 rotates palette indices 1..=2 and refreshes GPU image bytes.
        assert!(refresh_cached_sprite_texture(
            &mut cached,
            Some(&pal),
            6,
            &mut images
        ));
        assert_eq!(
            images.get(&handle).expect("img").data.as_deref(),
            Some(&[200u8, 40, 50, 255][..])
        );
    }

    #[test]
    fn portal_quad_world_size_preserves_square_display_aspect_across_viewports() {
        use pendulum_core::compute_viewport;
        use pendulum_schema::{AspectMode, ScalingFilter};

        let assert_square_and_covering = |logical_w: f32, logical_h: f32, vp_w: u32, vp_h: u32| {
            let size = portal_quad_world_size(logical_w, logical_h, vp_w, vp_h);
            assert!(
                size.x >= logical_w - 1e-4 && size.y >= logical_h - 1e-4,
                "portal quad {size:?} must cover logical viewport ({logical_w}, {logical_h})"
            );
            let phys_w = (size.x / logical_w) * (vp_w as f32);
            let phys_h = (size.y / logical_h) * (vp_h as f32);
            assert!(
                (phys_w - phys_h).abs() < 1e-3,
                "expected 1:1 physical aspect, got {phys_w}x{phys_h}"
            );
        };

        let square = compute_viewport(
            1280,
            720,
            512,
            512,
            AspectMode::FourByThreeSquare,
            ScalingFilter::SharpBilinear,
        );
        assert_square_and_covering(
            square.logical_width,
            square.logical_height,
            square.output_rect.width,
            square.output_rect.height,
        );

        let crt = compute_viewport(
            1280,
            800,
            512,
            512,
            AspectMode::FourByThreeSnesCrt,
            ScalingFilter::Integer,
        );
        assert_square_and_covering(
            crt.logical_width,
            crt.logical_height,
            crt.output_rect.width,
            crt.output_rect.height,
        );

        let wide = compute_viewport(
            1280,
            720,
            640,
            512,
            AspectMode::Widescreen,
            ScalingFilter::SharpBilinear,
        );
        assert_square_and_covering(
            wide.logical_width,
            wide.logical_height,
            wide.output_rect.width,
            wide.output_rect.height,
        );

        // Tall portrait viewport (vp_h > vp_w).
        assert_square_and_covering(256.0, 224.0, 720, 1280);
    }

    #[test]
    fn gpu_palette_cycle_updates_only_palette_lut_when_planes_are_indexed() {
        use std::path::Path;

        use pendulum_core::ContentStack;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let sim = pendulum_core::WorldSim::new(db).expect("boot sandbox");

        let mut app = App::new();
        app.insert_resource(Assets::<Image>::default());
        app.insert_resource(Assets::<Mesh>::default());
        app.insert_resource(Assets::<PpuColorMathMaterial>::default());
        app.init_resource::<PpuRenderState>();
        app.insert_resource(SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "clockwork_square".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        });
        app.add_systems(Update, sync_map_ppu_planes);

        // Tick 0: spawns indexed PPU planes and writes tick-0 palette LUT.
        app.update();
        let lut_handle = app
            .world()
            .resource::<PpuRenderState>()
            .palette_lut_image
            .clone()
            .expect("palette LUT image");
        let lut_tick0 = app
            .world()
            .resource::<Assets<Image>>()
            .get(&lut_handle)
            .and_then(|img| img.data.clone())
            .expect("lut tick0 data");
        let (plane_img_handle, initial_plane_bytes) = {
            let state = app.world().resource::<PpuRenderState>();
            assert!(!state.planes.is_empty());
            assert!(
                state
                    .planes
                    .iter()
                    .all(|p| p.format == PpuPlaneFormat::IndexedPalette8)
            );
            let h = state.planes[0].image.clone();
            let data = app
                .world()
                .resource::<Assets<Image>>()
                .get(&h)
                .and_then(|img| img.data.clone())
                .expect("plane0 bytes");
            (h, data)
        };

        // Advance to tick 18 (palette cycle interval = 18; tile_animations stay at tick 0..30).
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..18 {
                sim_res.sim.tick(pendulum_core::InputFrame::default());
            }
            assert_eq!(sim_res.sim.tick_count(), 18);
        }
        app.update();

        let lut_tick18 = app
            .world()
            .resource::<Assets<Image>>()
            .get(&lut_handle)
            .and_then(|img| img.data.clone())
            .expect("lut tick18 data");
        assert_ne!(lut_tick0, lut_tick18, "palette LUT must update on tick 18");
        let plane_bytes_tick18 = app
            .world()
            .resource::<Assets<Image>>()
            .get(&plane_img_handle)
            .and_then(|img| img.data.clone())
            .expect("plane0 bytes after palette cycle");
        assert_eq!(
            plane_bytes_tick18, initial_plane_bytes,
            "palette cycle alone must not re-rasterize indexed plane pixels"
        );

        // Advance to tick 30 (clockwork_square tile 3 -> tile 2 transition on bg2).
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..12 {
                sim_res.sim.tick(pendulum_core::InputFrame::default());
            }
            assert_eq!(sim_res.sim.tick_count(), 30);
        }
        app.update();

        let plane_bytes_tick30 = app
            .world()
            .resource::<Assets<Image>>()
            .get(&plane_img_handle)
            .and_then(|img| img.data.clone())
            .expect("plane0 bytes after tile animation frame");
        assert_ne!(
            plane_bytes_tick30, initial_plane_bytes,
            "tile animation transition must re-rasterize indexed plane indices"
        );
    }

    #[test]
    fn parallax_plane_uses_unshifted_camera_y_so_every_layer_gets_full_scanline_shift() {
        let base_x = 128.0;
        let base_y = 128.0;
        let plane_h = 256.0;
        let logical_h = 224.0;
        let cam_x = 128.0;
        let cam_y_unshifted = 144.0;
        let cam_y_shifted = cam_y_unshifted - crate::world::PPU_BG_SCANLINE_OFFSET_PX;

        for parallax_y in [0.0_f32, 0.25, 0.5, 1.0, 1.5] {
            let (px, py) =
                parallax_plane_xy(base_x, base_y, 1.0, parallax_y, cam_x, cam_y_unshifted);
            assert!((px - base_x).abs() < 1e-6);
            let expected_py = base_y + (cam_y_unshifted - base_y) * (1.0 - parallax_y);
            assert!((py - expected_py).abs() < 1e-6);

            let plane_top = py + plane_h * 0.5;
            let unshifted_vofs = plane_top - (cam_y_unshifted + logical_h * 0.5);
            let shifted_vofs = plane_top - (cam_y_shifted + logical_h * 0.5);
            assert!(
                (shifted_vofs - (unshifted_vofs + 1.0)).abs() < 1e-6,
                "parallax_y={parallax_y} must receive exact +1.0 scanline shift"
            );
        }
    }

    #[test]
    fn sync_parallax_planes_preserves_unshifted_parallax_and_hdma_scanline_alignment() {
        use std::path::Path;

        use pendulum_core::{ContentStack, sample_hdma_table};

        use crate::hdma_render::apply_plane_hdma_uv;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = pendulum_core::WorldSim::new(db).expect("boot sandbox");
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter overworld with water_shimmer HDMA");
        assert!(!sim.is_mode7_active());
        let hdma_cfg = sim
            .active_hdma()
            .cloned()
            .expect("overworld has active HDMA");
        let table = sample_hdma_table(&hdma_cfg, sim.tick_count());

        let mut app = App::new();
        app.insert_resource(Assets::<PpuColorMathMaterial>::default());
        app.insert_resource(SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "clockwork_overworld".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        });
        app.add_systems(Update, sync_parallax_planes);

        let base_x = 256.0;
        let base_y = 256.0;
        let cam_y_unshifted = 300.0;
        let cam_y_shifted = cam_y_unshifted - crate::world::PPU_BG_SCANLINE_OFFSET_PX;
        app.world_mut().spawn((
            MainCamera,
            Projection::Orthographic(OrthographicProjection {
                scaling_mode: ScalingMode::Fixed {
                    width: 256.0,
                    height: 224.0,
                },
                ..OrthographicProjection::default_2d()
            }),
            Transform::from_xyz(280.0, cam_y_shifted, 0.0),
        ));

        let mat_handle = app
            .world_mut()
            .resource_mut::<Assets<PpuColorMathMaterial>>()
            .add(PpuColorMathMaterial {
                texture: Handle::default(),
                hdma: PpuPlaneHdmaUniform::default(),
                palette_lut: Handle::default(),
                blend: BlendMode::Normal,
            });
        let plane_entity = app
            .world_mut()
            .spawn((
                PpuPlaneEntity {
                    parallax_x: 0.5,
                    parallax_y: 0.5,
                    base_x,
                    base_y,
                    width: 512.0,
                    height: 512.0,
                    indexed_palette: true,
                    material: mat_handle.clone(),
                },
                Transform::from_xyz(base_x, base_y, 0.0),
                Visibility::Inherited,
            ))
            .id();

        app.update();

        let plane_tf = app
            .world()
            .get::<Transform>(plane_entity)
            .expect("plane transform");
        assert!((plane_tf.translation.x - 268.0).abs() < 1e-6);
        assert!(
            (plane_tf.translation.y - 278.0).abs() < 1e-6,
            "parallax Y must use unshifted camera center (278.0), not shifted (277.5)"
        );

        let mat = app
            .world()
            .resource::<Assets<PpuColorMathMaterial>>()
            .get(&mat_handle)
            .expect("material");
        let plane_top_y = plane_tf.translation.y + 256.0;
        let cam_top_y = cam_y_shifted + 112.0;
        assert!((mat.hdma.plane_viewport.z - plane_top_y).abs() < 1e-6);
        assert!((mat.hdma.plane_viewport.w - cam_top_y).abs() < 1e-6);

        for screen_row in [0usize, 56, 112, 223] {
            let world_y = cam_top_y - (screen_row as f32 + 0.5);
            let uv_y = (plane_top_y - world_y) / 512.0;
            let shifted_uv = apply_plane_hdma_uv(Vec2::new(0.5, uv_y), &mat.hdma);
            let expected_u = 0.5 + table[screen_row].scroll_x_px / 512.0;
            assert!(
                (shifted_uv.x - expected_u).abs() < 1e-6,
                "screen row {screen_row} must sample HDMA line {screen_row}"
            );
        }
    }

    #[test]
    fn gpu_opt_in_map_entry_palette_keyframes_delay_reset_and_pause() {
        use std::path::Path;

        use pendulum_core::ContentStack;
        use pendulum_schema::PaletteKeyframeAnim;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let mut db = stack.load_database().expect("load sandbox db");

        let base_c = Rgba8 {
            r: 14,
            g: 28,
            b: 42,
            a: 255,
        };
        let f0_c = Rgba8 {
            r: 40,
            g: 90,
            b: 140,
            a: 255,
        };
        let f1_c = Rgba8 {
            r: 70,
            g: 120,
            b: 170,
            a: 255,
        };
        let f2_c = Rgba8 {
            r: 100,
            g: 150,
            b: 200,
            a: 255,
        };
        let f3_c = Rgba8 {
            r: 130,
            g: 180,
            b: 230,
            a: 255,
        };

        let ow_pal_id = db.maps["clockwork_overworld"]
            .palette
            .clone()
            .expect("overworld palette id");
        let ow_pal = db
            .palettes
            .get_mut(&ow_pal_id)
            .expect("overworld palette def");
        if ow_pal.colors.len() < 48 {
            ow_pal.colors.resize(48, base_c);
        }
        ow_pal.colors[33] = base_c;
        ow_pal.cycles.clear();
        ow_pal.keyframes = vec![PaletteKeyframeAnim {
            start_index: 33,
            interval_ticks: 10,
            initial_delay_ticks: 10,
            frames: vec![vec![f0_c], vec![f1_c], vec![f2_c], vec![f3_c]],
        }];
        ow_pal.reset_on_map_enter = true;

        let mut sim = pendulum_core::WorldSim::new(db).expect("boot sandbox");
        for _ in 0..47 {
            sim.tick(pendulum_core::InputFrame::default());
        }
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter overworld");

        let mut app = App::new();
        app.insert_resource(Assets::<Image>::default());
        app.insert_resource(Assets::<Mesh>::default());
        app.insert_resource(Assets::<PpuColorMathMaterial>::default());
        app.init_resource::<PpuRenderState>();
        app.insert_resource(SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "clockwork_overworld".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        });
        app.add_systems(Update, sync_map_ppu_planes);

        let lut_color_33 = |app: &App, handle: &Handle<Image>| -> [u8; 4] {
            let data = app
                .world()
                .resource::<Assets<Image>>()
                .get(handle)
                .and_then(|img| img.data.as_ref())
                .expect("lut bytes");
            [
                data[33 * 4],
                data[33 * 4 + 1],
                data[33 * 4 + 2],
                data[33 * 4 + 3],
            ]
        };

        // Entry (`tick = 47, map_tick = 0`): base color, not drifted by prior indoor ticks.
        app.update();
        let lut_handle = app
            .world()
            .resource::<PpuRenderState>()
            .palette_lut_image
            .clone()
            .expect("lut handle");
        let plane_handle = app.world().resource::<PpuRenderState>().planes[0]
            .image
            .clone();
        let initial_plane = app
            .world()
            .resource::<Assets<Image>>()
            .get(&plane_handle)
            .and_then(|img| img.data.clone())
            .expect("initial plane");
        assert_eq!(lut_color_33(&app, &lut_handle), [14, 28, 42, 255]);

        // Pre-delay tick 9 still holds base color.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..9 {
                sim_res.sim.tick(pendulum_core::InputFrame::default());
            }
        }
        app.update();
        assert_eq!(lut_color_33(&app, &lut_handle), [14, 28, 42, 255]);

        // Tick 10 activates frame 0 and updates only the palette LUT (no plane re-rasterization).
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res.sim.tick(pendulum_core::InputFrame::default());
        }
        app.update();
        assert_eq!(lut_color_33(&app, &lut_handle), [40, 90, 140, 255]);
        let plane_after_kf = app
            .world()
            .resource::<Assets<Image>>()
            .get(&plane_handle)
            .and_then(|img| img.data.clone())
            .expect("plane after keyframe");
        assert_eq!(plane_after_kf, initial_plane);

        // Advance to `map_tick = 56` (frame 0), pause across menu updates, then advance 67 to `123` (frame 3).
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..46 {
                sim_res.sim.tick(pendulum_core::InputFrame::default());
            }
        }
        app.update();
        assert_eq!(lut_color_33(&app, &lut_handle), [40, 90, 140, 255]);
        // Menu open pauses `sim.tick()`; rendering updates preserve exact LUT color.
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(lut_color_33(&app, &lut_handle), [40, 90, 140, 255]);
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..67 {
                sim_res.sim.tick(pendulum_core::InputFrame::default());
            }
        }
        app.update();
        assert_eq!(lut_color_33(&app, &lut_handle), [130, 180, 230, 255]);

        // Exiting to indoor map and re-entering overworld resets phase to base color at `map_tick = 0`.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("clockwork_square", Some("default"))
                .expect("exit overworld");
        }
        app.update();
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("clockwork_overworld", Some("from_square"))
                .expect("re-enter overworld");
        }
        app.update();
        assert_eq!(lut_color_33(&app, &lut_handle), [14, 28, 42, 255]);
    }
}
