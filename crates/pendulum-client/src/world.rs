use bevy::camera::{ScalingMode, Viewport};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use pendulum_core::{ContentStack, InputFrame, WorldSim, clamp_camera, compute_viewport};
use pendulum_schema::{BlendMode, FramePacing, PaletteDef};

use crate::launcher::{LauncherInputSet, LauncherState};
use crate::settings_store::SettingsState;

/// Pure-Rust deterministic simulation held inside a Bevy resource.
#[derive(Resource)]
pub struct SimResource {
    pub sim: WorldSim,
    pub stack: ContentStack,
    pub rendered_map_id: String,
    pub queued_confirm: bool,
}

#[derive(Component)]
pub struct MainCamera;

#[derive(Component)]
struct MapEntity;

#[derive(Component)]
struct PlayerSprite;

#[derive(Component)]
struct ActorSprite {
    id: String,
}

pub fn plugin(app: &mut App) {
    app.insert_resource(Time::<Fixed>::from_hz(60.0))
        .add_systems(Startup, (setup_camera, rebuild_map_visuals).chain())
        .add_systems(Update, capture_discrete_input.before(LauncherInputSet))
        .add_systems(FixedUpdate, step_simulation)
        .add_systems(
            Update,
            (sync_map_if_changed, sync_entities_and_camera).chain(),
        );
}

fn setup_camera(mut commands: Commands) {
    commands.spawn((
        MainCamera,
        Camera2d,
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::Fixed {
                width: 256.0,
                height: 224.0,
            },
            ..OrthographicProjection::default_2d()
        }),
    ));
}

fn capture_discrete_input(
    keys: Res<ButtonInput<KeyCode>>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mut sim_res: ResMut<SimResource>,
) {
    if settings.menu_open || launcher.open {
        return;
    }
    if keys.just_pressed(KeyCode::KeyZ)
        || keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
    {
        sim_res.queued_confirm = true;
    }
}

fn step_simulation(
    keys: Res<ButtonInput<KeyCode>>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mut sim_res: ResMut<SimResource>,
) {
    if settings.menu_open || launcher.open {
        sim_res.queued_confirm = false;
        return;
    }

    let mut move_x = 0i8;
    let mut move_y = 0i8;
    if keys.pressed(KeyCode::ArrowLeft) || keys.pressed(KeyCode::KeyA) {
        move_x -= 1;
    }
    if keys.pressed(KeyCode::ArrowRight) || keys.pressed(KeyCode::KeyD) {
        move_x += 1;
    }
    if keys.pressed(KeyCode::ArrowUp) || keys.pressed(KeyCode::KeyW) {
        move_y -= 1;
    }
    if keys.pressed(KeyCode::ArrowDown) || keys.pressed(KeyCode::KeyS) {
        move_y += 1;
    }

    let confirm_pressed = sim_res.queued_confirm;
    sim_res.queued_confirm = false;

    sim_res.sim.tick(InputFrame {
        move_x,
        move_y,
        confirm_pressed,
    });
}

fn sync_map_if_changed(
    mut commands: Commands,
    mut sim_res: ResMut<SimResource>,
    existing: Query<Entity, With<MapEntity>>,
) {
    if sim_res.rendered_map_id == sim_res.sim.current_map().id {
        return;
    }
    for entity in &existing {
        commands.entity(entity).despawn();
    }
    spawn_map_entities(&mut commands, &mut sim_res);
}

fn rebuild_map_visuals(mut commands: Commands, mut sim_res: ResMut<SimResource>) {
    spawn_map_entities(&mut commands, &mut sim_res);
}

fn spawn_map_entities(commands: &mut Commands, sim_res: &mut SimResource) {
    let map = sim_res.sim.current_map().clone();
    let palette = map
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id))
        .cloned();

    let tile_px = f32::from(map.tile_size);
    let map_h_px = f32::from(map.height) * tile_px;

    for layer in &map.layers {
        for ty in 0..map.height {
            for tx in 0..map.width {
                let idx = usize::from(ty) * usize::from(map.width) + usize::from(tx);
                let Some(cell) = layer.tiles.get(idx) else {
                    continue;
                };
                if cell.tile == 0 {
                    continue;
                }
                let color = tile_color(palette.as_ref(), cell.tile, layer.blend, layer.opacity);
                let z = f32::from(layer.z_order) + if cell.high_priority { 15.0 } else { 0.0 };
                let world_x = (f32::from(tx) + 0.5) * tile_px;
                let world_y = map_h_px - (f32::from(ty) + 0.5) * tile_px;

                commands.spawn((
                    MapEntity,
                    Sprite::from_color(color, Vec2::splat(tile_px)),
                    Transform::from_xyz(world_x, world_y, z),
                ));
            }
        }
    }

    for actor in sim_res.sim.actors() {
        let (ax, ay) = actor.pos_px();
        let [r, g, b, a] = actor.tint;
        commands.spawn((
            MapEntity,
            ActorSprite {
                id: actor.id.clone(),
            },
            Sprite::from_color(
                Color::srgba_u8(r, g, b, a),
                Vec2::new(tile_px * 0.85, tile_px * 0.95),
            ),
            Transform::from_xyz(ax, map_h_px - ay, 12.0),
        ));
    }

    let (px, py) = sim_res.sim.player_pos_px();
    commands.spawn((
        MapEntity,
        PlayerSprite,
        Sprite::from_color(
            Color::srgb(0.95, 0.38, 0.30),
            Vec2::new(tile_px * 0.8, tile_px * 0.95),
        ),
        Transform::from_xyz(px, map_h_px - py, 13.0),
    ));

    sim_res.rendered_map_id = map.id;
}

type PlayerTransformQuery<'w, 's> =
    Query<'w, 's, &'static mut Transform, (With<PlayerSprite>, Without<MainCamera>)>;
type ActorTransformQuery<'w, 's> = Query<
    'w,
    's,
    (&'static ActorSprite, &'static mut Transform),
    (Without<PlayerSprite>, Without<MainCamera>),
>;
type MainCameraQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Camera,
        &'static mut Projection,
        &'static mut Transform,
    ),
    With<MainCamera>,
>;

fn sync_entities_and_camera(
    fixed_time: Res<Time<Fixed>>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    window_q: Query<&Window, With<PrimaryWindow>>,
    mut player_q: PlayerTransformQuery,
    mut actor_q: ActorTransformQuery,
    mut camera_q: MainCameraQuery,
) {
    let map = sim_res.sim.current_map();
    let tile_px = f32::from(map.tile_size);
    let map_w_px = f32::from(map.width) * tile_px;
    let map_h_px = f32::from(map.height) * tile_px;

    let (px, py) = match settings.settings.graphics.frame_pacing {
        FramePacing::Snapped60Hz => {
            let (x, y) = sim_res.sim.player_pos_px();
            (x.round(), y.round())
        }
        FramePacing::Interpolated => sim_res
            .sim
            .player_pos_interpolated_px(fixed_time.overstep_fraction()),
    };

    if let Ok(mut transform) = player_q.single_mut() {
        transform.translation.x = px;
        transform.translation.y = map_h_px - py;
    }

    for (sprite, mut transform) in &mut actor_q {
        if let Some(actor) = sim_res.sim.actors().iter().find(|a| a.id == sprite.id) {
            let (ax, ay) = actor.pos_px();
            transform.translation.x = ax;
            transform.translation.y = map_h_px - ay;
        }
    }

    let Ok(window) = window_q.single() else {
        return;
    };
    let Ok((mut camera, mut projection, mut cam_tf)) = camera_q.single_mut() else {
        return;
    };

    let phys_w = window.physical_width().max(1);
    let phys_h = window.physical_height().max(1);
    let metrics = compute_viewport(
        phys_w,
        phys_h,
        map_w_px as u32,
        map_h_px as u32,
        settings.settings.graphics.aspect_mode,
        settings.settings.graphics.scaling,
    );

    camera.viewport = Some(Viewport {
        physical_position: UVec2::new(metrics.output_rect.x, metrics.output_rect.y),
        physical_size: UVec2::new(metrics.output_rect.width, metrics.output_rect.height),
        ..default()
    });

    if let Projection::Orthographic(ortho) = &mut *projection {
        ortho.scaling_mode = ScalingMode::Fixed {
            width: metrics.logical_width,
            height: metrics.logical_height,
        };
    }

    let (cam_x, cam_y_top_down) = clamp_camera(
        px,
        py,
        map_w_px,
        map_h_px,
        metrics.logical_width,
        metrics.logical_height,
    );
    let cam_y = map_h_px - cam_y_top_down;
    match settings.settings.graphics.frame_pacing {
        FramePacing::Snapped60Hz => {
            cam_tf.translation.x = cam_x.round();
            cam_tf.translation.y = cam_y.round();
        }
        FramePacing::Interpolated => {
            cam_tf.translation.x = cam_x;
            cam_tf.translation.y = cam_y;
        }
    }
}

fn tile_color(palette: Option<&PaletteDef>, tile_id: u16, blend: BlendMode, opacity: f32) -> Color {
    let base = palette
        .and_then(|p| p.colors.get(usize::from(tile_id)))
        .copied()
        .map(|c| {
            let alpha = (f32::from(c.a) / 255.0) * opacity.clamp(0.0, 1.0);
            Color::srgba(
                f32::from(c.r) / 255.0,
                f32::from(c.g) / 255.0,
                f32::from(c.b) / 255.0,
                alpha,
            )
        })
        .unwrap_or_else(|| Color::srgba(0.45, 0.48, 0.55, opacity));

    match blend {
        BlendMode::Normal => base,
        BlendMode::Additive => {
            let s = base.to_srgba();
            Color::srgba(
                (s.red * 1.2).min(1.0),
                (s.green * 1.2).min(1.0),
                (s.blue * 1.25).min(1.0),
                s.alpha,
            )
        }
        BlendMode::Subtractive => {
            let s = base.to_srgba();
            Color::srgba(s.red * 0.6, s.green * 0.6, s.blue * 0.6, s.alpha)
        }
        BlendMode::AlphaHalf => {
            let s = base.to_srgba();
            Color::srgba(s.red, s.green, s.blue, s.alpha * 0.5)
        }
    }
}
