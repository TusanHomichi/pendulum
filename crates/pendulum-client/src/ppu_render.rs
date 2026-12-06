use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;

use bevy::asset::{AssetPath, RenderAssetUsages, embedded_asset, embedded_path};
use bevy::camera::ScalingMode;
use bevy::image::ImageSampler;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, BlendComponent, BlendFactor, BlendOperation, BlendState, Extent3d,
    RenderPipelineDescriptor, SpecializedMeshPipelineError, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{
    AlphaMode2d, Material2d, Material2dKey, Material2dPipeline, Material2dPlugin,
};
use pendulum_core::{
    CombatantSide, Direction, TileSheet, TileSheetData, palette_cycle_signature,
    rasterize_map_planes, rasterize_sprite_sheet_rgba, render_portal_distortion_rgba,
    resolve_sprite_frame,
};
use pendulum_schema::{BlendMode, PaletteDef, Rgba8, SpriteAnimDef, SpriteFrame};

use crate::hdma_render::{
    PpuPlaneHdmaUniform, build_plane_hdma_uniform, camera_logical_size, pack_hdma_scanline_scrolls,
};
use crate::world::{
    ActorSprite, BattleCombatantSprite, MainCamera, PartyFollowerSprite, PlayerSprite, SimResource,
    WorldSyncSet,
};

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
    material: Handle<PpuColorMathMaterial>,
}

#[derive(Component)]
struct PortalOverlay;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GpuColorMathOp {
    Blend,
    Additive,
    Subtractive,
}

impl From<BlendMode> for GpuColorMathOp {
    fn from(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Additive => Self::Additive,
            BlendMode::Subtractive => Self::Subtractive,
            BlendMode::Normal | BlendMode::AlphaHalf => Self::Blend,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PpuColorMathKey {
    op: GpuColorMathOp,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(PpuColorMathKey)]
struct PpuColorMathMaterial {
    #[texture(0)]
    #[sampler(1)]
    texture: Handle<Image>,
    #[uniform(2)]
    hdma: PpuPlaneHdmaUniform,
    blend: BlendMode,
}

impl From<&PpuColorMathMaterial> for PpuColorMathKey {
    fn from(material: &PpuColorMathMaterial) -> Self {
        Self {
            op: GpuColorMathOp::from(material.blend),
        }
    }
}

impl Material2d for PpuColorMathMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("ppu_color_math.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }

    fn specialize(
        _pipeline: &Material2dPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        key: Material2dKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        let blend_mode = match key.bind_group_data.op {
            GpuColorMathOp::Blend => BlendMode::Normal,
            GpuColorMathOp::Additive => BlendMode::Additive,
            GpuColorMathOp::Subtractive => BlendMode::Subtractive,
        };
        if let Some(fragment) = &mut descriptor.fragment {
            for target in fragment.targets.iter_mut().flatten() {
                target.blend = Some(blend_state_for_mode(blend_mode));
            }
        }
        Ok(())
    }
}

fn blend_state_for_mode(mode: BlendMode) -> BlendState {
    match mode {
        BlendMode::Additive => BlendState {
            color: BlendComponent {
                src_factor: BlendFactor::SrcAlpha,
                dst_factor: BlendFactor::One,
                operation: BlendOperation::Add,
            },
            alpha: BlendComponent::OVER,
        },
        BlendMode::Subtractive => BlendState {
            color: BlendComponent {
                src_factor: BlendFactor::SrcAlpha,
                dst_factor: BlendFactor::One,
                operation: BlendOperation::ReverseSubtract,
            },
            alpha: BlendComponent::OVER,
        },
        BlendMode::Normal | BlendMode::AlphaHalf => BlendState::ALPHA_BLENDING,
    }
}

struct SpawnedPpuPlane {
    entity: Entity,
    image: Handle<Image>,
    width: u32,
    height: u32,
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

#[derive(Resource, Default)]
pub(crate) struct PpuRenderState {
    rendered_pack_generation: u64,
    rendered_map_id: String,
    last_palette_sig: u64,
    pub(crate) tilesets: BTreeMap<String, TileSheet>,
    sprite_handles: BTreeMap<String, CachedSpriteTexture>,
    planes: Vec<SpawnedPpuPlane>,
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

fn setup_portal_overlay(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<PpuRenderState>,
) {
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
    let palette = map
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));
    let tick = sim_res.sim.tick_count();
    let pal_sig = palette_cycle_signature(palette, tick);

    let pack_changed = state.rendered_pack_generation != sim_res.pack_generation
        || state.rendered_map_id.is_empty();
    let map_changed = state.rendered_map_id != map.id;
    let palette_changed = state.last_palette_sig != pal_sig;

    if !pack_changed && !map_changed && !palette_changed {
        return;
    }

    if pack_changed {
        state.tilesets.clear();
        state.sprite_handles.clear();
    }

    if pack_changed || map_changed {
        let mut needed_tilesets: BTreeSet<String> = BTreeSet::new();
        if let Some(id) = &map.tileset {
            needed_tilesets.insert(id.clone());
        }
        for layer in &map.layers {
            if let Some(id) = &layer.tileset {
                needed_tilesets.insert(id.clone());
            }
        }
        for ts_id in needed_tilesets {
            if state.tilesets.contains_key(&ts_id) {
                continue;
            }
            let path = sim_res
                .stack
                .resolve_file(format!("assets/tilesets/{ts_id}.png"))
                .or_else(|| sim_res.stack.resolve_file(&ts_id));
            if let Some(path) = path {
                let bpp = if ts_id.contains("_l3_") { 2 } else { 4 };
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

    let planes = rasterize_map_planes(map, palette, tick, &state.tilesets);
    let tile_px = f32::from(map.tile_size);
    let base_x = f32::from(map.width) * tile_px * 0.5;
    let base_y = f32::from(map.height) * tile_px * 0.5;

    let layout_matches = !pack_changed
        && !map_changed
        && state.planes.len() == planes.len()
        && state.planes.iter().zip(&planes).all(|(old, new)| {
            old.width == new.width
                && old.height == new.height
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
            let handle = images.add(rgba_to_bevy_image(plane.width, plane.height, plane.pixels));
            let plane_w = plane.width as f32;
            let plane_h = plane.height as f32;
            let mesh = meshes.add(Rectangle::new(plane_w, plane_h));
            let material = color_math_materials.add(PpuColorMathMaterial {
                texture: handle.clone(),
                hdma: PpuPlaneHdmaUniform::default(),
                blend: plane.blend,
            });
            let plane_marker = PpuPlaneEntity {
                parallax_x: plane.parallax_x,
                parallax_y: plane.parallax_y,
                base_x,
                base_y,
                width: plane_w,
                height: plane_h,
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
                z: plane.z,
                parallax_x: plane.parallax_x,
                parallax_y: plane.parallax_y,
                blend: plane.blend,
            });
        }
    }

    state.rendered_pack_generation = sim_res.pack_generation;
    state.rendered_map_id = map.id.clone();
    state.last_palette_sig = pal_sig;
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

fn sync_parallax_planes(
    sim_res: Res<SimResource>,
    mut color_math_materials: ResMut<Assets<PpuColorMathMaterial>>,
    camera_q: CameraPosQuery,
    mut planes_q: ParallaxPlaneQuery,
) {
    let hide_for_mode7 = sim_res.sim.is_mode7_active();
    let cam_info = camera_q.single().ok().map(|(proj, tf)| {
        let (_, logical_h) = camera_logical_size(proj);
        (tf.translation.x, tf.translation.y, logical_h)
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
        let (cam_x, cam_y, logical_h) = cam_info.unwrap_or((plane.base_x, plane.base_y, 224.0));
        if (plane.parallax_x - 1.0).abs() > f32::EPSILON
            || (plane.parallax_y - 1.0).abs() > f32::EPSILON
        {
            tf.translation.x = plane.base_x + (cam_x - plane.base_x) * (1.0 - plane.parallax_x);
            tf.translation.y = plane.base_y + (cam_y - plane.base_y) * (1.0 - plane.parallax_y);
        }
        if let Some(mut mat) = color_math_materials.get_mut(&plane.material) {
            mat.hdma = build_plane_hdma_uniform(
                plane.width,
                plane.height,
                tf.translation.y,
                cam_y,
                logical_h,
                packed_scrolls.as_ref(),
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
        if let Some(actor) = sim_res.sim.actors().iter().find(|a| a.id == marker.id)
            && let Some(anim) = db.sprite_anims.get(&actor.sprite).cloned()
        {
            let clip = clip_for_motion(
                actor.facing,
                actor.pos_px() != actor.pos_interpolated_px(0.0),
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
    let Some(handle) = ensure_sprite_image(sim_res, images, sprite_handles, anim, tick) else {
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
    tick: u64,
) -> Option<Handle<Image>> {
    let palette = anim
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));

    if let Some(cached) = sprite_handles.get_mut(&anim.id) {
        refresh_cached_sprite_texture(cached, palette, tick, images);
        return Some(cached.handle.clone());
    }

    let path = sim_res.stack.resolve_file(&anim.sheet)?;
    let sheet = decode_tile_sheet_png(&path, 4).ok()?;
    let rgba = rasterize_sprite_sheet_rgba(&sheet, palette, tick);
    let handle = images.add(rgba_to_bevy_image(sheet.width, sheet.height, rgba));
    let last_palette_sig = palette_cycle_signature(palette, tick);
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

/// Decodes an indexed-color (`PLTE` + `tRNS`) or direct RGBA PNG file into a [`TileSheet`].
pub fn decode_tile_sheet_png(path: &Path, bpp: u8) -> Result<TileSheet, String> {
    let bytes = fs::read(path).map_err(|err| format!("read {}: {err}", path.display()))?;

    let mut id_decoder = png::Decoder::new(Cursor::new(&bytes));
    id_decoder.set_transformations(png::Transformations::IDENTITY);
    let mut id_reader = id_decoder
        .read_info()
        .map_err(|err| format!("read PNG header {}: {err}", path.display()))?;

    let (width, height, bit_depth, color_type, fallback_palette) = {
        let info = id_reader.info();
        let palette = if info.color_type == png::ColorType::Indexed {
            decode_plte_trns(info.palette.as_deref(), info.trns.as_deref())
        } else {
            Vec::new()
        };
        (
            info.width,
            info.height,
            info.bit_depth,
            info.color_type,
            palette,
        )
    };

    if color_type == png::ColorType::Indexed {
        let buf_len = id_reader
            .output_buffer_size()
            .ok_or_else(|| format!("{}: unknown PNG output buffer size", path.display()))?;
        let mut raw = vec![0u8; buf_len];
        let frame_info = id_reader
            .next_frame(&mut raw)
            .map_err(|err| format!("decode PNG pixels {}: {err}", path.display()))?;
        let indices =
            unpack_indexed_pixels(&raw[..frame_info.buffer_size()], width, height, bit_depth)?;
        return Ok(TileSheet {
            width,
            height,
            data: TileSheetData::Indexed {
                indices,
                bpp,
                fallback_palette,
            },
        });
    }

    let mut rgba_decoder = png::Decoder::new(Cursor::new(&bytes));
    rgba_decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = rgba_decoder
        .read_info()
        .map_err(|err| format!("read PNG header {}: {err}", path.display()))?;
    let buf_len = reader
        .output_buffer_size()
        .ok_or_else(|| format!("{}: unknown PNG output buffer size", path.display()))?;
    let mut raw = vec![0u8; buf_len];
    let frame_info = reader
        .next_frame(&mut raw)
        .map_err(|err| format!("decode PNG pixels {}: {err}", path.display()))?;
    let frame_bytes = &raw[..frame_info.buffer_size()];
    let pixel_count = (frame_info.width as usize).saturating_mul(frame_info.height as usize);
    let pixels = match frame_info.color_type {
        png::ColorType::Rgba => frame_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[1],
                b: c[2],
                a: c[3],
            })
            .collect(),
        png::ColorType::Rgb => frame_bytes
            .as_chunks::<3>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[1],
                b: c[2],
                a: 255,
            })
            .collect(),
        png::ColorType::GrayscaleAlpha => frame_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[0],
                b: c[0],
                a: c[1],
            })
            .collect(),
        png::ColorType::Grayscale => frame_bytes
            .iter()
            .take(pixel_count)
            .map(|&v| Rgba8 {
                r: v,
                g: v,
                b: v,
                a: 255,
            })
            .collect(),
        other => {
            return Err(format!(
                "{}: unsupported PNG color type {:?}",
                path.display(),
                other
            ));
        }
    };

    Ok(TileSheet {
        width: frame_info.width,
        height: frame_info.height,
        data: TileSheetData::Rgba(pixels),
    })
}

fn decode_plte_trns(plte: Option<&[u8]>, trns: Option<&[u8]>) -> Vec<Rgba8> {
    let Some(plte) = plte else {
        return Vec::new();
    };
    plte.as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .map(|(idx, rgb)| {
            let default_alpha = if idx == 0 { 0 } else { 255 };
            let alpha = trns
                .and_then(|t| t.get(idx))
                .copied()
                .unwrap_or(default_alpha);
            Rgba8 {
                r: rgb[0],
                g: rgb[1],
                b: rgb[2],
                a: alpha,
            }
        })
        .collect()
}

fn unpack_indexed_pixels(
    raw: &[u8],
    width: u32,
    height: u32,
    bit_depth: png::BitDepth,
) -> Result<Vec<u8>, String> {
    let w = usize::try_from(width).map_err(|_| "PNG width overflow".to_string())?;
    let h = usize::try_from(height).map_err(|_| "PNG height overflow".to_string())?;
    let expected = w
        .checked_mul(h)
        .ok_or_else(|| "PNG pixel count overflow".to_string())?;

    match bit_depth {
        png::BitDepth::Eight => {
            if raw.len() < expected {
                return Err(format!(
                    "PNG pixel buffer too short: {} < {expected}",
                    raw.len()
                ));
            }
            Ok(raw[..expected].to_vec())
        }
        png::BitDepth::Four | png::BitDepth::Two | png::BitDepth::One => {
            let bits_per_pixel = match bit_depth {
                png::BitDepth::Four => 4usize,
                png::BitDepth::Two => 2usize,
                png::BitDepth::One => 1usize,
                _ => unreachable!(),
            };
            let mask = (1u8 << bits_per_pixel) - 1;
            let row_bytes = (w * bits_per_pixel).div_ceil(8);
            if raw.len() < row_bytes * h {
                return Err(format!(
                    "packed indexed PNG buffer too short: {} < {}",
                    raw.len(),
                    row_bytes * h
                ));
            }
            let mut out = Vec::with_capacity(expected);
            for row in raw.chunks_exact(row_bytes).take(h) {
                for x in 0..w {
                    let bit_offset = x * bits_per_pixel;
                    let byte = row[bit_offset / 8];
                    let shift = 8 - bits_per_pixel - (bit_offset % 8);
                    out.push((byte >> shift) & mask);
                }
            }
            Ok(out)
        }
        other => Err(format!("unsupported indexed PNG bit depth: {other:?}")),
    }
}

pub fn rgba_to_bevy_image(width: u32, height: u32, rgba: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::nearest();
    image
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn decodes_indexed_png_with_palette_and_transparency() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("pendulum-ppu-test-{nanos}.png"));

        let indices = vec![0, 1, 2, 1, 0, 2, 1, 0];
        let palette_rgb = [0u8, 0, 0, 250, 80, 40, 20, 180, 220];
        let trns = [0u8, 255, 160];

        {
            let file = File::create(&path).expect("create temp png");
            let mut encoder = png::Encoder::new(file, 4, 2);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(&palette_rgb);
            encoder.set_trns(&trns);
            let mut writer = encoder.write_header().expect("write png header");
            writer.write_image_data(&indices).expect("write png pixels");
        }

        let decoded = decode_tile_sheet_png(&path, 4).expect("decode indexed png");
        let _ = fs::remove_file(&path);

        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 2);
        match decoded.data {
            TileSheetData::Indexed {
                bpp,
                indices: decoded_indices,
                fallback_palette,
            } => {
                assert_eq!(bpp, 4);
                assert_eq!(decoded_indices, indices);
                assert_eq!(
                    fallback_palette,
                    vec![
                        Rgba8 {
                            r: 0,
                            g: 0,
                            b: 0,
                            a: 0
                        },
                        Rgba8 {
                            r: 250,
                            g: 80,
                            b: 40,
                            a: 255
                        },
                        Rgba8 {
                            r: 20,
                            g: 180,
                            b: 220,
                            a: 160
                        },
                    ]
                );
            }
            other => panic!("expected indexed sheet, got {other:?}"),
        }
    }

    #[test]
    fn decodes_rgba_png_as_direct_rgba_tile_sheet() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("pendulum-rgba-test-{nanos}.png"));

        let rgba_bytes = vec![
            10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 0, 100, 110, 120, 255, 130, 140, 150,
            255, 160, 170, 180, 255, 190, 200, 210, 255, 220, 230, 240, 255,
        ];
        {
            let file = File::create(&path).expect("create temp png");
            let mut encoder = png::Encoder::new(file, 4, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("write png header");
            writer.write_image_data(&rgba_bytes).expect("write pixels");
        }

        let decoded = decode_tile_sheet_png(&path, 4).expect("decode rgba png");
        let _ = fs::remove_file(&path);
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 2);
        match decoded.data {
            TileSheetData::Rgba(pixels) => {
                assert_eq!(pixels.len(), 8);
                assert_eq!(
                    pixels[0],
                    Rgba8 {
                        r: 10,
                        g: 20,
                        b: 30,
                        a: 255
                    }
                );
                assert_eq!(
                    pixels[1],
                    Rgba8 {
                        r: 40,
                        g: 50,
                        b: 60,
                        a: 128
                    }
                );
            }
            other => panic!("expected Rgba sheet, got {other:?}"),
        }
    }

    #[test]
    fn blend_state_for_mode_uses_gpu_add_and_reverse_subtract() {
        let add = blend_state_for_mode(BlendMode::Additive);
        assert_eq!(add.color.operation, BlendOperation::Add);
        assert_eq!(add.color.src_factor, BlendFactor::SrcAlpha);
        assert_eq!(add.color.dst_factor, BlendFactor::One);

        let sub = blend_state_for_mode(BlendMode::Subtractive);
        assert_eq!(sub.color.operation, BlendOperation::ReverseSubtract);
        assert_eq!(sub.color.src_factor, BlendFactor::SrcAlpha);
        assert_eq!(sub.color.dst_factor, BlendFactor::One);

        assert_eq!(
            blend_state_for_mode(BlendMode::Normal),
            BlendState::ALPHA_BLENDING
        );
    }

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
}
