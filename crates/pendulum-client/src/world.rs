use bevy::camera::{ScalingMode, Viewport};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use pendulum_core::{
    BattleCombatant, BattleMenuFocus, CombatantSide, ContentStack, InputFrame, WorldSim,
    clamp_camera, compute_viewport,
};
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
    pub queued_cancel: bool,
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

#[derive(Component)]
struct PartyFollowerSprite {
    index: usize,
}

#[derive(Component)]
struct BattleEntity;

#[derive(Component)]
struct BattleCombatantSprite {
    side: CombatantSide,
    index: usize,
}

#[derive(Component)]
struct BattleTargetReticle;

#[derive(Component)]
struct ScreenFadeOverlay;

const FOLLOWER_POOL_COUNT: usize = 2;
const FOLLOWER_TINTS: [Color; FOLLOWER_POOL_COUNT] =
    [Color::srgb(0.32, 0.84, 0.58), Color::srgb(0.42, 0.68, 0.96)];

pub fn plugin(app: &mut App) {
    app.insert_resource(Time::<Fixed>::from_hz(60.0))
        .add_systems(
            Startup,
            (setup_camera, setup_screen_fade, rebuild_map_visuals).chain(),
        )
        .add_systems(Update, capture_discrete_input.before(LauncherInputSet))
        .add_systems(FixedUpdate, step_simulation)
        .add_systems(
            Update,
            (
                sync_map_if_changed,
                sync_battle_sprites,
                sync_entities_and_camera,
            )
                .chain(),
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

fn setup_screen_fade(mut commands: Commands) {
    commands.spawn((
        ScreenFadeOverlay,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            ..default()
        },
        BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)),
        Visibility::Hidden,
        GlobalZIndex(15),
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
    if keys.just_pressed(KeyCode::KeyX) || keys.just_pressed(KeyCode::Backspace) {
        sim_res.queued_cancel = true;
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
        sim_res.queued_cancel = false;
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
    let cancel_pressed = sim_res.queued_cancel;
    sim_res.queued_confirm = false;
    sim_res.queued_cancel = false;

    sim_res.sim.tick(InputFrame {
        move_x,
        move_y,
        confirm_pressed,
        cancel_pressed,
    });
    // Drain SFX events cleanly until Milestone 2D's SPC/S-DSP router consumes them.
    let _ = sim_res.sim.take_queued_sfx();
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
            visibility_for(actor.visible),
        ));
    }

    let (px, py) = sim_res.sim.player_pos_px();
    for (index, tint) in FOLLOWER_TINTS.into_iter().enumerate() {
        let (fx, fy, vis) = match sim_res.sim.followers().get(index) {
            Some(f) => {
                let (x, y) = f.pos_px();
                (x, y, Visibility::Inherited)
            }
            None => (px, py, Visibility::Hidden),
        };
        commands.spawn((
            MapEntity,
            PartyFollowerSprite { index },
            Sprite::from_color(tint, Vec2::new(tile_px * 0.78, tile_px * 0.92)),
            Transform::from_xyz(fx, map_h_px - fy, 12.5),
            vis,
        ));
    }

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

type BattleCombatantQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattleCombatantSprite,
        &'static mut Transform,
        &'static mut Visibility,
    ),
    Without<BattleTargetReticle>,
>;
type BattleReticleQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (With<BattleTargetReticle>, Without<BattleCombatantSprite>),
>;

fn sync_battle_sprites(
    mut commands: Commands,
    fixed_time: Res<Time<Fixed>>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    existing_q: Query<Entity, With<BattleEntity>>,
    mut combatant_q: BattleCombatantQuery,
    mut reticle_q: BattleReticleQuery,
) {
    let Some(battle) = sim_res.sim.active_battle() else {
        for entity in &existing_q {
            commands.entity(entity).despawn();
        }
        return;
    };

    let map = sim_res.sim.current_map();
    let tile_px = f32::from(map.tile_size);
    let map_h_px = f32::from(map.height) * tile_px;
    let pacing = settings.settings.graphics.frame_pacing;
    let overstep = fixed_time.overstep_fraction();

    let expected_sprites = battle.party.len() + battle.enemies.len();
    if combatant_q.iter().count() != expected_sprites {
        for entity in &existing_q {
            commands.entity(entity).despawn();
        }
        for (index, c) in battle.party.iter().enumerate() {
            spawn_battle_combatant(
                &mut commands,
                CombatantSide::Party,
                index,
                c,
                tile_px,
                map_h_px,
            );
        }
        for (index, e) in battle.enemies.iter().enumerate() {
            spawn_battle_combatant(
                &mut commands,
                CombatantSide::Enemy,
                index,
                e,
                tile_px,
                map_h_px,
            );
        }
        commands.spawn((
            BattleEntity,
            BattleTargetReticle,
            Sprite::from_color(Color::srgb(1.0, 0.92, 0.25), Vec2::splat(5.0)),
            Transform::from_xyz(0.0, 0.0, 16.0),
            Visibility::Hidden,
        ));
        return;
    }

    for (sprite, mut tf, mut vis) in &mut combatant_q {
        let combatant = match sprite.side {
            CombatantSide::Party => battle.party.get(sprite.index),
            CombatantSide::Enemy => battle.enemies.get(sprite.index),
        };
        if let Some(c) = combatant {
            let (cx, cy) = paced_coords(pacing, c.pos_px(), c.pos_interpolated_px(overstep));
            tf.translation.x = cx;
            tf.translation.y = map_h_px - cy;
            *vis = visibility_for(c.is_alive());
        } else {
            *vis = Visibility::Hidden;
        }
    }

    let targeted = match &battle.menu {
        Some(BattleMenuFocus::TargetEnemy { selected_enemy, .. }) => {
            battle.enemies.get(*selected_enemy)
        }
        Some(BattleMenuFocus::TargetAlly { selected_ally, .. }) => battle.party.get(*selected_ally),
        _ => None,
    };

    for (mut tf, mut vis) in &mut reticle_q {
        if let Some(target) = targeted.filter(|t| t.is_alive()) {
            let (tx, ty) = paced_coords(
                pacing,
                target.pos_px(),
                target.pos_interpolated_px(overstep),
            );
            tf.translation.x = tx;
            tf.translation.y = map_h_px - ty + tile_px * 0.78;
            *vis = Visibility::Inherited;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

fn spawn_battle_combatant(
    commands: &mut Commands,
    side: CombatantSide,
    index: usize,
    combatant: &BattleCombatant,
    tile_px: f32,
    map_h_px: f32,
) {
    let (cx, cy) = combatant.pos_px();
    let [r, g, b, a] = combatant.tint;
    let z = match side {
        CombatantSide::Party => 13.0,
        CombatantSide::Enemy => 12.8,
    };
    let size = match side {
        CombatantSide::Party => Vec2::new(tile_px * 0.8, tile_px * 0.95),
        CombatantSide::Enemy => Vec2::new(tile_px * 0.95, tile_px * 0.95),
    };
    commands.spawn((
        BattleEntity,
        BattleCombatantSprite { side, index },
        Sprite::from_color(Color::srgba_u8(r, g, b, a), size),
        Transform::from_xyz(cx, map_h_px - cy, z),
        visibility_for(combatant.is_alive()),
    ));
}

type PlayerTransformQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<PlayerSprite>,
        Without<ActorSprite>,
        Without<PartyFollowerSprite>,
        Without<MainCamera>,
        Without<ScreenFadeOverlay>,
    ),
>;
type ActorTransformQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static ActorSprite,
        &'static mut Transform,
        &'static mut Visibility,
    ),
    (
        Without<PlayerSprite>,
        Without<PartyFollowerSprite>,
        Without<MainCamera>,
        Without<ScreenFadeOverlay>,
    ),
>;
type FollowerTransformQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static PartyFollowerSprite,
        &'static mut Transform,
        &'static mut Visibility,
    ),
    (
        Without<PlayerSprite>,
        Without<ActorSprite>,
        Without<MainCamera>,
        Without<ScreenFadeOverlay>,
    ),
>;
type MainCameraQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Camera,
        &'static mut Projection,
        &'static mut Transform,
    ),
    (
        With<MainCamera>,
        Without<PlayerSprite>,
        Without<ActorSprite>,
        Without<PartyFollowerSprite>,
    ),
>;

type ScreenFadeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (
        With<ScreenFadeOverlay>,
        Without<PlayerSprite>,
        Without<ActorSprite>,
        Without<PartyFollowerSprite>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_entities_and_camera(
    fixed_time: Res<Time<Fixed>>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    window_q: Query<&Window, With<PrimaryWindow>>,
    mut player_q: PlayerTransformQuery,
    mut actor_q: ActorTransformQuery,
    mut follower_q: FollowerTransformQuery,
    mut camera_q: MainCameraQuery,
    mut fade_q: ScreenFadeQuery,
) {
    let map = sim_res.sim.current_map();
    let tile_px = f32::from(map.tile_size);
    let map_w_px = f32::from(map.width) * tile_px;
    let map_h_px = f32::from(map.height) * tile_px;
    let pacing = settings.settings.graphics.frame_pacing;
    let overstep = fixed_time.overstep_fraction();
    let in_battle = sim_res.sim.active_battle().is_some();

    let (px, py) = paced_coords(
        pacing,
        sim_res.sim.player_pos_px(),
        sim_res.sim.player_pos_interpolated_px(overstep),
    );

    if let Ok((mut transform, mut visibility)) = player_q.single_mut() {
        transform.translation.x = px;
        transform.translation.y = map_h_px - py;
        *visibility = visibility_for(!in_battle);
    }

    for (sprite, mut transform, mut visibility) in &mut actor_q {
        if let Some(actor) = sim_res.sim.actors().iter().find(|a| a.id == sprite.id) {
            let (ax, ay) =
                paced_coords(pacing, actor.pos_px(), actor.pos_interpolated_px(overstep));
            transform.translation.x = ax;
            transform.translation.y = map_h_px - ay;
            *visibility = visibility_for(actor.visible);
        }
    }

    for (follower_sprite, mut transform, mut visibility) in &mut follower_q {
        if !in_battle && let Some(follower) = sim_res.sim.followers().get(follower_sprite.index) {
            let (fx, fy) = paced_coords(
                pacing,
                follower.pos_px(),
                follower.pos_interpolated_px(overstep),
            );
            transform.translation.x = fx;
            transform.translation.y = map_h_px - fy;
            *visibility = Visibility::Inherited;
        } else {
            *visibility = Visibility::Hidden;
        }
    }

    let fade_alpha = sim_res.sim.screen_effect().fade_alpha.clamp(0.0, 1.0);
    for (mut bg, mut vis) in &mut fade_q {
        bg.0 = Color::srgba(0.0, 0.0, 0.0, fade_alpha);
        *vis = visibility_for(fade_alpha > 0.001);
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

    let (focus_x, focus_y) = sim_res
        .sim
        .camera_override()
        .map(|c| (c.x_px, c.y_px))
        .unwrap_or((px, py));
    let (cam_x, cam_y_top_down) = clamp_camera(
        focus_x,
        focus_y,
        map_w_px,
        map_h_px,
        metrics.logical_width,
        metrics.logical_height,
    );
    let cam_y = map_h_px - cam_y_top_down;
    match pacing {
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

fn paced_coords(pacing: FramePacing, snapped: (f32, f32), interp: (f32, f32)) -> (f32, f32) {
    match pacing {
        FramePacing::Snapped60Hz => (snapped.0.round(), snapped.1.round()),
        FramePacing::Interpolated => interp,
    }
}

const fn visibility_for(visible: bool) -> Visibility {
    if visible {
        Visibility::Inherited
    } else {
        Visibility::Hidden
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
