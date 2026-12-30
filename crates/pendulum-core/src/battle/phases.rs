use std::collections::BTreeMap;

use pendulum_schema::{EnemyDef, EnemyPhaseTransition, EnemyPhaseTrigger, MultipartRole};

use crate::vfs::GameDatabase;

use super::status::clear_all_statuses;
use super::types::{
    BattleCombatant, BattlePhase, CombatantSide, DamagePopup, PHASE_TRANSITION_TICKS,
    POPUP_MAX_TICKS, PopupKind,
};
use super::{BattleState, ENEMY_SPREAD_PX};
use crate::sim::SUBPIXELS_PER_PIXEL;

/// Replaces an in-battle enemy combatant's definition, stats, multipart flags, and AI state.
pub(super) fn replace_enemy_with_def(
    enemy: &mut BattleCombatant,
    next_enemy_id: &str,
    next_def: &EnemyDef,
    heal_to_full: bool,
    clear_statuses: bool,
) {
    let old_hp = enemy.hp;
    let new_max_hp = next_def.stats.hp.max(1);
    enemy.def_id = next_enemy_id.to_string();
    enemy.name = next_def.name.clone();
    enemy.sprite = next_def.sprite.clone();
    enemy.level = next_def.level.max(1);
    enemy.max_hp = new_max_hp;
    enemy.hp = if heal_to_full {
        new_max_hp
    } else {
        old_hp.clamp(1, new_max_hp)
    };
    enemy.max_mp = next_def.stats.mp;
    enemy.mp = next_def.stats.mp;
    enemy.power = next_def.stats.power;
    enemy.speed = next_def.stats.speed;
    enemy.magic = next_def.stats.magic;
    enemy.defense = next_def.stats.defense;
    enemy.magic_defense = next_def.stats.magic_defense;
    enemy.stamina = next_def.stamina;
    enemy.hit = next_def.hit;
    enemy.evade = next_def.evade;
    enemy.elemental_affinities = next_def.elemental_affinities.clone();
    enemy.status_immunities = next_def.status_immunities.clone();
    enemy.ai_script = next_def.ai_script.clone();
    enemy.multipart_group = next_def.multipart_group.clone();
    enemy.multipart_role = next_def.multipart_role;
    enemy.protected_while_parts_alive = next_def.protected_while_parts_alive;
    enemy.exp_reward = next_def.exp;
    enemy.gold_reward = next_def.gold;
    enemy.tp_reward = next_def.tech_points;
    enemy.drop_item = next_def.drop_item.clone();
    enemy.charm_item = next_def.charm_item.clone();
    enemy.atb = 0;
    enemy.ai_turns_taken = 0;
    enemy.times_hit = 0;
    enemy.ai_counter = 0;
    enemy.last_attacker_party_idx = None;
    enemy.rule_cooldowns.clear();
    enemy.counter_cooldowns.clear();
    enemy.ai_cycle_cursors.clear();
    if clear_statuses {
        clear_all_statuses(enemy);
    }
}

impl BattleState {
    /// Attaches original field-encounter slot indices (`0..=7`) to each initial enemy
    /// in encounter order (`start_field_battle`, `$C0:04ED` / `$FD:B2A6`).
    #[must_use]
    pub fn with_field_slots(mut self, slots: &[u8]) -> Self {
        for (enemy, &slot) in self.enemies.iter_mut().zip(slots) {
            if slot < 8 {
                enemy.field_slot = Some(slot);
            }
        }
        self
    }

    /// Packs per-slot enemy removal marks into the 8-bit bitmask written to `$7F:01EE` on
    /// battle exit (`$C1:845A` -> `$FD:AAB0`): KO'd, collapsed, or fled field-slot enemies
    /// set their bit (`$C1:AC6C`), while alive, revived, or replaced enemies clear it (`$C1:9ED5`).
    #[must_use]
    pub fn removed_slots_mask(&self) -> u8 {
        let mut mask = 0u8;
        for enemy in &self.enemies {
            if let Some(slot) = enemy.field_slot.filter(|&s| s < 8) {
                let bit = 1u8 << slot;
                if enemy.is_alive() {
                    mask &= !bit;
                } else {
                    mask |= bit;
                }
            }
        }
        mask
    }

    /// Checks all participating enemies for eligible mid-battle phase transitions and applies the first match.
    pub(super) fn evaluate_boss_phase_transitions(
        &mut self,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) -> bool {
        for idx in 0..self.enemies.len() {
            let def_id = self.enemies[idx].def_id.clone();
            let Some(def) = db.enemies.get(&def_id) else {
                continue;
            };
            let Some(transition) = def
                .phase_transitions
                .iter()
                .find(|tr| self.matches_phase_trigger(idx, &tr.trigger))
                .cloned()
            else {
                continue;
            };
            if self.apply_enemy_phase_transition(idx, &transition, db, queued_sfx) {
                return true;
            }
        }
        false
    }

    fn matches_phase_trigger(&self, enemy_idx: usize, trigger: &EnemyPhaseTrigger) -> bool {
        let Some(enemy) = self.enemies.get(enemy_idx) else {
            return false;
        };
        match trigger {
            EnemyPhaseTrigger::OnDefeat => !enemy.is_alive(),
            EnemyPhaseTrigger::HpAtOrBelowPct { pct } => {
                enemy.is_alive()
                    && u64::from(enemy.hp) * 100 <= u64::from(enemy.max_hp) * u64::from(*pct)
            }
            EnemyPhaseTrigger::AfterTurns { turns } => {
                enemy.is_alive() && enemy.ai_turns_taken >= *turns
            }
            EnemyPhaseTrigger::MultipartPartsDead => {
                let Some(group) = &enemy.multipart_group else {
                    return false;
                };
                if !enemy.is_alive() {
                    return false;
                }
                let has_parts = self.enemies.iter().any(|other| {
                    other.multipart_role == MultipartRole::Part
                        && other.multipart_group.as_ref() == Some(group)
                });
                let any_part_alive = self.enemies.iter().any(|other| {
                    other.is_alive()
                        && other.multipart_role == MultipartRole::Part
                        && other.multipart_group.as_ref() == Some(group)
                });
                has_parts && !any_part_alive
            }
        }
    }

    fn apply_enemy_phase_transition(
        &mut self,
        enemy_idx: usize,
        transition: &EnemyPhaseTransition,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) -> bool {
        let Some(next_def) = db.enemies.get(&transition.next_enemy_id) else {
            return false;
        };

        let (boss_x, boss_y, new_phase_index, boss_name, departed_core_group) = {
            let enemy = &mut self.enemies[enemy_idx];
            let was_alive = enemy.is_alive();
            let departed_core_group = (enemy.multipart_role == MultipartRole::Core)
                .then(|| enemy.multipart_group.clone())
                .flatten();
            if matches!(transition.trigger, EnemyPhaseTrigger::OnDefeat) {
                self.banked_exp = self.banked_exp.saturating_add(enemy.exp_reward);
                self.banked_gold = self.banked_gold.saturating_add(enemy.gold_reward);
                self.banked_tp = self.banked_tp.saturating_add(enemy.tp_reward);
                if let Some(drop) = enemy.drop_item.take() {
                    self.banked_drops.push(drop);
                }
            }

            replace_enemy_with_def(
                enemy,
                &transition.next_enemy_id,
                next_def,
                transition.heal_to_full || !was_alive,
                transition.clear_statuses || !was_alive,
            );
            enemy.tint = [255, 208, 76, 255];
            enemy.phase_index = enemy.phase_index.saturating_add(1);
            (
                enemy.home_x_subpx,
                enemy.home_y_subpx,
                enemy.phase_index,
                enemy.name.clone(),
                departed_core_group,
            )
        };

        for (spawn_idx, add_id) in transition.spawn_enemies.iter().enumerate() {
            let Some(add_def) = db.enemies.get(add_id) else {
                continue;
            };
            let ring = (spawn_idx as i32 / 2) + 1;
            let sign = if spawn_idx % 2 == 0 { 1 } else { -1 };
            let offset = sign * ring * (ENEMY_SPREAD_PX * SUBPIXELS_PER_PIXEL);
            let ax =
                (boss_x + self.battle_perp_x * offset).clamp(self.battle_min_x, self.battle_max_x);
            let ay =
                (boss_y + self.battle_perp_y * offset).clamp(self.battle_min_y, self.battle_max_y);
            let total_of_id = transition
                .spawn_enemies
                .iter()
                .filter(|id| *id == add_id)
                .count();
            let add_name = if total_of_id > 1 {
                let occ = transition.spawn_enemies[..spawn_idx]
                    .iter()
                    .filter(|id| *id == add_id)
                    .count();
                let suffix = (b'A' + (occ as u8 % 26)) as char;
                format!("{} {suffix}", add_def.name)
            } else {
                add_def.name.clone()
            };
            let new_idx = self.enemies.len();
            let stats = add_def.stats;
            self.enemies.push(BattleCombatant {
                id: format!("enemy_{new_idx}"),
                def_id: add_id.clone(),
                name: add_name,
                sprite: add_def.sprite.clone(),
                side: CombatantSide::Enemy,
                level: add_def.level.max(1),
                exp: 0,
                tech_points: 0,
                hp: stats.hp.max(1),
                max_hp: stats.hp.max(1),
                mp: stats.mp,
                max_mp: stats.mp,
                power: stats.power,
                speed: stats.speed,
                magic: stats.magic,
                defense: stats.defense,
                magic_defense: stats.magic_defense,
                stamina: add_def.stamina,
                hit: add_def.hit,
                evade: add_def.evade,
                crit_rate: 0,
                atb: (stats.speed * 10).min(300),
                x_subpx: ax,
                y_subpx: ay,
                prev_x_subpx: ax,
                prev_y_subpx: ay,
                home_x_subpx: ax,
                home_y_subpx: ay,
                start_x_subpx: ax,
                start_y_subpx: ay,
                tint: [225, 130, 95, 255],
                techs: Vec::new(),
                exp_reward: add_def.exp,
                gold_reward: add_def.gold,
                tp_reward: add_def.tech_points,
                drop_item: add_def.drop_item.clone(),
                charm_item: add_def.charm_item.clone(),
                statuses: BTreeMap::new(),
                poison_tick_accum: 0,
                elemental_affinities: add_def.elemental_affinities.clone(),
                status_immunities: add_def.status_immunities.clone(),
                ai_script: add_def.ai_script.clone(),
                multipart_group: add_def.multipart_group.clone(),
                multipart_role: add_def.multipart_role,
                protected_while_parts_alive: add_def.protected_while_parts_alive,
                phase_index: 0,
                ai_turns_taken: 0,
                times_hit: 0,
                ai_counter: 0,
                last_attacker_party_idx: None,
                rule_cooldowns: BTreeMap::new(),
                counter_cooldowns: BTreeMap::new(),
                ai_cycle_cursors: BTreeMap::new(),
                field_slot: None,
            });
        }
        self.collapse_orphaned_multipart_parts_with_departed(departed_core_group.as_deref());

        if let Some(track) = &transition.music {
            self.phase_music_override = Some(track.clone());
        }
        if let Some(hdma) = &transition.hdma_effect {
            self.hdma_override = Some(hdma.clone());
        }
        if transition.shake_intensity_px > 0 {
            self.phase_shake_request = Some((transition.shake_intensity_px, 24));
        }

        self.popups.push(DamagePopup {
            value: 0,
            kind: PopupKind::Status(format!("PHASE {}", new_phase_index + 1)),
            x_subpx: boss_x,
            y_subpx: boss_y,
            age_ticks: 0,
            max_ticks: POPUP_MAX_TICKS,
        });
        queued_sfx.push("sfx.portal_open".to_string());
        self.active_turn_party_idx = None;
        self.menu = None;
        self.phase = BattlePhase::PhaseTransition {
            actor_name: boss_name,
            banner: transition.banner.clone(),
            ticks_remaining: PHASE_TRANSITION_TICKS,
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pendulum_schema::{
        CharacterStats, Element, ElementAffinity, EnemyDef, EnemyPhaseTransition,
        EnemyPhaseTrigger, HdmaEffectConfig, HdmaPreset, MultipartRole, StatusEffect,
    };

    use super::*;
    use crate::battle::{BattleMenuFocus, BattleMode, BattleTickOutcome};
    use crate::sim::types::tile_center_subpx;
    use crate::sim::{Direction, InputFrame, WorldSim};
    use crate::vfs::ContentStack;

    fn sandbox_db() -> GameDatabase {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db")
    }

    fn base_enemy(name: &str, hp: u32, exp: u32, gold: u32, tp: u16) -> EnemyDef {
        EnemyDef {
            name: name.to_string(),
            sprite: name.to_lowercase(),
            level: 1,
            stats: CharacterStats {
                hp,
                mp: 0,
                power: 6,
                speed: 6,
                magic: 4,
                defense: 4,
                magic_defense: 4,
            },
            stamina: 0,
            hit: 0,
            evade: 0,
            exp,
            gold,
            tech_points: tp,
            drop_item: None,
            charm_item: None,
            elemental_affinities: BTreeMap::new(),
            status_immunities: Vec::new(),
            ai_script: None,
            multipart_group: None,
            multipart_role: MultipartRole::Standard,
            protected_while_parts_alive: false,
            phase_transitions: Vec::new(),
            can_flee: true,
        }
    }

    fn start_custom_battle(db: &GameDatabase, enemy_ids: &[&str]) -> BattleState {
        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.traveler".to_string(),
            crate::battle::compute_party_vitals(&db.characters["hero.traveler"], None),
        );
        let ids: Vec<String> = enemy_ids.iter().map(|s| (*s).to_string()).collect();
        BattleState::start(
            "phase_test",
            &ids,
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * SUBPIXELS_PER_PIXEL, 100 * SUBPIXELS_PER_PIXEL)],
            crate::sim::Direction::Right,
            db.maps.values().next().expect("map"),
            db,
        )
        .expect("start custom battle")
    }

    #[test]
    fn on_defeat_phase_banks_rewards_spawns_adds_clears_statuses_and_wins_phase_two() {
        let mut db = sandbox_db();
        let mut p1 = base_enemy("Core P1", 10, 20, 30, 2);
        p1.drop_item = Some("item.tonic".to_string());
        p1.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::OnDefeat,
            next_enemy_id: "enemy.p2".to_string(),
            banner: "Core Overloads!".to_string(),
            spawn_enemies: vec!["enemy.part".to_string()],
            music: Some("battle_phase2".to_string()),
            hdma_effect: Some(HdmaEffectConfig {
                preset: HdmaPreset::HeatWave,
                ..HdmaEffectConfig::default()
            }),
            heal_to_full: true,
            clear_statuses: true,
            shake_intensity_px: 5,
        });
        let mut p2 = base_enemy("Core P2", 15, 50, 70, 5);
        p2.elemental_affinities
            .insert(Element::Water, ElementAffinity::Weak);
        p2.multipart_group = Some("grp".to_string());
        p2.multipart_role = MultipartRole::Core;
        p2.protected_while_parts_alive = true;

        let mut part = base_enemy("Prism Part", 8, 10, 15, 1);
        part.multipart_group = Some("grp".to_string());
        part.multipart_role = MultipartRole::Part;

        db.enemies.insert("enemy.p1".to_string(), p1);
        db.enemies.insert("enemy.p2".to_string(), p2);
        db.enemies.insert("enemy.part".to_string(), part);

        let mut battle = start_custom_battle(&db, &["enemy.p1"]);
        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        battle.party[0].power = 80;
        battle.enemies[0].statuses.insert(StatusEffect::Slow, 90);

        // Advance intro -> hero attacks enemy.p1 and defeats Phase 1.
        for _ in 0..200 {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
            if matches!(battle.menu, Some(BattleMenuFocus::Command { .. })) {
                break;
            }
        }
        assert!(
            matches!(battle.menu, Some(BattleMenuFocus::Command { .. })),
            "expected Command menu to open, got phase={:?}, atb={}",
            battle.phase,
            battle.party[0].atb
        );
        battle.tick_battle(
            InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        battle.tick_battle(
            InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        for _ in 0..40 {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
            if matches!(battle.phase, BattlePhase::PhaseTransition { .. }) {
                break;
            }
        }

        assert!(matches!(
            &battle.phase,
            BattlePhase::PhaseTransition { banner, .. } if banner == "Core Overloads!"
        ));
        assert_eq!(battle.enemies.len(), 2);
        assert_eq!(battle.enemies[0].def_id, "enemy.p2");
        assert_eq!(battle.enemies[0].hp, 15);
        assert_eq!(battle.enemies[0].phase_index, 1);
        assert!(battle.enemies[0].statuses.is_empty());
        assert_eq!(battle.enemies[1].def_id, "enemy.part");
        assert_eq!(
            battle.phase_music_override.as_deref(),
            Some("battle_phase2")
        );
        assert_eq!(
            battle.hdma_override.as_ref().map(|h| h.preset),
            Some(HdmaPreset::HeatWave)
        );
        assert_eq!(battle.phase_shake_request, Some((5, 24)));

        // Wait out PhaseTransition pause -> defeat spawned part first -> defeat Core P2 -> Victory!
        for _ in 0..usize::from(PHASE_TRANSITION_TICKS) {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert!(matches!(battle.phase, BattlePhase::Active));

        // Kill Core P2 after manually downing part so we also verify collapse/rewards cleanly.
        battle.enemies[1].hp = 0;
        battle.enemies[0].hp = 0;
        battle.phase = BattlePhase::ActionAnim {
            actor_name: "Rowan".to_string(),
            label: "Finish".to_string(),
            ticks_remaining: 1,
        };
        let _ = battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        let BattlePhase::Victory { ref rewards, .. } = battle.phase else {
            panic!(
                "expected Victory after Phase 2 defeat, got {:?}",
                battle.phase
            );
        };
        // Rewards = Phase 1 (20 exp, 30 gold, 2 tp, tonic) + Phase 2 (50 exp, 70 gold, 5 tp) + Part (10 exp, 15 gold, 1 tp)
        assert_eq!(rewards.exp, 80);
        assert_eq!(rewards.gold, 115);
        assert_eq!(rewards.tech_points, 8);
        assert_eq!(rewards.items, vec!["item.tonic".to_string()]);
    }

    #[test]
    fn hp_threshold_after_turns_and_parts_dead_triggers_behave_accurately() {
        let mut db = sandbox_db();
        let mut p_hp = base_enemy("ShiftHp", 100, 15, 25, 2);
        p_hp.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            next_enemy_id: "enemy.shifted".to_string(),
            banner: "Power Surges!".to_string(),
            spawn_enemies: Vec::new(),
            music: None,
            hdma_effect: None,
            heal_to_full: false,
            clear_statuses: true,
            shake_intensity_px: 2,
        });
        let p_shifted = base_enemy("Shifted", 120, 40, 60, 4);

        let mut p_turns = base_enemy("TurnBoss", 100, 10, 10, 1);
        p_turns.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::AfterTurns { turns: 2 },
            next_enemy_id: "enemy.shifted".to_string(),
            banner: "Second Wind!".to_string(),
            spawn_enemies: Vec::new(),
            music: None,
            hdma_effect: None,
            heal_to_full: true,
            clear_statuses: true,
            shake_intensity_px: 0,
        });

        let mut p_parts = base_enemy("PairedBoss", 100, 10, 10, 1);
        p_parts.multipart_group = Some("twin".to_string());
        p_parts.multipart_role = MultipartRole::Core;
        p_parts.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::MultipartPartsDead,
            next_enemy_id: "enemy.shifted".to_string(),
            banner: "Shield Lost!".to_string(),
            spawn_enemies: Vec::new(),
            music: None,
            hdma_effect: None,
            heal_to_full: true,
            clear_statuses: true,
            shake_intensity_px: 2,
        });
        let mut add_part = base_enemy("Wing", 20, 5, 5, 1);
        add_part.multipart_group = Some("twin".to_string());
        add_part.multipart_role = MultipartRole::Part;

        db.enemies.insert("enemy.p_hp".to_string(), p_hp);
        db.enemies.insert("enemy.shifted".to_string(), p_shifted);
        db.enemies.insert("enemy.p_turns".to_string(), p_turns);
        db.enemies.insert("enemy.p_parts".to_string(), p_parts);
        db.enemies.insert("enemy.wing".to_string(), add_part);

        // 1) HpAtOrBelowPct with heal_to_full: false keeps remaining 45 HP and doesn't bank Phase 1 EXP/gold.
        let mut b_hp = start_custom_battle(&db, &["enemy.p_hp"]);
        let mut sfx = Vec::new();
        b_hp.enemies[0].hp = 45;
        assert!(b_hp.evaluate_boss_phase_transitions(&db, &mut sfx));
        assert_eq!(b_hp.enemies[0].def_id, "enemy.shifted");
        assert_eq!(b_hp.enemies[0].hp, 45);
        assert_eq!(b_hp.enemies[0].max_hp, 120);
        assert_eq!(b_hp.banked_exp, 0);

        // 2) AfterTurns fires once ai_turns_taken >= 2.
        let mut b_turns = start_custom_battle(&db, &["enemy.p_turns"]);
        assert!(!b_turns.evaluate_boss_phase_transitions(&db, &mut sfx));
        b_turns.enemies[0].ai_turns_taken = 2;
        assert!(b_turns.evaluate_boss_phase_transitions(&db, &mut sfx));
        assert_eq!(b_turns.enemies[0].def_id, "enemy.shifted");

        // 3) MultipartPartsDead waits until wing is dead.
        let mut b_parts = start_custom_battle(&db, &["enemy.p_parts", "enemy.wing"]);
        assert!(!b_parts.evaluate_boss_phase_transitions(&db, &mut sfx));
        b_parts.enemies[1].hp = 0;
        assert!(b_parts.evaluate_boss_phase_transitions(&db, &mut sfx));
        assert_eq!(b_parts.enemies[0].def_id, "enemy.shifted");
        let _ = (WorldSim::new, BattleTickOutcome::Ongoing);
    }

    #[test]
    fn sandbox_aether_sovereign_multiphase_hdma_and_part_spawn_flow() {
        let db = sandbox_db();
        let mut sim = WorldSim::new(db.clone()).expect("boot sandbox");

        // Warp onto Gale Ridge next to sovereign_altar (12, 3) with a Lv.8 3-hero party.
        let mut save = sim.to_save_data();
        save.map_id = "gale_ridge".to_string();
        save.player_x_subpx = tile_center_subpx(11, 16);
        save.player_y_subpx = tile_center_subpx(3, 16);
        save.facing = Direction::Right;
        save.party = vec![
            "hero.traveler".to_string(),
            "hero.tinkerer".to_string(),
            "hero.warden".to_string(),
        ];
        save.roster = save.party.clone();
        for id in &save.party {
            let mut v = crate::battle::compute_party_vitals(&db.characters[id], None);
            v.level = 8;
            let scaled = crate::battle::compute_party_vitals(&db.characters[id], Some(&v));
            save.party_vitals.insert(id.clone(), scaled);
        }
        sim.restore_save(&save).expect("restore onto gale_ridge");

        assert_eq!(
            sim.active_hdma().map(|h| h.preset),
            Some(HdmaPreset::VerticalGradient),
            "gale_ridge map should expose VerticalGradient HDMA on field"
        );

        // Activate sovereign_altar and advance challenge dialogue into battle.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("awaken line").dialogue_id,
            "sovereign.awaken"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_battle().expect("aether battle started").enemies[0].def_id,
            "enemy.aether_sovereign_shell"
        );

        let mut saw_phase_transition = false;
        let mut saw_phase_hdma_and_shake = false;
        let mut verified_core_shielded_while_prisms_alive = false;
        let mut victory_rewards = None;

        for _ in 0..2_400 {
            let Some(battle) = sim.active_battle() else {
                break;
            };
            match &battle.phase {
                BattlePhase::PhaseTransition { banner, .. } => {
                    saw_phase_transition = true;
                    assert!(banner.contains("Radiant Core"));
                    assert_eq!(battle.enemies.len(), 3);
                    assert_eq!(battle.enemies[0].def_id, "enemy.aether_sovereign_core");
                    assert_eq!(battle.enemies[0].phase_index, 1);
                    assert_eq!(battle.enemies[1].def_id, "enemy.aether_prism");
                    assert_eq!(battle.enemies[2].def_id, "enemy.aether_prism");
                    if sim.active_hdma().map(|h| h.preset) == Some(HdmaPreset::HeatWave)
                        && sim.screen_effect().shake_ticks_remaining > 0
                    {
                        saw_phase_hdma_and_shake = true;
                    }
                    if battle.is_core_protected(0) {
                        verified_core_shielded_while_prisms_alive = true;
                    }
                    sim.tick(InputFrame::default());
                }
                BattlePhase::Victory { rewards, .. } => {
                    victory_rewards = Some(rewards.clone());
                    sim.tick(InputFrame {
                        confirm_pressed: true,
                        ..InputFrame::default()
                    });
                    break;
                }
                BattlePhase::Active => match &battle.menu {
                    Some(BattleMenuFocus::Command { .. }) => {
                        sim.tick(InputFrame {
                            confirm_pressed: true,
                            ..InputFrame::default()
                        });
                    }
                    Some(BattleMenuFocus::TargetEnemy { selected_enemy, .. }) => {
                        let any_prism_alive = battle
                            .enemies
                            .iter()
                            .any(|e| e.def_id == "enemy.aether_prism" && e.is_alive());
                        let selected_is_prism = battle
                            .enemies
                            .get(*selected_enemy)
                            .is_some_and(|e| e.def_id == "enemy.aether_prism" && e.is_alive());
                        if !any_prism_alive || selected_is_prism {
                            sim.tick(InputFrame {
                                confirm_pressed: true,
                                ..InputFrame::default()
                            });
                        } else {
                            sim.tick(InputFrame {
                                move_y: 1,
                                ..InputFrame::default()
                            });
                        }
                    }
                    _ => sim.tick(InputFrame::default()),
                },
                BattlePhase::Defeat => {
                    panic!("party unexpectedly defeated during sovereign fight")
                }
                _ => sim.tick(InputFrame::default()),
            }
        }

        assert!(saw_phase_transition, "expected mid-battle PhaseTransition");
        assert!(
            saw_phase_hdma_and_shake,
            "expected HeatWave HDMA override and screen shake on phase transition"
        );
        assert!(
            verified_core_shielded_while_prisms_alive,
            "expected Phase 2 Core to be protected while Prisms are alive"
        );
        let rewards = victory_rewards.expect("expected Victory rewards");
        assert_eq!(rewards.exp, 210);
        assert_eq!(rewards.gold, 430);
        assert_eq!(rewards.tech_points, 16);
        assert!(rewards.items.contains(&"item.revive_tonic".to_string()));
        assert!(rewards.items.contains(&"item.panacea".to_string()));

        assert!(sim.active_battle().is_none());
        assert_eq!(
            sim.active_hdma().map(|h| h.preset),
            Some(HdmaPreset::VerticalGradient),
            "battle HDMA override should clear when returning to gale_ridge"
        );
        assert!(sim.flag("sovereign_defeated"));
        assert_eq!(
            sim.active_dialogue().expect("victory dialogue").dialogue_id,
            "sovereign.victory"
        );
    }

    #[test]
    fn hp_threshold_does_not_overflow_for_large_u32_hp() {
        let mut db = sandbox_db();
        let mut giant = base_enemy("GiantBoss", 100_000_000, 10, 10, 1);
        giant.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            next_enemy_id: "enemy.shifted".to_string(),
            banner: "Overdrive!".to_string(),
            spawn_enemies: Vec::new(),
            music: None,
            hdma_effect: None,
            heal_to_full: false,
            clear_statuses: true,
            shake_intensity_px: 0,
        });
        let shifted = base_enemy("GiantShifted", 100_000_000, 10, 10, 1);
        db.enemies.insert("enemy.giant".to_string(), giant);
        db.enemies.insert("enemy.shifted".to_string(), shifted);

        let mut battle = start_custom_battle(&db, &["enemy.giant"]);
        let mut sfx = Vec::new();
        assert!(
            !battle.evaluate_boss_phase_transitions(&db, &mut sfx),
            "full 100,000,000 HP must not trigger a 50% threshold"
        );
        battle.enemies[0].hp = 60_000_000;
        assert!(
            !battle.evaluate_boss_phase_transitions(&db, &mut sfx),
            "60,000,000 / 100,000,000 HP (60%) must not trigger a 50% threshold"
        );
        battle.enemies[0].hp = 50_000_000;
        assert!(
            battle.evaluate_boss_phase_transitions(&db, &mut sfx),
            "exact 50,000,000 / 100,000,000 HP (50%) must trigger transition"
        );
        assert_eq!(battle.enemies[0].def_id, "enemy.shifted");
    }

    #[test]
    fn phase_transition_replacing_core_while_spawning_new_core_keeps_surviving_parts_alive() {
        let mut db = sandbox_db();
        let mut core_a = base_enemy("CoreA", 100, 10, 10, 1);
        core_a.multipart_group = Some("grp".to_string());
        core_a.multipart_role = MultipartRole::Core;
        core_a.phase_transitions.push(EnemyPhaseTransition {
            trigger: EnemyPhaseTrigger::HpAtOrBelowPct { pct: 50 },
            next_enemy_id: "enemy.shell_std".to_string(),
            banner: "Core Split!".to_string(),
            spawn_enemies: vec!["enemy.core_b".to_string()],
            music: None,
            hdma_effect: None,
            heal_to_full: false,
            clear_statuses: true,
            shake_intensity_px: 0,
        });
        let shell_std = base_enemy("ShellStd", 100, 10, 10, 1);
        let mut core_b = base_enemy("CoreB", 100, 10, 10, 1);
        core_b.multipart_group = Some("grp".to_string());
        core_b.multipart_role = MultipartRole::Core;
        let mut part = base_enemy("Part", 100, 10, 10, 1);
        part.multipart_group = Some("grp".to_string());
        part.multipart_role = MultipartRole::Part;

        db.enemies.insert("enemy.core_a".to_string(), core_a);
        db.enemies.insert("enemy.shell_std".to_string(), shell_std);
        db.enemies.insert("enemy.core_b".to_string(), core_b);
        db.enemies.insert("enemy.part".to_string(), part);

        let mut battle = start_custom_battle(&db, &["enemy.core_a", "enemy.part"]);
        battle.enemies[0].hp = 40;
        let mut sfx = Vec::new();
        assert!(battle.evaluate_boss_phase_transitions(&db, &mut sfx));
        assert_eq!(battle.enemies[0].def_id, "enemy.shell_std");
        assert!(
            battle.enemies[1].is_alive(),
            "surviving Part must stay alive when the phase transition spawns a replacement Core in the same group"
        );
        assert!(
            battle
                .enemies
                .iter()
                .any(|e| e.def_id == "enemy.core_b" && e.is_alive())
        );
    }
}
