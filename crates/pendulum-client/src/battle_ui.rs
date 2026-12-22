use bevy::prelude::*;
use pendulum_core::{
    BattleMenuFocus, BattleMode, BattlePhase, BattleState, GameDatabase, PopupKind,
    status_short_label,
};
use pendulum_schema::{
    AoeGeometry, Element, FontStyle, InputBindings, MultipartRole, TechDef, TechKind,
};

use crate::input_map::{RebindAction, action_primary_label, cancel_hint_label, confirm_hint_label};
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
        text.0 = format_command_panel(
            battle,
            sim_res.sim.db(),
            sim_res.sim.inventory(),
            &settings.settings.input,
        );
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
        let (label, color) = match &popup.kind {
            PopupKind::Damage => (format!("{}", popup.value), Color::srgb(1.0, 0.92, 0.85)),
            PopupKind::Heal => (format!("+{}", popup.value), Color::srgb(0.38, 0.96, 0.56)),
            PopupKind::Miss => ("MISS".to_string(), Color::srgb(0.78, 0.82, 0.90)),
            PopupKind::Status(tag) => (tag.clone(), Color::srgb(0.55, 0.90, 1.0)),
            PopupKind::Immune => ("IMMUNE".to_string(), Color::srgb(0.75, 0.78, 0.86)),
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
    bindings: &InputBindings,
) -> String {
    let mode_tag = match battle.mode {
        BattleMode::Active => "ACTIVE",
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
    lines.push(format!("Foes: {enemy_summary}"));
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
    }
}
