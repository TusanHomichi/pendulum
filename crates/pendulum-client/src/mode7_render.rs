use bevy::asset::{AssetPath, RenderAssetUsages, embedded_asset, embedded_path};
use bevy::camera::ScalingMode;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use pendulum_core::{
    ActiveMode7Race, MODE7_CRAFT_SCREEN_V, Mode7Camera, RacePhase, WorldSim,
    composite_mode7_ground_rgba_with_clocks, mode7_project_world, palette_cycle_signature,
    tile_animation_signature,
};
use pendulum_schema::{FontStyle, FramePacing, InputBindings, MapDef, Mode7Config};

use crate::input_map::{
    RebindAction, action_primary_label, cancel_hint_label, confirm_hint_label,
    move_horizontal_hint_label, move_vertical_hint_label,
};
use crate::ppu_render::{PpuRenderState, PpuSyncSet, rgba_to_bevy_image};
use crate::settings_store::SettingsState;
use crate::snes_chrome::{self, ModdableChromeInner, ModdableTextRole};
use crate::world::{MainCamera, SimResource, WorldSyncSet};

const MODE7_PLANE_Z: f32 = 5.0;
const FLIGHT_SHADOW_Z: f32 = 14.0;
const FLIGHT_CRAFT_Z: f32 = 14.5;
const PARKED_CRAFT_Z: f32 = 12.2;

#[derive(ShaderType, Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Mode7Uniform {
    pub(crate) cam_pos_yaw_alt: Vec4,
    pub(crate) horizon_focal_aspect_fog: Vec4,
    pub(crate) map_size_wrap: Vec4,
    pub(crate) sky_top: Vec4,
    pub(crate) sky_horizon: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
struct Mode7Material {
    #[texture(0)]
    #[sampler(1)]
    ground_texture: Handle<Image>,
    #[uniform(2)]
    params: Mode7Uniform,
}

impl Material2d for Mode7Material {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("mode7_plane.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Opaque
    }
}

#[derive(Component)]
struct Mode7PlaneEntity;

#[derive(Component)]
struct FlightCraftSprite;

#[derive(Component)]
struct FlightShadowSprite;

#[derive(Component)]
struct RivalRacerSprite;

#[derive(Component)]
struct ParkedVehicleSprite;

#[derive(Component)]
struct Mode7FlightHudPanel;

#[derive(Component)]
struct Mode7FlightHudText;

#[derive(Resource, Default)]
struct Mode7RenderState {
    rendered_pack_generation: u64,
    rendered_map_id: String,
    rendered_map_tile_revision: u64,
    last_palette_sig: u64,
    last_tile_anim_sig: u64,
    ground_image: Option<Handle<Image>>,
    material: Option<Handle<Mode7Material>>,
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "mode7_plane.wgsl");

    app.add_plugins(Material2dPlugin::<Mode7Material>::default())
        .init_resource::<Mode7RenderState>()
        .add_systems(Startup, setup_mode7_visuals)
        .add_systems(
            Update,
            (
                sync_mode7_ground_texture
                    .after(PpuSyncSet)
                    .after(WorldSyncSet),
                sync_mode7_flight_scene.after(sync_mode7_ground_texture),
                sync_mode7_flight_hud,
            ),
        );
}

pub(crate) fn build_mode7_uniform(
    cam: &Mode7Camera,
    cfg: &Mode7Config,
    aspect: f32,
    map_w_px: f32,
    map_h_px: f32,
) -> Mode7Uniform {
    let to_linear_vec4 = |[r, g, b, a]: [u8; 4]| Color::srgba_u8(r, g, b, a).to_linear().to_vec4();
    Mode7Uniform {
        cam_pos_yaw_alt: Vec4::new(cam.x_px, cam.y_px, cam.yaw_rad, cam.altitude_px),
        horizon_focal_aspect_fog: Vec4::new(
            cfg.horizon_fraction,
            cfg.focal_length,
            aspect.max(1e-4),
            cfg.fog_strength,
        ),
        map_size_wrap: Vec4::new(
            map_w_px.max(1.0),
            map_h_px.max(1.0),
            if cfg.wrap_edges { 1.0 } else { 0.0 },
            0.0,
        ),
        sky_top: to_linear_vec4(cfg.sky_top),
        sky_horizon: to_linear_vec4(cfg.sky_horizon),
    }
}

pub(crate) fn format_flight_hud(sim: &WorldSim, bindings: &InputBindings) -> Option<String> {
    let flight = sim.overworld_flight().filter(|f| f.is_airborne())?;
    let map = sim.current_map();
    let cfg = map.mode7.as_ref()?;
    let craft_name = cfg.vehicle_name.as_deref().unwrap_or("Overworld Craft");
    let tile_px = f32::from(map.tile_size.max(1));
    let (cx, cy) = flight.craft_pos_px();
    let tx = (cx / tile_px).floor() as i32;
    let ty = (cy / tile_px).floor() as i32;
    let alt = flight.altitude_px().round() as i32;
    let compass = flight.compass_label();
    let confirm_key = action_primary_label(bindings, RebindAction::Confirm);
    let cancel_key = cancel_hint_label(bindings);
    let vert_hint = move_vertical_hint_label(bindings);
    let horiz_hint = move_horizontal_hint_label(bindings);
    let landing_status = if sim.can_land_overworld_vehicle() {
        "Clear"
    } else {
        "Blocked"
    };
    Some(format!(
        "FLIGHT [Mode 7] | {craft_name} | Heading: {compass} | Alt: {alt}px | Pos: ({tx}, {ty}) | [{vert_hint}] Fly  [{horiz_hint}] Steer  [{confirm_key}/{cancel_key}] Land ({landing_status})"
    ))
}

pub(crate) fn format_race_hud(sim: &WorldSim, bindings: &InputBindings) -> Option<String> {
    let race = sim.active_mode7_race()?;
    let confirm_hint = confirm_hint_label(bindings);
    let cancel_key = cancel_hint_label(bindings);
    let horiz_hint = move_horizontal_hint_label(bindings);
    match &race.phase {
        RacePhase::Countdown { ticks_remaining } => {
            let secs = (f32::from(*ticks_remaining) / 60.0).ceil() as u16;
            Some(format!(
                "RACE [Mode 7]: {} | {} vs {} | READY IN {secs}s | [{horiz_hint}] Lane  [{cancel_key}] Forfeit",
                race.name, race.racer_name, race.rival_name
            ))
        }
        RacePhase::Racing => {
            let pct = race.progress_pct();
            let pos_label = if race.is_leading() { "1st" } else { "2nd" };
            let gap = race.gap_px();
            let gap_str = if gap >= 0 {
                format!("+{gap}px")
            } else {
                format!("{gap}px")
            };
            let rem_ticks = race.time_limit_ticks.saturating_sub(race.elapsed_ticks);
            let rem_secs = f32::from(rem_ticks) / 60.0;
            let boost_note = if race.boost_ticks_remaining > 0 {
                "BOOST!"
            } else {
                "Ready"
            };
            Some(format!(
                "RACE [Mode 7]: {} | {pos_label} ({gap_str}) | Dist: {pct}% | Turbo: {}/{} ({boost_note}) | Time: {rem_secs:.1}s | [{horiz_hint}] Steer  [{confirm_hint}] Turbo  [{cancel_key}] Forfeit",
                race.racer_name, race.boost_charges_remaining, race.boost_charges_max
            ))
        }
        RacePhase::Finished(result) => {
            let mut reward_parts = Vec::new();
            if result.gold_awarded > 0 {
                reward_parts.push(format!("+{} GP", result.gold_awarded));
            }
            if let Some((item_id, count)) = &result.item_awarded {
                let item_name = sim
                    .db()
                    .items
                    .get(item_id)
                    .map(|d| d.name.as_str())
                    .unwrap_or(item_id.as_str());
                reward_parts.push(format!("+{count}x {item_name}"));
            }
            let reward_suffix = if reward_parts.is_empty() {
                String::new()
            } else {
                format!(" | Rewards: {}", reward_parts.join(", "))
            };
            Some(format!(
                "RACE RESULT: {}{reward_suffix} | [{confirm_hint}] Continue",
                result.summary
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn project_rival_sprite(
    race: &ActiveMode7Race,
    map: &MapDef,
    cam: &Mode7Camera,
    cfg: &Mode7Config,
    alpha: f32,
    logical_w: f32,
    logical_h: f32,
    cam_center: Vec2,
) -> Option<(Vec2, f32)> {
    let tile_px = f32::from(map.tile_size.max(1));
    let map_w_px = f32::from(map.width) * tile_px;
    let map_h_px = f32::from(map.height) * tile_px;
    let aspect = logical_w / logical_h.max(1.0);
    let (rx, ry) = race.rival_world_pos_px(alpha, map_h_px, cfg.wrap_edges);
    let (u, v, _) = mode7_project_world(rx, ry, aspect, cam, cfg, map_w_px, map_h_px)?;
    if v <= cfg.horizon_fraction || !(-0.2..=1.2).contains(&u) || !(0.0..=1.08).contains(&v) {
        return None;
    }
    let dy_craft = (MODE7_CRAFT_SCREEN_V - cfg.horizon_fraction).max(0.08);
    let scale = ((v - cfg.horizon_fraction) / dy_craft).clamp(0.22, 1.8);
    let pos = Vec2::new(
        cam_center.x + (u - 0.5) * logical_w,
        cam_center.y + (0.5 - v) * logical_h,
    );
    Some((pos, scale))
}

const CRAFT_SPRITE_W: u32 = 18;
const CRAFT_SPRITE_H: u32 = 14;
const SHADOW_SPRITE_W: u32 = 16;
const SHADOW_SPRITE_H: u32 = 6;

/// Procedural clean-room 18×14 pixel-art skycraft/speeder RGBA texture.
pub(crate) fn build_mode7_craft_rgba(rival: bool) -> Vec<u8> {
    // 18x14 symmetric pixel art:
    // '.' transparent, 'o' dark outline, 'h' primary hull, 's' shaded hull,
    // 'c' cockpit canopy, 'w' wing highlight, 't' thruster glow.
    const PATTERN: [&str; 14] = [
        "........oo........",
        ".......ohho.......",
        "......ohccho......",
        ".....oohcchoo.....",
        "....oohhccshho....",
        "...owwhhhhhwwso...",
        "..owwhhsssshhwso..",
        ".owwhhsssssshhwso.",
        ".osshhhsssshhhss..",
        "..ooohhhhhhhhooo..",
        "....ooshhhhsoo....",
        "....ootthhttoo....",
        ".....ot.oo.to.....",
        "..................",
    ];
    let (outline, hull, shade, canopy, wing, thrust) = if rival {
        (
            [18u8, 28, 48, 255],
            [62, 168, 236, 255],
            [36, 108, 178, 255],
            [218, 246, 255, 255],
            [148, 214, 255, 255],
            [255, 118, 86, 255],
        )
    } else {
        (
            [42u8, 28, 16, 255],
            [236, 194, 78, 255],
            [176, 126, 42, 255],
            [142, 224, 250, 255],
            [252, 232, 148, 255],
            [102, 212, 255, 255],
        )
    };
    let mut out = Vec::with_capacity((CRAFT_SPRITE_W * CRAFT_SPRITE_H * 4) as usize);
    for row in PATTERN {
        for ch in row.chars().take(CRAFT_SPRITE_W as usize) {
            let px = match ch {
                'o' => outline,
                'h' => hull,
                's' => shade,
                'c' => canopy,
                'w' => wing,
                't' => thrust,
                _ => [0, 0, 0, 0],
            };
            out.extend_from_slice(&px);
        }
    }
    out
}

/// Procedural clean-room 16×6 soft elliptical shadow RGBA texture beneath Mode 7 vehicles.
pub(crate) fn build_mode7_shadow_rgba() -> Vec<u8> {
    let mut out = Vec::with_capacity((SHADOW_SPRITE_W * SHADOW_SPRITE_H * 4) as usize);
    let cx = (SHADOW_SPRITE_W as f32 - 1.0) * 0.5;
    let cy = (SHADOW_SPRITE_H as f32 - 1.0) * 0.5;
    let rx = SHADOW_SPRITE_W as f32 * 0.48;
    let ry = SHADOW_SPRITE_H as f32 * 0.48;
    for y in 0..SHADOW_SPRITE_H {
        let dy = (y as f32 - cy) / ry;
        for x in 0..SHADOW_SPRITE_W {
            let dx = (x as f32 - cx) / rx;
            let d2 = dx * dx + dy * dy;
            let alpha = if d2 >= 1.0 {
                0
            } else {
                ((1.0 - d2) * 145.0).round().clamp(0.0, 150.0) as u8
            };
            out.extend_from_slice(&[10, 14, 28, alpha]);
        }
    }
    out
}

fn setup_mode7_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Mode7Material>>,
    mut state: ResMut<Mode7RenderState>,
) {
    let blank = vec![0u8; 4];
    let ground_handle = images.add(Image::new(
        bevy::render::render_resource::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        bevy::render::render_resource::TextureDimension::D2,
        blank,
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    ));
    let mat_handle = materials.add(Mode7Material {
        ground_texture: ground_handle.clone(),
        params: Mode7Uniform::default(),
    });
    state.ground_image = Some(ground_handle);
    state.material = Some(mat_handle.clone());

    let craft_tex = images.add(rgba_to_bevy_image(
        CRAFT_SPRITE_W,
        CRAFT_SPRITE_H,
        build_mode7_craft_rgba(false),
    ));
    let rival_tex = images.add(rgba_to_bevy_image(
        CRAFT_SPRITE_W,
        CRAFT_SPRITE_H,
        build_mode7_craft_rgba(true),
    ));
    let shadow_tex = images.add(rgba_to_bevy_image(
        SHADOW_SPRITE_W,
        SHADOW_SPRITE_H,
        build_mode7_shadow_rgba(),
    ));

    commands.spawn((
        Mode7PlaneEntity,
        Mesh2d(meshes.add(Rectangle::new(1.0, 1.0))),
        MeshMaterial2d(mat_handle),
        Transform::from_xyz(0.0, 0.0, MODE7_PLANE_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        FlightShadowSprite,
        Sprite {
            image: shadow_tex,
            custom_size: Some(Vec2::new(16.0, 6.0)),
            ..default()
        },
        Transform::from_xyz(0.0, 0.0, FLIGHT_SHADOW_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        FlightCraftSprite,
        Sprite {
            image: craft_tex.clone(),
            custom_size: Some(Vec2::new(18.0, 14.0)),
            ..default()
        },
        Transform::from_xyz(0.0, 0.0, FLIGHT_CRAFT_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        RivalRacerSprite,
        Sprite {
            image: rival_tex,
            custom_size: Some(Vec2::new(18.0, 14.0)),
            ..default()
        },
        Transform::from_xyz(0.0, 0.0, FLIGHT_CRAFT_Z - 0.1),
        Visibility::Hidden,
    ));

    commands.spawn((
        ParkedVehicleSprite,
        Sprite {
            image: craft_tex,
            custom_size: Some(Vec2::new(16.0, 12.0)),
            ..default()
        },
        Transform::from_xyz(0.0, 0.0, PARKED_CRAFT_Z),
        Visibility::Hidden,
    ));

    commands
        .spawn((
            Mode7FlightHudPanel,
            ModdableChromeInner::default(),
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(12.0),
                bottom: Val::Px(16.0),
                padding: UiRect::all(Val::Px(snes_chrome::DEFAULT_PANEL_PADDING_PX)),
                border: UiRect::all(Val::Px(snes_chrome::DEFAULT_PANEL_FRAME_PX)),
                ..default()
            },
            BackgroundColor(snes_chrome::INNER_BG),
            BorderColor::all(snes_chrome::INNER_BORDER),
            Visibility::Hidden,
            GlobalZIndex(12),
        ))
        .with_child((
            Mode7FlightHudText,
            ModdableTextRole::Body,
            Text::new(""),
            TextFont::from_font_size(14.0),
            TextColor(snes_chrome::BODY_WHITE),
        ));
}

fn sync_mode7_ground_texture(
    sim_res: Res<SimResource>,
    ppu_state: Res<PpuRenderState>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Mode7Material>>,
    mut state: ResMut<Mode7RenderState>,
) {
    let Some(map) = sim_res.sim.active_mode7_map() else {
        return;
    };

    let palette = map
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));
    let sim_tick = sim_res.sim.tick_count();
    let pal_tick = sim_res.sim.palette_tick_for(palette);
    let pal_sig = palette_cycle_signature(palette, pal_tick);
    let anim_sig = tile_animation_signature(map, sim_tick);

    let map_tile_revision = sim_res.sim.map_tile_revision();
    let needs_refresh = state.rendered_pack_generation != sim_res.pack_generation
        || state.rendered_map_id != map.id
        || state.rendered_map_tile_revision != map_tile_revision
        || state.last_palette_sig != pal_sig
        || state.last_tile_anim_sig != anim_sig;
    if !needs_refresh {
        return;
    }

    let (width, height, rgba) = composite_mode7_ground_rgba_with_clocks(
        map,
        palette,
        pal_tick,
        sim_tick,
        &ppu_state.tilesets,
    );
    let updated_in_place = state
        .ground_image
        .as_ref()
        .and_then(|handle| images.get_mut(handle))
        .is_some_and(|mut img| {
            if img.width() == width && img.height() == height {
                img.data = Some(rgba.clone());
                true
            } else {
                false
            }
        });
    if !updated_in_place {
        let new_handle = images.add(rgba_to_bevy_image(width, height, rgba));
        if let Some(mat_handle) = &state.material
            && let Some(mut mat) = materials.get_mut(mat_handle)
        {
            mat.ground_texture = new_handle.clone();
        }
        state.ground_image = Some(new_handle);
    }
    state.rendered_pack_generation = sim_res.pack_generation;
    state.rendered_map_id = map.id.clone();
    state.rendered_map_tile_revision = map_tile_revision;
    state.last_palette_sig = pal_sig;
    state.last_tile_anim_sig = anim_sig;
}

type Mode7CameraQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Projection, &'static Transform),
    (
        With<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
        Without<RivalRacerSprite>,
    ),
>;
type PlaneQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<Mode7PlaneEntity>,
        Without<MainCamera>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
        Without<RivalRacerSprite>,
    ),
>;
type CraftQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<FlightCraftSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
        Without<RivalRacerSprite>,
    ),
>;
type ShadowQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<FlightShadowSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<ParkedVehicleSprite>,
        Without<RivalRacerSprite>,
    ),
>;
type ParkedQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<ParkedVehicleSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<RivalRacerSprite>,
    ),
>;
type RivalQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<RivalRacerSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_mode7_flight_scene(
    fixed_time: Res<Time<Fixed>>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    state: Res<Mode7RenderState>,
    mut materials: ResMut<Assets<Mode7Material>>,
    camera_q: Mode7CameraQuery,
    mut plane_q: PlaneQuery,
    mut craft_q: CraftQuery,
    mut shadow_q: ShadowQuery,
    mut parked_q: ParkedQuery,
    mut rival_q: RivalQuery,
) {
    let alpha = match settings.settings.graphics.frame_pacing {
        FramePacing::Snapped60Hz => 1.0,
        FramePacing::Interpolated => fixed_time.overstep_fraction(),
    };

    let Ok((projection, cam_tf)) = camera_q.single() else {
        return;
    };
    let (logical_w, logical_h) = match projection {
        Projection::Orthographic(ortho) => match ortho.scaling_mode {
            ScalingMode::Fixed { width, height } => (width.max(1.0), height.max(1.0)),
            _ => (256.0, 224.0),
        },
        _ => (256.0, 224.0),
    };
    let aspect = logical_w / logical_h;

    if let Some((mode7_map, cam, cfg)) = sim_res.sim.active_mode7_view(alpha) {
        let m7_tile_px = f32::from(mode7_map.tile_size);
        let m7_w_px = f32::from(mode7_map.width) * m7_tile_px;
        let m7_h_px = f32::from(mode7_map.height) * m7_tile_px;

        if let Some(mat_handle) = &state.material
            && let Some(mut mat) = materials.get_mut(mat_handle)
        {
            mat.params = build_mode7_uniform(&cam, cfg, aspect, m7_w_px, m7_h_px);
        }

        if let Ok((mut tf, mut vis)) = plane_q.single_mut() {
            tf.translation = Vec3::new(cam_tf.translation.x, cam_tf.translation.y, MODE7_PLANE_Z);
            tf.scale = Vec3::new(logical_w, logical_h, 1.0);
            *vis = Visibility::Inherited;
        }

        let shadow_x = cam_tf.translation.x;
        let shadow_y = cam_tf.translation.y + (0.5 - MODE7_CRAFT_SCREEN_V) * logical_h;
        if let Ok((mut tf, mut vis)) = shadow_q.single_mut() {
            tf.translation = Vec3::new(shadow_x, shadow_y, FLIGHT_SHADOW_Z);
            *vis = Visibility::Inherited;
        }

        if let Ok((mut tf, mut vis)) = craft_q.single_mut() {
            let alt_frac = (cam.altitude_px / cfg.cruise_altitude_px.max(1.0)).clamp(0.0, 1.0);
            let lift_px = 4.0 + 18.0 * alt_frac;
            let turn = if let Some(race) = sim_res.sim.active_mode7_race() {
                f32::from(race.steer_input)
            } else {
                sim_res
                    .sim
                    .overworld_flight()
                    .map_or(0.0, |f| f32::from(f.turn_input))
            };
            tf.translation = Vec3::new(shadow_x, shadow_y + lift_px, FLIGHT_CRAFT_Z);
            tf.rotation = Quat::from_rotation_z(-turn * 0.18 * alt_frac);
            *vis = Visibility::Inherited;
        }

        if let Ok((mut tf, mut vis)) = rival_q.single_mut() {
            if let Some(race) = sim_res.sim.active_mode7_race()
                && let Some((pos, scale)) = project_rival_sprite(
                    race,
                    mode7_map,
                    &cam,
                    cfg,
                    alpha,
                    logical_w,
                    logical_h,
                    cam_tf.translation.truncate(),
                )
            {
                tf.translation = Vec3::new(pos.x, pos.y + 8.0 * scale, FLIGHT_CRAFT_Z - 0.1);
                tf.scale = Vec3::splat(scale);
                *vis = Visibility::Inherited;
            } else {
                *vis = Visibility::Hidden;
            }
        }

        if let Ok((_, mut vis)) = parked_q.single_mut() {
            *vis = Visibility::Hidden;
        }
        return;
    }

    if let Ok((_, mut vis)) = plane_q.single_mut() {
        *vis = Visibility::Hidden;
    }
    if let Ok((_, mut vis)) = shadow_q.single_mut() {
        *vis = Visibility::Hidden;
    }
    if let Ok((_, mut vis)) = craft_q.single_mut() {
        *vis = Visibility::Hidden;
    }
    if let Ok((_, mut vis)) = rival_q.single_mut() {
        *vis = Visibility::Hidden;
    }

    let map = sim_res.sim.current_map();
    let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
    if let Ok((mut tf, mut vis)) = parked_q.single_mut() {
        if map.mode7.is_some()
            && let Some(flight) = sim_res.sim.overworld_flight()
        {
            let (cx, cy) = flight.craft_pos_px();
            tf.translation = Vec3::new(cx, map_h_px - cy, PARKED_CRAFT_Z);
            *vis = Visibility::Inherited;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

fn sync_mode7_flight_hud(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    mut panel_q: Query<&mut Visibility, With<Mode7FlightHudPanel>>,
    mut text_q: Query<(&mut Text, &mut TextFont), With<Mode7FlightHudText>>,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let Some(hud) = format_race_hud(&sim_res.sim, &settings.settings.input)
        .or_else(|| format_flight_hud(&sim_res.sim, &settings.settings.input))
    else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;
    if let Ok((mut text, mut font)) = text_q.single_mut() {
        text.0 = hud;
        font.font_size = match settings.settings.graphics.font_style {
            FontStyle::ClassicPixel => FontSize::Px(13.0),
            FontStyle::ModernHd => FontSize::Px(15.0),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_core::{ContentStack, FLIGHT_TRANSITION_TICKS, InputFrame};

    use super::*;

    #[test]
    fn mode7_uniform_packs_camera_horizon_and_linear_sky_colors() {
        let cfg = Mode7Config::default();
        let cam = Mode7Camera::from_craft(200.0, 248.0, 1.25, 44.0, &cfg);
        let u = build_mode7_uniform(&cam, &cfg, 16.0 / 9.0, 512.0, 512.0);
        assert_eq!(u.cam_pos_yaw_alt, Vec4::new(cam.x_px, cam.y_px, 1.25, 44.0));
        assert!((u.horizon_focal_aspect_fog.x - cfg.horizon_fraction).abs() < 1e-6);
        assert!((u.horizon_focal_aspect_fog.y - cfg.focal_length).abs() < 1e-6);
        assert!((u.horizon_focal_aspect_fog.z - (16.0 / 9.0)).abs() < 1e-6);
        assert_eq!(u.map_size_wrap, Vec4::new(512.0, 512.0, 1.0, 0.0));
        assert!(u.sky_top.z > u.sky_top.x);
        assert!(u.sky_horizon.x > u.sky_top.x);
    }

    #[test]
    fn flight_hud_formats_craft_compass_altitude_and_landing_clearance() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db).expect("boot sim");
        let defaults = InputBindings::default();
        assert!(format_flight_hud(&sim, &defaults).is_none());

        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter overworld");
        assert!(format_flight_hud(&sim, &defaults).is_none());

        for _ in 0..22 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..usize::from(FLIGHT_TRANSITION_TICKS) {
            sim.tick(InputFrame::default());
        }

        let hud_clear = format_flight_hud(&sim, &defaults).expect("hud while cruising over plains");
        assert!(hud_clear.contains("Brass Glider"), "{hud_clear}");
        assert!(hud_clear.contains("Heading: E"), "{hud_clear}");
        assert!(hud_clear.contains("Alt: 44px"), "{hud_clear}");
        assert!(hud_clear.contains("Land (Clear)"), "{hud_clear}");

        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Confirm, KeyCode::KeyJ)
            .unwrap();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Cancel, KeyCode::KeyQ)
            .unwrap();
        let rebound_hud = format_flight_hud(&sim, &rebound).expect("rebound flight hud");
        assert!(rebound_hud.contains("[J/Q] Land"), "{rebound_hud}");
        assert!(!rebound_hud.contains("[Z/X] Land"), "{rebound_hud}");

        for _ in 0..24 {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        let hud_blocked = format_flight_hud(&sim, &defaults).expect("hud over sea");
        assert!(hud_blocked.contains("Land (Blocked)"), "{hud_blocked}");
    }

    #[test]
    fn race_hud_and_rival_projection_format_and_project_accurately() {
        use pendulum_schema::{
            MapKind, MapSpawn, MinigameDef, MinigameKind, Mode7RaceConfig, SpawnAnchor,
        };

        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db");
        let track = MapDef {
            id: "speedway".to_string(),
            name: "Speedway".to_string(),
            width: 16,
            height: 32,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: Some(Mode7Config {
                cruise_altitude_px: 26.0,
                wrap_edges: true,
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 32],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 8,
                tile_y: 28,
                facing: "up".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        db.maps.insert("speedway".to_string(), track);
        db.minigames.insert(
            "mg.race".to_string(),
            MinigameDef {
                name: "Brass Sprint".to_string(),
                description: String::new(),
                music: None,
                win_flag: None,
                result_flag: None,
                reward_gold: 50,
                reward_item: None,
                reward_item_count: 1,
                first_win_only_item: false,
                kind: MinigameKind::Mode7Race(Mode7RaceConfig {
                    track_map: "speedway".to_string(),
                    racer_name: "Brass Skimmer".to_string(),
                    rival_name: "Iron Comet".to_string(),
                    start_tile_x: 8,
                    start_tile_y: 28,
                    road_half_width_px: 48,
                    course_length_px: 480,
                    base_speed_subpx: 48,
                    boost_speed_subpx: 80,
                    steer_speed_subpx: 32,
                    boost_charges: 3,
                    boost_duration_ticks: 45,
                    rival_speed_subpx: 50,
                    rival_surge_subpx: 4,
                    countdown_ticks: 10,
                    time_limit_ticks: 600,
                }),
            },
        );
        let defaults = InputBindings::default();
        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Confirm, KeyCode::KeyJ)
            .unwrap();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Cancel, KeyCode::KeyQ)
            .unwrap();

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(sim.start_minigame("mg.race"));
        let countdown_hud = format_race_hud(&sim, &defaults).expect("countdown hud");
        assert!(countdown_hud.contains("READY IN 1s"), "{countdown_hud}");
        let rebound_countdown = format_race_hud(&sim, &rebound).expect("rebound countdown hud");
        assert!(
            rebound_countdown.contains("[Q] Forfeit"),
            "{rebound_countdown}"
        );
        assert!(
            !rebound_countdown.contains("[X] Forfeit"),
            "{rebound_countdown}"
        );

        for _ in 0..10 {
            sim.tick(InputFrame::default());
        }
        // Trigger boost and race ahead slightly to check projection and HUD.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..8 {
            sim.tick(InputFrame::default());
        }
        let race_hud = format_race_hud(&sim, &defaults).expect("active race hud");
        assert!(race_hud.contains("Brass Skimmer"), "{race_hud}");
        assert!(race_hud.contains("Turbo: 2/3 (BOOST!)"), "{race_hud}");
        let rebound_race_hud = format_race_hud(&sim, &rebound).expect("rebound active race hud");
        assert!(
            rebound_race_hud.contains("[J/Enter] Turbo  [Q] Forfeit"),
            "{rebound_race_hud}"
        );
        assert!(!rebound_race_hud.contains("[X]"), "{rebound_race_hud}");

        let race = sim.active_mode7_race().expect("active race");
        let (track_map, cam, cfg) = sim.active_mode7_view(1.0).expect("mode7 view");
        let (rival_pos, scale) =
            project_rival_sprite(race, track_map, &cam, cfg, 1.0, 256.0, 224.0, Vec2::ZERO)
                .expect("rival projected ahead of camera");
        assert!(rival_pos.x.abs() < 128.0);
        assert!(scale > 0.2 && scale <= 1.8);
    }

    #[test]
    fn procedural_mode7_craft_and_shadow_sprites_have_valid_dimensions_and_palettes() {
        let player = build_mode7_craft_rgba(false);
        let rival = build_mode7_craft_rgba(true);
        let shadow = build_mode7_shadow_rgba();

        assert_eq!(player.len(), (CRAFT_SPRITE_W * CRAFT_SPRITE_H * 4) as usize);
        assert_eq!(rival.len(), (CRAFT_SPRITE_W * CRAFT_SPRITE_H * 4) as usize);
        assert_eq!(
            shadow.len(),
            (SHADOW_SPRITE_W * SHADOW_SPRITE_H * 4) as usize
        );
        // Top-left corner is transparent; center hull is opaque and distinct between player & rival.
        assert_eq!(player[3], 0);
        assert_eq!(rival[3], 0);
        assert_eq!(shadow[3], 0);
        let center = ((7 * CRAFT_SPRITE_W + 9) * 4) as usize;
        assert_eq!(player[center + 3], 255);
        assert_eq!(rival[center + 3], 255);
        assert_ne!(&player[center..center + 3], &rival[center..center + 3]);
    }
}
