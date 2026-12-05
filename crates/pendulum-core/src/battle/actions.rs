use std::collections::BTreeMap;

use pendulum_schema::{AoeGeometry, ItemDef, ItemKind};

use crate::vfs::GameDatabase;

use super::types::{
    ACTION_ANIM_TICKS, BattleCombatant, BattlePhase, BattleRewards, CombatantSide, DamagePopup,
    POPUP_MAX_TICKS, PendingPartyAction, PopupKind,
};
use super::{BattleState, exp_for_next_level};

impl BattleState {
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

    pub(super) fn execute_party_enemy_action(
        &mut self,
        party_idx: usize,
        action: PendingPartyAction,
        target_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        let caster = &mut self.party[party_idx];
        let caster_name = caster.name.clone();
        let caster_px = caster.pos_px();
        let caster_power = caster.power;
        let caster_magic = caster.magic;
        let primary_pos = (
            self.enemies[target_idx].x_subpx,
            self.enemies[target_idx].y_subpx,
        );
        let primary_px = self.enemies[target_idx].pos_px();

        let label = match action {
            PendingPartyAction::Attack => {
                caster.atb = 0;
                let target = &mut self.enemies[target_idx];
                let dmg = ((u32::from(caster_power) * 3).saturating_sub(u32::from(target.defense)))
                    .max(1);
                target.hp = target.hp.saturating_sub(dmg);
                self.popups.push(DamagePopup {
                    value: dmg,
                    kind: PopupKind::Damage,
                    x_subpx: target.x_subpx,
                    y_subpx: target.y_subpx,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
                queued_sfx.push("sfx.attack".to_string());
                "Attack".to_string()
            }
            PendingPartyAction::Tech(tech_id) => {
                let Some(tech) = db.techs.get(&tech_id) else {
                    queued_sfx.push("sfx.buzzer".to_string());
                    return;
                };
                if caster.mp < tech.mp_cost {
                    queued_sfx.push("sfx.buzzer".to_string());
                    return;
                }
                let mp_cost = tech.mp_cost;
                let tech_power = tech.power;
                let aoe = tech.aoe;
                let tech_name = tech.name.clone();
                caster.mp = caster.mp.saturating_sub(mp_cost);
                caster.atb = 0;

                let hit_indices = Self::evaluate_aoe_targets(
                    aoe,
                    caster_px,
                    primary_px,
                    &self.enemies,
                    target_idx,
                );
                let raw = u32::from(tech_power) * 2
                    + (u32::from(caster_power) + u32::from(caster_magic)) / 2;
                for idx in hit_indices {
                    let target = &mut self.enemies[idx];
                    let def = (u32::from(target.defense) + u32::from(target.magic_defense)) / 2;
                    let dmg = raw.saturating_sub(def).max(2);
                    target.hp = target.hp.saturating_sub(dmg);
                    self.popups.push(DamagePopup {
                        value: dmg,
                        kind: PopupKind::Damage,
                        x_subpx: target.x_subpx,
                        y_subpx: target.y_subpx,
                        age_ticks: 0,
                        max_ticks: POPUP_MAX_TICKS,
                    });
                }
                queued_sfx.push("sfx.tech".to_string());
                tech_name
            }
            PendingPartyAction::Item(_) => return,
        };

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
            actor_name: caster_name,
            label,
            ticks_remaining: ACTION_ANIM_TICKS,
        };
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
        let Some(count) = inventory.get_mut(item_id) else {
            return;
        };
        if *count == 0 {
            return;
        }
        *count -= 1;

        let heal_amount = u32::from(item_def.power.max(1));
        let label = item_def.name.clone();

        self.party[party_idx].atb = 0;
        let actor_name = self.party[party_idx].name.clone();
        let target = &mut self.party[target_idx];
        let healed = (target.hp.saturating_add(heal_amount)).min(target.max_hp) - target.hp;
        target.hp = target.hp.saturating_add(healed);

        self.popups.push(DamagePopup {
            value: healed,
            kind: PopupKind::Heal,
            x_subpx: target.x_subpx,
            y_subpx: target.y_subpx,
            age_ticks: 0,
            max_ticks: POPUP_MAX_TICKS,
        });
        queued_sfx.push("sfx.heal".to_string());

        let (tx, ty) = (target.x_subpx, target.y_subpx);
        self.active_turn_party_idx = None;
        self.menu = None;
        self.turn_counter = self.turn_counter.saturating_add(1);
        self.active_lunge = Some((CombatantSide::Party, party_idx, tx, ty));
        self.phase = BattlePhase::ActionAnim {
            actor_name,
            label,
            ticks_remaining: ACTION_ANIM_TICKS,
        };
    }

    pub(super) fn execute_enemy_turn(&mut self, enemy_idx: usize, queued_sfx: &mut Vec<String>) {
        let alive_party: Vec<usize> = self
            .party
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_alive().then_some(i))
            .collect();
        let Some(&target_idx) =
            alive_party.get((self.turn_counter as usize) % alive_party.len().max(1))
        else {
            return;
        };

        let enemy = &mut self.enemies[enemy_idx];
        enemy.atb = 0;
        let enemy_name = enemy.name.clone();
        let enemy_power = enemy.power;

        let target = &mut self.party[target_idx];
        let dmg = ((u32::from(enemy_power) * 3).saturating_sub(u32::from(target.defense))).max(1);
        target.hp = target.hp.saturating_sub(dmg);
        self.popups.push(DamagePopup {
            value: dmg,
            kind: PopupKind::Damage,
            x_subpx: target.x_subpx,
            y_subpx: target.y_subpx,
            age_ticks: 0,
            max_ticks: POPUP_MAX_TICKS,
        });
        queued_sfx.push("sfx.enemy_hit".to_string());

        self.turn_counter = self.turn_counter.saturating_add(1);
        self.active_lunge = Some((
            CombatantSide::Enemy,
            enemy_idx,
            target.x_subpx,
            target.y_subpx,
        ));
        self.phase = BattlePhase::ActionAnim {
            actor_name: enemy_name,
            label: "Strike".to_string(),
            ticks_remaining: ACTION_ANIM_TICKS,
        };
    }

    pub(super) fn compute_rewards(&self) -> BattleRewards {
        let mut exp = 0u32;
        let mut gold = 0u32;
        let mut tech_points = 0u16;
        let mut items = Vec::new();
        for enemy in &self.enemies {
            exp = exp.saturating_add(enemy.exp_reward);
            gold = gold.saturating_add(enemy.gold_reward);
            tech_points = tech_points.saturating_add(enemy.tp_reward);
            if let Some(item) = &enemy.drop_item {
                items.push(item.clone());
            }
        }
        let mut level_ups = Vec::new();
        for member in &self.party {
            let mut lvl = member.level.max(1);
            let mut total_exp = member.exp.saturating_add(exp);
            let mut gained = false;
            while total_exp >= exp_for_next_level(lvl) && lvl < u8::MAX {
                total_exp -= exp_for_next_level(lvl);
                lvl += 1;
                gained = true;
            }
            if gained {
                level_ups.push((member.name.clone(), lvl));
            }
        }
        BattleRewards {
            exp,
            gold,
            tech_points,
            items,
            level_ups,
        }
    }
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
