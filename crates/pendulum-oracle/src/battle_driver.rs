//! Pure pad-driven ATB battle decision logic for `pendulum-oracle`.
//!
//! Translates the live `BattleState` and party inventory into concrete `InputFrame`
//! cursor/confirm/cancel pulses — supporting healing techs, consumable Tonics/Ethers/Revives,
//! element-safe offensive techs, and multipart/defense-aware enemy targeting.

use std::collections::BTreeMap;

use pendulum_core::{
    BattleMenuFocus, BattlePhase, BattleState, GameDatabase, InputFrame, PendingPartyAction,
};
use pendulum_schema::{
    AoeGeometry, Element, ElementAffinity, EnemyAiAction, MultipartRole, TechKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesiredCommand {
    Attack,
    Tech(usize),
    Item(usize),
}

fn is_enemy_core_protected(battle: &BattleState, enemy_idx: usize) -> bool {
    let Some(enemy) = battle.enemies.get(enemy_idx) else {
        return false;
    };
    if !enemy.protected_while_parts_alive || enemy.multipart_role != MultipartRole::Core {
        return false;
    }
    let Some(group) = &enemy.multipart_group else {
        return false;
    };
    battle.enemies.iter().enumerate().any(|(idx, other)| {
        idx != enemy_idx
            && other.is_alive()
            && other.multipart_role == MultipartRole::Part
            && other.multipart_group.as_ref() == Some(group)
    })
}

fn is_blocked_element(affinities: &BTreeMap<Element, ElementAffinity>, element: Element) -> bool {
    matches!(
        affinities.get(&element),
        Some(ElementAffinity::Immune | ElementAffinity::Absorb)
    )
}

fn pick_desired_command(
    battle: &BattleState,
    party_idx: usize,
    inventory: &BTreeMap<String, u16>,
    db: &GameDatabase,
) -> DesiredCommand {
    let selectable = battle.selectable_techs(party_idx, db);
    let consumables = BattleState::available_consumables(inventory, db);

    // 1. Revive any downed ally first (Tech -> Revive item).
    let has_downed = battle.party.iter().any(|c| !c.is_alive());
    if has_downed {
        if let Some((i, _)) = selectable.iter().enumerate().find(|(_, tid)| {
            battle.can_cast_tech(party_idx, tid, db)
                && db
                    .techs
                    .get(*tid)
                    .is_some_and(|t| t.kind == TechKind::Single && t.revive)
        }) {
            return DesiredCommand::Tech(i);
        }
        if let Some((i, _)) = consumables
            .iter()
            .enumerate()
            .find(|(_, (_, d, _))| d.revive)
        {
            return DesiredCommand::Item(i);
        }
    }

    // 2. Heal wounded allies (< 60% HP in multi-member parties so AoE bursts don't one-shot
    //    low-HP early-game members, < 40% in solo duels to conserve MP) via healing Tech or item.
    let heal_pct = if battle.party.len() >= 2 { 60 } else { 40 };
    let wounded_count = battle
        .party
        .iter()
        .filter(|c| c.is_alive() && c.hp.saturating_mul(100) < c.max_hp.saturating_mul(heal_pct))
        .count();
    if wounded_count > 0 {
        let best_heal_tech = selectable
            .iter()
            .enumerate()
            .filter_map(|(i, tid)| {
                if !battle.can_cast_tech(party_idx, tid, db) {
                    return None;
                }
                let t = db.techs.get(tid)?;
                if t.kind != TechKind::Single || !t.is_heal || t.revive {
                    return None;
                }
                let party_wide = t.aoe == AoeGeometry::AllScreen && wounded_count >= 2;
                Some((i, (party_wide, t.power)))
            })
            .max_by_key(|&(_, score)| score)
            .map(|(i, _)| i);
        if let Some(idx) = best_heal_tech {
            return DesiredCommand::Tech(idx);
        }

        let best_heal_item = consumables
            .iter()
            .enumerate()
            .filter_map(|(i, (_, def, _))| {
                if def.revive || def.power == 0 {
                    return None;
                }
                // Prefer pure HP tonics before elixirs when both are stocked.
                let pure_hp = def.mp_restore == 0;
                Some((i, (pure_hp, def.power)))
            })
            .max_by_key(|&(_, score)| score)
            .map(|(i, _)| i);
        if let Some(idx) = best_heal_item {
            return DesiredCommand::Item(idx);
        }
    }

    let alive_enemies: Vec<(usize, &_)> = battle
        .enemies
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_alive())
        .collect();
    let high_def_boss = alive_enemies.iter().any(|(_, e)| e.defense >= 180);
    let tanky_boss = alive_enemies.iter().any(|(_, e)| e.max_hp >= 800);
    let total_enemy_hp: u32 = alive_enemies.iter().map(|(_, e)| e.hp).sum();

    // 3. Restore MP with an Ether if facing a high-defense boss and magic techs are dry.
    if high_def_boss {
        let has_unaffordable_magic = selectable.iter().any(|tid| {
            !battle.can_cast_tech(party_idx, tid, db)
                && db.techs.get(tid).is_some_and(|t| {
                    t.kind == TechKind::Single
                        && t.is_magic
                        && !t.targets_allies
                        && !t.is_heal
                        && t.power > 0
                })
        });
        let has_affordable_magic = selectable.iter().any(|tid| {
            battle.can_cast_tech(party_idx, tid, db)
                && db.techs.get(tid).is_some_and(|t| {
                    t.kind == TechKind::Single
                        && t.is_magic
                        && !t.targets_allies
                        && !t.is_heal
                        && t.power > 0
                })
        });
        if has_unaffordable_magic
            && !has_affordable_magic
            && let Some((i, _)) = consumables
                .iter()
                .enumerate()
                .filter(|(_, (_, d, _))| !d.revive && d.mp_restore > 0)
                .max_by_key(|(_, (_, d, _))| (d.power == 0, d.mp_restore))
        {
            return DesiredCommand::Item(i);
        }
    }

    // 4. Offensive Single/Dual Tech when facing dangerous multi-enemy packs or bosses
    //    (conserving MP on low-HP dungeon trash so early-game heroes enter bosses ready).
    if (alive_enemies.len() >= 2 && total_enemy_hp >= 220) || high_def_boss || tanky_boss {
        let best_off_tech = selectable
            .iter()
            .enumerate()
            .filter_map(|(i, tid)| {
                if !battle.can_cast_tech(party_idx, tid, db) {
                    return None;
                }
                let t = db.techs.get(tid)?;
                if !matches!(t.kind, TechKind::Single | TechKind::Dual)
                    || t.targets_allies
                    || t.is_heal
                    || t.revive
                    || t.steals_item
                    || t.power == 0
                {
                    return None;
                }
                if high_def_boss && !t.is_magic {
                    return None;
                }
                let is_all = t.aoe == AoeGeometry::AllScreen;
                let any_absorbs = alive_enemies.iter().any(|(_, e)| {
                    matches!(
                        e.elemental_affinities.get(&t.element),
                        Some(ElementAffinity::Absorb)
                    )
                });
                let any_valid_target = alive_enemies.iter().any(|&(idx, e)| {
                    !is_enemy_core_protected(battle, idx)
                        && !is_blocked_element(&e.elemental_affinities, t.element)
                });
                if !any_valid_target || (is_all && any_absorbs) {
                    return None;
                }
                let is_aoe = t.aoe != AoeGeometry::Single;
                let aoe_bonus = is_aoe && alive_enemies.len() >= 2 && !any_absorbs;
                Some((i, (aoe_bonus, t.is_magic, t.power)))
            })
            .max_by_key(|&(_, score)| score)
            .map(|(i, _)| i);
        if let Some(idx) = best_off_tech {
            return DesiredCommand::Tech(idx);
        }
    }

    DesiredCommand::Attack
}

fn enemy_can_revive_allies(ai_script: Option<&str>, db: &GameDatabase) -> bool {
    let Some(script_id) = ai_script else {
        return false;
    };
    let Some(ai) = db.enemy_ai.get(script_id) else {
        return false;
    };
    ai.turn_rules
        .iter()
        .chain(ai.counter_rules.iter())
        .any(|r| matches!(r.action, EnemyAiAction::ReviveAlly { .. }))
}

fn pick_preferred_enemy(
    battle: &BattleState,
    action: &PendingPartyAction,
    db: &GameDatabase,
) -> Option<usize> {
    let (element, is_magic) = match action {
        PendingPartyAction::Attack => (Element::Physical, false),
        PendingPartyAction::Tech(tid) => db
            .techs
            .get(tid)
            .map_or((Element::Physical, false), |t| (t.element, t.is_magic)),
        PendingPartyAction::Item(_) => (Element::Physical, false),
    };
    battle
        .enemies
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_alive())
        .min_by_key(|&(idx, e)| {
            let protected = u8::from(is_enemy_core_protected(battle, idx));
            let affinity_rank: u8 = match e.elemental_affinities.get(&element) {
                Some(ElementAffinity::Weak) => 0,
                None | Some(ElementAffinity::Normal) => 1,
                Some(ElementAffinity::Resist) => 2,
                Some(ElementAffinity::Immune) => 3,
                Some(ElementAffinity::Absorb) => 4,
            };
            // Focus enemies that revive fallen allies (e.g. Guardian) before their adds.
            let non_reviver = u8::from(!enemy_can_revive_allies(e.ai_script.as_deref(), db));
            let def = if is_magic { e.magic_defense } else { e.defense };
            (protected, affinity_rank, non_reviver, def, idx)
        })
        .map(|(idx, _)| idx)
}

fn pick_preferred_ally(
    battle: &BattleState,
    party_idx: usize,
    action: &PendingPartyAction,
    db: &GameDatabase,
) -> Option<usize> {
    let (is_revive, is_mp_only) = match action {
        PendingPartyAction::Tech(tid) => db
            .techs
            .get(tid)
            .map_or((false, false), |t| (t.revive, false)),
        PendingPartyAction::Item(iid) => db.items.get(iid).map_or((false, false), |d| {
            (d.revive, d.power == 0 && d.mp_restore > 0)
        }),
        PendingPartyAction::Attack => (false, false),
    };
    if is_revive {
        return battle.party.iter().position(|c| !c.is_alive());
    }
    if is_mp_only {
        if battle.party.get(party_idx).is_some_and(|c| c.is_alive()) {
            return Some(party_idx);
        }
        return battle
            .party
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_alive())
            .min_by_key(|(_, c)| c.mp)
            .map(|(idx, _)| idx);
    }
    battle
        .party
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_alive())
        .min_by_key(|&(idx, c)| {
            let pct = c.hp.saturating_mul(1_000) / c.max_hp.max(1);
            (pct, idx)
        })
        .map(|(idx, _)| idx)
}

/// Computes the next pad `InputFrame` for an active battle tick, returning `None` on defeat.
pub(crate) fn decide_battle_input(
    battle: &BattleState,
    inventory: &BTreeMap<String, u16>,
    db: &GameDatabase,
    tick: usize,
) -> Option<InputFrame> {
    let pulse = tick.is_multiple_of(2);
    let desired = battle
        .active_turn_party_idx
        .map(|p_idx| (p_idx, pick_desired_command(battle, p_idx, inventory, db)));

    let (move_y, confirm_pressed, cancel_pressed) = match &battle.phase {
        BattlePhase::Active => match &battle.menu {
            Some(BattleMenuFocus::Command { selected }) => {
                let want_cmd = match desired.map(|(_, d)| d) {
                    Some(DesiredCommand::Tech(_)) => 1,
                    Some(DesiredCommand::Item(_)) => 2,
                    _ => 0,
                };
                if *selected != want_cmd {
                    let dir = if *selected < want_cmd { 1 } else { -1 };
                    (if pulse { dir } else { 0 }, false, false)
                } else {
                    (0, pulse, false)
                }
            }
            Some(BattleMenuFocus::TechSelect { selected }) => {
                if let Some((_, DesiredCommand::Tech(target_idx))) = desired {
                    if *selected != target_idx {
                        let dir = if *selected < target_idx { 1 } else { -1 };
                        (if pulse { dir } else { 0 }, false, false)
                    } else {
                        (0, pulse, false)
                    }
                } else {
                    (0, false, pulse)
                }
            }
            Some(BattleMenuFocus::ItemSelect { selected }) => {
                if let Some((_, DesiredCommand::Item(target_idx))) = desired {
                    if *selected != target_idx {
                        let dir = if *selected < target_idx { 1 } else { -1 };
                        (if pulse { dir } else { 0 }, false, false)
                    } else {
                        (0, pulse, false)
                    }
                } else {
                    (0, false, pulse)
                }
            }
            Some(BattleMenuFocus::TargetEnemy {
                action,
                selected_enemy,
            }) => {
                let preferred = pick_preferred_enemy(battle, action, db).unwrap_or(*selected_enemy);
                if *selected_enemy != preferred {
                    (if pulse { 1 } else { 0 }, false, false)
                } else {
                    (0, pulse, false)
                }
            }
            Some(BattleMenuFocus::TargetAlly {
                action,
                selected_ally,
            }) => {
                let p_idx = battle.active_turn_party_idx.unwrap_or(0);
                let preferred =
                    pick_preferred_ally(battle, p_idx, action, db).unwrap_or(*selected_ally);
                if *selected_ally != preferred {
                    (if pulse { 1 } else { 0 }, false, false)
                } else {
                    (0, pulse, false)
                }
            }
            None => (0, false, false),
        },
        BattlePhase::Victory { .. } => (0, pulse, false),
        BattlePhase::Defeat => return None,
        _ => (0, false, false),
    };

    Some(InputFrame {
        move_y,
        confirm_pressed,
        cancel_pressed,
        ..InputFrame::default()
    })
}
