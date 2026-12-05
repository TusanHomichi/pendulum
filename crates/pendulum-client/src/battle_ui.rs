use bevy::prelude::*;
use pendulum_core::{
    BattleMenuFocus, BattleMode, BattlePhase, BattleState, GameDatabase, PopupKind,
};
use pendulum_schema::{AoeGeometry, FontStyle};

use crate::settings_store::SettingsState;
use crate::world::SimResource;

#[derive(Component)]
struct BattleHudPanel;

#[derive(Component)]
struct BattleCommandText;

#[derive(Component)]
struct BattleStatusText;

#[derive(Component)]
struct BattlePopupEntity;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_battle_hud)
        .add_systems(Update, (sync_battle_hud, sync_battle_popups));
}

fn setup_battle_hud(mut commands: Commands) {
    commands
        .spawn((
            BattleHudPanel,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(6.0),
                right: Val::Percent(6.0),
                bottom: Val::Px(14.0),
                flex_direction: FlexDirection::Row,
                column_gap: Val::Px(18.0),
                padding: UiRect::all(Val::Px(12.0)),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.06, 0.10, 0.24, 0.94)),
            BorderColor::all(Color::srgb(0.84, 0.80, 0.68)),
            Visibility::Hidden,
            GlobalZIndex(22),
        ))
        .with_children(|row| {
            row.spawn((
                BattleCommandText,
                Node {
                    min_width: Val::Percent(36.0),
                    ..default()
                },
                Text::new(""),
                TextFont::from_font_size(16.0),
                TextColor(Color::srgb(0.98, 0.92, 0.72)),
            ));
            row.spawn((
                BattleStatusText,
                Node {
                    flex_grow: 1.0,
                    ..default()
                },
                Text::new(""),
                TextFont::from_font_size(15.0),
                TextColor(Color::srgb(0.92, 0.95, 0.99)),
            ));
        });
}

type BattleCommandQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (With<BattleCommandText>, Without<BattleStatusText>),
>;
type BattleStatusQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut TextFont),
    (With<BattleStatusText>, Without<BattleCommandText>),
>;

fn sync_battle_hud(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    mut panel_q: Query<&mut Visibility, With<BattleHudPanel>>,
    mut cmd_q: BattleCommandQuery,
    mut status_q: BattleStatusQuery,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let Some(battle) = sim_res.sim.active_battle() else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;

    let (cmd_size, status_size) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (14.0, 14.0),
        FontStyle::ModernHd => (16.0, 15.5),
    };

    if let Ok((mut text, mut font)) = cmd_q.single_mut() {
        text.0 = format_command_panel(battle, sim_res.sim.db(), sim_res.sim.inventory());
        font.font_size = FontSize::Px(cmd_size);
    }
    if let Ok((mut text, mut font)) = status_q.single_mut() {
        text.0 = format_status_panel(battle);
        font.font_size = FontSize::Px(status_size);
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

    for popup in &battle.popups {
        let (px, py) = popup.pos_px();
        let (label, color) = match popup.kind {
            PopupKind::Damage => (format!("{}", popup.value), Color::srgb(1.0, 0.92, 0.85)),
            PopupKind::Heal => (format!("+{}", popup.value), Color::srgb(0.38, 0.96, 0.56)),
            PopupKind::Miss => ("MISS".to_string(), Color::srgb(0.78, 0.82, 0.90)),
        };
        commands.spawn((
            BattlePopupEntity,
            Text2d::new(label),
            TextFont::from_font_size(10.0),
            TextColor(color),
            Transform::from_xyz(px, map_h_px - py, 25.0),
        ));
    }
}

fn format_command_panel(
    battle: &BattleState,
    db: &GameDatabase,
    inventory: &std::collections::BTreeMap<String, u16>,
) -> String {
    let mode_tag = match battle.mode {
        BattleMode::Active => "ACTIVE",
        BattleMode::Wait => "WAIT",
    };

    match &battle.phase {
        BattlePhase::Intro { .. } => format!("ENCOUNTER [{mode_tag}]\nPreparing stances..."),
        BattlePhase::ActionAnim {
            actor_name, label, ..
        } => {
            format!("ACTION [{mode_tag}]\n{actor_name}: {label}!")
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
            lines.push("[Confirm] Continue".to_string());
            lines.join("\n")
        }
        BattlePhase::Defeat => "DEFEATED...\n[Confirm] Recover to camp".to_string(),
        BattlePhase::Active => {
            let Some(actor) = battle.active_actor() else {
                return format!("ATB [{mode_tag}]\nWaiting for next turn...");
            };
            let header = format!("{} TURN [{mode_tag}]", actor.name.to_uppercase());
            let body = match &battle.menu {
                Some(BattleMenuFocus::Command { selected }) => {
                    let choices = ["Attack", "Tech", "Item"];
                    choices
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let mark = if i == *selected { ">" } else { " " };
                            format!("{mark} {c}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                Some(BattleMenuFocus::TechSelect { selected }) => {
                    let mut lines = Vec::new();
                    for (i, tech_id) in actor.techs.iter().enumerate() {
                        let mark = if i == *selected { ">" } else { " " };
                        if let Some(tech) = db.techs.get(tech_id) {
                            lines.push(format!(
                                "{mark} {} ({} MP, {})",
                                tech.name,
                                tech.mp_cost,
                                aoe_label(tech.aoe)
                            ));
                        } else {
                            lines.push(format!("{mark} {tech_id}"));
                        }
                    }
                    lines.push("[Z Confirm / X Back]".to_string());
                    lines.join("\n")
                }
                Some(BattleMenuFocus::ItemSelect { selected }) => {
                    let items = BattleState::available_consumables(inventory, db);
                    let mut lines = Vec::new();
                    for (i, (_id, def, count)) in items.iter().enumerate() {
                        let mark = if i == *selected { ">" } else { " " };
                        lines.push(format!("{mark} {} x{count}", def.name));
                    }
                    lines.push("[Z Confirm / X Back]".to_string());
                    lines.join("\n")
                }
                Some(BattleMenuFocus::TargetEnemy { selected_enemy, .. }) => {
                    let target_name = battle
                        .enemies
                        .get(*selected_enemy)
                        .map_or("Enemy", |e| e.name.as_str());
                    format!("Target Enemy:\n> {target_name}\n[Arrows/Z Confirm / X Back]")
                }
                Some(BattleMenuFocus::TargetAlly { selected_ally, .. }) => {
                    let target_name = battle
                        .party
                        .get(*selected_ally)
                        .map_or("Ally", |p| p.name.as_str());
                    format!("Target Ally:\n> {target_name}\n[Arrows/Z Confirm / X Back]")
                }
                None => "Preparing...".to_string(),
            };
            format!("{header}\n{body}")
        }
    }
}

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
        lines.push(format!(
            "{:<8} HP {:>3}/{:<3} MP {:>2}/{:<2} [{bar}]{tag}",
            member.name, member.hp, member.max_hp, member.mp, member.max_mp
        ));
    }

    let enemy_summary = battle
        .enemies
        .iter()
        .map(|e| {
            if e.is_alive() {
                format!("{}: {}/{}", e.name, e.hp, e.max_hp)
            } else {
                format!("{}: KO", e.name)
            }
        })
        .collect::<Vec<_>>()
        .join("  |  ");
    lines.push(format!("Foes: {enemy_summary}"));
    lines.join("\n")
}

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
