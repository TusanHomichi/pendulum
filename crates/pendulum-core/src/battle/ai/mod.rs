mod eval;

use std::collections::BTreeMap;

use pendulum_schema::{Element, EnemyAiAction, EnemyAiCondition, EnemyTargetPolicy, MultipartRole};

use crate::mod_runtime::PendulumModRuntime;
use crate::vfs::GameDatabase;

use super::phases::replace_enemy_with_def;
use super::stats::{
    apply_enemy_stat_change, condition_requires_on_defeated, decrement_cooldowns,
    deterministic_ai_roll,
};
use super::status::{
    apply_offensive_hit_with_rules, apply_status, clear_all_statuses, is_blind_miss,
    status_short_label,
};
use super::types::{
    ACTION_ANIM_TICKS, BattleCombatant, BattlePhase, CombatantSide, DamagePopup, POPUP_MAX_TICKS,
    PopupKind,
};
use super::{
    BattleState, dispatch_battle_damage_hook, dispatch_battle_turn_hook,
    resolve_enemy_ai_policy_override, resolve_enemy_attack_damage_with_runtime,
};

pub(super) const MAX_AI_NESTING_DEPTH: usize = 4;

#[derive(Clone, Copy)]
pub(super) struct CounterEvent<'a> {
    pub(super) element: Element,
    pub(super) tech_id: Option<&'a str>,
    pub(super) defeated: bool,
}

impl BattleState {
    /// Returns true if `enemy_idx` is a multi-part `Core` currently shielded by a living `Part`.
    pub(super) fn is_core_protected(&self, enemy_idx: usize) -> bool {
        let Some(enemy) = self.enemies.get(enemy_idx) else {
            return false;
        };
        if !enemy.protected_while_parts_alive || enemy.multipart_role != MultipartRole::Core {
            return false;
        }
        let Some(group) = &enemy.multipart_group else {
            return false;
        };
        self.enemies.iter().enumerate().any(|(idx, other)| {
            idx != enemy_idx
                && other.is_alive()
                && other.multipart_role == MultipartRole::Part
                && other.multipart_group.as_ref() == Some(group)
        })
    }

    /// Defeats any remaining `Part` segments whose linked `Core` segments are all defeated
    /// or transformed out of the group.
    pub(super) fn collapse_orphaned_multipart_parts(&mut self) {
        self.collapse_orphaned_multipart_parts_with_departed(None);
    }

    pub(super) fn collapse_orphaned_multipart_parts_with_departed(
        &mut self,
        departed_core_group: Option<&str>,
    ) {
        let mut core_alive_by_group: BTreeMap<String, bool> = BTreeMap::new();
        if let Some(group) = departed_core_group {
            core_alive_by_group.insert(group.to_string(), false);
        }
        for enemy in &self.enemies {
            if enemy.multipart_role == MultipartRole::Core
                && let Some(group) = &enemy.multipart_group
            {
                let entry = core_alive_by_group.entry(group.clone()).or_insert(false);
                if enemy.is_alive() {
                    *entry = true;
                }
            }
        }
        for enemy in &mut self.enemies {
            if enemy.is_alive()
                && enemy.multipart_role == MultipartRole::Part
                && let Some(group) = &enemy.multipart_group
                && core_alive_by_group.get(group) == Some(&false)
            {
                enemy.hp = 0;
                enemy.atb = 0;
                clear_all_statuses(enemy);
            }
        }
    }

    /// Executes an enemy's scheduled ATB turn using `data/enemy_ai.json` or fallback Strike.
    pub(super) fn execute_enemy_turn_with_runtime(
        &mut self,
        enemy_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
        mut mod_runtime: Option<&mut PendulumModRuntime>,
    ) {
        if !self
            .enemies
            .get(enemy_idx)
            .is_some_and(BattleCombatant::is_ready)
        {
            return;
        }
        let enemy_def_id = self.enemies[enemy_idx].def_id.clone();
        if dispatch_battle_turn_hook(self.turn_counter, &enemy_def_id, mod_runtime.as_deref_mut()) {
            self.enemies[enemy_idx].atb = 0;
            self.turn_counter = self.turn_counter.saturating_add(1);
            return;
        }
        self.enemies[enemy_idx].atb = 0;
        let actor_name = self.enemies[enemy_idx].name.clone();

        if self.enemies[enemy_idx].is_confused() {
            let mut target_pos = None;
            let blind_miss = is_blind_miss(
                &self.enemies[enemy_idx],
                Element::Physical,
                self.turn_counter,
            );
            let power = self.enemies[enemy_idx].power;

            if let Some(ally_idx) = self
                .enemies
                .iter()
                .enumerate()
                .position(|(i, e)| i != enemy_idx && e.is_alive())
            {
                let core_protected = self.is_core_protected(ally_idx);
                let target = &mut self.enemies[ally_idx];
                let (raw, canceled) = resolve_enemy_attack_damage_with_runtime(
                    &enemy_def_id,
                    power,
                    100,
                    Element::Physical,
                    &target.def_id,
                    target.defense,
                    target.magic_defense,
                    mod_runtime.as_deref_mut(),
                );
                target_pos = Some((target.x_subpx, target.y_subpx));
                if !canceled {
                    apply_offensive_hit_with_rules(
                        target,
                        core_protected,
                        raw,
                        Element::Physical,
                        &[],
                        blind_miss,
                        &db.rules,
                        &mut self.popups,
                        queued_sfx,
                    );
                    self.collapse_orphaned_multipart_parts();
                }
            } else if let Some(p_idx) =
                self.pick_party_target(enemy_idx, EnemyTargetPolicy::Rotating, 0)
            {
                let target = &mut self.party[p_idx];
                let (raw, canceled) = resolve_enemy_attack_damage_with_runtime(
                    &enemy_def_id,
                    power,
                    100,
                    Element::Physical,
                    &target.def_id,
                    target.defense,
                    target.magic_defense,
                    mod_runtime.as_deref_mut(),
                );
                target_pos = Some((target.x_subpx, target.y_subpx));
                if !canceled {
                    apply_offensive_hit_with_rules(
                        target,
                        false,
                        raw,
                        Element::Physical,
                        &[],
                        blind_miss,
                        &db.rules,
                        &mut self.popups,
                        queued_sfx,
                    );
                }
            }
            queued_sfx.push("sfx.enemy_hit".to_string());
            decrement_cooldowns(&mut self.enemies[enemy_idx].rule_cooldowns);
            decrement_cooldowns(&mut self.enemies[enemy_idx].counter_cooldowns);
            self.enemies[enemy_idx].ai_turns_taken =
                self.enemies[enemy_idx].ai_turns_taken.saturating_add(1);
            self.turn_counter = self.turn_counter.saturating_add(1);
            let (tx, ty) = target_pos.unwrap_or((
                self.enemies[enemy_idx].x_subpx,
                self.enemies[enemy_idx].y_subpx,
            ));
            self.active_lunge = Some((CombatantSide::Enemy, enemy_idx, tx, ty));
            self.phase = BattlePhase::ActionAnim {
                actor_name,
                label: "Confused Strike".to_string(),
                ticks_remaining: ACTION_ANIM_TICKS,
            };
            return;
        }

        let policy_override = resolve_enemy_ai_policy_override(
            &self.enemies[enemy_idx],
            &self.enemies,
            &self.party,
            db,
            mod_runtime.as_deref(),
        );

        let ai_def = self.enemies[enemy_idx]
            .ai_script
            .as_deref()
            .and_then(|id| db.enemy_ai.get(id));

        let chosen = policy_override
            .map(|action| (usize::MAX, 0u16, action))
            .or_else(|| {
                ai_def.and_then(|def| {
                    def.turn_rules
                        .iter()
                        .enumerate()
                        .find_map(|(rule_idx, rule)| {
                            let cd = self.enemies[enemy_idx]
                                .rule_cooldowns
                                .get(&rule_idx)
                                .copied()
                                .unwrap_or(0);
                            (cd == 0
                                && self.eval_ai_condition_depth(
                                    enemy_idx,
                                    &rule.condition,
                                    None,
                                    rule_idx,
                                    0,
                                )
                                && self.is_ai_action_eligible(enemy_idx, &rule.action, db))
                            .then_some((rule_idx, rule.cooldown_turns, rule.action.clone()))
                        })
                })
            });

        decrement_cooldowns(&mut self.enemies[enemy_idx].rule_cooldowns);
        decrement_cooldowns(&mut self.enemies[enemy_idx].counter_cooldowns);

        let mut transformed = false;
        let (label, target_pos) = if let Some((rule_idx, cooldown, action)) = chosen {
            if cooldown > 0 && rule_idx != usize::MAX {
                self.enemies[enemy_idx]
                    .rule_cooldowns
                    .insert(rule_idx, cooldown);
            }
            self.execute_enemy_ai_action(
                enemy_idx,
                &action,
                rule_idx,
                db,
                queued_sfx,
                mod_runtime,
                &mut transformed,
            )
        } else {
            let fallback = EnemyAiAction::Attack {
                label: "Strike".to_string(),
                power_pct: 100,
                element: Element::Physical,
                target: EnemyTargetPolicy::Rotating,
                inflicts_status: Vec::new(),
            };
            self.execute_enemy_ai_action(
                enemy_idx,
                &fallback,
                usize::MAX,
                db,
                queued_sfx,
                mod_runtime,
                &mut transformed,
            )
        };

        if !transformed {
            self.enemies[enemy_idx].ai_turns_taken =
                self.enemies[enemy_idx].ai_turns_taken.saturating_add(1);
        }
        self.turn_counter = self.turn_counter.saturating_add(1);
        self.active_lunge = Some((CombatantSide::Enemy, enemy_idx, target_pos.0, target_pos.1));
        self.phase = BattlePhase::ActionAnim {
            actor_name,
            label,
            ticks_remaining: ACTION_ANIM_TICKS,
        };
    }

    /// Evaluates enemy `counter_rules` after a connected party offensive hit or lethal defeat.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn trigger_enemy_counter_with_runtime(
        &mut self,
        enemy_idx: usize,
        hit_element: Element,
        hit_tech_id: Option<&str>,
        defeated: bool,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
        mod_runtime: Option<&mut PendulumModRuntime>,
    ) {
        let Some(enemy) = self.enemies.get(enemy_idx) else {
            return;
        };
        if defeated {
            if enemy.is_alive() {
                return;
            }
        } else if !enemy.is_alive() || enemy.is_incapacitated() || enemy.is_confused() {
            return;
        }
        let Some(ai_def) = enemy
            .ai_script
            .as_deref()
            .and_then(|id| db.enemy_ai.get(id))
        else {
            return;
        };
        let event = CounterEvent {
            element: hit_element,
            tech_id: hit_tech_id,
            defeated,
        };
        let mut generic_fallback: Option<(usize, u16, EnemyAiAction)> = None;
        let mut chosen: Option<(usize, u16, EnemyAiAction)> = None;
        for (idx, rule) in ai_def.counter_rules.iter().enumerate() {
            let cd = self.enemies[enemy_idx]
                .counter_cooldowns
                .get(&idx)
                .copied()
                .unwrap_or(0);
            if cd != 0
                || (defeated && !condition_requires_on_defeated(&rule.condition, 0))
                || !self.eval_ai_condition_depth(enemy_idx, &rule.condition, Some(event), idx, 0)
                || !self.is_ai_action_eligible(enemy_idx, &rule.action, db)
            {
                continue;
            }
            let is_generic_hit = matches!(
                rule.condition,
                EnemyAiCondition::OnDamaged
                    | EnemyAiCondition::OnMagicHit
                    | EnemyAiCondition::OnPhysicalHit
            );
            let is_specific_hit = matches!(
                rule.condition,
                EnemyAiCondition::OnElementHit { .. } | EnemyAiCondition::OnTechHit { .. }
            );
            if generic_fallback.is_some() {
                if is_specific_hit {
                    chosen = Some((idx, rule.cooldown_turns, rule.action.clone()));
                    break;
                }
            } else if is_generic_hit {
                generic_fallback = Some((idx, rule.cooldown_turns, rule.action.clone()));
            } else {
                chosen = Some((idx, rule.cooldown_turns, rule.action.clone()));
                break;
            }
        }
        let chosen = chosen.or(generic_fallback);

        if let Some((rule_idx, cooldown, action)) = chosen {
            if cooldown > 0 {
                self.enemies[enemy_idx]
                    .counter_cooldowns
                    .insert(rule_idx, cooldown);
            }
            let mut transformed = false;
            self.execute_enemy_ai_action(
                enemy_idx,
                &action,
                0x1_0000usize.saturating_add(rule_idx),
                db,
                queued_sfx,
                mod_runtime,
                &mut transformed,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_enemy_ai_action(
        &mut self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        cursor_key: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
        mod_runtime: Option<&mut PendulumModRuntime>,
        transformed: &mut bool,
    ) -> (String, (i32, i32)) {
        self.execute_enemy_ai_action_depth(
            enemy_idx,
            action,
            cursor_key,
            db,
            queued_sfx,
            mod_runtime,
            transformed,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_enemy_ai_action_depth(
        &mut self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        cursor_key: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
        mut mod_runtime: Option<&mut PendulumModRuntime>,
        transformed: &mut bool,
        depth: usize,
    ) -> (String, (i32, i32)) {
        let rules = &db.rules;
        let caster_def_id = self.enemies[enemy_idx].def_id.clone();
        let caster_x = self.enemies[enemy_idx].x_subpx;
        let caster_y = self.enemies[enemy_idx].y_subpx;
        let caster_px = self.enemies[enemy_idx].pos_px();
        let caster_power = self.enemies[enemy_idx].power;
        let caster_magic = self.enemies[enemy_idx].magic;

        match action {
            EnemyAiAction::Attack {
                label,
                power_pct,
                element,
                target,
                inflicts_status,
            } => {
                let targets: Vec<usize> = if *target == EnemyTargetPolicy::AllParty {
                    self.party
                        .iter()
                        .enumerate()
                        .filter_map(|(i, p)| p.is_alive().then_some(i))
                        .collect()
                } else {
                    self.pick_party_target(enemy_idx, *target, cursor_key)
                        .into_iter()
                        .collect()
                };
                let blind_miss =
                    is_blind_miss(&self.enemies[enemy_idx], *element, self.turn_counter);
                let mut primary_pos = (caster_x, caster_y);
                for (n, p_idx) in targets.into_iter().enumerate() {
                    let target_member = &mut self.party[p_idx];
                    if n == 0 {
                        primary_pos = (target_member.x_subpx, target_member.y_subpx);
                    }
                    let (raw, canceled) = resolve_enemy_attack_damage_with_runtime(
                        &caster_def_id,
                        caster_power,
                        *power_pct,
                        *element,
                        &target_member.def_id,
                        target_member.defense,
                        target_member.magic_defense,
                        mod_runtime.as_deref_mut(),
                    );
                    if !canceled {
                        apply_offensive_hit_with_rules(
                            target_member,
                            false,
                            raw,
                            *element,
                            inflicts_status,
                            blind_miss,
                            rules,
                            &mut self.popups,
                            queued_sfx,
                        );
                    }
                }
                queued_sfx.push("sfx.enemy_hit".to_string());
                (label.clone(), primary_pos)
            }
            EnemyAiAction::Skill {
                label,
                power,
                element,
                aoe,
                target,
                inflicts_status,
            } => {
                let primary_idx = self.pick_party_target(enemy_idx, *target, cursor_key);
                let mut primary_pos = (caster_x, caster_y);
                if let Some(p_idx) = primary_idx {
                    let primary_px = self.party[p_idx].pos_px();
                    primary_pos = (self.party[p_idx].x_subpx, self.party[p_idx].y_subpx);
                    let hit_indices = if *target == EnemyTargetPolicy::AllParty {
                        self.party
                            .iter()
                            .enumerate()
                            .filter_map(|(i, p)| p.is_alive().then_some(i))
                            .collect()
                    } else {
                        Self::evaluate_aoe_targets(*aoe, caster_px, primary_px, &self.party, p_idx)
                    };
                    let blind_miss =
                        is_blind_miss(&self.enemies[enemy_idx], *element, self.turn_counter);
                    let raw_base = if *element == Element::Physical {
                        (u32::from(caster_power.max(1)).saturating_mul(u32::from(*power))) / 12
                    } else {
                        (u32::from(caster_magic.max(1)).saturating_mul(u32::from(*power))) / 8
                    };
                    for idx in hit_indices {
                        let target_member = &mut self.party[idx];
                        let base_raw = if *element == Element::Physical {
                            let mit =
                                256u32.saturating_sub(u32::from(target_member.defense).min(255));
                            ((raw_base.saturating_mul(mit)) >> 8).max(2)
                        } else {
                            let mit = 100u32
                                .saturating_sub(u32::from(target_member.magic_defense).min(99));
                            ((raw_base.saturating_mul(mit)) / 100).max(2)
                        };
                        let (raw, canceled) = dispatch_battle_damage_hook(
                            &caster_def_id,
                            &target_member.def_id,
                            base_raw,
                            mod_runtime.as_deref_mut(),
                        );
                        if !canceled {
                            apply_offensive_hit_with_rules(
                                target_member,
                                false,
                                raw,
                                *element,
                                inflicts_status,
                                blind_miss,
                                rules,
                                &mut self.popups,
                                queued_sfx,
                            );
                        }
                    }
                    queued_sfx.push("sfx.tech".to_string());
                }
                (label.clone(), primary_pos)
            }
            EnemyAiAction::Heal {
                label,
                power,
                target,
            } => {
                let indices = self.pick_enemy_ally_targets(enemy_idx, *target);
                let mut primary_pos = (caster_x, caster_y);
                let heal_amount = (u32::from(*power) + u32::from(caster_magic) * 2).max(1);
                for (n, e_idx) in indices.into_iter().enumerate() {
                    let ally = &mut self.enemies[e_idx];
                    if !ally.is_alive() {
                        continue;
                    }
                    if n == 0 {
                        primary_pos = (ally.x_subpx, ally.y_subpx);
                    }
                    let gained = (ally.hp.saturating_add(heal_amount)).min(ally.max_hp) - ally.hp;
                    ally.hp = ally.hp.saturating_add(gained);
                    self.popups.push(DamagePopup {
                        value: gained,
                        kind: PopupKind::Heal,
                        x_subpx: ally.x_subpx,
                        y_subpx: ally.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
                queued_sfx.push("sfx.heal".to_string());
                (label.clone(), primary_pos)
            }
            EnemyAiAction::Buff {
                label,
                statuses,
                target,
            } => {
                let indices = self.pick_enemy_ally_targets(enemy_idx, *target);
                let mut primary_pos = (caster_x, caster_y);
                for (n, e_idx) in indices.into_iter().enumerate() {
                    let ally = &mut self.enemies[e_idx];
                    if !ally.is_alive() {
                        continue;
                    }
                    if n == 0 {
                        primary_pos = (ally.x_subpx, ally.y_subpx);
                    }
                    for &status in statuses {
                        if apply_status(ally, status) {
                            self.popups.push(DamagePopup {
                                value: 0,
                                kind: PopupKind::Status(status_short_label(status).to_string()),
                                x_subpx: ally.x_subpx,
                                y_subpx: ally.y_subpx,
                                age_ticks: 0,
                                max_ticks: POPUP_MAX_TICKS,
                            });
                        }
                    }
                }
                queued_sfx.push("sfx.tech".to_string());
                (label.clone(), primary_pos)
            }
            EnemyAiAction::ModifyStats {
                label,
                changes,
                target,
            } => {
                let indices = self.pick_enemy_ally_targets(enemy_idx, *target);
                let mut primary_pos = (caster_x, caster_y);
                for (n, e_idx) in indices.into_iter().enumerate() {
                    let ally = &mut self.enemies[e_idx];
                    if !ally.is_alive() {
                        continue;
                    }
                    if n == 0 {
                        primary_pos = (ally.x_subpx, ally.y_subpx);
                    }
                    for &change in changes {
                        apply_enemy_stat_change(ally, change);
                    }
                    self.popups.push(DamagePopup {
                        value: 0,
                        kind: PopupKind::Status(label.clone()),
                        x_subpx: ally.x_subpx,
                        y_subpx: ally.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
                queued_sfx.push("sfx.tech".to_string());
                (label.clone(), primary_pos)
            }
            EnemyAiAction::AdjustAiCounter {
                label,
                delta,
                reset,
            } => {
                let enemy = &mut self.enemies[enemy_idx];
                if *reset {
                    enemy.ai_counter = 0;
                } else if *delta > 0 {
                    enemy.ai_counter = enemy.ai_counter.saturating_add(*delta as u16);
                } else if *delta < 0 {
                    enemy.ai_counter = enemy.ai_counter.saturating_sub(delta.unsigned_abs());
                }
                (label.clone(), (caster_x, caster_y))
            }
            EnemyAiAction::Transform {
                label,
                enemy_id,
                reset_hp,
            } => {
                if let Some(next_def) = db.enemies.get(enemy_id) {
                    let departed_core_group = (self.enemies[enemy_idx].multipart_role
                        == MultipartRole::Core)
                        .then(|| self.enemies[enemy_idx].multipart_group.clone())
                        .flatten();
                    replace_enemy_with_def(
                        &mut self.enemies[enemy_idx],
                        enemy_id,
                        next_def,
                        *reset_hp,
                        *reset_hp,
                    );
                    *transformed = true;
                    self.collapse_orphaned_multipart_parts_with_departed(
                        departed_core_group.as_deref(),
                    );
                    self.popups.push(DamagePopup {
                        value: 0,
                        kind: PopupKind::Status(label.clone()),
                        x_subpx: caster_x,
                        y_subpx: caster_y,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                    queued_sfx.push("sfx.tech".to_string());
                }
                (label.clone(), (caster_x, caster_y))
            }
            EnemyAiAction::ReviveAlly {
                label,
                hp_pct,
                fixed_hp,
                revive_all,
            } => {
                let mut primary_pos: Option<(i32, i32)> = None;
                for idx in 0..self.enemies.len() {
                    if idx == enemy_idx || self.enemies[idx].is_alive() {
                        continue;
                    }
                    let ally = &mut self.enemies[idx];
                    let revive_hp = if let Some(hp) = fixed_hp {
                        (*hp).max(1).min(ally.max_hp)
                    } else {
                        ((u64::from(ally.max_hp) * u64::from(*hp_pct)) / 100)
                            .max(1)
                            .min(u64::from(ally.max_hp)) as u32
                    };
                    ally.hp = revive_hp;
                    ally.atb = 0;
                    ally.times_hit = 0;
                    ally.ai_counter = 0;
                    ally.last_attacker_party_idx = None;
                    ally.ai_cycle_cursors.clear();
                    clear_all_statuses(ally);
                    primary_pos.get_or_insert((ally.x_subpx, ally.y_subpx));
                    self.popups.push(DamagePopup {
                        value: ally.hp,
                        kind: PopupKind::Heal,
                        x_subpx: ally.x_subpx,
                        y_subpx: ally.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                    if !*revive_all {
                        break;
                    }
                }
                if primary_pos.is_some() {
                    queued_sfx.push("sfx.heal".to_string());
                }
                (label.clone(), primary_pos.unwrap_or((caster_x, caster_y)))
            }
            EnemyAiAction::ReviveMultipartPart { label, hp_pct } => {
                let mut primary_pos = (caster_x, caster_y);
                if let Some(part_idx) = self.first_dead_multipart_part(enemy_idx) {
                    let part = &mut self.enemies[part_idx];
                    let revive_hp =
                        ((u64::from(part.max_hp) * u64::from(*hp_pct)) / 100).max(1) as u32;
                    part.hp = revive_hp.min(part.max_hp);
                    part.atb = 0;
                    clear_all_statuses(part);
                    primary_pos = (part.x_subpx, part.y_subpx);
                    self.popups.push(DamagePopup {
                        value: part.hp,
                        kind: PopupKind::Heal,
                        x_subpx: part.x_subpx,
                        y_subpx: part.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                    queued_sfx.push("sfx.heal".to_string());
                }
                (label.clone(), primary_pos)
            }
            EnemyAiAction::Wait { label } => (label.clone(), (caster_x, caster_y)),
            EnemyAiAction::Flee { label } => {
                let enemy = &mut self.enemies[enemy_idx];
                enemy.hp = 0;
                enemy.atb = 0;
                enemy.exp_reward = 0;
                enemy.gold_reward = 0;
                enemy.tp_reward = 0;
                enemy.drop_item = None;
                clear_all_statuses(enemy);
                self.collapse_orphaned_multipart_parts();
                self.popups.push(DamagePopup {
                    value: 0,
                    kind: PopupKind::Status(label.clone()),
                    x_subpx: caster_x,
                    y_subpx: caster_y,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
                queued_sfx.push("sfx.cursor".to_string());
                (label.clone(), (caster_x, caster_y))
            }
            EnemyAiAction::RandomChoice { choices } => {
                if depth < MAX_AI_NESTING_DEPTH && !choices.is_empty() {
                    let roll = deterministic_ai_roll(
                        self.turn_counter,
                        enemy_idx,
                        self.enemies[enemy_idx].ai_turns_taken,
                        depth,
                    );
                    let choice_idx = (roll as usize) % choices.len();
                    let picked = &choices[choice_idx];
                    if self.is_ai_action_eligible_depth(enemy_idx, picked, db, depth + 1) {
                        self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            picked,
                            cursor_key.wrapping_mul(31).wrapping_add(choice_idx + 1),
                            db,
                            queued_sfx,
                            mod_runtime,
                            transformed,
                            depth + 1,
                        )
                    } else {
                        ("Wait".to_string(), (caster_x, caster_y))
                    }
                } else {
                    ("Wait".to_string(), (caster_x, caster_y))
                }
            }
            EnemyAiAction::Cycle { steps } => {
                if depth < MAX_AI_NESTING_DEPTH && !steps.is_empty() {
                    let cursor = self.enemies[enemy_idx]
                        .ai_cycle_cursors
                        .entry(cursor_key)
                        .or_insert(0);
                    let step_idx = *cursor % steps.len();
                    *cursor = (*cursor).wrapping_add(1);
                    let step = &steps[step_idx];
                    if self.is_ai_action_eligible_depth(enemy_idx, step, db, depth + 1) {
                        self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            step,
                            cursor_key.wrapping_mul(31).wrapping_add(step_idx + 1),
                            db,
                            queued_sfx,
                            mod_runtime,
                            transformed,
                            depth + 1,
                        )
                    } else {
                        ("Wait".to_string(), (caster_x, caster_y))
                    }
                } else {
                    ("Wait".to_string(), (caster_x, caster_y))
                }
            }
            EnemyAiAction::Sequence { steps, .. } => {
                if depth >= MAX_AI_NESTING_DEPTH {
                    return ("Strike".to_string(), (caster_x, caster_y));
                }
                let mut primary: Option<(String, (i32, i32))> = None;
                for (step_idx, step) in steps.iter().enumerate() {
                    if self.is_ai_action_eligible_depth(enemy_idx, step, db, depth + 1) {
                        let res = self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            step,
                            cursor_key.wrapping_mul(31).wrapping_add(step_idx + 1),
                            db,
                            queued_sfx,
                            mod_runtime.as_deref_mut(),
                            transformed,
                            depth + 1,
                        );
                        if primary.is_none() {
                            primary = Some(res);
                        }
                    }
                }
                primary.unwrap_or_else(|| ("Strike".to_string(), (caster_x, caster_y)))
            }
        }
    }
}
