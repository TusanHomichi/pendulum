use std::cmp::Reverse;

use pendulum_schema::{
    Element, EnemyAiAction, EnemyAiCondition, EnemyStatKind, EnemyTargetPolicy, MultipartRole,
};

use crate::vfs::GameDatabase;

use super::super::BattleState;
use super::super::stats::deterministic_ai_roll;
use super::super::types::BattleCombatant;
use super::{CounterEvent, MAX_AI_NESTING_DEPTH};

fn dist_sq_subpx(a: &BattleCombatant, b: &BattleCombatant) -> i64 {
    let dx = i64::from(a.x_subpx) - i64::from(b.x_subpx);
    let dy = i64::from(a.y_subpx) - i64::from(b.y_subpx);
    dx * dx + dy * dy
}

const fn combatant_stat_value(combatant: &BattleCombatant, stat: EnemyStatKind) -> u16 {
    match stat {
        EnemyStatKind::Stamina => combatant.stamina,
        EnemyStatKind::Speed => combatant.speed,
        EnemyStatKind::Magic => combatant.magic,
        EnemyStatKind::Hit => combatant.hit,
        EnemyStatKind::Evade => combatant.evade,
        EnemyStatKind::MagicDefense => combatant.magic_defense,
        EnemyStatKind::Power => combatant.power,
        EnemyStatKind::Defense => combatant.defense,
    }
}

impl BattleState {
    pub(super) fn eval_ai_condition_depth(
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
            EnemyAiCondition::AlivePartyLessThan { count } => {
                self.party.iter().filter(|p| p.is_alive()).count() < *count
            }
            EnemyAiCondition::EnemyPresent { enemy_id } => self
                .enemies
                .iter()
                .any(|e| e.is_alive() && e.def_id == *enemy_id),
            EnemyAiCondition::EnemyAbsent { enemy_id } => !self
                .enemies
                .iter()
                .any(|e| e.is_alive() && e.def_id == *enemy_id),
            EnemyAiCondition::AllEnemiesOfKind { enemy_id } => {
                let mut any_alive = false;
                for other in &self.enemies {
                    if other.is_alive() {
                        any_alive = true;
                        if other.def_id != *enemy_id {
                            return false;
                        }
                    }
                }
                any_alive
            }
            EnemyAiCondition::AnyEnemyNotOfKind {
                enemy_id,
                exclude_self,
            } => self.enemies.iter().enumerate().any(|(idx, other)| {
                other.is_alive()
                    && (!*exclude_self || idx != enemy_idx)
                    && other.def_id != *enemy_id
            }),
            EnemyAiCondition::AllyTargetIs { target, enemy_id } => self
                .pick_enemy_ally_targets(enemy_idx, *target)
                .into_iter()
                .any(|idx| self.enemies[idx].is_alive() && self.enemies[idx].def_id == *enemy_id),
            EnemyAiCondition::TimesHitAtLeast { count } => enemy.times_hit >= *count,
            EnemyAiCondition::AiCounterAtLeast { count } => enemy.ai_counter >= *count,
            EnemyAiCondition::AiCounterAtMost { count } => enemy.ai_counter <= *count,
            EnemyAiCondition::StatEquals {
                target,
                stat,
                value,
            } => self.any_stat_target_matches(enemy_idx, *target, salt, |c| {
                combatant_stat_value(c, *stat) == *value
            }),
            EnemyAiCondition::StatBelow {
                target,
                stat,
                value,
            } => self.any_stat_target_matches(enemy_idx, *target, salt, |c| {
                combatant_stat_value(c, *stat) < *value
            }),
            EnemyAiCondition::StatAbove {
                target,
                stat,
                value,
            } => self.any_stat_target_matches(enemy_idx, *target, salt, |c| {
                combatant_stat_value(c, *stat) > *value
            }),
            EnemyAiCondition::StatusActive { on_enemies, status } => {
                let side = if *on_enemies {
                    &self.enemies
                } else {
                    &self.party
                };
                side.iter()
                    .any(|combatant| combatant.is_alive() && combatant.has_status(*status))
            }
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

    fn any_stat_target_matches(
        &self,
        enemy_idx: usize,
        policy: EnemyTargetPolicy,
        salt: usize,
        predicate: impl Fn(&BattleCombatant) -> bool,
    ) -> bool {
        match policy {
            EnemyTargetPolicy::SelfTarget
            | EnemyTargetPolicy::AllEnemies
            | EnemyTargetPolicy::OtherAllies
            | EnemyTargetPolicy::NearestAlly
            | EnemyTargetPolicy::FarthestAlly => self
                .pick_enemy_ally_targets(enemy_idx, policy)
                .into_iter()
                .any(|idx| self.enemies[idx].is_alive() && predicate(&self.enemies[idx])),
            EnemyTargetPolicy::AllParty => self
                .party
                .iter()
                .any(|member| member.is_alive() && predicate(member)),
            EnemyTargetPolicy::LastAttacker
            | EnemyTargetPolicy::NearestParty
            | EnemyTargetPolicy::FarthestParty
            | EnemyTargetPolicy::LowestHp
            | EnemyTargetPolicy::HighestHp
            | EnemyTargetPolicy::RandomParty
            | EnemyTargetPolicy::Rotating => self
                .pick_party_target(enemy_idx, policy, salt)
                .is_some_and(|idx| predicate(&self.party[idx])),
            EnemyTargetPolicy::DeadMultipartPart => false,
        }
    }

    pub(super) fn is_ai_action_eligible(
        &self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        db: &GameDatabase,
    ) -> bool {
        self.is_ai_action_eligible_depth(enemy_idx, action, db, 0)
    }

    pub(super) fn is_ai_action_eligible_depth(
        &self,
        enemy_idx: usize,
        action: &EnemyAiAction,
        db: &GameDatabase,
        depth: usize,
    ) -> bool {
        match action {
            EnemyAiAction::ModifyStats { changes, .. } => !changes.is_empty(),
            EnemyAiAction::Transform { enemy_id, .. } => db.enemies.contains_key(enemy_id),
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
                    && steps.iter().any(|step| {
                        self.is_ai_action_eligible_depth(enemy_idx, step, db, depth + 1)
                    })
            }
            _ => true,
        }
    }

    pub(super) fn first_dead_multipart_part(&self, enemy_idx: usize) -> Option<usize> {
        let group = self.enemies[enemy_idx].multipart_group.as_ref()?;
        self.enemies.iter().position(|e| {
            !e.is_alive()
                && e.multipart_role == MultipartRole::Part
                && e.multipart_group.as_ref() == Some(group)
        })
    }

    pub(super) fn pick_party_target(
        &self,
        enemy_idx: usize,
        policy: EnemyTargetPolicy,
        salt: usize,
    ) -> Option<usize> {
        let alive: Vec<usize> = self
            .party
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_alive().then_some(i))
            .collect();
        if alive.is_empty() {
            return None;
        }
        let enemy = &self.enemies[enemy_idx];
        match policy {
            EnemyTargetPolicy::LowestHp => alive.into_iter().min_by_key(|&i| (self.party[i].hp, i)),
            EnemyTargetPolicy::HighestHp => alive
                .into_iter()
                .max_by_key(|&i| (self.party[i].hp, Reverse(i))),
            EnemyTargetPolicy::LastAttacker => enemy
                .last_attacker_party_idx
                .filter(|&i| self.party.get(i).is_some_and(BattleCombatant::is_alive))
                .or_else(|| {
                    alive
                        .get((self.turn_counter as usize) % alive.len())
                        .copied()
                }),
            EnemyTargetPolicy::RandomParty => {
                let roll = deterministic_ai_roll(
                    self.turn_counter,
                    enemy_idx,
                    enemy.ai_turns_taken,
                    salt.wrapping_add(0x5A17),
                );
                alive.get((roll as usize) % alive.len()).copied()
            }
            EnemyTargetPolicy::NearestParty => alive
                .into_iter()
                .min_by_key(|&i| (dist_sq_subpx(enemy, &self.party[i]), i)),
            EnemyTargetPolicy::FarthestParty => alive
                .into_iter()
                .max_by_key(|&i| (dist_sq_subpx(enemy, &self.party[i]), Reverse(i))),
            _ => alive
                .get((self.turn_counter as usize) % alive.len())
                .copied(),
        }
    }

    pub(super) fn pick_enemy_ally_targets(
        &self,
        enemy_idx: usize,
        policy: EnemyTargetPolicy,
    ) -> Vec<usize> {
        let alive: Vec<usize> = self
            .enemies
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.is_alive().then_some(i))
            .collect();
        if alive.is_empty() {
            return Vec::new();
        }
        let enemy = &self.enemies[enemy_idx];
        match policy {
            EnemyTargetPolicy::SelfTarget => vec![enemy_idx],
            EnemyTargetPolicy::AllEnemies => alive,
            EnemyTargetPolicy::OtherAllies => {
                alive.into_iter().filter(|&i| i != enemy_idx).collect()
            }
            EnemyTargetPolicy::NearestAlly => alive
                .into_iter()
                .filter(|&i| i != enemy_idx)
                .min_by_key(|&i| (dist_sq_subpx(enemy, &self.enemies[i]), i))
                .into_iter()
                .collect(),
            EnemyTargetPolicy::FarthestAlly => alive
                .into_iter()
                .filter(|&i| i != enemy_idx)
                .max_by_key(|&i| (dist_sq_subpx(enemy, &self.enemies[i]), Reverse(i)))
                .into_iter()
                .collect(),
            EnemyTargetPolicy::LowestHp => alive
                .into_iter()
                .min_by_key(|&i| (self.enemies[i].hp, i))
                .into_iter()
                .collect(),
            EnemyTargetPolicy::HighestHp => alive
                .into_iter()
                .max_by_key(|&i| (self.enemies[i].hp, Reverse(i)))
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
