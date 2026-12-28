use std::collections::BTreeMap;

use pendulum_schema::{
    Element, ElementAffinity, EnemyAiAction, EnemyAiCondition, EnemyStatChange, EnemyStatOp,
    EnemyTargetPolicy, MultipartRole,
};

use crate::rules::CompiledRules;
use crate::vfs::GameDatabase;

use super::BattleState;
use super::status::{
    apply_offensive_hit_with_rules, apply_status, clear_all_statuses, is_blind_miss,
    status_short_label,
};
use super::types::{
    ACTION_ANIM_TICKS, BattleCombatant, BattlePhase, CombatantSide, DamagePopup, POPUP_MAX_TICKS,
    PopupKind,
};

const MAX_AI_NESTING_DEPTH: usize = 4;

#[derive(Clone, Copy)]
struct CounterEvent<'a> {
    element: Element,
    tech_id: Option<&'a str>,
    defeated: bool,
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

    /// Defeats any remaining `Part` segments whose linked `Core` segments are all defeated.
    pub(super) fn collapse_orphaned_multipart_parts(&mut self) {
        let mut core_alive_by_group: BTreeMap<String, bool> = BTreeMap::new();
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
    pub(super) fn execute_enemy_turn(
        &mut self,
        enemy_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        if !self
            .enemies
            .get(enemy_idx)
            .is_some_and(BattleCombatant::is_ready)
        {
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
                let mit = 256u32.saturating_sub(u32::from(target.defense).min(255));
                let raw = ((u32::from(power) * 2).saturating_mul(mit) >> 8).max(1);
                target_pos = Some((target.x_subpx, target.y_subpx));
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
            } else if let Some(p_idx) = self.pick_party_target(EnemyTargetPolicy::Rotating) {
                let target = &mut self.party[p_idx];
                let mit = 256u32.saturating_sub(u32::from(target.defense).min(255));
                let raw = ((u32::from(power) * 2).saturating_mul(mit) >> 8).max(1);
                target_pos = Some((target.x_subpx, target.y_subpx));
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

        let policy_override = if db.rules.has_rule_table(crate::rules::RULE_TABLE_AI_POLICY) {
            let enemy = &self.enemies[enemy_idx];
            let hp_pct = (u64::from(enemy.hp) * 100 / u64::from(enemy.max_hp.max(1))) as u32;
            let alive_allies = self.enemies.iter().filter(|e| e.is_alive()).count();
            let alive_party = self.party.iter().filter(|p| p.is_alive()).count();
            db.rules
                .eval_ai_policy(
                    hp_pct,
                    u32::from(enemy.ai_turns_taken),
                    u32::from(enemy.times_hit),
                    alive_allies,
                    alive_party,
                    !enemy.statuses.is_empty(),
                )
                .and_then(|tag| crate::rules::parse_ai_policy_tag(&tag, db))
        } else {
            None
        };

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
                                && self.is_ai_action_eligible(enemy_idx, &rule.action))
                            .then_some((rule_idx, rule.cooldown_turns, rule.action.clone()))
                        })
                })
            });

        decrement_cooldowns(&mut self.enemies[enemy_idx].rule_cooldowns);
        decrement_cooldowns(&mut self.enemies[enemy_idx].counter_cooldowns);

        let (label, target_pos) = if let Some((rule_idx, cooldown, action)) = chosen {
            if cooldown > 0 && rule_idx != usize::MAX {
                self.enemies[enemy_idx]
                    .rule_cooldowns
                    .insert(rule_idx, cooldown);
            }
            self.execute_enemy_ai_action(enemy_idx, &action, rule_idx, &db.rules, queued_sfx)
        } else {
            let fallback = EnemyAiAction::Attack {
                label: "Strike".to_string(),
                power_pct: 100,
                element: Element::Physical,
                target: EnemyTargetPolicy::Rotating,
                inflicts_status: Vec::new(),
            };
            self.execute_enemy_ai_action(enemy_idx, &fallback, usize::MAX, &db.rules, queued_sfx)
        };

        self.enemies[enemy_idx].ai_turns_taken =
            self.enemies[enemy_idx].ai_turns_taken.saturating_add(1);
        self.turn_counter = self.turn_counter.saturating_add(1);
        self.active_lunge = Some((CombatantSide::Enemy, enemy_idx, target_pos.0, target_pos.1));
        self.phase = BattlePhase::ActionAnim {
            actor_name,
            label,
            ticks_remaining: ACTION_ANIM_TICKS,
        };
    }

    /// Evaluates enemy `counter_rules` after a connected party offensive hit or lethal defeat.
    pub(super) fn trigger_enemy_counter(
        &mut self,
        enemy_idx: usize,
        hit_element: Element,
        hit_tech_id: Option<&str>,
        defeated: bool,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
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
                || !self.is_ai_action_eligible(enemy_idx, &rule.action)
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
            self.execute_enemy_ai_action(
                enemy_idx,
                &action,
                0x1_0000usize.saturating_add(rule_idx),
                &db.rules,
                queued_sfx,
            );
        }
    }

    fn execute_enemy_ai_action(
        &mut self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        cursor_key: usize,
        rules: &CompiledRules,
        queued_sfx: &mut Vec<String>,
    ) -> (String, (i32, i32)) {
        self.execute_enemy_ai_action_depth(enemy_idx, action, cursor_key, rules, queued_sfx, 0)
    }

    fn execute_enemy_ai_action_depth(
        &mut self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        cursor_key: usize,
        rules: &CompiledRules,
        queued_sfx: &mut Vec<String>,
        depth: usize,
    ) -> (String, (i32, i32)) {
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
                    self.pick_party_target(*target).into_iter().collect()
                };
                let blind_miss =
                    is_blind_miss(&self.enemies[enemy_idx], *element, self.turn_counter);
                let mut primary_pos = (caster_x, caster_y);
                for (n, p_idx) in targets.into_iter().enumerate() {
                    let target_member = &mut self.party[p_idx];
                    if n == 0 {
                        primary_pos = (target_member.x_subpx, target_member.y_subpx);
                    }
                    let base = u32::from(caster_power) * 2 * u32::from(*power_pct) / 100;
                    let raw = if *element == Element::Physical {
                        let mit = 256u32.saturating_sub(u32::from(target_member.defense).min(255));
                        ((base.saturating_mul(mit)) >> 8).max(1)
                    } else {
                        let mit =
                            100u32.saturating_sub(u32::from(target_member.magic_defense).min(99));
                        ((base.saturating_mul(mit)) / 100).max(1)
                    };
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
                let primary_idx = self.pick_party_target(*target);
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
                        let raw = if *element == Element::Physical {
                            let mit =
                                256u32.saturating_sub(u32::from(target_member.defense).min(255));
                            ((raw_base.saturating_mul(mit)) >> 8).max(2)
                        } else {
                            let mit = 100u32
                                .saturating_sub(u32::from(target_member.magic_defense).min(99));
                            ((raw_base.saturating_mul(mit)) / 100).max(2)
                        };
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
                    if self.is_ai_action_eligible_depth(enemy_idx, picked, depth + 1) {
                        self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            picked,
                            cursor_key.wrapping_mul(31).wrapping_add(choice_idx + 1),
                            rules,
                            queued_sfx,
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
                    if self.is_ai_action_eligible_depth(enemy_idx, step, depth + 1) {
                        self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            step,
                            cursor_key.wrapping_mul(31).wrapping_add(step_idx + 1),
                            rules,
                            queued_sfx,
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
                    if self.is_ai_action_eligible_depth(enemy_idx, step, depth + 1) {
                        let res = self.execute_enemy_ai_action_depth(
                            enemy_idx,
                            step,
                            cursor_key.wrapping_mul(31).wrapping_add(step_idx + 1),
                            rules,
                            queued_sfx,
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

    fn eval_ai_condition_depth(
        &self,
        enemy_idx: usize,
        condition: &EnemyAiCondition,
        counter_event: Option<CounterEvent<'_>>,
        salt: usize,
        depth: usize,
    ) -> bool {
        if depth > MAX_AI_NESTING_DEPTH {
            return false;
        }
        let enemy = &self.enemies[enemy_idx];
        match condition {
            EnemyAiCondition::Always => true,
            EnemyAiCondition::HpBelow { hp } => enemy.hp < *hp,
            EnemyAiCondition::HpBelowPct { pct } => {
                enemy.hp.saturating_mul(100) < enemy.max_hp.saturating_mul(u32::from(*pct))
            }
            EnemyAiCondition::HpAtOrAbovePct { pct } => {
                enemy.hp.saturating_mul(100) >= enemy.max_hp.saturating_mul(u32::from(*pct))
            }
            EnemyAiCondition::TurnModulo { every, offset } => {
                *every > 0 && (enemy.ai_turns_taken % *every) == (*offset % *every)
            }
            EnemyAiCondition::ChancePct { pct } => {
                *pct >= 100
                    || (*pct > 0
                        && (deterministic_ai_roll(
                            self.turn_counter,
                            enemy_idx,
                            enemy.ai_turns_taken,
                            salt,
                        ) % 100)
                            < u32::from(*pct))
            }
            EnemyAiCondition::AllOf { conditions } => {
                !conditions.is_empty()
                    && conditions.iter().enumerate().all(|(i, child)| {
                        self.eval_ai_condition_depth(
                            enemy_idx,
                            child,
                            counter_event,
                            salt.wrapping_mul(31).wrapping_add(i + 1),
                            depth + 1,
                        )
                    })
            }
            EnemyAiCondition::AliveAlliesLessThan { count } => {
                self.enemies.iter().filter(|e| e.is_alive()).count() < *count
            }
            EnemyAiCondition::EnemyPresent { enemy_id } => self
                .enemies
                .iter()
                .any(|e| e.is_alive() && e.def_id == *enemy_id),
            EnemyAiCondition::EnemyAbsent { enemy_id } => !self
                .enemies
                .iter()
                .any(|e| e.is_alive() && e.def_id == *enemy_id),
            EnemyAiCondition::TimesHitAtLeast { count } => enemy.times_hit >= *count,
            EnemyAiCondition::MultipartPartsAlive { min } => {
                let alive_parts = enemy
                    .multipart_group
                    .as_ref()
                    .map(|group| {
                        self.enemies
                            .iter()
                            .filter(|e| {
                                e.is_alive()
                                    && e.multipart_role == MultipartRole::Part
                                    && e.multipart_group.as_ref() == Some(group)
                            })
                            .count()
                    })
                    .unwrap_or(0);
                alive_parts >= *min
            }
            EnemyAiCondition::MultipartPartsDead => {
                let Some(group) = &enemy.multipart_group else {
                    return false;
                };
                let has_dead_part = self.enemies.iter().any(|e| {
                    !e.is_alive()
                        && e.multipart_role == MultipartRole::Part
                        && e.multipart_group.as_ref() == Some(group)
                });
                let any_alive_part = self.enemies.iter().any(|e| {
                    e.is_alive()
                        && e.multipart_role == MultipartRole::Part
                        && e.multipart_group.as_ref() == Some(group)
                });
                has_dead_part && !any_alive_part
            }
            EnemyAiCondition::OnDamaged => counter_event.is_some(),
            EnemyAiCondition::OnDefeated => counter_event.is_some_and(|ev| ev.defeated),
            EnemyAiCondition::OnPhysicalHit => {
                counter_event.is_some_and(|ev| ev.element == Element::Physical)
            }
            EnemyAiCondition::OnMagicHit => {
                counter_event.is_some_and(|ev| ev.element != Element::Physical)
            }
            EnemyAiCondition::OnTechHit { tech_id } => {
                counter_event.is_some_and(|ev| ev.tech_id == Some(tech_id.as_str()))
            }
            EnemyAiCondition::OnElementHit { element } => {
                counter_event.is_some_and(|ev| ev.element == *element)
            }
        }
    }

    fn is_ai_action_eligible(&self, enemy_idx: usize, action: &EnemyAiAction) -> bool {
        self.is_ai_action_eligible_depth(enemy_idx, action, 0)
    }

    fn is_ai_action_eligible_depth(
        &self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        depth: usize,
    ) -> bool {
        match action {
            EnemyAiAction::ModifyStats { changes, .. } => !changes.is_empty(),
            EnemyAiAction::ReviveAlly { .. } => self
                .enemies
                .iter()
                .enumerate()
                .any(|(i, e)| i != enemy_idx && !e.is_alive()),
            EnemyAiAction::ReviveMultipartPart { .. } => {
                self.first_dead_multipart_part(enemy_idx).is_some()
            }
            EnemyAiAction::Heal { target, .. } => self
                .pick_enemy_ally_targets(enemy_idx, *target)
                .into_iter()
                .any(|i| self.enemies[i].is_alive() && self.enemies[i].hp < self.enemies[i].max_hp),
            EnemyAiAction::RandomChoice { choices } => {
                depth < MAX_AI_NESTING_DEPTH && !choices.is_empty()
            }
            EnemyAiAction::Cycle { steps } => depth < MAX_AI_NESTING_DEPTH && !steps.is_empty(),
            EnemyAiAction::Sequence {
                steps,
                min_alive_allies,
            } => {
                depth < MAX_AI_NESTING_DEPTH
                    && !steps.is_empty()
                    && (*min_alive_allies == 0
                        || self.enemies.iter().filter(|e| e.is_alive()).count()
                            >= *min_alive_allies)
                    && steps
                        .iter()
                        .any(|step| self.is_ai_action_eligible_depth(enemy_idx, step, depth + 1))
            }
            _ => true,
        }
    }

    fn first_dead_multipart_part(&self, enemy_idx: usize) -> Option<usize> {
        let group = self.enemies[enemy_idx].multipart_group.as_ref()?;
        self.enemies.iter().position(|e| {
            !e.is_alive()
                && e.multipart_role == MultipartRole::Part
                && e.multipart_group.as_ref() == Some(group)
        })
    }

    fn pick_party_target(&self, policy: EnemyTargetPolicy) -> Option<usize> {
        let alive: Vec<usize> = self
            .party
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_alive().then_some(i))
            .collect();
        if alive.is_empty() {
            return None;
        }
        match policy {
            EnemyTargetPolicy::LowestHp => alive.into_iter().min_by_key(|&i| self.party[i].hp),
            EnemyTargetPolicy::HighestHp => alive.into_iter().max_by_key(|&i| self.party[i].hp),
            _ => alive
                .get((self.turn_counter as usize) % alive.len())
                .copied(),
        }
    }

    fn pick_enemy_ally_targets(&self, enemy_idx: usize, policy: EnemyTargetPolicy) -> Vec<usize> {
        let alive: Vec<usize> = self
            .enemies
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.is_alive().then_some(i))
            .collect();
        if alive.is_empty() {
            return Vec::new();
        }
        match policy {
            EnemyTargetPolicy::SelfTarget => vec![enemy_idx],
            EnemyTargetPolicy::AllEnemies => alive,
            EnemyTargetPolicy::LowestHp => alive
                .into_iter()
                .min_by_key(|&i| self.enemies[i].hp)
                .into_iter()
                .collect(),
            EnemyTargetPolicy::HighestHp => alive
                .into_iter()
                .max_by_key(|&i| self.enemies[i].hp)
                .into_iter()
                .collect(),
            _ => alive
                .get((self.turn_counter as usize) % alive.len())
                .copied()
                .into_iter()
                .collect(),
        }
    }
}

fn decrement_cooldowns(cooldowns: &mut BTreeMap<usize, u16>) {
    cooldowns.retain(|_, turns| {
        *turns = turns.saturating_sub(1);
        *turns > 0
    });
}

fn condition_requires_on_defeated(condition: &EnemyAiCondition, depth: usize) -> bool {
    if depth > MAX_AI_NESTING_DEPTH {
        return false;
    }
    match condition {
        EnemyAiCondition::OnDefeated => true,
        EnemyAiCondition::AllOf { conditions } => conditions
            .iter()
            .any(|child| condition_requires_on_defeated(child, depth + 1)),
        _ => false,
    }
}

fn deterministic_ai_roll(seed_a: u32, seed_b: usize, seed_c: u16, salt: usize) -> u32 {
    let mut x = u64::from(seed_a)
        ^ (seed_b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(seed_c).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (salt as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 32) as u32
}

fn apply_stat_op(stat: &mut u16, op: EnemyStatOp, value: u16) {
    *stat = match op {
        EnemyStatOp::Set => value,
        EnemyStatOp::Add => stat.saturating_add(value),
        EnemyStatOp::Sub => stat.saturating_sub(value),
    };
}

fn apply_enemy_stat_change(target: &mut BattleCombatant, change: EnemyStatChange) {
    match change {
        EnemyStatChange::Power { op, value } => apply_stat_op(&mut target.power, op, value),
        EnemyStatChange::Speed { op, value } => apply_stat_op(&mut target.speed, op, value),
        EnemyStatChange::Magic { op, value } => apply_stat_op(&mut target.magic, op, value),
        EnemyStatChange::Defense { op, value } => {
            apply_stat_op(&mut target.defense, op, value);
            target.defense = target.defense.min(255);
        }
        EnemyStatChange::MagicDefense { op, value } => {
            apply_stat_op(&mut target.magic_defense, op, value);
            target.magic_defense = target.magic_defense.min(255);
        }
        EnemyStatChange::ElementAffinity { element, affinity } => {
            if affinity == ElementAffinity::Normal {
                target.elemental_affinities.remove(&element);
            } else {
                target.elemental_affinities.insert(element, affinity);
            }
        }
    }
}
