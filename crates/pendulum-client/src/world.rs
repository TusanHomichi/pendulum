use std::path::PathBuf;

use bevy::camera::visibility::RenderLayers;
use bevy::camera::{RenderTarget, ScalingMode, Viewport};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use kit_bevy_host::DisplayOutputTarget;
use pendulum_core::{
    BattleCombatant, BattleMenuFocus, BattleMode, CombatantSide, ContentStack, InputFrame,
    WorldSim, clamp_camera, compute_viewport,
};
use pendulum_schema::FramePacing;

use crate::crt_overlay::{ActiveViewportMetrics, SceneRenderTarget, WORLD_RENDER_LAYER};
use crate::input_map::{
    GamepadInputState, cancel_just_pressed, cancel_pressed, confirm_just_pressed, confirm_pressed,
    is_unclaimed_key, move_axes, turbo_just_pressed,
};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::mod_manager::ModManagerState;
use crate::session_ui::SessionState;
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
    let sim = stack.boot_world_sim(db).map_err(|err| err.to_string())?;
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

/// The first visible 2D row samples VOFS + 1. Shift the world camera once
/// so all tile layers and world sprites stay together.
pub(crate) const PPU_BG_SCANLINE_OFFSET_PX: f32 = 1.0;

/// Mode 7 projects directly into screen space.
pub(crate) const fn ppu_scanline_offset_px(in_mode7: bool) -> f32 {
    if in_mode7 {
        0.0
    } else {
        PPU_BG_SCANLINE_OFFSET_PX
    }
}

/// Resolves Bevy Y-up `MainCamera` translation `(x, y)` from clamped top-down
/// camera coordinates, screen shake, pacing mode, and Mode 7 state.
fn resolve_world_camera_xy(
    cam_top_down: (f32, f32),
    map_h_px: f32,
    shake_px: (f32, f32),
    pacing: FramePacing,
    in_mode7: bool,
) -> (f32, f32) {
    let scanline_offset = ppu_scanline_offset_px(in_mode7);
    let cam_y_unshifted = map_h_px - cam_top_down.1;
    match pacing {
        FramePacing::Snapped60Hz => (
            (cam_top_down.0 + shake_px.0).round(),
            (cam_y_unshifted - shake_px.1).round() - scanline_offset,
        ),
        FramePacing::Interpolated => (
            cam_top_down.0 + shake_px.0,
            cam_y_unshifted - shake_px.1 - scanline_offset,
        ),
    }
}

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
    session: Option<Res<SessionState>>,
    launcher: Res<LauncherState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut turbo: Option<ResMut<TurboState>>,
    mut dialogue_reveal: Option<ResMut<DialogueRevealState>>,
    mut menu: ResMut<FieldMenuState>,
    mut sim_res: ResMut<SimResource>,
) {
    if menu.consume_world_input_lock()
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
        || session.as_ref().is_some_and(|s| s.blocks_world())
        || settings.menu_open
        || launcher.open
        || menu.open
        || sim_res.sim.active_ending().is_some()
        || sim_res.sim.active_shop().is_some()
    {
        return;
    }

    let gp = gamepad.as_deref();
    if (turbo_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.turbo))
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
    session: Option<Res<SessionState>>,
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
        || session.as_ref().is_some_and(|s| s.blocks_world())
        || launcher.open
        || mod_manager.as_ref().is_some_and(|m| m.open)
        || menu.open
        || sim_res.sim.active_shop().is_some()
        || sim_res.sim.active_special_screen().is_some()
    {
        sim_res.queued_confirm = false;
        sim_res.queued_cancel = false;
        return;
    }

    let (move_x, move_y) = if sim_res.sim.active_ending().is_some() {
        (0, 0)
    } else {
        let (mut mx, mut my) = move_axes(&keys, &settings.settings.input);
        if let Some(gp) = gamepad.as_deref() {
            mx = (mx + gp.move_x).clamp(-1, 1);
            my = (my + gp.move_y).clamp(-1, 1);
        }
        (mx, my)
    };

    let confirm_edge = sim_res.queued_confirm;
    let cancel_edge = sim_res.queued_cancel;
    sim_res.queued_confirm = false;
    sim_res.queued_cancel = false;
    let gp = gamepad.as_deref();
    let confirm_held =
        confirm_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.confirm_held);
    let cancel_held =
        cancel_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.cancel_held);
    let dash_left_free = is_unclaimed_key(KeyCode::ShiftLeft, &settings.settings.input);
    let dash_right_free = is_unclaimed_key(KeyCode::ShiftRight, &settings.settings.input);
    let dash_held = (dash_left_free && keys.pressed(KeyCode::ShiftLeft))
        || (dash_right_free && keys.pressed(KeyCode::ShiftRight));
    let dash_pressed = (dash_left_free && keys.just_pressed(KeyCode::ShiftLeft))
        || (dash_right_free && keys.just_pressed(KeyCode::ShiftRight));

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
            confirm_pressed: step_idx == 0 && confirm_edge,
            cancel_pressed: step_idx == 0 && cancel_edge,
            confirm_held,
            cancel_held,
            dash_held,
            dash_pressed: step_idx == 0 && dash_pressed,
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
            Transform::from_xyz(fx, map_h_px - fy, pendulum_core::FOLLOWER_Z),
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
        Transform::from_xyz(px, map_h_px - py, pendulum_core::PLAYER_Z),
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
        CombatantSide::Party => pendulum_core::PLAYER_Z,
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
        let mut window_spec = kit_bevy_shell::window::WindowSpec::new("Pendulum", (1280, 720));
        window_spec.fullscreen = settings.settings.graphics.fullscreen;
        window_spec.vsync = settings.settings.graphics.vsync;
        window_spec.apply_live(&mut window);
        window_phys = Some((
            window.physical_width().max(1),
            window.physical_height().max(1),
        ));
    }

    let Some((phys_w, phys_h)) = output_target
        .as_deref()
        .map(|target| target.size())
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
    let (resolved_x, resolved_y) = resolve_world_camera_xy(
        (cam_x, cam_y_top_down),
        map_h_px,
        (screen.shake_offset_x_px, screen.shake_offset_y_px),
        pacing,
        in_mode7,
    );
    cam_tf.translation.x = resolved_x;
    cam_tf.translation.y = resolved_y;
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_core::FLIGHT_TRANSITION_TICKS;
    use pendulum_schema::{AspectMode, PlayerSettings, ScalingFilter};

    use super::*;

    #[test]
    fn ppu_scanline_offset_applies_to_2d_world_and_skips_mode7() {
        assert!((ppu_scanline_offset_px(false) - 1.0).abs() < f32::EPSILON);
        assert!(ppu_scanline_offset_px(true).abs() < f32::EPSILON);
    }

    #[test]
    fn world_camera_resolution_shifts_2d_scanline_across_edges_pacing_and_skips_mode7() {
        // 256x224 interior at VOFS (0, 0): clamp_camera stays unshifted at (128, 112),
        // while MainCamera shifts down by 1.0 in Bevy Y-up so screen_y=0 samples map_y=1.
        let clamped_224 = clamp_camera(0.0, 0.0, 256.0, 224.0, 256.0, 224.0);
        assert_eq!(clamped_224, (128.0, 112.0));
        let cam_224 = resolve_world_camera_xy(
            clamped_224,
            224.0,
            (0.0, 0.0),
            FramePacing::Snapped60Hz,
            false,
        );
        assert_eq!(cam_224, (128.0, 111.0));

        // 256x256 scrolling map at north edge (VOFS_y=0) and south edge (VOFS_y=32).
        let north = clamp_camera(32.0, 32.0, 256.0, 256.0, 256.0, 224.0);
        assert_eq!(north, (128.0, 112.0));
        assert_eq!(
            resolve_world_camera_xy(north, 256.0, (0.0, 0.0), FramePacing::Snapped60Hz, false),
            (128.0, 143.0)
        );
        let south = clamp_camera(32.0, 240.0, 256.0, 256.0, 256.0, 224.0);
        assert_eq!(south, (128.0, 144.0));
        assert_eq!(
            resolve_world_camera_xy(south, 256.0, (0.0, 0.0), FramePacing::Snapped60Hz, false),
            (128.0, 111.0)
        );

        // Small room (256x192 < 224) keeps logical_h = 192 and shifts by exact +1 scanline.
        let small = clamp_camera(64.0, 64.0, 256.0, 192.0, 256.0, 192.0);
        assert_eq!(small, (128.0, 96.0));
        assert_eq!(
            resolve_world_camera_xy(small, 192.0, (0.0, 0.0), FramePacing::Snapped60Hz, false),
            (128.0, 95.0)
        );

        // Interpolated pacing and shake preserve exact -1.0 Y shift and 0.0 X shift.
        let interp = resolve_world_camera_xy(
            (130.25, 112.75),
            256.0,
            (1.5, -2.25),
            FramePacing::Interpolated,
            false,
        );
        assert!((interp.0 - 131.75).abs() < 1e-6);
        assert!((interp.1 - (256.0 - 112.75 + 2.25 - 1.0)).abs() < 1e-6);

        // Snapped60Hz subtracts scanline_offset after rounding so cam_y + offset recovers
        // the exact unshifted snapped camera Y even around half-integer boundaries.
        let half = resolve_world_camera_xy(
            (128.0, 0.5),
            1.0,
            (0.0, 0.0),
            FramePacing::Snapped60Hz,
            false,
        );
        assert_eq!(half, (128.0, 0.0));

        // Mode 7 active: MainCamera stays unshifted (0.0 scanline offset).
        let mode7 = resolve_world_camera_xy(
            (256.0, 256.0),
            512.0,
            (0.0, 0.0),
            FramePacing::Snapped60Hz,
            true,
        );
        assert_eq!(mode7, (256.0, 256.0));
    }

    #[test]
    fn sync_entities_and_camera_shifts_2d_world_and_clears_offset_in_mode7() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let (stack, sim) = mount_sim(&[pack]).expect("mount sandbox");
        let initial_save = sim.to_save_data();

        let mut defaults = PlayerSettings::default();
        defaults.graphics.aspect_mode = AspectMode::FourByThreeSquare;
        defaults.graphics.scaling = ScalingFilter::Integer;
        defaults.graphics.frame_pacing = FramePacing::Snapped60Hz;

        let mut app = App::new();
        app.insert_resource(Time::<Fixed>::from_hz(60.0))
            .insert_resource(SettingsState::in_memory(defaults, "unused.json"))
            .init_resource::<Assets<Image>>()
            .init_resource::<ActiveViewportMetrics>()
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: "clockwork_square".to_string(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_systems(Update, sync_entities_and_camera);
        DisplayOutputTarget::insert_into(
            app.world_mut(),
            std::num::NonZeroU32::new(pendulum_core::viewport::SNES_LOGICAL_WIDTH).unwrap(),
            std::num::NonZeroU32::new(pendulum_core::viewport::SNES_LOGICAL_HEIGHT).unwrap(),
        )
        .unwrap();

        let cam_entity = app
            .world_mut()
            .spawn((
                MainCamera,
                Camera2d,
                Camera::default(),
                Projection::Orthographic(OrthographicProjection {
                    scaling_mode: ScalingMode::Fixed {
                        width: 256.0,
                        height: 224.0,
                    },
                    ..OrthographicProjection::default_2d()
                }),
                Transform::default(),
            ))
            .id();
        let player_entity = app
            .world_mut()
            .spawn((PlayerSprite, Transform::default(), Visibility::Inherited))
            .id();

        // 2D interior/field mode (`clockwork_square`, 384x256): +1 scanline camera shift,
        // world player sprite unshifted relative to BG, and simulation state untouched.
        app.update();
        {
            let sim = &app.world().resource::<SimResource>().sim;
            assert!(!sim.is_mode7_active());
            assert_eq!(sim.to_save_data(), initial_save);
            let map = sim.current_map();
            let map_w_px = f32::from(map.width) * f32::from(map.tile_size);
            let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
            let (px, py) = sim.player_pos_px();
            let (expected_x, expected_y_td) =
                clamp_camera(px, py, map_w_px, map_h_px, 256.0, 224.0);
            let cam_tf = app.world().get::<Transform>(cam_entity).expect("cam tf");
            let player_tf = app
                .world()
                .get::<Transform>(player_entity)
                .expect("player tf");
            assert_eq!(cam_tf.translation.x, expected_x.round());
            assert_eq!(
                cam_tf.translation.y,
                (map_h_px - expected_y_td).round() - PPU_BG_SCANLINE_OFFSET_PX
            );
            assert_eq!(player_tf.translation.x, px.round());
            assert_eq!(player_tf.translation.y, map_h_px - py.round());
        }

        // Transition to sandbox overworld on foot (2D PPU) -> still shifted by +1 scanline.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("clockwork_overworld", Some("from_square"))
                .expect("enter overworld");
            assert!(!sim_res.sim.is_mode7_active());
        }
        app.update();
        {
            let sim = &app.world().resource::<SimResource>().sim;
            let map = sim.current_map();
            let map_w_px = f32::from(map.width) * f32::from(map.tile_size);
            let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
            let (px, py) = sim.player_pos_px();
            let (_, expected_y_td) = clamp_camera(px, py, map_w_px, map_h_px, 256.0, 224.0);
            let cam_tf = app.world().get::<Transform>(cam_entity).expect("cam tf");
            assert_eq!(
                cam_tf.translation.y,
                (map_h_px - expected_y_td).round() - PPU_BG_SCANLINE_OFFSET_PX
            );
        }

        // Board the overworld craft into Mode 7 -> scanline offset clears to 0.0.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..22 {
                sim_res.sim.tick(InputFrame {
                    move_x: 1,
                    ..InputFrame::default()
                });
            }
            sim_res.sim.tick(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            });
            for _ in 0..usize::from(FLIGHT_TRANSITION_TICKS) {
                sim_res.sim.tick(InputFrame::default());
            }
            assert!(sim_res.sim.is_mode7_active());
        }
        app.update();
        {
            let sim = &app.world().resource::<SimResource>().sim;
            let map = sim.current_map();
            let map_w_px = f32::from(map.width) * f32::from(map.tile_size);
            let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
            let (px, py) = sim.player_pos_px();
            let (_, expected_y_td) = clamp_camera(px, py, map_w_px, map_h_px, 256.0, 224.0);
            let cam_tf = app.world().get::<Transform>(cam_entity).expect("cam tf");
            assert_eq!(cam_tf.translation.y, (map_h_px - expected_y_td).round());
        }
    }

    #[test]
    fn world_simulation_honors_rebound_directions_turbo_and_held_confirm_cancel() {
        use std::time::{SystemTime, UNIX_EPOCH};

        use crate::input_map::{RebindAction, assign_binding};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!(
            "pendulum-world-rebind-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_root).expect("create temp dir");

        let overlay_dir = temp_root.join("overlay");
        std::fs::create_dir_all(overlay_dir.join("assets/scripts")).expect("create scripts dir");
        std::fs::write(
            overlay_dir.join("mod.json"),
            r#"{"schema_version":1,"id":"world_rebind_test","name":"World Rebind Test","version":"0.1.0","kind":"overlay","requires":{"sandbox":"*"}}"#,
        )
        .expect("write mod.json");
        std::fs::write(
            overlay_dir.join("assets/scripts/clockwork_square.script"),
            concat!(
                "handler init(\"clockwork_square\") {\n",
                "  wait(1)\n",
                "  if input_held(\"confirm\") {\n",
                "    set_flag(\"held_confirm_seen\", true)\n",
                "  }\n",
                "  if input_held(\"cancel\") {\n",
                "    set_flag(\"held_cancel_seen\", true)\n",
                "  }\n",
                "}\n",
            ),
        )
        .expect("write square script");

        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let (stack, sim) =
            mount_sim(&[sandbox.clone(), overlay_dir]).expect("mount sandbox + overlay");
        let mut settings = SettingsState::open(
            temp_root.join("settings.json"),
            &kit_settings::MigrationContext::default(),
        );
        assign_binding(
            &mut settings.settings.input,
            RebindAction::MoveRight,
            KeyCode::KeyL,
        )
        .unwrap();
        assign_binding(
            &mut settings.settings.input,
            RebindAction::Turbo,
            KeyCode::KeyT,
        )
        .unwrap();
        assign_binding(
            &mut settings.settings.input,
            RebindAction::Confirm,
            KeyCode::KeyJ,
        )
        .unwrap();
        assign_binding(
            &mut settings.settings.input,
            RebindAction::Cancel,
            KeyCode::KeyQ,
        )
        .unwrap();

        let mut app = App::new();
        app.insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(GamepadInputState::default())
            .insert_resource(settings)
            .insert_resource(LauncherState::unscanned(
                temp_root.join("base"),
                sandbox,
                temp_root.join("roms"),
            ))
            .insert_resource(FieldMenuState::new(temp_root.join("saves")))
            .insert_resource(TurboState::default())
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: String::new(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_systems(Update, (capture_discrete_input, step_simulation).chain());

        // 1. Old Confirm (KeyZ) and old Cancel (KeyX) held during init wait(1) must NOT fire held input.
        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::KeyZ);
            keys.press(KeyCode::KeyX);
            keys.clear_just_pressed(KeyCode::KeyZ);
            keys.clear_just_pressed(KeyCode::KeyX);
            app.insert_resource(keys);
        }
        app.update();
        app.update();
        {
            let sim = &app.world().resource::<SimResource>().sim;
            assert!(
                !sim.flag("held_confirm_seen"),
                "old KeyZ must not trigger held confirm"
            );
            assert!(
                !sim.flag("held_cancel_seen"),
                "old KeyX must not trigger held cancel"
            );
        }

        // 2. Rebound Confirm (KeyJ) and Cancel (KeyQ) held (with just_pressed cleared) reach WorldSim.
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .enter_map("clockwork_square", Some("default"))
            .expect("re-enter square");
        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::KeyJ);
            keys.press(KeyCode::KeyQ);
            keys.clear_just_pressed(KeyCode::KeyJ);
            keys.clear_just_pressed(KeyCode::KeyQ);
            app.insert_resource(keys);
        }
        app.update();
        app.update();
        {
            let sim = &app.world().resource::<SimResource>().sim;
            assert!(
                sim.flag("held_confirm_seen"),
                "rebound held KeyJ must reach WorldSim"
            );
            assert!(
                sim.flag("held_cancel_seen"),
                "rebound held KeyQ must reach WorldSim"
            );
        }

        // 3. Rebound Turbo key (KeyT) toggles Turbo; old F4 does not.
        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::F4);
            app.insert_resource(keys);
        }
        app.update();
        assert!(!app.world().resource::<TurboState>().active);

        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::KeyT);
            app.insert_resource(keys);
        }
        app.update();
        assert!(app.world().resource::<TurboState>().active);

        // Toggle Turbo back off and test rebound directional movement (KeyL -> +X).
        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::KeyT);
            app.insert_resource(keys);
        }
        app.update();
        assert!(!app.world().resource::<TurboState>().active);

        let start_x = app.world().resource::<SimResource>().sim.player_pos_px().0;
        {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(KeyCode::KeyL);
            app.insert_resource(keys);
        }
        app.update();
        let moved_x = app.world().resource::<SimResource>().sim.player_pos_px().0;
        assert!(
            moved_x > start_x,
            "rebound MoveRight (KeyL) must move player right: {start_x} -> {moved_x}"
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
