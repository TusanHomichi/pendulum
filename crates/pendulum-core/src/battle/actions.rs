use std::collections::BTreeMap;

use pendulum_schema::{AoeGeometry, CharacterDef, Element, ItemDef, ItemKind, TechDef, TechKind};

use crate::rules::CompiledRules;
use crate::vfs::GameDatabase;

use super::status::{
    apply_offensive_hit_with_rules, apply_status, clear_all_statuses, cure_statuses,
    default_duration, is_blind_miss, status_short_label,
};
use super::types::{
    ACTION_ANIM_TICKS, BattleCombatant, BattlePhase, BattleRewards, CombatantSide, DamagePopup,
    POPUP_MAX_TICKS, PendingPartyAction, PopupKind,
};
use super::{BattleState, exp_for_next_level_for_rules, max_level_for};

/// Returns all single techs known by `def` at `tech_points` (`starting_techs` + unlocked `learnable_techs`).
pub fn learned_single_techs(
    def: &CharacterDef,
    tech_points: u16,
    techs: &BTreeMap<String, TechDef>,
) -> Vec<String> {
    let mut known: Vec<String> = def
        .starting_techs
        .iter()
        .filter(|id| techs.contains_key(*id))
        .cloned()
        .collect();
    for entry in &def.learnable_techs {
        if tech_points >= entry.tp_required
            && techs.contains_key(&entry.tech_id)
            && !known.contains(&entry.tech_id)
        {
            known.push(entry.tech_id.clone());
        }
    }
    known
}

/// Returns all unlocked Dual and Triple combo tech IDs sorted deterministically.
pub fn unlocked_combo_techs(
    party_ids: &[String],
    known_singles: &BTreeMap<String, Vec<String>>,
    techs: &BTreeMap<String, TechDef>,
) -> Vec<String> {
    let mut combos = Vec::new();
    for (tech_id, tech) in techs {
        if tech.kind == TechKind::Single || tech.participants.is_empty() {
            continue;
        }
        let all_present = tech
            .participants
            .iter()
            .all(|pid| party_ids.iter().any(|member| member == pid));
        if !all_present {
            continue;
        }
        let all_reqs_met = tech.required_techs.iter().all(|req| {
            tech.participants.iter().any(|pid| {
                known_singles
                    .get(pid)
                    .is_some_and(|list| list.iter().any(|known| known == req))
            })
        });
        if all_reqs_met {
            combos.push(tech_id.clone());
        }
    }
    combos
}

/// Computes raw physical strike damage using SNES 256-scale physical defense mitigation
/// (`((power * 3) * (256 - min(defense, 255)) >> 8).max(1)`).
pub fn physical_attack_raw_damage(attacker_power: u16, target_defense: u16) -> u32 {
    let base = u32::from(attacker_power).saturating_mul(3);
    let mitigation = 256u32.saturating_sub(u32::from(target_defense).min(255));
    ((base.saturating_mul(mitigation)) >> 8).max(1)
}

/// Returns the MP cost paid by participant at `participant_idx` for `tech`,
/// where `is_caster` indicates the party member who selected the technique.
///
/// When `tech.participant_mp_costs` is populated, each participant pays its
/// indexed entry. When omitted (single techs or legacy combo definitions),
/// the aggregate `tech.mp_cost` is charged once to the selecting actor only.
pub fn tech_participant_mp_cost(tech: &TechDef, participant_idx: usize, is_caster: bool) -> u16 {
    if !tech.participant_mp_costs.is_empty() {
        return tech
            .participant_mp_costs
            .get(participant_idx)
            .copied()
            .unwrap_or(0);
    }
    if is_caster { tech.mp_cost } else { 0 }
}

impl BattleState {
    /// Returns all single and unlocked combo techs currently visible in `party_idx`'s Tech menu.
    pub fn selectable_techs(&self, party_idx: usize, db: &GameDatabase) -> Vec<String> {
        let Some(actor) = self.party.get(party_idx) else {
            return Vec::new();
        };
        let party_ids: Vec<String> = self.party.iter().map(|m| m.def_id.clone()).collect();
        let mut known_singles = BTreeMap::new();
        for member in &self.party {
            known_singles.insert(member.def_id.clone(), member.techs.clone());
        }
        let mut list = actor.techs.clone();
        for combo_id in unlocked_combo_techs(&party_ids, &known_singles, &db.techs) {
            if let Some(combo) = db.techs.get(&combo_id)
                && combo.participants.iter().any(|pid| pid == &actor.def_id)
                && !list.contains(&combo_id)
            {
                list.push(combo_id);
            }
        }
        list
    }

    /// Returns whether `party_idx` can immediately cast `tech_id` (checking Lock, MP, and combo readiness).
    pub fn can_cast_tech(&self, party_idx: usize, tech_id: &str, db: &GameDatabase) -> bool {
        let Some(actor) = self.party.get(party_idx) else {
            return false;
        };
        if !actor.is_ready() || actor.is_locked() || actor.is_confused() {
            return false;
        }
        let Some(tech) = db.techs.get(tech_id) else {
            return false;
        };
        if !self
            .selectable_techs(party_idx, db)
            .iter()
            .any(|id| id == tech_id)
        {
            return false;
        }
        let Some(indices) = self.tech_participant_indices(party_idx, tech) else {
            return false;
        };
        for (slot, &idx) in indices.iter().enumerate() {
            let member = &self.party[idx];
            let mp_cost = tech_participant_mp_cost(tech, slot, idx == party_idx);
            if !member.is_ready()
                || member.is_locked()
                || member.is_confused()
                || member.mp < mp_cost
            {
                return false;
            }
        }
        true
    }

    /// Evaluates which living target indices are struck by an attack/tech's [`AoeGeometry`].
    pub fn evaluate_aoe_targets(
        aoe: AoeGeometry,
        caster_px: (f32, f32),
        primary_px: (f32, f32),
        targets: &[BattleCombatant],
        primary_idx: usize,
    ) -> Vec<usize> {
        let mut hit = Vec::new();
        for (idx, target) in targets.iter().enumerate() {
            if !target.is_alive() {
                continue;
            }
            if idx == primary_idx {
                hit.push(idx);
                continue;
            }
            let (tx, ty) = target.pos_px();
            let in_area = match aoe {
                AoeGeometry::Single => false,
                AoeGeometry::Circle { radius_px } => {
                    let dx = tx - primary_px.0;
                    let dy = ty - primary_px.1;
                    (dx * dx + dy * dy) <= f32::from(radius_px).powi(2)
                }
                AoeGeometry::CasterRing { radius_px } => {
                    let dx = tx - caster_px.0;
                    let dy = ty - caster_px.1;
                    (dx * dx + dy * dy) <= f32::from(radius_px).powi(2)
                }
                AoeGeometry::Line { width_px } => {
                    point_near_ray(caster_px, primary_px, (tx, ty), f32::from(width_px) * 0.5)
                }
                AoeGeometry::AllScreen => true,
            };
            if in_area {
                hit.push(idx);
            }
        }
        hit
    }

    /// Returns usable consumable item IDs sorted by item ID.
    pub fn available_consumables<'a>(
        inventory: &'a BTreeMap<String, u16>,
        db: &'a GameDatabase,
    ) -> Vec<(String, &'a ItemDef, u16)> {
        inventory
            .iter()
            .filter(|&(_, &count)| count > 0)
            .filter_map(|(id, &count)| {
                let def = db.items.get(id)?;
                (def.kind == ItemKind::Consumable).then(|| (id.clone(), def, count))
            })
            .collect()
    }

    pub(super) fn tech_participant_indices(
        &self,
        party_idx: usize,
        tech: &TechDef,
    ) -> Option<Vec<usize>> {
        if tech.participants.is_empty() {
            return (party_idx < self.party.len()).then(|| vec![party_idx]);
        }
        let mut indices = Vec::with_capacity(tech.participants.len());
        for participant_id in &tech.participants {
            let idx = self
                .party
                .iter()
                .position(|member| member.def_id == *participant_id)?;
            if indices.contains(&idx) {
                return None;
            }
            indices.push(idx);
        }
        indices.contains(&party_idx).then_some(indices)
    }

    fn combo_actor_label(&self, party_idx: usize, participants: &[usize]) -> String {
        if participants.len() <= 1 {
            return self.party[party_idx].name.clone();
        }
        participants
            .iter()
            .map(|&idx| self.party[idx].name.as_str())
            .collect::<Vec<_>>()
            .join(" + ")
    }

    fn consume_tech_participants(&mut self, party_idx: usize, indices: &[usize], tech: &TechDef) {
        for (slot, &idx) in indices.iter().enumerate() {
            let mp_cost = tech_participant_mp_cost(tech, slot, idx == party_idx);
            let member = &mut self.party[idx];
            member.mp = member.mp.saturating_sub(mp_cost);
            member.atb = 0;
        }
    }

    pub(super) fn execute_confused_party_turn(
        &mut self,
        party_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        if !self
            .party
            .get(party_idx)
            .is_some_and(BattleCombatant::is_ready)
        {
            return;
        }
        let caster_name = self.party[party_idx].name.clone();
        let caster_power = self.party[party_idx].power;
        let blind_miss =
            is_blind_miss(&self.party[party_idx], Element::Physical, self.turn_counter);
        self.party[party_idx].atb = 0;

        let mut primary_pos = (self.party[party_idx].x_subpx, self.party[party_idx].y_subpx);
        if let Some(ally_idx) = self
            .party
            .iter()
            .enumerate()
            .position(|(i, p)| i != party_idx && p.is_alive())
        {
            let target = &mut self.party[ally_idx];
            primary_pos = (target.x_subpx, target.y_subpx);
            let raw = db.rules.physical_damage(caster_power, target.defense);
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
        } else if let Some(enemy_idx) = self.enemies.iter().position(BattleCombatant::is_alive) {
            let core_protected = self.is_core_protected(enemy_idx);
            let target = &mut self.enemies[enemy_idx];
            primary_pos = (target.x_subpx, target.y_subpx);
            let raw = db.rules.physical_damage(caster_power, target.defense);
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
        queued_sfx.push("sfx.attack".to_string());
        self.finish_party_action(
            party_idx,
            caster_name,
            "Confused Strike".to_string(),
            primary_pos,
        );
    }

    pub(super) fn execute_party_enemy_action(
        &mut self,
        party_idx: usize,
        action: PendingPartyAction,
        target_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        let Some(target) = self.enemies.get(target_idx).filter(|e| e.is_alive()) else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };
        let primary_pos = (target.x_subpx, target.y_subpx);
        let primary_px = target.pos_px();
        let mut actor_name = self.party[party_idx].name.clone();
        let caster_px = self.party[party_idx].pos_px();
        let caster_power = self.party[party_idx].power;

        let (label, hit_element, hit_tech_id, hits) = match action {
            PendingPartyAction::Attack => {
                let attacker = &self.party[party_idx];
                let blind_miss = is_blind_miss(attacker, Element::Physical, self.turn_counter);
                let attacker_hit = attacker.hit;
                let attacker_crit_rate = attacker.crit_rate;
                self.party[party_idx].atb = 0;
                let core_protected = self.is_core_protected(target_idx);
                let target = &mut self.enemies[target_idx];
                let was_alive = target.is_alive();
                let evade_miss = !blind_miss
                    && is_physical_evade_miss(
                        attacker_hit,
                        target.evade,
                        self.turn_counter,
                        target_idx,
                        &db.rules,
                    );
                let mut raw = db.rules.physical_damage(caster_power, target.defense);
                let is_crit = !blind_miss
                    && !evade_miss
                    && is_physical_crit(attacker_crit_rate, self.turn_counter, party_idx);
                if is_crit {
                    raw = db.rules.crit_damage(raw, caster_power, attacker_crit_rate);
                }
                let popup_start = self.popups.len();
                let connected = apply_offensive_hit_with_rules(
                    target,
                    core_protected,
                    raw,
                    Element::Physical,
                    &[],
                    blind_miss || evade_miss,
                    &db.rules,
                    &mut self.popups,
                    queued_sfx,
                );
                if connected {
                    target.times_hit = target.times_hit.saturating_add(1);
                    if is_crit {
                        for popup in &mut self.popups[popup_start..] {
                            if popup.kind == PopupKind::Damage {
                                popup.kind = PopupKind::Critical;
                            }
                        }
                    }
                }
                queued_sfx.push("sfx.attack".to_string());
                (
                    "Attack".to_string(),
                    Element::Physical,
                    None,
                    vec![(target_idx, connected, was_alive)],
                )
            }
            PendingPartyAction::Tech(tech_id) => {
                let Some(tech) = db.techs.get(&tech_id).filter(|t| !t.is_ally_targeted()) else {
                    queued_sfx.push("sfx.buzzer".to_string());
                    return;
                };
                if !self.can_cast_tech(party_idx, &tech_id, db) {
                    queued_sfx.push("sfx.buzzer".to_string());
                    return;
                }
                let Some(participants) = self.tech_participant_indices(party_idx, tech) else {
                    queued_sfx.push("sfx.buzzer".to_string());
                    return;
                };
                actor_name = self.combo_actor_label(party_idx, &participants);
                let sum_power: u32 = participants
                    .iter()
                    .map(|&idx| u32::from(self.party[idx].power))
                    .sum();
                let sum_magic: u32 = participants
                    .iter()
                    .map(|&idx| u32::from(self.party[idx].magic))
                    .sum();
                let tech_power = tech.power;
                let is_magic = tech.is_magic;
                let hit_count = u32::from(tech.hit_count.max(1));
                let aoe = tech.aoe;
                let element = tech.element;
                let steals_item = tech.steals_item;
                let inflicts = tech.inflicts_status.clone();
                let tech_name = tech.name.clone();
                let blind_miss = if tech.kind == TechKind::Single && !is_magic {
                    is_blind_miss(&self.party[party_idx], element, self.turn_counter)
                } else {
                    false
                };

                let tech_ref = tech.clone();
                self.consume_tech_participants(party_idx, &participants, &tech_ref);

                let hit_indices = Self::evaluate_aoe_targets(
                    aoe,
                    caster_px,
                    primary_px,
                    &self.enemies,
                    target_idx,
                );
                let steal_only = steals_item && tech_power == 0 && inflicts.is_empty();
                let status_only = tech_power == 0 && !inflicts.is_empty();
                let mut hits = Vec::with_capacity(hit_indices.len());
                for idx in hit_indices {
                    let core_protected = self.is_core_protected(idx);
                    let target = &mut self.enemies[idx];
                    let was_alive = target.is_alive();
                    let mut stolen_hit = false;
                    if steals_item {
                        if let Some(stolen_id) = target.charm_item.take() {
                            let stolen_label = db
                                .items
                                .get(&stolen_id)
                                .map(|i| i.name.clone())
                                .unwrap_or_else(|| stolen_id.clone());
                            self.banked_drops.push(stolen_id);
                            self.popups.push(DamagePopup {
                                value: 0,
                                kind: PopupKind::Status(format!("STOLE {stolen_label}")),
                                x_subpx: target.x_subpx,
                                y_subpx: target.y_subpx,
                                age_ticks: 0,
                                max_ticks: POPUP_MAX_TICKS,
                            });
                            stolen_hit = true;
                        } else if steal_only {
                            self.popups.push(DamagePopup {
                                value: 0,
                                kind: PopupKind::Miss,
                                x_subpx: target.x_subpx,
                                y_subpx: target.y_subpx,
                                age_ticks: 0,
                                max_ticks: POPUP_MAX_TICKS,
                            });
                        }
                    }
                    let connected = if steal_only {
                        stolen_hit
                    } else if status_only {
                        let mut applied = false;
                        for &status in &inflicts {
                            if apply_status(target, status) {
                                applied = true;
                                self.popups.push(DamagePopup {
                                    value: 0,
                                    kind: PopupKind::Status(status_short_label(status).to_string()),
                                    x_subpx: target.x_subpx,
                                    y_subpx: target.y_subpx,
                                    age_ticks: 0,
                                    max_ticks: POPUP_MAX_TICKS,
                                });
                            }
                        }
                        if !applied {
                            self.popups.push(DamagePopup {
                                value: 0,
                                kind: PopupKind::Immune,
                                x_subpx: target.x_subpx,
                                y_subpx: target.y_subpx,
                                age_ticks: 0,
                                max_ticks: POPUP_MAX_TICKS,
                            });
                        }
                        applied
                    } else {
                        let raw = if is_magic {
                            db.rules.tech_magic_damage(
                                tech_power,
                                sum_magic,
                                target.magic_defense,
                                hit_count,
                            )
                        } else {
                            db.rules.tech_physical_damage(
                                tech_power,
                                sum_power,
                                target.defense,
                                hit_count,
                            )
                        };
                        apply_offensive_hit_with_rules(
                            target,
                            core_protected,
                            raw,
                            element,
                            &inflicts,
                            blind_miss,
                            &db.rules,
                            &mut self.popups,
                            queued_sfx,
                        )
                    };
                    if connected {
                        target.times_hit = target.times_hit.saturating_add(1);
                    }
                    hits.push((idx, connected, was_alive));
                }
                queued_sfx.push("sfx.tech".to_string());
                (tech_name, element, Some(tech_id), hits)
            }
            PendingPartyAction::Item(_) => return,
        };

        self.collapse_orphaned_multipart_parts();
        for (idx, connected, was_alive) in hits {
            if !connected || !was_alive {
                continue;
            }
            let Some(enemy) = self.enemies.get(idx) else {
                continue;
            };
            let defeated = !enemy.is_alive();
            self.trigger_enemy_counter(
                idx,
                hit_element,
                hit_tech_id.as_deref(),
                defeated,
                db,
                queued_sfx,
            );
        }
        self.finish_party_action(party_idx, actor_name, label, primary_pos);
    }

    pub(super) fn execute_party_heal_tech_action(
        &mut self,
        party_idx: usize,
        tech_id: &str,
        target_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        let Some(tech) = db.techs.get(tech_id).filter(|t| t.is_ally_targeted()) else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };
        let Some(primary) = self.party.get(target_idx) else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };
        if tech.revive == primary.is_alive() {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }
        if !self.can_cast_tech(party_idx, tech_id, db) {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }
        let Some(participants) = self.tech_participant_indices(party_idx, tech) else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };

        let primary_pos = (primary.x_subpx, primary.y_subpx);
        let primary_px = primary.pos_px();
        let caster_name = self.combo_actor_label(party_idx, &participants);
        let caster_px = self.party[party_idx].pos_px();
        let sum_magic: u16 = participants
            .iter()
            .map(|&idx| self.party[idx].magic)
            .fold(0u16, u16::saturating_add);
        let heal_amount = if (tech.is_heal || tech.revive) && tech.power > 0 {
            super::tech_heal_amount_with_rules(tech.power, sum_magic, &db.rules)
        } else if tech.revive {
            super::tech_heal_amount_with_rules(50, sum_magic, &db.rules)
        } else {
            0
        };

        if tech.revive {
            let tech_cloned = tech.clone();
            self.consume_tech_participants(party_idx, &participants, &tech_cloned);
            let target = &mut self.party[target_idx];
            let revived_hp = heal_amount.min(target.max_hp).max(1);
            target.hp = revived_hp;
            target.atb = 0;
            clear_all_statuses(target);
            self.popups.push(DamagePopup {
                value: revived_hp,
                kind: PopupKind::Heal,
                x_subpx: target.x_subpx,
                y_subpx: target.y_subpx,
                age_ticks: 0,
                max_ticks: POPUP_MAX_TICKS,
            });
            queued_sfx.push("sfx.heal".to_string());
            self.finish_party_action(party_idx, caster_name, tech_cloned.name, primary_pos);
            return;
        }

        let hit_indices =
            Self::evaluate_aoe_targets(tech.aoe, caster_px, primary_px, &self.party, target_idx);

        let mut any_effect = false;
        let plans: Vec<(usize, u32)> = hit_indices
            .into_iter()
            .map(|idx| {
                let target = &self.party[idx];
                let gained = if heal_amount > 0 {
                    (target.hp.saturating_add(heal_amount)).min(target.max_hp) - target.hp
                } else {
                    0
                };
                let would_cure = tech
                    .cures_status
                    .iter()
                    .any(|status| target.has_status(*status));
                let would_buff = tech.inflicts_status.iter().any(|status| {
                    target.is_alive()
                        && !target.status_immunities.contains(status)
                        && target.statuses.get(status).copied() != Some(default_duration(*status))
                });
                if gained > 0 || would_cure || would_buff {
                    any_effect = true;
                }
                (idx, gained)
            })
            .collect();

        if !any_effect {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }

        let tech_cloned = tech.clone();
        self.consume_tech_participants(party_idx, &participants, &tech_cloned);

        for (idx, gained) in plans {
            let target = &mut self.party[idx];
            if gained > 0 {
                target.hp = target.hp.saturating_add(gained);
                self.popups.push(DamagePopup {
                    value: gained,
                    kind: PopupKind::Heal,
                    x_subpx: target.x_subpx,
                    y_subpx: target.y_subpx,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
            }
            if !tech_cloned.cures_status.is_empty() {
                let cured = cure_statuses(target, &tech_cloned.cures_status);
                if !cured.is_empty() {
                    self.popups.push(DamagePopup {
                        value: 0,
                        kind: PopupKind::Status("CURED".to_string()),
                        x_subpx: target.x_subpx,
                        y_subpx: target.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
            }
            for &status in &tech_cloned.inflicts_status {
                if apply_status(target, status) {
                    self.popups.push(DamagePopup {
                        value: 0,
                        kind: PopupKind::Status(status_short_label(status).to_string()),
                        x_subpx: target.x_subpx,
                        y_subpx: target.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
            }
        }
        queued_sfx.push(if heal_amount > 0 {
            "sfx.heal".to_string()
        } else {
            "sfx.tech".to_string()
        });
        self.finish_party_action(party_idx, caster_name, tech_cloned.name, primary_pos);
    }

    pub(super) fn execute_party_item_action(
        &mut self,
        party_idx: usize,
        item_id: &str,
        target_idx: usize,
        db: &GameDatabase,
        inventory: &mut BTreeMap<String, u16>,
        queued_sfx: &mut Vec<String>,
    ) {
        let Some(item_def) = db
            .items
            .get(item_id)
            .filter(|i| i.kind == ItemKind::Consumable)
        else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };
        let Some(target) = self.party.get(target_idx) else {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        };
        if item_def.revive == target.is_alive() {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }
        if inventory.get(item_id).copied().unwrap_or(0) == 0 {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }

        let item_cloned = item_def.clone();
        let primary_pos = (target.x_subpx, target.y_subpx);
        let target_indices: Vec<usize> = if item_cloned.targets_all_allies && !item_cloned.revive {
            self.party
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.is_alive().then_some(i))
                .collect()
        } else {
            vec![target_idx]
        };

        let mut any_effect = false;
        let plans: Vec<(usize, u32, u16)> = target_indices
            .into_iter()
            .map(|idx| {
                let c = &self.party[idx];
                let hp_gain = if item_cloned.revive {
                    u32::from(item_cloned.power.max(1)).min(c.max_hp)
                } else if item_cloned.power > 0 {
                    c.hp.saturating_add(u32::from(item_cloned.power))
                        .min(c.max_hp)
                        - c.hp
                } else {
                    0
                };
                let mp_gain = if item_cloned.mp_restore > 0 {
                    c.mp.saturating_add(item_cloned.mp_restore).min(c.max_mp) - c.mp
                } else {
                    0
                };
                let would_cure = item_cloned
                    .cures_status
                    .iter()
                    .any(|status| c.has_status(*status));
                let would_buff = item_cloned.grants_status.iter().any(|status| {
                    c.is_alive()
                        && !c.status_immunities.contains(status)
                        && c.statuses.get(status).copied() != Some(default_duration(*status))
                });
                if item_cloned.revive || hp_gain > 0 || mp_gain > 0 || would_cure || would_buff {
                    any_effect = true;
                }
                (idx, hp_gain, mp_gain)
            })
            .collect();

        if !any_effect {
            queued_sfx.push("sfx.buzzer".to_string());
            return;
        }

        if let Some(count) = inventory.get_mut(item_id) {
            *count -= 1;
            if *count == 0 {
                inventory.remove(item_id);
            }
        }

        self.party[party_idx].atb = 0;
        let actor_name = self.party[party_idx].name.clone();
        for (idx, hp_gain, mp_gain) in plans {
            let target = &mut self.party[idx];
            if item_cloned.revive {
                target.hp = hp_gain;
                target.atb = 0;
                clear_all_statuses(target);
            } else {
                target.hp = target.hp.saturating_add(hp_gain);
            }
            target.mp = target.mp.saturating_add(mp_gain);
            let cured = cure_statuses(target, &item_cloned.cures_status);

            let heal_popup_value = if item_cloned.revive || (item_cloned.power > 0 && hp_gain > 0) {
                Some(hp_gain)
            } else if mp_gain > 0 {
                Some(u32::from(mp_gain))
            } else {
                None
            };
            if let Some(value) = heal_popup_value {
                self.popups.push(DamagePopup {
                    value,
                    kind: PopupKind::Heal,
                    x_subpx: target.x_subpx,
                    y_subpx: target.y_subpx,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
            }
            if !cured.is_empty() {
                self.popups.push(DamagePopup {
                    value: 0,
                    kind: PopupKind::Status("CURED".to_string()),
                    x_subpx: target.x_subpx,
                    y_subpx: target.y_subpx,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
            }
            for &status in &item_cloned.grants_status {
                if apply_status(target, status) {
                    self.popups.push(DamagePopup {
                        value: 0,
                        kind: PopupKind::Status(status_short_label(status).to_string()),
                        x_subpx: target.x_subpx,
                        y_subpx: target.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
            }
        }
        queued_sfx.push("sfx.heal".to_string());
        self.finish_party_action(party_idx, actor_name, item_cloned.name, primary_pos);
    }

    pub(super) fn finish_party_action(
        &mut self,
        party_idx: usize,
        actor_name: String,
        label: String,
        primary_pos: (i32, i32),
    ) {
        self.active_turn_party_idx = None;
        self.menu = None;
        self.turn_counter = self.turn_counter.saturating_add(1);
        self.active_lunge = Some((
            CombatantSide::Party,
            party_idx,
            primary_pos.0,
            primary_pos.1,
        ));
        self.phase = BattlePhase::ActionAnim {
            actor_name,
            label,
            ticks_remaining: ACTION_ANIM_TICKS,
        };
    }

    pub(super) fn compute_rewards(&self, db: &GameDatabase) -> BattleRewards {
        let mut exp = self.banked_exp;
        let mut gold = self.banked_gold;
        let mut tech_points = self.banked_tp;
        let mut items = self.banked_drops.clone();
        for enemy in &self.enemies {
            exp = exp.saturating_add(enemy.exp_reward);
            gold = gold.saturating_add(enemy.gold_reward);
            tech_points = tech_points.saturating_add(enemy.tp_reward);
            if let Some(item) = &enemy.drop_item {
                items.push(item.clone());
            }
        }
        let mut level_ups = Vec::new();
        let mut learned_techs = Vec::new();
        for member in &self.party {
            let def = db.characters.get(&member.def_id);
            let max_level = max_level_for(def);
            let mut lvl = member.level.max(1);
            let mut total_exp = member.exp.saturating_add(exp);
            let mut gained = false;
            while lvl < max_level {
                let req = exp_for_next_level_for_rules(def, lvl, &db.rules);
                if total_exp < req {
                    break;
                }
                total_exp -= req;
                lvl += 1;
                gained = true;
            }
            if gained {
                level_ups.push((member.name.clone(), lvl));
            }
            if let Some(def) = def {
                let new_tp = member.tech_points.saturating_add(tech_points);
                for entry in &def.learnable_techs {
                    if member.tech_points < entry.tp_required
                        && new_tp >= entry.tp_required
                        && let Some(tech) = db.techs.get(&entry.tech_id)
                    {
                        learned_techs.push((member.name.clone(), tech.name.clone()));
                    }
                }
            }
        }
        BattleRewards {
            exp,
            gold,
            tech_points,
            items,
            level_ups,
            learned_techs,
        }
    }
}

fn is_physical_evade_miss(
    attacker_hit: u16,
    target_evade: u16,
    turn_counter: u32,
    target_idx: usize,
    rules: &CompiledRules,
) -> bool {
    let dodge_pct = rules.evade_chance_pct(attacker_hit, target_evade);
    if dodge_pct == 0 {
        return false;
    }
    let roll = (turn_counter
        .wrapping_mul(17)
        .wrapping_add((target_idx as u32).wrapping_mul(7)))
        % 100;
    roll < dodge_pct
}

fn is_physical_crit(crit_rate: u8, turn_counter: u32, party_idx: usize) -> bool {
    if crit_rate == 0 {
        return false;
    }
    let roll = (turn_counter
        .wrapping_mul(29)
        .wrapping_add((party_idx as u32).wrapping_mul(13))
        .wrapping_add(7))
        % 100;
    roll < u32::from(crit_rate.min(100))
}

fn point_near_ray(
    caster: (f32, f32),
    primary: (f32, f32),
    point: (f32, f32),
    half_width: f32,
) -> bool {
    let vx = primary.0 - caster.0;
    let vy = primary.1 - caster.1;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1.0 {
        return false;
    }
    let px = point.0 - caster.0;
    let py = point.1 - caster.1;
    let proj = px * vx + py * vy;
    if proj < 0.0 {
        return false;
    }
    let len = len_sq.sqrt();
    let perp_dist = (vx * py - vy * px).abs() / len;
    perp_dist <= half_width
}
