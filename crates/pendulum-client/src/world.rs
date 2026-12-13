use std::path::PathBuf;

use bevy::camera::visibility::RenderLayers;
use bevy::camera::{RenderTarget, ScalingMode, Viewport};
use bevy::prelude::*;
use bevy::window::{MonitorSelection, PresentMode, PrimaryWindow, WindowMode};
use pendulum_core::{
    BattleCombatant, BattleMenuFocus, BattleMode, CombatantSide, ContentStack, InputFrame,
    WorldSim, clamp_camera, compute_viewport,
};
use pendulum_schema::FramePacing;

use crate::crt_overlay::{
    ActiveViewportMetrics, DisplayOutputTarget, SceneRenderTarget, WORLD_RENDER_LAYER,
};
use crate::input_map::{GamepadInputState, cancel_just_pressed, confirm_just_pressed};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::mod_manager::ModManagerState;
use crate::settings_store::SettingsState;
use crate::ui::DialogueRevealState;

/// Global turbo / fast-forward toggle (`F4`), stepping simulation by `turbo_multiplier` per tick.
#[derive(Resource, Debug, Default, Clone, Copy)]
pub struct TurboState {
    pub active: bool,
}

/// Ordering set for world/camera/combatant transform sync before PPU parallax & sprite animation updates.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WorldSyncSet;

/// Pure-Rust deterministic simulation held inside a Bevy resource.
#[derive(Resource)]
pub struct SimResource {
    pub sim: WorldSim,
    pub stack: ContentStack,
    pub pack_generation: u64,
    pub rendered_map_id: String,
    pub queued_confirm: bool,
    pub queued_cancel: bool,
}

impl SimResource {
    pub fn mounted_pack_dirs(&self) -> Vec<PathBuf> {
        self.stack
            .packs()
            .iter()
            .map(|pack| pack.root.clone())
            .collect()
    }

    pub fn mounted_pack_ids(&self) -> Vec<String> {
        self.stack
            .packs()
            .iter()
            .map(|pack| pack.manifest.id.to_string())
            .collect()
    }

    /// Activates a newly mounted stack; the field menu's save slots follow
    /// it, so saves made under one pack set never land in another's folder.
    pub fn apply_pack_swap(
        &mut self,
        stack: ContentStack,
        sim: WorldSim,
        menu: &mut FieldMenuState,
    ) {
        menu.follow_packs(&stack);
        self.sim = sim;
        self.stack = stack;
        self.pack_generation = self.pack_generation.wrapping_add(1);
        self.rendered_map_id.clear();
        self.queued_confirm = false;
        self.queued_cancel = false;
    }
}

/// Mounts `pack_dirs` into a [`ContentStack`], loads its merged database, and initializes a [`WorldSim`].
pub fn mount_sim(pack_dirs: &[PathBuf]) -> Result<(ContentStack, WorldSim), String> {
    let stack = ContentStack::mount(pack_dirs).map_err(|err| err.to_string())?;
    let db = stack.load_database().map_err(|err| err.to_string())?;
    let sim = WorldSim::new(db).map_err(|err| err.to_string())?;
    Ok((stack, sim))
}

#[derive(Component)]
pub struct MainCamera;

#[derive(Component)]
struct MapEntity;

#[derive(Component)]
pub(crate) struct PlayerSprite;

#[derive(Component)]
pub(crate) struct ActorSprite {
    pub(crate) id: String,
}

#[derive(Component)]
pub(crate) struct PartyFollowerSprite {
    pub(crate) index: usize,
}

#[derive(Component)]
struct BattleEntity;

#[derive(Component)]
pub(crate) struct BattleCombatantSprite {
    pub(crate) side: CombatantSide,
    pub(crate) index: usize,
    pub(crate) def_id: String,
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
        .add_systems(
            Update,
            capture_discrete_input
                .after(crate::menu_ui::MenuInputSet)
                .after(crate::ui::SettingsInputSet)
                .before(LauncherInputSet),
        )
        .add_systems(FixedUpdate, step_simulation)
        .add_systems(
            Update,
            (
                sync_map_if_changed,
                sync_battle_sprites,
                sync_entities_and_camera,
            )
                .chain()
                .in_set(WorldSyncSet),
        );
}

fn setup_camera(mut commands: Commands, scene_rt: Option<Res<SceneRenderTarget>>) {
    let camera = Camera {
        order: 0,
        ..default()
    };
    let projection = Projection::Orthographic(OrthographicProjection {
        scaling_mode: ScalingMode::Fixed {
            width: 256.0,
            height: 224.0,
        },
        ..OrthographicProjection::default_2d()
    });
    if let Some(rt) = scene_rt {
        commands.spawn((
            MainCamera,
            Camera2d,
            camera,
            RenderTarget::Image(rt.image.clone().into()),
            RenderLayers::layer(WORLD_RENDER_LAYER),
            projection,
        ));
    } else {
        commands.spawn((MainCamera, Camera2d, camera, projection));
    }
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_discrete_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut turbo: Option<ResMut<TurboState>>,
    mut dialogue_reveal: Option<ResMut<DialogueRevealState>>,
    mut menu: ResMut<FieldMenuState>,
    mut sim_res: ResMut<SimResource>,
) {
    if menu.consume_world_input_lock()
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
        || settings.menu_open
        || launcher.open
        || menu.open
        || sim_res.sim.active_ending().is_some()
        || sim_res.sim.active_shop().is_some()
    {
        return;
    }

    let gp = gamepad.as_deref();
    if (keys.just_pressed(KeyCode::F4) || gp.is_some_and(|g| g.turbo))
        && let Some(turbo_state) = turbo.as_deref_mut()
    {
        turbo_state.active = !turbo_state.active;
    }

    if confirm_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.confirm) {
        if let Some(dialogue) = sim_res.sim.active_dialogue()
            && let Some(reveal) = dialogue_reveal.as_deref_mut()
        {
            reveal.sync_with_dialogue(Some(dialogue), settings.settings.gameplay.text_speed);
            if !reveal.is_complete() {
                reveal.complete_now();
                return;
            }
        }
        sim_res.queued_confirm = true;
    }
    if cancel_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.cancel) {
        sim_res.queued_cancel = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn step_simulation(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    settings: Res<SettingsState>,
    launcher: Res<LauncherState>,
    mod_manager: Option<Res<ModManagerState>>,
    turbo: Option<Res<TurboState>>,
    mut dialogue_reveal: Option<ResMut<DialogueRevealState>>,
    menu: Res<FieldMenuState>,
    mut sim_res: ResMut<SimResource>,
) {
    let target_battle_mode = if settings.settings.gameplay.wait_mode_atb {
        BattleMode::Wait
    } else {
        BattleMode::Active
    };
    if sim_res.sim.battle_mode() != target_battle_mode {
        sim_res.sim.set_battle_mode(target_battle_mode);
    }

    if settings.menu_open
        || launcher.open
        || mod_manager.as_ref().is_some_and(|m| m.open)
        || menu.open
        || sim_res.sim.active_shop().is_some()
    {
        sim_res.queued_confirm = false;
        sim_res.queued_cancel = false;
        return;
    }

    let (move_x, move_y) = if sim_res.sim.active_ending().is_some() {
        (0, 0)
    } else {
        let mut mx = 0i8;
        let mut my = 0i8;
        if keys.pressed(KeyCode::ArrowLeft) || keys.pressed(KeyCode::KeyA) {
            mx -= 1;
        }
        if keys.pressed(KeyCode::ArrowRight) || keys.pressed(KeyCode::KeyD) {
            mx += 1;
        }
        if keys.pressed(KeyCode::ArrowUp) || keys.pressed(KeyCode::KeyW) {
            my -= 1;
        }
        if keys.pressed(KeyCode::ArrowDown) || keys.pressed(KeyCode::KeyS) {
            my += 1;
        }
        if let Some(gp) = gamepad.as_deref() {
            mx = (mx + gp.move_x).clamp(-1, 1);
            my = (my + gp.move_y).clamp(-1, 1);
        }
        (mx, my)
    };

    let confirm_pressed = sim_res.queued_confirm;
    let cancel_pressed = sim_res.queued_cancel;
    sim_res.queued_confirm = false;
    sim_res.queued_cancel = false;

    let steps = if turbo.as_ref().is_some_and(|t| t.active)
        && sim_res.sim.active_dialogue().is_none()
        && sim_res.sim.active_choice().is_none()
    {
        usize::from(settings.settings.gameplay.turbo_multiplier.clamp(2, 4))
    } else {
        1
    };

    for step_idx in 0..steps {
        sim_res.sim.tick(InputFrame {
            move_x,
            move_y,
            confirm_pressed: step_idx == 0 && confirm_pressed,
            cancel_pressed: step_idx == 0 && cancel_pressed,
        });
        if let Some(reveal) = dialogue_reveal.as_deref_mut() {
            reveal.advance_tick(
                sim_res.sim.active_dialogue(),
                settings.settings.gameplay.text_speed,
            );
        }
    }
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
    let tile_px = f32::from(map.tile_size);
    let map_h_px = f32::from(map.height) * tile_px;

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
    let needs_rebuild = combatant_q.iter().count() != expected_sprites
        || combatant_q.iter().any(|(sprite, _, _)| {
            let expected = match sprite.side {
                CombatantSide::Party => battle.party.get(sprite.index),
                CombatantSide::Enemy => battle.enemies.get(sprite.index),
            };
            expected.is_none_or(|c| c.def_id != sprite.def_id)
        });
    if needs_rebuild {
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
            Transform::from_xyz(0.0, 0.0, 21.0),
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
        BattleCombatantSprite {
            side,
            index,
            def_id: combatant.def_id.clone(),
        },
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
    scene_rt: Option<Res<SceneRenderTarget>>,
    output_target: Option<Res<DisplayOutputTarget>>,
    mut active_viewport: Option<ResMut<ActiveViewportMetrics>>,
    mut window_q: Query<&mut Window, With<PrimaryWindow>>,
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
    let in_mode7 = sim_res.sim.is_mode7_active();

    let (px, py) = paced_coords(
        pacing,
        sim_res.sim.player_pos_px(),
        sim_res.sim.player_pos_interpolated_px(overstep),
    );

    if let Ok((mut transform, mut visibility)) = player_q.single_mut() {
        transform.translation.x = px;
        transform.translation.y = map_h_px - py;
        *visibility = visibility_for(!in_battle && !in_mode7);
    }

    for (sprite, mut transform, mut visibility) in &mut actor_q {
        if let Some(actor) = sim_res.sim.actors().iter().find(|a| a.id == sprite.id) {
            let (ax, ay) =
                paced_coords(pacing, actor.pos_px(), actor.pos_interpolated_px(overstep));
            transform.translation.x = ax;
            transform.translation.y = map_h_px - ay;
            *visibility = visibility_for(!in_mode7 && actor.visible);
        }
    }

    for (follower_sprite, mut transform, mut visibility) in &mut follower_q {
        if !in_battle
            && !in_mode7
            && let Some(follower) = sim_res.sim.followers().get(follower_sprite.index)
        {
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

    let screen = sim_res.sim.screen_effect();
    let fade_alpha = screen.fade_alpha.clamp(0.0, 1.0);
    let [fr, fg, fb] = screen.fade_color;
    for (mut bg, mut vis) in &mut fade_q {
        bg.0 = Color::srgba(
            f32::from(fr) / 255.0,
            f32::from(fg) / 255.0,
            f32::from(fb) / 255.0,
            fade_alpha,
        );
        *vis = visibility_for(fade_alpha > 0.001);
    }

    let mut window_phys = None;
    if let Ok(mut window) = window_q.single_mut() {
        let target_mode = if settings.settings.graphics.fullscreen {
            WindowMode::BorderlessFullscreen(MonitorSelection::Current)
        } else {
            WindowMode::Windowed
        };
        if window.mode != target_mode {
            window.mode = target_mode;
        }
        let target_present = if settings.settings.graphics.vsync {
            PresentMode::AutoVsync
        } else {
            PresentMode::AutoNoVsync
        };
        if window.present_mode != target_present {
            window.present_mode = target_present;
        }
        window_phys = Some((
            window.physical_width().max(1),
            window.physical_height().max(1),
        ));
    }

    let Some((phys_w, phys_h)) = output_target
        .as_deref()
        .map(|_| {
            (
                pendulum_core::viewport::SNES_LOGICAL_WIDTH,
                pendulum_core::viewport::SNES_LOGICAL_HEIGHT,
            )
        })
        .or(window_phys)
    else {
        return;
    };

    let Ok((mut camera, mut projection, mut cam_tf)) = camera_q.single_mut() else {
        return;
    };
    let metrics = compute_viewport(
        phys_w,
        phys_h,
        map_w_px as u32,
        map_h_px as u32,
        settings.settings.graphics.aspect_mode,
        settings.settings.graphics.scaling,
    );
    if let Some(vp) = active_viewport.as_deref_mut() {
        vp.metrics = metrics;
    }

    if scene_rt.is_some() {
        camera.viewport = None;
    } else {
        camera.viewport = Some(Viewport {
            physical_position: UVec2::new(metrics.output_rect.x, metrics.output_rect.y),
            physical_size: UVec2::new(metrics.output_rect.width, metrics.output_rect.height),
            ..default()
        });
    }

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
    let shake_x = screen.shake_offset_x_px;
    let shake_y = screen.shake_offset_y_px;
    match pacing {
        FramePacing::Snapped60Hz => {
            cam_tf.translation.x = (cam_x + shake_x).round();
            cam_tf.translation.y = (cam_y - shake_y).round();
        }
        FramePacing::Interpolated => {
            cam_tf.translation.x = cam_x + shake_x;
            cam_tf.translation.y = cam_y - shake_y;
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
