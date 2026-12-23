use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{
    ACTION_ANIM_TICKS, BattleMenuFocus, BattleMode, BattlePhase, BattleState, GameDatabase,
    PopupKind, status_short_label,
};
use pendulum_schema::{
    AoeGeometry, Element, FontStyle, InputBindings, MultipartRole, TechDef, TechKind,
};

use crate::crt_overlay::WORLD_RENDER_LAYER;
use crate::input_map::{RebindAction, action_primary_label, cancel_hint_label, confirm_hint_label};
use crate::settings_store::SettingsState;
use crate::snes_chrome;
use crate::ui::DialoguePortraitCache;
use crate::world::SimResource;

const MAX_PARTY_HUD_SLOTS: usize = 3;

#[derive(Component)]
struct BattleHudPanel;

#[derive(Component)]
struct BattleCommandText;

#[derive(Component)]
struct BattleEnemyText;

#[derive(Component)]
struct BattlePartyRow(usize);

#[derive(Component)]
struct BattlePartyPortrait(usize);

#[derive(Component)]
struct BattlePartyNameText(usize);

#[derive(Component)]
struct BattlePartyHpText(usize);

#[derive(Component)]
struct BattlePartyMpText(usize);

#[derive(Component)]
struct BattlePartyAtbFill(usize);

#[derive(Component)]
struct BattlePartyTagText(usize);

#[derive(Component)]
struct BattlePopupEntity;

#[derive(Component)]
struct BattleFxEntity;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_battle_hud).add_systems(
        Update,
        (sync_battle_hud, sync_battle_popups, sync_battle_fx),
    );
}

fn setup_battle_hud(mut commands: Commands) {
    snes_chrome::spawn_snes_window(
        &mut commands,
        BattleHudPanel,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(5.0),
            right: Val::Percent(5.0),
            bottom: Val::Px(14.0),
            ..default()
        },
        Node {
            flex_direction: FlexDirection::Row,
            column_gap: Val::Px(16.0),
            padding: UiRect::all(Val::Px(12.0)),
            ..default()
        },
        snes_chrome::BATTLE_INNER_BG,
        22,
        |row| {
            row.spawn((
                Node {
                    min_width: Val::Percent(36.0),
                    max_width: Val::Percent(44.0),
                    padding: UiRect::right(Val::Px(12.0)),
                    border: UiRect::right(Val::Px(2.0)),
                    ..default()
                },
                BorderColor::all(snes_chrome::PANE_DIVIDER),
            ))
            .with_child((
                BattleCommandText,
                Text::new(""),
                TextFont::from_font_size(15.0),
                TextColor(snes_chrome::HEADER_GOLD),
            ));

            row.spawn(Node {
                flex_grow: 1.0,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(6.0),
                ..default()
            })
            .with_children(|status_col| {
                for slot in 0..MAX_PARTY_HUD_SLOTS {
                    status_col
                        .spawn((
                            BattlePartyRow(slot),
                            Node {
                                width: Val::Percent(100.0),
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: Val::Px(8.0),
                                padding: UiRect::axes(Val::Px(8.0), Val::Px(4.0)),
                                border: UiRect::all(Val::Px(1.5)),
                                display: Display::None,
                                ..default()
                            },
                            BackgroundColor(snes_chrome::IDLE_ROW_BG),
                            BorderColor::all(snes_chrome::IDLE_ROW_BORDER),
                        ))
                        .with_children(|member_row| {
                            member_row.spawn((
                                BattlePartyPortrait(slot),
                                ImageNode::default(),
                                Node {
                                    width: Val::Px(26.0),
                                    height: Val::Px(26.0),
                                    display: Display::None,
                                    ..default()
                                },
                            ));
                            member_row.spawn((
                                BattlePartyNameText(slot),
                                Node {
                                    min_width: Val::Px(74.0),
                                    ..default()
                                },
                                Text::new(""),
                                TextFont::from_font_size(14.0),
                                TextColor(snes_chrome::BODY_WHITE),
                            ));
                            member_row.spawn((
                                BattlePartyHpText(slot),
                                Node {
                                    min_width: Val::Px(96.0),
                                    ..default()
                                },
                                Text::new(""),
                                TextFont::from_font_size(14.0),
                                TextColor(snes_chrome::HP_OK),
                            ));
                            member_row.spawn((
                                BattlePartyMpText(slot),
                                Node {
                                    min_width: Val::Px(72.0),
                                    ..default()
                                },
                                Text::new(""),
                                TextFont::from_font_size(14.0),
                                TextColor(snes_chrome::MP_CYAN),
                            ));
                            member_row
                                .spawn((
                                    Node {
                                        width: Val::Px(92.0),
                                        height: Val::Px(10.0),
                                        padding: UiRect::all(Val::Px(1.0)),
                                        border: UiRect::all(Val::Px(1.0)),
                                        ..default()
                                    },
                                    BackgroundColor(snes_chrome::ATB_TRACK_BG),
                                    BorderColor::all(snes_chrome::ATB_TRACK_BORDER),
                                ))
                                .with_child((
                                    BattlePartyAtbFill(slot),
                                    Node {
                                        width: Val::Percent(0.0),
                                        height: Val::Percent(100.0),
                                        ..default()
                                    },
                                    BackgroundColor(snes_chrome::ATB_FILL_CHARGING),
                                ));
                            member_row.spawn((
                                BattlePartyTagText(slot),
                                Node {
                                    flex_grow: 1.0,
                                    ..default()
                                },
                                Text::new(""),
                                TextFont::from_font_size(13.0),
                                TextColor(snes_chrome::HEADER_GOLD),
                            ));
                        });
                }

                status_col
                    .spawn((
                        Node {
                            width: Val::Percent(100.0),
                            padding: UiRect::top(Val::Px(4.0)),
                            border: UiRect::top(Val::Px(1.0)),
                            ..default()
                        },
                        BorderColor::all(snes_chrome::PANE_DIVIDER),
                    ))
                    .with_child((
                        BattleEnemyText,
                        Text::new(""),
                        TextFont::from_font_size(14.0),
                        TextColor(snes_chrome::HINT_SILVER),
                    ));
            });
        },
    );
}

type BattleCommandQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<BattleCommandText>,
        Without<BattleEnemyText>,
        Without<BattlePartyNameText>,
        Without<BattlePartyHpText>,
        Without<BattlePartyMpText>,
        Without<BattlePartyTagText>,
    ),
>;
type BattleEnemyQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (
        With<BattleEnemyText>,
        Without<BattleCommandText>,
        Without<BattlePartyNameText>,
        Without<BattlePartyHpText>,
        Without<BattlePartyMpText>,
        Without<BattlePartyTagText>,
    ),
>;
type BattlePartyRowQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyRow,
        &'static mut Node,
        &'static mut BackgroundColor,
        &'static mut BorderColor,
    ),
    (
        Without<BattlePartyPortrait>,
        Without<BattlePartyAtbFill>,
        Without<BattleHudPanel>,
    ),
>;
type BattlePartyPortraitQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyPortrait,
        &'static mut ImageNode,
        &'static mut Node,
    ),
    (Without<BattlePartyRow>, Without<BattlePartyAtbFill>),
>;
type BattlePartyAtbQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyAtbFill,
        &'static mut Node,
        &'static mut BackgroundColor,
    ),
    (Without<BattlePartyRow>, Without<BattlePartyPortrait>),
>;
type BattlePartyNameQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyNameText,
        &'static mut Text,
        &'static mut TextFont,
        &'static mut TextColor,
    ),
    (
        Without<BattleCommandText>,
        Without<BattleEnemyText>,
        Without<BattlePartyHpText>,
        Without<BattlePartyMpText>,
        Without<BattlePartyTagText>,
    ),
>;
type BattlePartyHpQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyHpText,
        &'static mut Text,
        &'static mut TextFont,
        &'static mut TextColor,
    ),
    (
        Without<BattleCommandText>,
        Without<BattleEnemyText>,
        Without<BattlePartyNameText>,
        Without<BattlePartyMpText>,
        Without<BattlePartyTagText>,
    ),
>;
type BattlePartyMpQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyMpText,
        &'static mut Text,
        &'static mut TextFont,
    ),
    (
        Without<BattleCommandText>,
        Without<BattleEnemyText>,
        Without<BattlePartyNameText>,
        Without<BattlePartyHpText>,
        Without<BattlePartyTagText>,
    ),
>;
type BattlePartyTagQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static BattlePartyTagText,
        &'static mut Text,
        &'static mut TextFont,
        &'static mut TextColor,
    ),
    (
        Without<BattleCommandText>,
        Without<BattleEnemyText>,
        Without<BattlePartyNameText>,
        Without<BattlePartyHpText>,
        Without<BattlePartyMpText>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_battle_hud(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    portrait_cache: Option<Res<DialoguePortraitCache>>,
    mut panel_q: Query<&mut Visibility, With<BattleHudPanel>>,
    mut cmd_q: BattleCommandQuery,
    mut enemy_q: BattleEnemyQuery,
    mut row_q: BattlePartyRowQuery,
    mut portrait_q: BattlePartyPortraitQuery,
    mut atb_q: BattlePartyAtbQuery,
    mut name_q: BattlePartyNameQuery,
    mut hp_q: BattlePartyHpQuery,
    mut mp_q: BattlePartyMpQuery,
    mut tag_q: BattlePartyTagQuery,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let Some(battle) = sim_res.sim.active_battle() else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;

    let (cmd_size, status_size, tag_size) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (14.0, 13.5, 12.0),
        FontStyle::ModernHd => (15.5, 14.5, 13.0),
    };

    if let Ok((mut text, mut font)) = cmd_q.single_mut() {
        text.0 = format_command_panel(
            battle,
            sim_res.sim.db(),
            sim_res.sim.inventory(),
            &settings.settings.input,
        );
        font.font_size = FontSize::Px(cmd_size);
    }
    if let Ok((mut text, mut font)) = enemy_q.single_mut() {
        text.0 = format_enemy_roster(battle);
        font.font_size = FontSize::Px(status_size);
    }

    let tick = sim_res.sim.tick_count();
    let wait_paused = battle.is_wait_paused();
    for (row, mut node, mut bg, mut border) in &mut row_q {
        if let Some(member) = battle.party.get(row.0) {
            node.display = Display::Flex;
            let is_active = battle.active_turn_party_idx == Some(row.0);
            bg.0 = if is_active {
                snes_chrome::ACTIVE_ROW_BG
            } else {
                snes_chrome::IDLE_ROW_BG
            };
            *border = BorderColor::all(if is_active {
                snes_chrome::ACTIVE_ROW_BORDER
            } else if !member.is_alive() {
                snes_chrome::HP_KO
            } else {
                snes_chrome::IDLE_ROW_BORDER
            });
        } else {
            node.display = Display::None;
        }
    }

    for (slot, mut img, mut node) in &mut portrait_q {
        let handle = battle
            .party
            .get(slot.0)
            .and_then(|m| portrait_cache.as_deref().and_then(|c| c.get(&m.def_id)));
        if let Some(h) = handle {
            img.image = h;
            node.display = Display::Flex;
        } else {
            node.display = Display::None;
        }
    }

    for (slot, mut fill_node, mut bg) in &mut atb_q {
        if let Some(member) = battle.party.get(slot.0) {
            fill_node.width = Val::Percent((member.atb_fraction() * 100.0).clamp(0.0, 100.0));
            bg.0 = snes_chrome::atb_bar_color(member.is_ready(), wait_paused, tick);
        } else {
            fill_node.width = Val::Percent(0.0);
        }
    }

    for (slot, mut text, mut font, mut color) in &mut name_q {
        if let Some(member) = battle.party.get(slot.0) {
            let mark = if battle.active_turn_party_idx == Some(slot.0) {
                ">"
            } else {
                " "
            };
            text.0 = format!("{mark}{}", member.name);
            font.font_size = FontSize::Px(status_size);
            color.0 = if !member.is_alive() {
                snes_chrome::HP_KO
            } else if battle.active_turn_party_idx == Some(slot.0) {
                snes_chrome::HEADER_GOLD
            } else {
                snes_chrome::BODY_WHITE
            };
        }
    }

    for (slot, mut text, mut font, mut color) in &mut hp_q {
        if let Some(member) = battle.party.get(slot.0) {
            text.0 = format!("HP {:>3}/{:<3}", member.hp, member.max_hp);
            font.font_size = FontSize::Px(status_size);
            color.0 = snes_chrome::hp_status_color(member.hp, member.max_hp);
        }
    }

    for (slot, mut text, mut font) in &mut mp_q {
        if let Some(member) = battle.party.get(slot.0) {
            text.0 = format!("MP {:>2}/{:<2}", member.mp, member.max_mp);
            font.font_size = FontSize::Px(status_size);
        }
    }

    for (slot, mut text, mut font, mut color) in &mut tag_q {
        if let Some(member) = battle.party.get(slot.0) {
            let state_tag = if !member.is_alive() {
                "KO"
            } else if member.is_ready() {
                "READY"
            } else if wait_paused {
                "WAIT"
            } else {
                ""
            };
            let status_str = format_status_badges(&member.statuses);
            text.0 = format!("{state_tag}{status_str}").trim().to_string();
            font.font_size = FontSize::Px(tag_size);
            color.0 = if !member.is_alive() {
                snes_chrome::HP_KO
            } else if member.is_ready() {
                snes_chrome::HEADER_GOLD
            } else {
                snes_chrome::HINT_SILVER
            };
        }
    }
}

fn sync_battle_popups(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    existing_q: Query<Entity, With<BattlePopupEntity>>,
) {
    for entity in &existing_q {
        commands.entity(entity).despawn();
    }

    let Some(battle) = sim_res.sim.active_battle() else {
        return;
    };

    let map = sim_res.sim.current_map();
    let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
    let world_layer = RenderLayers::layer(WORLD_RENDER_LAYER);

    for popup in &battle.popups {
        let (px, py) = popup.pos_px();
        let (label, color, font_size) = match &popup.kind {
            PopupKind::Damage => (
                format!("{}", popup.value),
                Color::srgb(1.0, 0.94, 0.88),
                10.0,
            ),
            PopupKind::Critical => (
                format!("{}!", popup.value),
                Color::srgb(1.0, 0.90, 0.24),
                12.0,
            ),
            PopupKind::Heal => (
                format!("+{}", popup.value),
                Color::srgb(0.38, 0.96, 0.56),
                10.0,
            ),
            PopupKind::Miss => ("MISS".to_string(), Color::srgb(0.78, 0.82, 0.90), 10.0),
            PopupKind::Status(tag) => (tag.clone(), Color::srgb(0.55, 0.90, 1.0), 10.0),
            PopupKind::Immune => ("IMMUNE".to_string(), Color::srgb(0.75, 0.78, 0.86), 10.0),
        };
        commands.spawn((
            BattlePopupEntity,
            Text2d::new(label),
            TextFont::from_font_size(font_size),
            TextColor(color),
            Transform::from_xyz(px, map_h_px - py, 25.0),
            world_layer.clone(),
        ));
    }
}

/// Resolves an expressive battlefield FX tint for an active battle action or tech name.
pub(crate) fn battle_action_fx_color(label: &str, db: &GameDatabase) -> Color {
    if let Some(tech) = db
        .techs
        .values()
        .find(|t| t.name.eq_ignore_ascii_case(label))
    {
        if tech.is_heal || tech.revive {
            return Color::srgba(0.32, 0.96, 0.58, 0.85);
        }
        return match tech.element {
            Element::Fire => Color::srgba(1.0, 0.42, 0.16, 0.88),
            Element::Water => Color::srgba(0.24, 0.78, 1.0, 0.88),
            Element::Lightning => Color::srgba(1.0, 0.92, 0.28, 0.90),
            Element::Shadow => Color::srgba(0.68, 0.34, 0.96, 0.88),
            Element::Physical => Color::srgba(0.98, 0.94, 0.78, 0.85),
        };
    }
    let lower = label.to_ascii_lowercase();
    if lower.contains("heal") || lower.contains("tonic") || lower.contains("potion") {
        Color::srgba(0.32, 0.96, 0.58, 0.85)
    } else if lower.contains("fire") || lower.contains("flame") {
        Color::srgba(1.0, 0.42, 0.16, 0.88)
    } else if lower.contains("ice") || lower.contains("water") {
        Color::srgba(0.24, 0.78, 1.0, 0.88)
    } else if lower.contains("bolt") || lower.contains("volt") || lower.contains("light") {
        Color::srgba(1.0, 0.92, 0.28, 0.90)
    } else {
        Color::srgba(0.98, 0.90, 0.62, 0.82)
    }
}

fn sync_battle_fx(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    existing_q: Query<Entity, With<BattleFxEntity>>,
) {
    for entity in &existing_q {
        commands.entity(entity).despawn();
    }

    let Some(battle) = sim_res.sim.active_battle() else {
        return;
    };
    let map = sim_res.sim.current_map();
    let map_h_px = f32::from(map.height) * f32::from(map.tile_size);
    let world_layer = RenderLayers::layer(WORLD_RENDER_LAYER);
    let pulse = ((sim_res.sim.tick_count() as f32) * 0.22).sin() * 0.5 + 0.5;

    match &battle.phase {
        BattlePhase::ActionAnim {
            actor_name,
            label,
            ticks_remaining,
        } => {
            let progress = 1.0
                - (f32::from(*ticks_remaining) / f32::from(ACTION_ANIM_TICKS.max(1)))
                    .clamp(0.0, 1.0);
            let tint = battle_action_fx_color(label, sim_res.sim.db());
            // Center burst over the most recent popup or acting combatant.
            let (fx_x, fx_y) = battle
                .popups
                .last()
                .map(|p| {
                    (
                        p.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
                        p.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
                    )
                })
                .or_else(|| {
                    battle
                        .party
                        .iter()
                        .chain(&battle.enemies)
                        .find(|c| c.name == *actor_name)
                        .map(|c| {
                            (
                                c.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
                                c.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
                            )
                        })
                })
                .unwrap_or((128.0, 112.0));
            let radius = 10.0 + progress * 22.0;
            let fade = (1.0 - progress * 0.65).clamp(0.2, 1.0);
            let burst_color = tint.with_alpha(fade * 0.72);
            commands.spawn((
                BattleFxEntity,
                Sprite::from_color(burst_color, Vec2::new(radius, radius * 0.72)),
                Transform::from_xyz(fx_x, map_h_px - fx_y, 24.0).with_rotation(
                    Quat::from_rotation_z(progress * std::f32::consts::FRAC_PI_2),
                ),
                world_layer.clone(),
            ));
            commands.spawn((
                BattleFxEntity,
                Sprite::from_color(
                    Color::srgba(1.0, 0.98, 0.92, fade * 0.85),
                    Vec2::new(radius * 0.45, radius * 0.45),
                ),
                Transform::from_xyz(fx_x, map_h_px - fx_y, 24.2),
                world_layer,
            ));
        }
        BattlePhase::PhaseTransition {
            actor_name,
            ticks_remaining,
            ..
        } => {
            if let Some(boss) = battle.enemies.iter().find(|e| e.name == *actor_name) {
                let bx = boss.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                let by = boss.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                let wave = 18.0 + ((f32::from(*ticks_remaining) * 0.35).sin().abs()) * 16.0;
                commands.spawn((
                    BattleFxEntity,
                    Sprite::from_color(Color::srgba(0.95, 0.30, 0.85, 0.55), Vec2::new(wave, wave)),
                    Transform::from_xyz(bx, map_h_px - by, 24.0),
                    world_layer,
                ));
            }
        }
        BattlePhase::Active => {
            if let Some(actor) = battle.active_actor() {
                let ax = actor.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                let ay = actor.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                let bob = pulse * 3.0;
                commands.spawn((
                    BattleFxEntity,
                    Sprite::from_color(Color::srgba(1.0, 0.90, 0.32, 0.92), Vec2::new(7.0, 7.0)),
                    Transform::from_xyz(ax, map_h_px - ay + 15.0 + bob, 24.0)
                        .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4)),
                    world_layer.clone(),
                ));
            }
            match &battle.menu {
                Some(BattleMenuFocus::TargetEnemy { selected_enemy, .. }) => {
                    if let Some(enemy) = battle.enemies.get(*selected_enemy) {
                        let ex = enemy.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                        let ey = enemy.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                        let bob = pulse * 3.5;
                        commands.spawn((
                            BattleFxEntity,
                            Sprite::from_color(
                                Color::srgba(1.0, 0.36, 0.24, 0.94),
                                Vec2::new(8.0, 8.0),
                            ),
                            Transform::from_xyz(ex, map_h_px - ey + 17.0 + bob, 24.5)
                                .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4)),
                            world_layer,
                        ));
                    }
                }
                Some(BattleMenuFocus::TargetAlly { selected_ally, .. }) => {
                    if let Some(ally) = battle.party.get(*selected_ally) {
                        let tx = ally.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                        let ty = ally.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
                        let bob = pulse * 3.5;
                        commands.spawn((
                            BattleFxEntity,
                            Sprite::from_color(
                                Color::srgba(0.32, 0.96, 0.58, 0.94),
                                Vec2::new(8.0, 8.0),
                            ),
                            Transform::from_xyz(tx, map_h_px - ty + 17.0 + bob, 24.5)
                                .with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4)),
                            world_layer,
                        ));
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn format_command_panel(
    battle: &BattleState,
    db: &GameDatabase,
    inventory: &std::collections::BTreeMap<String, u16>,
    bindings: &InputBindings,
) -> String {
    let mode_tag = match battle.mode {
        BattleMode::Active => "ACTIVE",
        BattleMode::Wait if battle.is_wait_paused() => "WAIT PAUSED",
        BattleMode::Wait => "WAIT",
    };
    let confirm_key = action_primary_label(bindings, RebindAction::Confirm);
    let confirm_hint = confirm_hint_label(bindings);
    let cancel_key = cancel_hint_label(bindings);

    match &battle.phase {
        BattlePhase::Intro { .. } => format!("ENCOUNTER [{mode_tag}]\nPreparing stances..."),
        BattlePhase::ActionAnim {
            actor_name, label, ..
        } => {
            format!("ACTION [{mode_tag}]\n{actor_name}: {label}!")
        }
        BattlePhase::PhaseTransition {
            actor_name, banner, ..
        } => {
            format!("{actor_name}\n{banner}")
        }
        BattlePhase::Victory { rewards, .. } => {
            let mut lines = vec![
                "VICTORY!".to_string(),
                format!(
                    "+{} EXP   +{} GP   +{} TP",
                    rewards.exp, rewards.gold, rewards.tech_points
                ),
            ];
            for (name, lvl) in &rewards.level_ups {
                lines.push(format!("{name} reached Lv.{lvl}!"));
            }
            for (hero_name, tech_name) in &rewards.learned_techs {
                lines.push(format!("{hero_name} learned {tech_name}!"));
            }
            lines.push(format!("[{confirm_hint}] Continue"));
            lines.join("\n")
        }
        BattlePhase::Defeat => format!("DEFEATED...\n[{confirm_hint}] Recover to camp"),
        BattlePhase::Active => {
            let (Some(party_idx), Some(actor)) =
                (battle.active_turn_party_idx, battle.active_actor())
            else {
                return format!("ATB [{mode_tag}]\nWaiting for next turn...");
            };
            let header = format!("{} TURN [{mode_tag}]", actor.name.to_uppercase());
            let body = match &battle.menu {
                Some(BattleMenuFocus::Command { selected }) => {
                    let tech_label = if actor.is_locked() {
                        "Tech [LOCKED]"
                    } else {
                        "Tech"
                    };
                    let run_label = if battle.can_flee(db) {
                        "Run"
                    } else {
                        "Run [NO ESCAPE]"
                    };
                    let choices = ["Attack", tech_label, "Item", run_label];
                    let mut lines: Vec<String> = choices
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let mark = if i == *selected { ">" } else { " " };
                            format!("{mark} {c}")
                        })
                        .collect();
                    if battle.ready_party_count() > 1 {
                        lines.push("[Left/Right] Switch Ready Ally".to_string());
                    }
                    lines.join("\n")
                }
                Some(BattleMenuFocus::TechSelect { selected }) => {
                    let selectable = battle.selectable_techs(party_idx, db);
                    let mut lines = Vec::new();
                    for (i, tech_id) in selectable.iter().enumerate() {
                        let mark = if i == *selected { ">" } else { " " };
                        if let Some(tech) = db.techs.get(tech_id) {
                            let kind_tag = match tech.kind {
                                TechKind::Single => "",
                                TechKind::Dual => "[DUAL] ",
                                TechKind::Triple => "[TRIPLE] ",
                            };
                            let mp_str = format_tech_mp_cost(tech);
                            let elem_str = match tech.element {
                                Element::Physical => String::new(),
                                other => format!(", {}", element_short_label(other)),
                            };
                            let wait_str = if battle.can_cast_tech(party_idx, tech_id, db) {
                                ""
                            } else {
                                " [WAIT]"
                            };
                            lines.push(format!(
                                "{mark} {kind_tag}{} ({mp_str}{elem_str}, {}){wait_str}",
                                tech.name,
                                aoe_label(tech.aoe)
                            ));
                        } else {
                            lines.push(format!("{mark} {tech_id}"));
                        }
                    }
                    lines.push(format!("[{confirm_key} Confirm / {cancel_key} Back]"));
                    lines.join("\n")
                }
                Some(BattleMenuFocus::ItemSelect { selected }) => {
                    let items = BattleState::available_consumables(inventory, db);
                    let mut lines = Vec::new();
                    for (i, (_id, def, count)) in items.iter().enumerate() {
                        let mark = if i == *selected { ">" } else { " " };
                        lines.push(format!("{mark} {} x{count}", def.name));
                    }
                    lines.push(format!("[{confirm_key} Confirm / {cancel_key} Back]"));
                    lines.join("\n")
                }
                Some(BattleMenuFocus::TargetEnemy { selected_enemy, .. }) => {
                    let target_name = battle
                        .enemies
                        .get(*selected_enemy)
                        .map_or("Enemy", |e| e.name.as_str());
                    format!(
                        "Target Enemy:\n> {target_name}\n[Arrows/{confirm_key} Confirm / {cancel_key} Back]"
                    )
                }
                Some(BattleMenuFocus::TargetAlly { selected_ally, .. }) => {
                    let target_name = battle
                        .party
                        .get(*selected_ally)
                        .map_or("Ally", |p| p.name.as_str());
                    format!(
                        "Target Ally:\n> {target_name}\n[Arrows/{confirm_key} Confirm / {cancel_key} Back]"
                    )
                }
                None => "Preparing...".to_string(),
            };
            format!("{header}\n{body}")
        }
    }
}

fn format_enemy_roster(battle: &BattleState) -> String {
    let enemy_summary = battle
        .enemies
        .iter()
        .map(|e| {
            let role_tag = match e.multipart_role {
                MultipartRole::Standard => "",
                MultipartRole::Core => " [CORE]",
                MultipartRole::Part => " [PART]",
            };
            let phase_tag = if e.phase_index > 0 {
                format!(" [P{}]", e.phase_index + 1)
            } else {
                String::new()
            };
            let status_str = format_status_badges(&e.statuses);
            if e.is_alive() {
                format!(
                    "{}{role_tag}{phase_tag}: {}/{}{status_str}",
                    e.name, e.hp, e.max_hp
                )
            } else {
                format!("{}{role_tag}{phase_tag}: KO", e.name)
            }
        })
        .collect::<Vec<_>>()
        .join("  |  ");
    format!("Foes: {enemy_summary}")
}

#[cfg(test)]
fn format_status_panel(battle: &BattleState) -> String {
    let mut lines = Vec::new();
    for member in &battle.party {
        let bar = format_atb_bar(member.atb_fraction());
        let tag = if !member.is_alive() {
            " KO"
        } else if member.is_ready() {
            " READY"
        } else {
            ""
        };
        let status_str = format_status_badges(&member.statuses);
        lines.push(format!(
            "{:<8} HP {:>3}/{:<3} MP {:>2}/{:<2} [{bar}]{tag}{status_str}",
            member.name, member.hp, member.max_hp, member.mp, member.max_mp
        ));
    }

    lines.push(format_enemy_roster(battle));
    lines.join("\n")
}

fn format_status_badges(
    statuses: &std::collections::BTreeMap<pendulum_schema::StatusEffect, u16>,
) -> String {
    if statuses.is_empty() {
        return String::new();
    }
    let tags: Vec<&'static str> = statuses.keys().copied().map(status_short_label).collect();
    format!(" [{}]", tags.join(" "))
}

pub(crate) fn format_tech_mp_cost(tech: &TechDef) -> String {
    if tech.participant_mp_costs.is_empty() {
        return format!("{} MP", tech.mp_cost);
    }
    let costs: Vec<String> = tech
        .participant_mp_costs
        .iter()
        .map(u16::to_string)
        .collect();
    format!("{} MP", costs.join("+"))
}

const fn element_short_label(element: Element) -> &'static str {
    match element {
        Element::Physical => "PHY",
        Element::Lightning => "LTN",
        Element::Water => "WTR",
        Element::Fire => "FIR",
        Element::Shadow => "SHD",
    }
}

#[cfg(test)]
fn format_atb_bar(frac: f32) -> String {
    let filled = (frac * 8.0).round().clamp(0.0, 8.0) as usize;
    let empty = 8usize.saturating_sub(filled);
    format!("{}{}", "#".repeat(filled), "-".repeat(empty))
}

const fn aoe_label(aoe: AoeGeometry) -> &'static str {
    match aoe {
        AoeGeometry::Single => "1-target",
        AoeGeometry::Circle { .. } => "Circle",
        AoeGeometry::Line { .. } => "Line",
        AoeGeometry::CasterRing { .. } => "Ring",
        AoeGeometry::AllScreen => "All",
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_core::{ATB_MAX, BattleRewards, ContentStack, Direction, InputFrame, PartyVitals};
    use pendulum_schema::StatusEffect;

    use super::*;

    #[test]
    fn battle_hud_renders_combos_status_badges_multipart_roles_and_learned_techs() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut vitals = std::collections::BTreeMap::new();
        for id in ["hero.traveler", "hero.tinkerer"] {
            let def = &db.characters[id];
            vitals.insert(
                id.to_string(),
                PartyVitals {
                    level: 1,
                    hp: def.base_stats.hp,
                    max_hp: def.base_stats.hp,
                    mp: def.base_stats.mp,
                    max_mp: def.base_stats.mp,
                    exp: 0,
                    tech_points: 0,
                },
            );
        }

        let mut battle = BattleState::start(
            "hud_check",
            &[
                "enemy.sentinel_node".to_string(),
                "enemy.sentinel_core".to_string(),
            ],
            pendulum_core::BattleMode::Wait,
            &["hero.traveler".to_string(), "hero.tinkerer".to_string()],
            &vitals,
            &std::collections::BTreeMap::new(),
            &[(100 * 16, 100 * 16), (112 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[1].atb = 100;
        battle.party[0].statuses.insert(StatusEffect::Haste, 300);
        battle.enemies[1]
            .statuses
            .insert(StatusEffect::Poison, u16::MAX);
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: 0 });

        let defaults = InputBindings::default();
        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Confirm, KeyCode::KeyJ)
            .unwrap();
        crate::input_map::assign_binding(&mut rebound, RebindAction::Cancel, KeyCode::KeyQ)
            .unwrap();

        let cmd = format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &defaults);
        assert!(
            cmd.contains("[WAIT PAUSED]"),
            "TechSelect in Wait mode must show [WAIT PAUSED]: {cmd}"
        );
        let volt_wait_line = cmd
            .lines()
            .find(|l| l.contains("[DUAL] Volt Cyclone"))
            .expect("volt cyclone line");
        assert!(
            volt_wait_line.contains("[WAIT]"),
            "partner not ready -> [WAIT]: {cmd}"
        );
        let rcmd = format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &rebound);
        assert!(rcmd.contains("[J Confirm / Q Back]"), "{rcmd}");
        assert!(!rcmd.contains("[Z Confirm / X Back]"), "{rcmd}");

        battle.party[1].atb = ATB_MAX;
        let cmd_ready =
            format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &defaults);
        let volt_ready_line = cmd_ready
            .lines()
            .find(|l| l.contains("[DUAL] Volt Cyclone"))
            .expect("volt cyclone ready line");
        assert!(
            !volt_ready_line.contains("[WAIT]"),
            "both ready -> no [WAIT]: {cmd_ready}"
        );

        battle.party[0].statuses.insert(StatusEffect::Lock, 200);
        battle.menu = Some(BattleMenuFocus::Command { selected: 0 });
        let cmd_locked =
            format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &defaults);
        assert!(cmd_locked.contains("Tech [LOCKED]"), "cmd: {cmd_locked}");

        battle.enemies[1].phase_index = 1;
        let status = format_status_panel(&battle);
        assert!(status.contains("[HST LCK]"), "status: {status}");
        assert!(status.contains("Shield Rotor [PART]"), "status: {status}");
        assert!(
            status.contains("Chronos Sentinel [CORE] [P2]"),
            "status: {status}"
        );
        assert!(status.contains("[PSN]"), "enemy poison badge: {status}");

        battle.phase = BattlePhase::PhaseTransition {
            actor_name: "Chronos Sentinel".to_string(),
            banner: "Phase Two Ignites!".to_string(),
            ticks_remaining: 30,
        };
        let phase_cmd =
            format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &defaults);
        assert_eq!(phase_cmd, "Chronos Sentinel\nPhase Two Ignites!");

        let _ = battle.tick_battle(
            InputFrame::default(),
            0,
            0,
            &db,
            &mut std::collections::BTreeMap::new(),
            &mut Vec::new(),
        );
        battle.phase = BattlePhase::Victory {
            rewards: BattleRewards {
                exp: 90,
                gold: 180,
                tech_points: 6,
                items: Vec::new(),
                level_ups: Vec::new(),
                learned_techs: vec![("Rowan".to_string(), "Chrono Slash".to_string())],
            },
            ticks_elapsed: 0,
        };
        let vic = format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &defaults);
        assert!(
            vic.contains("Rowan learned Chrono Slash!"),
            "victory: {vic}"
        );
        let rvic = format_command_panel(&battle, &db, &std::collections::BTreeMap::new(), &rebound);
        assert!(rvic.contains("[J/Enter] Continue"), "{rvic}");

        // Elemental & heal FX tint lookup stays responsive to tech/action names.
        let volt_color = battle_action_fx_color("Volt Cyclone", &db);
        let heal_color = battle_action_fx_color("Tonic", &db);
        assert_ne!(volt_color, heal_color);
    }
}
