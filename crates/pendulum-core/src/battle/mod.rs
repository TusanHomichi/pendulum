mod actions;
mod ai;
mod phases;
mod stats;
pub mod status;
pub mod types;

use std::collections::BTreeMap;

use pendulum_schema::{HdmaEffectConfig, MapDef, MultipartRole};

use crate::mod_runtime::PendulumModRuntime;
use crate::sim::{Direction, EquipmentLoadout, InputFrame, PartyVitals, SUBPIXELS_PER_PIXEL};
use crate::vfs::GameDatabase;

pub use actions::{
    learned_single_techs, physical_attack_raw_damage, tech_participant_mp_cost,
    unlocked_combo_techs,
};
pub use stats::effective_character_stats;
pub(crate) use stats::{
    collect_equipment_passives, compute_party_vitals, dispatch_battle_damage_hook,
    dispatch_battle_turn_hook, effective_combat_precision, exp_for_next_level_for_rules,
    exp_for_next_level_observational, exp_for_next_level_with_runtime, max_level_for,
    resolve_enemy_ai_policy_override, resolve_enemy_attack_damage_with_runtime,
    resolve_physical_attack_damage_with_runtime, tech_heal_amount_with_rules,
};
use stats::{first_alive, first_matching, step_alive, step_matching, step_wrap};
pub use status::{ElementalOutcome, resolve_elemental_damage, status_short_label};
pub use types::{
    ACTION_ANIM_TICKS, ATB_MAX, BATTLE_INTRO_TICKS, BattleCombatant, BattleError, BattleMenuFocus,
    BattleMode, BattlePhase, BattleRewards, BattleTickOutcome, CombatantSide, DamagePopup,
    PHASE_TRANSITION_TICKS, POPUP_MAX_TICKS, PendingPartyAction, PopupKind,
};

const PARTY_SPREAD_PX: i32 = 22;
const ENEMY_SPREAD_PX: i32 = 28;
const ENEMY_ENGAGE_DIST_PX: i32 = 48;

/// Full deterministic state of one seamless on-map ATB battle.
#[derive(Debug, Clone)]
pub struct BattleState {
    pub encounter_id: String,
    pub mode: BattleMode,
    pub phase: BattlePhase,
    pub party: Vec<BattleCombatant>,
    pub enemies: Vec<BattleCombatant>,
    pub active_turn_party_idx: Option<usize>,
    pub menu: Option<BattleMenuFocus>,
    pub popups: Vec<DamagePopup>,
    pub(super) turn_counter: u32,
    pub(super) active_lunge: Option<(CombatantSide, usize, i32, i32)>,
    pub phase_music_override: Option<String>,
    pub hdma_override: Option<HdmaEffectConfig>,
    pub phase_shake_request: Option<(u8, u16)>,
    pub(super) banked_exp: u32,
    pub(super) banked_gold: u32,
    pub(super) banked_tp: u16,
    pub(super) banked_drops: Vec<String>,
    pub(super) pending_flee: bool,
    pub(super) battle_min_x: i32,
    pub(super) battle_max_x: i32,
    pub(super) battle_min_y: i32,
    pub(super) battle_max_y: i32,
    pub(super) battle_perp_x: i32,
    pub(super) battle_perp_y: i32,
}

impl BattleState {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        encounter_id: impl Into<String>,
        enemy_ids: &[String],
        mode: BattleMode,
        party_ids: &[String],
        party_vitals: &BTreeMap<String, PartyVitals>,
        equipment: &BTreeMap<String, EquipmentLoadout>,
        party_start_positions: &[(i32, i32)],
        facing: Direction,
        map: &MapDef,
        db: &GameDatabase,
    ) -> Result<Self, BattleError> {
        let encounter_id = encounter_id.into();
        if party_ids.is_empty() {
            return Err(BattleError::EmptyParty);
        }
        if enemy_ids.is_empty() {
            return Err(BattleError::EmptyEncounter(encounter_id));
        }

        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let map_w_subpx = i32::from(map.width) * tile_subpx;
        let map_h_subpx = i32::from(map.height) * tile_subpx;
        let min_x = tile_subpx;
        let min_y = tile_subpx;
        let max_x = (map_w_subpx - tile_subpx).max(min_x);
        let max_y = (map_h_subpx - tile_subpx).max(min_y);
        let clamp_pos = |x: i32, y: i32| (x.clamp(min_x, max_x), y.clamp(min_y, max_y));

        let (anchor_x, anchor_y) = party_start_positions
            .first()
            .copied()
            .unwrap_or((map_w_subpx / 2, map_h_subpx / 2));

        let (mut dir_x, mut dir_y) = facing.unit_delta();
        let engage_subpx = ENEMY_ENGAGE_DIST_PX * SUBPIXELS_PER_PIXEL;
        let probe_x = anchor_x + dir_x * engage_subpx;
        let probe_y = anchor_y + dir_y * engage_subpx;
        if probe_x < min_x || probe_x > max_x || probe_y < min_y || probe_y > max_y {
            dir_x = -dir_x;
            dir_y = -dir_y;
        }
        let perp_x = -dir_y;
        let perp_y = dir_x;

        let mut party = Vec::with_capacity(party_ids.len());
        let p_count = party_ids.len() as i32;
        for (idx, char_id) in party_ids.iter().enumerate() {
            let Some(def) = db.characters.get(char_id) else {
                return Err(BattleError::MissingCharacter(char_id.clone()));
            };
            let vitals = compute_party_vitals(def, party_vitals.get(char_id));
            let stats =
                effective_character_stats(def, vitals.level, equipment.get(char_id), &db.items);
            let (hit, evade, crit_rate) =
                effective_combat_precision(def, vitals.level, equipment.get(char_id), &db.items);
            let offset =
                (idx as i32 * 2 - (p_count - 1)) * (PARTY_SPREAD_PX * SUBPIXELS_PER_PIXEL) / 2;
            let (hx, hy) = clamp_pos(anchor_x + perp_x * offset, anchor_y + perp_y * offset);
            let (sx, sy) = party_start_positions
                .get(idx)
                .copied()
                .unwrap_or((anchor_x, anchor_y));
            let tint = match idx {
                0 => [242, 97, 76, 255],
                1 => [82, 214, 148, 255],
                _ => [107, 173, 245, 255],
            };
            let hp = if vitals.hp == 0 {
                1
            } else {
                vitals.hp.min(stats.hp)
            };
            let mut techs = def.starting_techs.clone();
            for learned in learned_single_techs(def, vitals.tech_points, &db.techs) {
                if !techs.contains(&learned) {
                    techs.push(learned);
                }
            }
            let (equip_affinities, equip_immunities, equip_statuses) =
                collect_equipment_passives(equipment.get(char_id), &db.items);
            party.push(BattleCombatant {
                id: format!("party_{idx}"),
                def_id: char_id.clone(),
                name: def.name.clone(),
                sprite: def.sprite.clone(),
                side: CombatantSide::Party,
                level: vitals.level,
                exp: vitals.exp,
                tech_points: vitals.tech_points,
                hp,
                max_hp: stats.hp,
                mp: vitals.mp.min(stats.mp),
                max_mp: stats.mp,
                power: stats.power,
                speed: stats.speed,
                magic: stats.magic,
                defense: stats.defense,
                magic_defense: stats.magic_defense,
                stamina: 0,
                hit,
                evade,
                crit_rate,
                atb: (stats.speed * 15).min(400),
                x_subpx: sx,
                y_subpx: sy,
                prev_x_subpx: sx,
                prev_y_subpx: sy,
                home_x_subpx: hx,
                home_y_subpx: hy,
                start_x_subpx: sx,
                start_y_subpx: sy,
                tint,
                techs,
                exp_reward: 0,
                gold_reward: 0,
                tp_reward: 0,
                drop_item: None,
                charm_item: None,
                statuses: equip_statuses,
                poison_tick_accum: 0,
                elemental_affinities: equip_affinities,
                status_immunities: equip_immunities,
                ai_script: None,
                multipart_group: None,
                multipart_role: MultipartRole::Standard,
                protected_while_parts_alive: false,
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

        let enemy_center_x = (anchor_x + dir_x * engage_subpx).clamp(min_x, max_x);
        let enemy_center_y = (anchor_y + dir_y * engage_subpx).clamp(min_y, max_y);
        let e_count = enemy_ids.len() as i32;
        let mut enemies = Vec::with_capacity(enemy_ids.len());
        for (idx, enemy_id) in enemy_ids.iter().enumerate() {
            let Some(def) = db.enemies.get(enemy_id) else {
                return Err(BattleError::MissingEnemy(enemy_id.clone()));
            };
            if let Some(drop_id) = &def.drop_item
                && !db.items.contains_key(drop_id)
            {
                return Err(BattleError::MissingDropItem {
                    enemy: enemy_id.clone(),
                    item: drop_id.clone(),
                });
            }
            let stats = def.stats;
            let offset =
                (idx as i32 * 2 - (e_count - 1)) * (ENEMY_SPREAD_PX * SUBPIXELS_PER_PIXEL) / 2;
            let (hx, hy) = clamp_pos(
                enemy_center_x + perp_x * offset,
                enemy_center_y + perp_y * offset,
            );
            let total_of_id = enemy_ids.iter().filter(|id| *id == enemy_id).count();
            let display_name = if total_of_id > 1 {
                let occ = enemy_ids[..idx].iter().filter(|id| *id == enemy_id).count();
                let suffix = (b'A' + (occ as u8 % 26)) as char;
                format!("{} {suffix}", def.name)
            } else {
                def.name.clone()
            };
            enemies.push(BattleCombatant {
                id: format!("enemy_{idx}"),
                def_id: enemy_id.clone(),
                name: display_name,
                sprite: def.sprite.clone(),
                side: CombatantSide::Enemy,
                level: def.level.max(1),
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
                stamina: def.stamina,
                hit: def.hit,
                evade: def.evade,
                crit_rate: 0,
                atb: (stats.speed * 15).min(400),
                x_subpx: hx,
                y_subpx: hy,
                prev_x_subpx: hx,
                prev_y_subpx: hy,
                home_x_subpx: hx,
                home_y_subpx: hy,
                start_x_subpx: hx,
                start_y_subpx: hy,
                tint: [225, 100, 95, 255],
                techs: Vec::new(),
                exp_reward: def.exp,
                gold_reward: def.gold,
                tp_reward: def.tech_points,
                drop_item: def.drop_item.clone(),
                charm_item: def.charm_item.clone(),
                statuses: BTreeMap::new(),
                poison_tick_accum: 0,
                elemental_affinities: def.elemental_affinities.clone(),
                status_immunities: def.status_immunities.clone(),
                ai_script: def.ai_script.clone(),
                multipart_group: def.multipart_group.clone(),
                multipart_role: def.multipart_role,
                protected_while_parts_alive: def.protected_while_parts_alive,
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

        Ok(Self {
            encounter_id,
            mode,
            phase: BattlePhase::Intro {
                ticks_remaining: BATTLE_INTRO_TICKS,
            },
            party,
            enemies,
            active_turn_party_idx: None,
            menu: None,
            popups: Vec::new(),
            turn_counter: 0,
            active_lunge: None,
            phase_music_override: None,
            hdma_override: None,
            phase_shake_request: None,
            banked_exp: 0,
            banked_gold: 0,
            banked_tp: 0,
            banked_drops: Vec::new(),
            pending_flee: false,
            battle_min_x: min_x,
            battle_max_x: max_x,
            battle_min_y: min_y,
            battle_max_y: max_y,
            battle_perp_x: perp_x,
            battle_perp_y: perp_y,
        })
    }

    pub fn active_actor(&self) -> Option<&BattleCombatant> {
        self.active_turn_party_idx
            .and_then(|idx| self.party.get(idx))
    }

    /// Returns whether the party can flee this encounter (`false` if any living enemy is a boss/un-fleeable).
    pub fn can_flee(&self, db: &GameDatabase) -> bool {
        self.enemies.iter().filter(|e| e.is_alive()).all(|e| {
            e.multipart_group.is_none()
                && db
                    .enemies
                    .get(&e.def_id)
                    .is_none_or(|def| def.can_flee && def.phase_transitions.is_empty())
        })
    }

    /// Returns the count of living, ready, non-confused party members awaiting commands.
    pub fn ready_party_count(&self) -> usize {
        self.party
            .iter()
            .filter(|m| m.is_ready() && !m.is_confused())
            .count()
    }

    fn next_ready_party_member(&self, current: usize, delta: i8) -> Option<usize> {
        step_matching(&self.party, current, delta, |m| {
            m.is_ready() && !m.is_confused()
        })
        .filter(|&next| next != current)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tick_battle(
        &mut self,
        input: InputFrame,
        prev_move_x: i8,
        prev_move_y: i8,
        db: &GameDatabase,
        inventory: &mut BTreeMap<String, u16>,
        queued_sfx: &mut Vec<String>,
    ) -> BattleTickOutcome {
        self.tick_battle_with_runtime(
            input,
            prev_move_x,
            prev_move_y,
            db,
            inventory,
            queued_sfx,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tick_battle_with_runtime(
        &mut self,
        input: InputFrame,
        prev_move_x: i8,
        prev_move_y: i8,
        db: &GameDatabase,
        inventory: &mut BTreeMap<String, u16>,
        queued_sfx: &mut Vec<String>,
        mod_runtime: Option<&mut PendulumModRuntime>,
    ) -> BattleTickOutcome {
        self.snapshot_prev_positions();
        self.age_popups();

        match self.phase.clone() {
            BattlePhase::Intro { ticks_remaining } => {
                let next = ticks_remaining.saturating_sub(1);
                let progress = f32::from(BATTLE_INTRO_TICKS.saturating_sub(next))
                    / f32::from(BATTLE_INTRO_TICKS);
                for member in &mut self.party {
                    let dx = member.home_x_subpx - member.start_x_subpx;
                    let dy = member.home_y_subpx - member.start_y_subpx;
                    member.x_subpx = member.start_x_subpx + (dx as f32 * progress).round() as i32;
                    member.y_subpx = member.start_y_subpx + (dy as f32 * progress).round() as i32;
                }
                if next == 0 {
                    for member in &mut self.party {
                        member.x_subpx = member.home_x_subpx;
                        member.y_subpx = member.home_y_subpx;
                    }
                    self.phase = BattlePhase::Active;
                } else {
                    self.phase = BattlePhase::Intro {
                        ticks_remaining: next,
                    };
                }
                BattleTickOutcome::Ongoing
            }
            BattlePhase::ActionAnim {
                actor_name,
                label,
                ticks_remaining,
            } => {
                let next = ticks_remaining.saturating_sub(1);
                self.update_lunge_position(next);
                if next == 0 {
                    self.reset_all_positions_home();
                    self.active_lunge = None;
                    if self.pending_flee {
                        self.pending_flee = false;
                        return BattleTickOutcome::FinishedFled;
                    }
                    if self.evaluate_boss_phase_transitions(db, queued_sfx) {
                        return BattleTickOutcome::Ongoing;
                    }
                    if self.enemies.iter().all(|e| !e.is_alive()) {
                        let rewards = self.compute_rewards_with_runtime(db, mod_runtime);
                        queued_sfx.push("sfx.victory".to_string());
                        self.active_turn_party_idx = None;
                        self.menu = None;
                        self.phase = BattlePhase::Victory {
                            rewards,
                            ticks_elapsed: 0,
                        };
                    } else if self.party.iter().all(|p| !p.is_alive()) {
                        self.active_turn_party_idx = None;
                        self.menu = None;
                        self.phase = BattlePhase::Defeat;
                    } else {
                        if let Some(p_idx) = self.active_turn_party_idx
                            && !self.party.get(p_idx).is_some_and(BattleCombatant::is_alive)
                        {
                            self.active_turn_party_idx = None;
                            self.menu = None;
                        }
                        self.phase = BattlePhase::Active;
                    }
                } else {
                    self.phase = BattlePhase::ActionAnim {
                        actor_name,
                        label,
                        ticks_remaining: next,
                    };
                }
                BattleTickOutcome::Ongoing
            }
            BattlePhase::Victory {
                rewards,
                ticks_elapsed,
            } => {
                if input.confirm_pressed {
                    BattleTickOutcome::FinishedVictory(rewards)
                } else {
                    self.phase = BattlePhase::Victory {
                        rewards,
                        ticks_elapsed: ticks_elapsed.saturating_add(1),
                    };
                    BattleTickOutcome::Ongoing
                }
            }
            BattlePhase::PhaseTransition {
                actor_name,
                banner,
                ticks_remaining,
            } => {
                let next = ticks_remaining.saturating_sub(1);
                if next == 0 {
                    self.phase = BattlePhase::Active;
                } else {
                    self.phase = BattlePhase::PhaseTransition {
                        actor_name,
                        banner,
                        ticks_remaining: next,
                    };
                }
                BattleTickOutcome::Ongoing
            }
            BattlePhase::Defeat => {
                if input.confirm_pressed {
                    BattleTickOutcome::FinishedDefeat
                } else {
                    BattleTickOutcome::Ongoing
                }
            }
            BattlePhase::Active => {
                self.tick_active_phase(
                    input,
                    prev_move_x,
                    prev_move_y,
                    db,
                    inventory,
                    queued_sfx,
                    mod_runtime,
                );
                BattleTickOutcome::Ongoing
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_active_phase(
        &mut self,
        input: InputFrame,
        prev_move_x: i8,
        prev_move_y: i8,
        db: &GameDatabase,
        inventory: &mut BTreeMap<String, u16>,
        queued_sfx: &mut Vec<String>,
        mut mod_runtime: Option<&mut PendulumModRuntime>,
    ) {
        if !self.is_wait_paused() {
            for member in &mut self.party {
                status::tick_combatant_statuses(member, &mut self.popups);
                let inc = status::atb_increment_for_rules(member, &db.rules);
                if inc > 0 {
                    member.atb = member.atb.saturating_add(inc).min(ATB_MAX);
                }
            }
            for enemy in &mut self.enemies {
                status::tick_combatant_statuses(enemy, &mut self.popups);
                let inc = status::atb_increment_for_rules(enemy, &db.rules);
                if inc > 0 {
                    enemy.atb = enemy.atb.saturating_add(inc).min(ATB_MAX);
                }
            }
        }

        if self.evaluate_boss_phase_transitions(db, queued_sfx) {
            return;
        }
        self.collapse_orphaned_multipart_parts();
        if self.enemies.iter().all(|e| !e.is_alive()) {
            let rewards = self.compute_rewards_with_runtime(db, mod_runtime);
            queued_sfx.push("sfx.victory".to_string());
            self.active_turn_party_idx = None;
            self.menu = None;
            self.phase = BattlePhase::Victory {
                rewards,
                ticks_elapsed: 0,
            };
            return;
        }
        if self.party.iter().all(|p| !p.is_alive()) {
            self.active_turn_party_idx = None;
            self.menu = None;
            self.phase = BattlePhase::Defeat;
            return;
        }

        if let Some(idx) = self.active_turn_party_idx
            && !self
                .party
                .get(idx)
                .is_some_and(|m| m.is_ready() && !m.is_confused())
        {
            self.active_turn_party_idx = None;
            self.menu = None;
        }

        if self.active_turn_party_idx.is_none()
            && let Some(idx) = self.party.iter().position(BattleCombatant::is_ready)
        {
            let actor_id = self.party[idx].def_id.clone();
            if dispatch_battle_turn_hook(self.turn_counter, &actor_id, mod_runtime.as_deref_mut()) {
                self.party[idx].atb = 0;
                self.turn_counter = self.turn_counter.saturating_add(1);
                return;
            }
            if self.party[idx].is_confused() {
                self.execute_confused_party_turn(idx, db, queued_sfx, mod_runtime);
                return;
            }
            self.active_turn_party_idx = Some(idx);
            self.menu = Some(BattleMenuFocus::Command { selected: 0 });
            queued_sfx.push("sfx.atb_ready".to_string());
        }

        let nav_x = if input.move_x != prev_move_x {
            input.move_x
        } else {
            0
        };
        let nav_y = if input.move_y != prev_move_y {
            input.move_y
        } else {
            0
        };

        if let Some(party_idx) = self.active_turn_party_idx {
            self.handle_menu_input(
                party_idx,
                input,
                (nav_x, nav_y),
                db,
                inventory,
                queued_sfx,
                mod_runtime.as_deref_mut(),
            );
        }

        if matches!(self.phase, BattlePhase::Active)
            && !self.is_wait_paused()
            && let Some(enemy_idx) = self.enemies.iter().position(BattleCombatant::is_ready)
        {
            self.execute_enemy_turn_with_runtime(enemy_idx, db, queued_sfx, mod_runtime);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_menu_input(
        &mut self,
        party_idx: usize,
        input: InputFrame,
        (nav_x, nav_y): (i8, i8),
        db: &GameDatabase,
        inventory: &mut BTreeMap<String, u16>,
        queued_sfx: &mut Vec<String>,
        mod_runtime: Option<&mut PendulumModRuntime>,
    ) {
        let Some(menu) = self.menu.clone() else {
            return;
        };

        match menu {
            BattleMenuFocus::Command { mut selected } => {
                if nav_x != 0 || input.cancel_pressed {
                    let step = if nav_x < 0 { -1 } else { 1 };
                    if let Some(next_idx) = self.next_ready_party_member(party_idx, step) {
                        self.active_turn_party_idx = Some(next_idx);
                        self.menu = Some(BattleMenuFocus::Command { selected: 0 });
                        queued_sfx.push("sfx.cursor".to_string());
                    }
                    return;
                }
                if nav_y != 0 {
                    selected = step_wrap(selected, 4, nav_y);
                    self.menu = Some(BattleMenuFocus::Command { selected });
                    return;
                }
                if input.confirm_pressed {
                    match selected {
                        0 => {
                            if let Some(target) = first_alive(&self.enemies) {
                                self.menu = Some(BattleMenuFocus::TargetEnemy {
                                    action: PendingPartyAction::Attack,
                                    selected_enemy: target,
                                });
                                queued_sfx.push("sfx.cursor".to_string());
                            }
                        }
                        1 => {
                            if self.party[party_idx].is_locked()
                                || self.selectable_techs(party_idx, db).is_empty()
                            {
                                queued_sfx.push("sfx.buzzer".to_string());
                            } else {
                                self.menu = Some(BattleMenuFocus::TechSelect { selected: 0 });
                                queued_sfx.push("sfx.cursor".to_string());
                            }
                        }
                        2 => {
                            if Self::available_consumables(inventory, db).is_empty() {
                                queued_sfx.push("sfx.buzzer".to_string());
                            } else {
                                self.menu = Some(BattleMenuFocus::ItemSelect { selected: 0 });
                                queued_sfx.push("sfx.cursor".to_string());
                            }
                        }
                        _ => {
                            if self.can_flee(db) {
                                let actor_name = self.party[party_idx].name.clone();
                                self.party[party_idx].atb = 0;
                                self.pending_flee = true;
                                self.active_turn_party_idx = None;
                                self.menu = None;
                                queued_sfx.push("sfx.cursor".to_string());
                                self.phase = BattlePhase::ActionAnim {
                                    actor_name,
                                    label: "Escaped!".to_string(),
                                    ticks_remaining: ACTION_ANIM_TICKS,
                                };
                            } else {
                                let actor = &self.party[party_idx];
                                self.popups.push(DamagePopup {
                                    value: 0,
                                    kind: PopupKind::Status("NO ESCAPE".to_string()),
                                    x_subpx: actor.x_subpx,
                                    y_subpx: actor.y_subpx,
                                    age_ticks: 0,
                                    max_ticks: POPUP_MAX_TICKS,
                                });
                                queued_sfx.push("sfx.buzzer".to_string());
                            }
                        }
                    }
                }
            }
            BattleMenuFocus::TechSelect { mut selected } => {
                if input.cancel_pressed {
                    self.menu = Some(BattleMenuFocus::Command { selected: 1 });
                    return;
                }
                if self.party[party_idx].is_locked() {
                    queued_sfx.push("sfx.buzzer".to_string());
                    self.menu = Some(BattleMenuFocus::Command { selected: 1 });
                    return;
                }
                let selectable = self.selectable_techs(party_idx, db);
                let count = selectable.len();
                if count == 0 {
                    self.menu = Some(BattleMenuFocus::Command { selected: 1 });
                    return;
                }
                selected = selected.min(count - 1);
                if nav_y != 0 {
                    selected = step_wrap(selected, count, nav_y);
                    self.menu = Some(BattleMenuFocus::TechSelect { selected });
                    return;
                }
                if input.confirm_pressed {
                    let tech_id = selectable[selected].clone();
                    if let Some(tech) = db.techs.get(&tech_id)
                        && self.can_cast_tech(party_idx, &tech_id, db)
                    {
                        if tech.is_ally_targeted() {
                            let target = if tech.revive {
                                first_matching(&self.party, |c| !c.is_alive())
                            } else {
                                first_alive(&self.party)
                            };
                            if let Some(target) = target {
                                self.menu = Some(BattleMenuFocus::TargetAlly {
                                    action: PendingPartyAction::Tech(tech_id),
                                    selected_ally: target,
                                });
                                queued_sfx.push("sfx.cursor".to_string());
                            } else {
                                queued_sfx.push("sfx.buzzer".to_string());
                            }
                        } else if let Some(target) = first_alive(&self.enemies) {
                            self.menu = Some(BattleMenuFocus::TargetEnemy {
                                action: PendingPartyAction::Tech(tech_id),
                                selected_enemy: target,
                            });
                            queued_sfx.push("sfx.cursor".to_string());
                        } else {
                            queued_sfx.push("sfx.buzzer".to_string());
                        }
                    } else {
                        queued_sfx.push("sfx.buzzer".to_string());
                    }
                }
            }
            BattleMenuFocus::ItemSelect { mut selected } => {
                if input.cancel_pressed {
                    self.menu = Some(BattleMenuFocus::Command { selected: 2 });
                    return;
                }
                let items = Self::available_consumables(inventory, db);
                if items.is_empty() {
                    self.menu = Some(BattleMenuFocus::Command { selected: 2 });
                    return;
                }
                selected = selected.min(items.len() - 1);
                if nav_y != 0 {
                    selected = step_wrap(selected, items.len(), nav_y);
                    self.menu = Some(BattleMenuFocus::ItemSelect { selected });
                    return;
                }
                if input.confirm_pressed {
                    let (item_id, item_def, _) = &items[selected];
                    let target = if item_def.revive {
                        first_matching(&self.party, |c| !c.is_alive())
                    } else {
                        first_alive(&self.party)
                    };
                    if let Some(target) = target {
                        self.menu = Some(BattleMenuFocus::TargetAlly {
                            action: PendingPartyAction::Item(item_id.clone()),
                            selected_ally: target,
                        });
                        queued_sfx.push("sfx.cursor".to_string());
                    } else {
                        queued_sfx.push("sfx.buzzer".to_string());
                    }
                }
            }
            BattleMenuFocus::TargetEnemy {
                action,
                selected_enemy,
            } => {
                if input.cancel_pressed {
                    self.menu = Some(match action {
                        PendingPartyAction::Attack => BattleMenuFocus::Command { selected: 0 },
                        PendingPartyAction::Tech(_) => BattleMenuFocus::TechSelect { selected: 0 },
                        PendingPartyAction::Item(_) => BattleMenuFocus::ItemSelect { selected: 0 },
                    });
                    return;
                }
                let delta = if nav_y != 0 { nav_y } else { nav_x };
                if delta != 0 {
                    if let Some(next_enemy) = step_alive(&self.enemies, selected_enemy, delta) {
                        self.menu = Some(BattleMenuFocus::TargetEnemy {
                            action,
                            selected_enemy: next_enemy,
                        });
                    }
                    return;
                }
                if input.confirm_pressed {
                    let target = if self
                        .enemies
                        .get(selected_enemy)
                        .is_some_and(BattleCombatant::is_alive)
                    {
                        Some(selected_enemy)
                    } else {
                        first_alive(&self.enemies)
                    };
                    if let Some(target_idx) = target {
                        self.execute_party_enemy_action_with_runtime(
                            party_idx,
                            action,
                            target_idx,
                            db,
                            queued_sfx,
                            mod_runtime,
                        );
                    }
                }
            }
            BattleMenuFocus::TargetAlly {
                action,
                selected_ally,
            } => {
                if input.cancel_pressed {
                    self.menu = Some(match action {
                        PendingPartyAction::Attack => BattleMenuFocus::Command { selected: 0 },
                        PendingPartyAction::Tech(_) => BattleMenuFocus::TechSelect { selected: 0 },
                        PendingPartyAction::Item(_) => BattleMenuFocus::ItemSelect { selected: 0 },
                    });
                    return;
                }
                let target_downed = match &action {
                    PendingPartyAction::Item(id) => db.items.get(id).is_some_and(|i| i.revive),
                    PendingPartyAction::Tech(id) => db.techs.get(id).is_some_and(|t| t.revive),
                    PendingPartyAction::Attack => false,
                };
                let is_eligible = |c: &BattleCombatant| {
                    if target_downed {
                        !c.is_alive()
                    } else {
                        c.is_alive()
                    }
                };
                let delta = if nav_y != 0 { nav_y } else { nav_x };
                if delta != 0 {
                    if let Some(next_ally) =
                        step_matching(&self.party, selected_ally, delta, is_eligible)
                    {
                        self.menu = Some(BattleMenuFocus::TargetAlly {
                            action,
                            selected_ally: next_ally,
                        });
                    }
                    return;
                }
                if input.confirm_pressed {
                    let target = if self.party.get(selected_ally).is_some_and(is_eligible) {
                        Some(selected_ally)
                    } else {
                        first_matching(&self.party, is_eligible)
                    };
                    let Some(target_idx) = target else {
                        queued_sfx.push("sfx.buzzer".to_string());
                        self.menu = Some(match action {
                            PendingPartyAction::Attack => BattleMenuFocus::Command { selected: 0 },
                            PendingPartyAction::Tech(_) => {
                                BattleMenuFocus::TechSelect { selected: 0 }
                            }
                            PendingPartyAction::Item(_) => {
                                BattleMenuFocus::ItemSelect { selected: 0 }
                            }
                        });
                        return;
                    };
                    match action {
                        PendingPartyAction::Item(item_id) => {
                            self.execute_party_item_action(
                                party_idx, &item_id, target_idx, db, inventory, queued_sfx,
                            );
                        }
                        PendingPartyAction::Tech(tech_id) => {
                            self.execute_party_heal_tech_action(
                                party_idx, &tech_id, target_idx, db, queued_sfx,
                            );
                        }
                        PendingPartyAction::Attack => {}
                    }
                }
            }
        }
    }

    pub fn is_wait_paused(&self) -> bool {
        self.mode == BattleMode::Wait
            && matches!(
                self.menu,
                Some(
                    BattleMenuFocus::TechSelect { .. }
                        | BattleMenuFocus::ItemSelect { .. }
                        | BattleMenuFocus::TargetEnemy { .. }
                        | BattleMenuFocus::TargetAlly { .. }
                )
            )
    }

    fn snapshot_prev_positions(&mut self) {
        for c in self.party.iter_mut().chain(self.enemies.iter_mut()) {
            c.prev_x_subpx = c.x_subpx;
            c.prev_y_subpx = c.y_subpx;
        }
    }

    fn age_popups(&mut self) {
        for popup in &mut self.popups {
            popup.age_ticks = popup.age_ticks.saturating_add(1);
        }
        self.popups.retain(|p| p.age_ticks < p.max_ticks);
    }

    fn update_lunge_position(&mut self, ticks_remaining: u16) {
        let Some((side, idx, tx, ty)) = self.active_lunge else {
            return;
        };
        let list = match side {
            CombatantSide::Party => &mut self.party,
            CombatantSide::Enemy => &mut self.enemies,
        };
        let Some(actor) = list.get_mut(idx) else {
            return;
        };
        let elapsed = ACTION_ANIM_TICKS.saturating_sub(ticks_remaining);
        let half = ACTION_ANIM_TICKS / 2;
        let t = if elapsed <= half {
            (f32::from(elapsed) / f32::from(half.max(1))) * 0.45
        } else {
            (f32::from(ticks_remaining) / f32::from(half.max(1))) * 0.45
        };
        actor.x_subpx = actor.home_x_subpx + ((tx - actor.home_x_subpx) as f32 * t).round() as i32;
        actor.y_subpx = actor.home_y_subpx + ((ty - actor.home_y_subpx) as f32 * t).round() as i32;
    }

    fn reset_all_positions_home(&mut self) {
        for c in self.party.iter_mut().chain(self.enemies.iter_mut()) {
            c.x_subpx = c.home_x_subpx;
            c.y_subpx = c.home_y_subpx;
        }
    }
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{
        AoeGeometry, CharacterDef, CharacterStats, Element, EnemyDef, ItemDef, ItemKind, MapKind,
        MapSpawn, MultipartRole, SpawnAnchor, TechDef, TechKind,
    };

    use super::*;

    fn test_db() -> GameDatabase {
        let mut characters = BTreeMap::new();
        characters.insert(
            "hero.a".to_string(),
            CharacterDef {
                name: "Rowan".to_string(),
                sprite: "a".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 90,
                    mp: 15,
                    power: 14,
                    speed: 16,
                    magic: 10,
                    defense: 8,
                    magic_defense: 8,
                },
                hit: 0,
                evade: 0,
                starting_techs: vec!["tech.ring".to_string()],
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );
        characters.insert(
            "hero.b".to_string(),
            CharacterDef {
                name: "Mina".to_string(),
                sprite: "b".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 75,
                    mp: 20,
                    power: 9,
                    speed: 10,
                    magic: 14,
                    defense: 6,
                    magic_defense: 10,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );

        let mut enemies = BTreeMap::new();
        enemies.insert(
            "enemy.beetle".to_string(),
            EnemyDef {
                name: "Beetle".to_string(),
                sprite: "beetle".to_string(),
                level: 1,
                stats: CharacterStats {
                    hp: 65,
                    mp: 0,
                    power: 8,
                    speed: 8,
                    magic: 4,
                    defense: 6,
                    magic_defense: 4,
                },
                stamina: 0,
                hit: 0,
                evade: 0,
                exp: 12,
                gold: 25,
                tech_points: 2,
                drop_item: Some("item.tonic".to_string()),
                charm_item: None,
                elemental_affinities: BTreeMap::new(),
                status_immunities: Vec::new(),
                ai_script: None,
                multipart_group: None,
                multipart_role: MultipartRole::Standard,
                protected_while_parts_alive: false,
                phase_transitions: Vec::new(),
                can_flee: true,
            },
        );

        let mut techs = BTreeMap::new();
        techs.insert(
            "tech.ring".to_string(),
            TechDef {
                name: "Whirlwind".to_string(),
                kind: TechKind::Single,
                mp_cost: 3,
                power: 20,
                aoe: AoeGeometry::CasterRing { radius_px: 64 },
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: Vec::new(),
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Hits nearby enemies.".to_string(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );

        let mut items = BTreeMap::new();
        items.insert(
            "item.tonic".to_string(),
            ItemDef {
                name: "Herbal Tonic".to_string(),
                kind: ItemKind::Consumable,
                price: 10,
                power: 50,
                description: "Restores 50 HP.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.ether".to_string(),
            ItemDef {
                name: "Aether Phial".to_string(),
                kind: ItemKind::Consumable,
                price: 45,
                power: 0,
                mp_restore: 12,
                description: "Restores 12 MP.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.revive".to_string(),
            ItemDef {
                name: "Phoenix Draft".to_string(),
                kind: ItemKind::Consumable,
                price: 90,
                power: 80,
                revive: true,
                description: "Revives a fallen ally.".to_string(),
                ..ItemDef::default()
            },
        );
        techs.insert(
            "tech.mend".to_string(),
            TechDef {
                name: "Mend Pulse".to_string(),
                kind: TechKind::Single,
                mp_cost: 3,
                power: 35,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: Vec::new(),
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Restores an ally's HP.".to_string(),
                is_heal: true,
                revive: false,
                targets_allies: true,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );

        let map = MapDef {
            id: "field".to_string(),
            name: "Field".to_string(),
            width: 24,
            height: 16,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 24 * 16],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 10,
                tile_y: 8,
                facing: "right".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let mut maps = BTreeMap::new();
        maps.insert("field".to_string(), map);

        GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "field".to_string(),
            entry_spawn: None,
            characters,
            enemies,
            enemy_ai: BTreeMap::new(),
            techs,
            items,
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            scripts: BTreeMap::new(),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        }
    }

    #[test]
    fn evaluates_all_aoe_geometries_accurately() {
        let dummy = |x_px: i32, y_px: i32, alive: bool| BattleCombatant {
            id: "e".to_string(),
            def_id: "e".to_string(),
            name: "E".to_string(),
            sprite: "e".to_string(),
            side: CombatantSide::Enemy,
            level: 1,
            exp: 0,
            tech_points: 0,
            hp: u32::from(alive),
            max_hp: 10,
            mp: 0,
            max_mp: 0,
            power: 5,
            speed: 5,
            magic: 5,
            defense: 5,
            magic_defense: 5,
            stamina: 0,
            hit: 0,
            evade: 0,
            crit_rate: 0,
            atb: 0,
            x_subpx: x_px * SUBPIXELS_PER_PIXEL,
            y_subpx: y_px * SUBPIXELS_PER_PIXEL,
            prev_x_subpx: 0,
            prev_y_subpx: 0,
            home_x_subpx: 0,
            home_y_subpx: 0,
            start_x_subpx: 0,
            start_y_subpx: 0,
            tint: [255; 4],
            techs: Vec::new(),
            exp_reward: 0,
            gold_reward: 0,
            tp_reward: 0,
            drop_item: None,
            charm_item: None,
            statuses: BTreeMap::new(),
            poison_tick_accum: 0,
            elemental_affinities: BTreeMap::new(),
            status_immunities: Vec::new(),
            ai_script: None,
            multipart_group: None,
            multipart_role: MultipartRole::Standard,
            protected_while_parts_alive: false,
            phase_index: 0,
            ai_turns_taken: 0,
            times_hit: 0,
            ai_counter: 0,
            last_attacker_party_idx: None,
            rule_cooldowns: BTreeMap::new(),
            counter_cooldowns: BTreeMap::new(),
            ai_cycle_cursors: BTreeMap::new(),
            field_slot: None,
        };
        let targets = vec![
            dummy(100, 100, true),
            dummy(125, 100, true),
            dummy(100, 180, true),
            dummy(110, 100, false),
            dummy(65, 100, true),
        ];

        assert_eq!(
            BattleState::evaluate_aoe_targets(
                AoeGeometry::Single,
                (50.0, 100.0),
                (100.0, 100.0),
                &targets,
                0
            ),
            vec![0]
        );
        assert_eq!(
            BattleState::evaluate_aoe_targets(
                AoeGeometry::Circle { radius_px: 30 },
                (50.0, 100.0),
                (100.0, 100.0),
                &targets,
                0
            ),
            vec![0, 1]
        );
        assert_eq!(
            BattleState::evaluate_aoe_targets(
                AoeGeometry::CasterRing { radius_px: 30 },
                (50.0, 100.0),
                (100.0, 100.0),
                &targets,
                0
            ),
            vec![0, 4]
        );
        assert_eq!(
            BattleState::evaluate_aoe_targets(
                AoeGeometry::Line { width_px: 20 },
                (50.0, 100.0),
                (100.0, 100.0),
                &targets,
                0
            ),
            vec![0, 1, 4]
        );
        assert_eq!(
            BattleState::evaluate_aoe_targets(
                AoeGeometry::AllScreen,
                (50.0, 100.0),
                (100.0, 100.0),
                &targets,
                0
            ),
            vec![0, 1, 2, 4]
        );
    }

    #[test]
    fn deterministic_atb_wait_pause_tech_heal_rewards_and_defeat() {
        let db = test_db();
        let map = &db.maps["field"];
        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.a".to_string(),
            compute_party_vitals(&db.characters["hero.a"], None),
        );
        vitals.insert(
            "hero.b".to_string(),
            PartyVitals {
                hp: 30,
                ..compute_party_vitals(&db.characters["hero.b"], None)
            },
        );
        let mut inv = BTreeMap::new();
        inv.insert("item.tonic".to_string(), 1);
        let mut sfx = Vec::new();

        let equipment = BTreeMap::new();
        let mut battle = BattleState::start(
            "test_enc",
            &["enemy.beetle".to_string(), "enemy.beetle".to_string()],
            BattleMode::Wait,
            &["hero.a".to_string(), "hero.b".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16), (120 * 16, 120 * 16)],
            Direction::Right,
            map,
            &db,
        )
        .expect("start battle");

        // Slide intro to completion.
        for _ in 0..BATTLE_INTRO_TICKS {
            assert_eq!(
                battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx),
                BattleTickOutcome::Ongoing
            );
        }
        assert!(matches!(battle.phase, BattlePhase::Active));

        // Advance until fast hero.a gets first ATB turn.
        for _ in 0..80 {
            if battle.active_turn_party_idx.is_some() {
                break;
            }
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert_eq!(battle.active_turn_party_idx, Some(0));

        // Open Tech submenu -> Wait mode freezes enemy ATB while browsing.
        battle.tick_battle(
            InputFrame {
                move_y: 1,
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
            1,
            &db,
            &mut inv,
            &mut sfx,
        );
        assert!(matches!(
            battle.menu,
            Some(BattleMenuFocus::TechSelect { .. })
        ));
        let enemy_atb_before = battle.enemies[0].atb;
        battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        assert_eq!(battle.enemies[0].atb, enemy_atb_before);

        // Cast AoE Whirlwind hitting both Beetles.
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
        assert_eq!(battle.party[0].mp, 12);
        assert_eq!(battle.popups.len(), 2);
        assert!(battle.enemies[0].hp < 40 && battle.enemies[1].hp < 40);

        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }

        // Wait until next turn (hero.b heals with Tonic or finishes enemies with attacks).
        for _ in 0..320 {
            if matches!(battle.phase, BattlePhase::Victory { .. }) {
                break;
            }
            if !matches!(battle.phase, BattlePhase::Active) {
                battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
                continue;
            }
            if let Some(turn_idx) = battle.active_turn_party_idx {
                if turn_idx == 1 && inv.get("item.tonic").copied().unwrap_or(0) > 0 {
                    // Command -> Down x2 -> Item -> Confirm -> Down -> hero.b -> Confirm
                    battle.tick_battle(
                        InputFrame {
                            move_y: 1,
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
                            move_y: 1,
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
                            move_y: 1,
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
                } else {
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
                }
            } else {
                battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
            }
        }

        assert_eq!(inv.get("item.tonic").copied().unwrap_or(0), 0);
        assert!(!inv.contains_key("item.tonic"));
        assert!(battle.party[1].hp > 30);
        assert!(matches!(battle.phase, BattlePhase::Victory { .. }));
        let outcome = battle.tick_battle(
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
        match outcome {
            BattleTickOutcome::FinishedVictory(rewards) => {
                assert_eq!(rewards.exp, 24);
                assert_eq!(rewards.gold, 50);
                assert_eq!(rewards.tech_points, 4);
                assert_eq!(rewards.items.len(), 2);
                assert_eq!(rewards.level_ups.len(), 2);
            }
            other => panic!("expected FinishedVictory, got {other:?}"),
        }

        // Defeat path test.
        let mut doomed = BattleState::start(
            "doomed",
            &["enemy.beetle".to_string()],
            BattleMode::Active,
            &["hero.b".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            map,
            &db,
        )
        .expect("start doomed battle");
        doomed.phase = BattlePhase::Active;
        doomed.party[0].hp = 1;
        doomed.enemies[0].atb = ATB_MAX;
        for _ in 0..ACTION_ANIM_TICKS + 2 {
            doomed.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert!(matches!(doomed.phase, BattlePhase::Defeat));
        assert_eq!(
            doomed.tick_battle(
                InputFrame {
                    confirm_pressed: true,
                    ..InputFrame::default()
                },
                0,
                0,
                &db,
                &mut inv,
                &mut sfx
            ),
            BattleTickOutcome::FinishedDefeat
        );
    }

    #[test]
    fn rejects_unresolved_tech_id_without_granting_free_attack() {
        let mut db = test_db();
        db.characters
            .get_mut("hero.a")
            .expect("hero.a")
            .starting_techs = vec!["tech.missing".to_string()];
        let map = &db.maps["field"];
        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.a".to_string(),
            compute_party_vitals(&db.characters["hero.a"], None),
        );
        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        let equipment = BTreeMap::new();

        let mut battle = BattleState::start(
            "missing_tech_enc",
            &["enemy.beetle".to_string()],
            BattleMode::Wait,
            &["hero.a".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            map,
            &db,
        )
        .expect("start battle");
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: 0 });
        let initial_hp = battle.enemies[0].hp;
        let initial_mp = battle.party[0].mp;

        // Selecting an unresolved tech ID from TechSelect emits buzzer and stays on TechSelect.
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
        assert_eq!(sfx.last().map(String::as_str), Some("sfx.buzzer"));
        assert!(matches!(
            battle.menu,
            Some(BattleMenuFocus::TechSelect { selected: 0 })
        ));
        assert_eq!(battle.enemies[0].hp, initial_hp);
        assert_eq!(battle.party[0].atb, ATB_MAX);
        assert_eq!(battle.party[0].mp, initial_mp);

        // Even if TargetEnemy somehow holds an unresolved tech ID, confirming must reject it cleanly.
        sfx.clear();
        battle.menu = Some(BattleMenuFocus::TargetEnemy {
            action: PendingPartyAction::Tech("tech.missing".to_string()),
            selected_enemy: 0,
        });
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
        assert_eq!(sfx.last().map(String::as_str), Some("sfx.buzzer"));
        assert!(matches!(battle.phase, BattlePhase::Active));
        assert_eq!(battle.enemies[0].hp, initial_hp);
        assert_eq!(battle.party[0].atb, ATB_MAX);
        assert_eq!(battle.party[0].mp, initial_mp);
        assert!(battle.popups.is_empty());
    }

    #[test]
    fn rejects_unresolved_enemy_or_missing_drop_item_on_battle_start() {
        let mut db = test_db();
        let map = db.maps["field"].clone();
        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.a".to_string(),
            compute_party_vitals(&db.characters["hero.a"], None),
        );
        let equipment = BTreeMap::new();

        let err = BattleState::start(
            "bad_enemy",
            &["enemy.missing".to_string()],
            BattleMode::Active,
            &["hero.a".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect_err("missing enemy must error");
        assert_eq!(err, BattleError::MissingEnemy("enemy.missing".to_string()));

        db.items.remove("item.tonic");
        let err = BattleState::start(
            "bad_drop",
            &["enemy.beetle".to_string()],
            BattleMode::Active,
            &["hero.a".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect_err("missing enemy drop item must error");
        assert_eq!(
            err,
            BattleError::MissingDropItem {
                enemy: "enemy.beetle".to_string(),
                item: "item.tonic".to_string(),
            }
        );

        let err = BattleState::start(
            "bad_char",
            &["enemy.beetle".to_string()],
            BattleMode::Active,
            &["hero.missing".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect_err("missing party character must error");
        assert_eq!(
            err,
            BattleError::MissingCharacter("hero.missing".to_string())
        );

        let err = BattleState::start(
            "empty_party",
            &["enemy.beetle".to_string()],
            BattleMode::Active,
            &[],
            &vitals,
            &equipment,
            &[],
            Direction::Right,
            &map,
            &db,
        )
        .expect_err("empty party must error");
        assert_eq!(err, BattleError::EmptyParty);

        let err = BattleState::start(
            "empty_encounter",
            &[],
            BattleMode::Active,
            &["hero.a".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect_err("empty encounter must error");
        assert_eq!(
            err,
            BattleError::EmptyEncounter("empty_encounter".to_string())
        );
    }

    #[test]
    fn battle_items_honor_mp_restore_and_revive_and_heal_techs() {
        let mut db = test_db();
        db.characters
            .get_mut("hero.a")
            .expect("hero.a")
            .starting_techs
            .push("tech.mend".to_string());
        let map = db.maps["field"].clone();

        let mut vitals = BTreeMap::new();
        let mut a_vitals = compute_party_vitals(&db.characters["hero.a"], None);
        a_vitals.hp = 50;
        a_vitals.mp = 3;
        vitals.insert("hero.a".to_string(), a_vitals);
        vitals.insert(
            "hero.b".to_string(),
            compute_party_vitals(&db.characters["hero.b"], None),
        );

        let equipment = BTreeMap::new();
        let mut inv = BTreeMap::new();
        inv.insert("item.ether".to_string(), 1);
        inv.insert("item.revive".to_string(), 1);
        let mut sfx = Vec::new();

        let mut battle = BattleState::start(
            "consumable_test",
            &["enemy.beetle".to_string()],
            BattleMode::Wait,
            &["hero.a".to_string(), "hero.b".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16), (132 * 16, 136 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");

        for _ in 0..BATTLE_INTRO_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        for _ in 0..80 {
            if battle.active_turn_party_idx == Some(0) {
                break;
            }
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert_eq!(battle.active_turn_party_idx, Some(0));

        // 1. MP-only consumable (item.ether) restores 12 MP without touching HP and removes key at 0.
        for move_y in [1_i8, 1] {
            battle.tick_battle(
                InputFrame {
                    move_y,
                    ..InputFrame::default()
                },
                0,
                0,
                &db,
                &mut inv,
                &mut sfx,
            );
        }
        // Open ItemSelect (index 0 = item.ether) -> TargetAlly (hero.a) -> Confirm.
        for _ in 0..3 {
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
        }
        assert_eq!(battle.party[0].hp, 50);
        assert_eq!(battle.party[0].mp, 15);
        assert!(!inv.contains_key("item.ether"));
        let popup = battle.popups.last().expect("ether popup");
        assert_eq!(popup.kind, PopupKind::Heal);
        assert_eq!(popup.value, 12);

        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }

        // Wait for hero.a's turn (letting hero.b perform a basic Attack if ready first).
        for _ in 0..200 {
            if !matches!(battle.phase, BattlePhase::Active) {
                battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
                continue;
            }
            match battle.active_turn_party_idx {
                Some(0) => break,
                Some(_) => {
                    for _ in 0..2 {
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
                    }
                }
                None => {
                    battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
                }
            }
        }
        assert_eq!(battle.active_turn_party_idx, Some(0));

        // 2. Revive item rejects when no ally is knocked out and does not consume item.revive.
        sfx.clear();
        for move_y in [1_i8, 1] {
            battle.tick_battle(
                InputFrame {
                    move_y,
                    ..InputFrame::default()
                },
                0,
                0,
                &db,
                &mut inv,
                &mut sfx,
            );
        }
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
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert!(matches!(
            battle.menu,
            Some(BattleMenuFocus::ItemSelect { .. })
        ));
        assert_eq!(inv.get("item.revive"), Some(&1));

        // 3. With hero.b KO'd, selecting item.revive targets KO'd hero.b and revives them.
        battle.party[1].hp = 0;
        battle.party[1].atb = 900;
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
        assert!(matches!(
            &battle.menu,
            Some(BattleMenuFocus::TargetAlly {
                action: PendingPartyAction::Item(id),
                selected_ally: 1,
            }) if id == "item.revive"
        ));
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
        assert_eq!(battle.party[1].hp, 75);
        assert_eq!(battle.party[1].atb, 0);
        assert!(!inv.contains_key("item.revive"));
        let revive_popup = battle.popups.last().expect("revive popup");
        assert_eq!(revive_popup.kind, PopupKind::Heal);
        assert_eq!(revive_popup.value, 75);

        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }

        // 4. Heal tech (tech.mend, is_heal: true) targets allies and heals instead of striking foes.
        for _ in 0..200 {
            if !matches!(battle.phase, BattlePhase::Active) {
                battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
                continue;
            }
            match battle.active_turn_party_idx {
                Some(0) => break,
                Some(_) => {
                    for _ in 0..2 {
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
                    }
                }
                None => {
                    battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
                }
            }
        }
        assert_eq!(battle.active_turn_party_idx, Some(0));
        battle.party[1].hp = 20;
        let mp_before = battle.party[0].mp;
        let enemy_hps_before: Vec<u32> = battle.enemies.iter().map(|e| e.hp).collect();

        // Command -> Down (Tech) -> Confirm -> Down (tech.mend) -> Confirm
        battle.tick_battle(
            InputFrame {
                move_y: 1,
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
        battle.tick_battle(
            InputFrame {
                move_y: 1,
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
        assert!(matches!(
            &battle.menu,
            Some(BattleMenuFocus::TargetAlly {
                action: PendingPartyAction::Tech(id),
                selected_ally: 0,
            }) if id == "tech.mend"
        ));
        battle.tick_battle(
            InputFrame {
                move_y: 1,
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
        assert_eq!(battle.party[0].mp, mp_before - 3);
        assert_eq!(battle.party[1].hp, 75);
        assert_eq!(
            battle.enemies.iter().map(|e| e.hp).collect::<Vec<_>>(),
            enemy_hps_before
        );
        let heal_popup = battle.popups.last().expect("heal tech popup");
        assert_eq!(heal_popup.kind, PopupKind::Heal);
        assert_eq!(heal_popup.value, 55);
    }

    #[test]
    fn battle_rejects_no_effect_consumables_and_heal_techs_without_consuming_turn() {
        let mut db = test_db();
        db.characters
            .get_mut("hero.a")
            .expect("hero.a")
            .starting_techs
            .push("tech.mend".to_string());
        let map = db.maps["field"].clone();

        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.a".to_string(),
            compute_party_vitals(&db.characters["hero.a"], None),
        );
        vitals.insert(
            "hero.b".to_string(),
            compute_party_vitals(&db.characters["hero.b"], None),
        );

        let equipment = BTreeMap::new();
        let mut inv = BTreeMap::new();
        inv.insert("item.tonic".to_string(), 1);
        inv.insert("item.ether".to_string(), 1);
        let mut sfx = Vec::new();

        let mut battle = BattleState::start(
            "no_effect_test",
            &["enemy.beetle".to_string()],
            BattleMode::Wait,
            &["hero.a".to_string(), "hero.b".to_string()],
            &vitals,
            &equipment,
            &[(140 * 16, 120 * 16), (132 * 16, 136 * 16)],
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");

        for _ in 0..BATTLE_INTRO_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        for _ in 0..80 {
            if battle.active_turn_party_idx == Some(0) {
                break;
            }
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert_eq!(battle.active_turn_party_idx, Some(0));

        // 1. item.ether on full-MP ally must buzz without consuming item, turn, or spawning popups.
        sfx.clear();
        for move_y in [1_i8, 1] {
            battle.tick_battle(
                InputFrame {
                    move_y,
                    ..InputFrame::default()
                },
                0,
                0,
                &db,
                &mut inv,
                &mut sfx,
            );
        }
        for _ in 0..3 {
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
        }
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(inv.get("item.ether"), Some(&1));
        assert_eq!(battle.active_turn_party_idx, Some(0));
        assert!(matches!(battle.phase, BattlePhase::Active));
        assert!(matches!(
            battle.menu,
            Some(BattleMenuFocus::TargetAlly {
                selected_ally: 0,
                ..
            })
        ));
        assert!(battle.popups.is_empty());

        // 2. item.tonic on full-HP ally must also buzz without consuming item or turn.
        sfx.clear();
        battle.tick_battle(
            InputFrame {
                cancel_pressed: true,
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
                move_y: 1,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        for _ in 0..2 {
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
        }
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(inv.get("item.tonic"), Some(&1));
        assert_eq!(battle.active_turn_party_idx, Some(0));
        assert!(matches!(battle.phase, BattlePhase::Active));
        assert!(battle.popups.is_empty());

        // 3. tech.mend on full-HP ally must buzz without spending MP or consuming turn.
        sfx.clear();
        for _ in 0..2 {
            battle.tick_battle(
                InputFrame {
                    cancel_pressed: true,
                    ..InputFrame::default()
                },
                0,
                0,
                &db,
                &mut inv,
                &mut sfx,
            );
        }
        battle.tick_battle(
            InputFrame {
                move_y: -1,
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
        battle.tick_battle(
            InputFrame {
                move_y: 1,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        for _ in 0..2 {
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
        }
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(battle.party[0].mp, battle.party[0].max_mp);
        assert_eq!(battle.active_turn_party_idx, Some(0));
        assert!(matches!(battle.phase, BattlePhase::Active));
        assert!(battle.popups.is_empty());
    }

    fn sandbox_battle_db() -> GameDatabase {
        let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        crate::vfs::ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db")
    }

    fn sandbox_vitals(db: &GameDatabase, tp: u16) -> BTreeMap<String, PartyVitals> {
        let mut vitals = BTreeMap::new();
        for id in ["hero.traveler", "hero.tinkerer", "hero.warden"] {
            let mut v = compute_party_vitals(&db.characters[id], None);
            v.tech_points = tp;
            vitals.insert(id.to_string(), v);
        }
        vitals
    }

    #[test]
    fn dual_and_triple_combo_techs_require_all_participants_ready_and_spend_shared_atb_and_mp() {
        let db = sandbox_battle_db();
        let vitals = sandbox_vitals(&db, 0);
        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "combo_test",
            &["enemy.sentinel_core".to_string()],
            BattleMode::Wait,
            &[
                "hero.traveler".to_string(),
                "hero.tinkerer".to_string(),
                "hero.warden".to_string(),
            ],
            &vitals,
            &BTreeMap::new(),
            &[
                (100 * 16, 100 * 16),
                (110 * 16, 110 * 16),
                (120 * 16, 120 * 16),
            ],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[1].atb = 200;
        battle.party[2].atb = 200;
        battle.active_turn_party_idx = Some(0);

        let selectable = battle.selectable_techs(0, &db);
        assert!(selectable.iter().any(|t| t == "tech.whirlwind"));
        assert!(selectable.iter().any(|t| t == "tech.volt_cyclone"));
        assert!(selectable.iter().any(|t| t == "tech.bulwark_surge"));
        assert!(selectable.iter().any(|t| t == "tech.pendulum_convergence"));

        // Partner ATB not full -> Dual and Triple cannot cast.
        assert!(!battle.can_cast_tech(0, "tech.volt_cyclone", &db));
        assert!(!battle.can_cast_tech(0, "tech.pendulum_convergence", &db));

        // Partner ready -> Dual ready, Triple still blocked by 3rd partner ATB.
        battle.party[1].atb = ATB_MAX;
        assert!(battle.can_cast_tech(0, "tech.volt_cyclone", &db));
        assert!(!battle.can_cast_tech(0, "tech.pendulum_convergence", &db));

        // Partner locked or short on MP blocks Dual combo.
        battle.party[1]
            .statuses
            .insert(pendulum_schema::StatusEffect::Lock, 100);
        assert!(!battle.can_cast_tech(0, "tech.volt_cyclone", &db));
        battle.party[1]
            .statuses
            .remove(&pendulum_schema::StatusEffect::Lock);
        let saved_mp = battle.party[1].mp;
        battle.party[1].mp = 1;
        assert!(!battle.can_cast_tech(0, "tech.volt_cyclone", &db));
        battle.party[1].mp = saved_mp;
        assert!(battle.can_cast_tech(0, "tech.volt_cyclone", &db));

        // Select and cast Dual Volt Cyclone via menu input.
        let volt_idx = selectable
            .iter()
            .position(|t| t == "tech.volt_cyclone")
            .expect("volt_cyclone index");
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: volt_idx });
        for _ in 0..2 {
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
        }
        assert_eq!(battle.party[0].mp, 14 - 2);
        assert_eq!(battle.party[1].mp, 22 - 3);
        assert_eq!(battle.party[2].mp, 18);
        assert_eq!(battle.party[0].atb, 0);
        assert_eq!(battle.party[1].atb, 0);
        assert_eq!(battle.party[2].atb, 200);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim {
                actor_name,
                label,
                ..
            } if actor_name == "Rowan + Mina" && label == "Volt Cyclone"
        ));

        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }

        // Now ready all 3 allies and cast Triple Pendulum Convergence.
        for member in &mut battle.party {
            member.atb = ATB_MAX;
            member.statuses.clear();
        }
        battle.active_turn_party_idx = Some(0);
        let conv_idx = battle
            .selectable_techs(0, &db)
            .iter()
            .position(|t| t == "tech.pendulum_convergence")
            .expect("convergence index");
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: conv_idx });
        for _ in 0..2 {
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
        }
        assert_eq!(battle.party[0].mp, 10);
        assert_eq!(battle.party[1].mp, 16);
        assert_eq!(battle.party[2].mp, 15);
        assert!(battle.party.iter().all(|m| m.atb == 0));
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim {
                actor_name,
                label,
                ..
            } if actor_name == "Rowan + Mina + Kael" && label == "Pendulum Convergence"
        ));
    }

    #[test]
    fn legacy_combo_without_participant_mp_costs_charges_actor_once() {
        let mut db = sandbox_battle_db();
        db.techs.insert(
            "tech.legacy_dual".to_string(),
            TechDef {
                name: "Legacy Dual".to_string(),
                kind: TechKind::Dual,
                mp_cost: 6,
                power: 40,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.traveler".to_string(), "hero.tinkerer".to_string()],
                required_techs: vec!["tech.whirlwind".to_string(), "tech.spark_bolt".to_string()],
                participant_mp_costs: Vec::new(),
                element: Element::Lightning,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Legacy combo.".to_string(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: true,
                steals_item: false,
                hit_count: 1,
            },
        );
        let legacy_tech = &db.techs["tech.legacy_dual"];
        assert_eq!(tech_participant_mp_cost(legacy_tech, 0, true), 6);
        assert_eq!(tech_participant_mp_cost(legacy_tech, 1, false), 0);
        assert_eq!(tech_participant_mp_cost(legacy_tech, 0, false), 0);
        assert_eq!(tech_participant_mp_cost(legacy_tech, 1, true), 6);

        let split_tech = &db.techs["tech.volt_cyclone"];
        assert_eq!(tech_participant_mp_cost(split_tech, 0, true), 2);
        assert_eq!(tech_participant_mp_cost(split_tech, 1, false), 3);

        let vitals = sandbox_vitals(&db, 0);
        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "legacy_combo_test",
            &["enemy.sentinel_core".to_string()],
            BattleMode::Wait,
            &["hero.traveler".to_string(), "hero.tinkerer".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16), (110 * 16, 110 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // Case A: selecting actor is slot 0 (hero.traveler); partner has < mp_cost (1 < 6).
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[1].atb = ATB_MAX;
        battle.party[0].mp = 6;
        battle.party[1].mp = 1;
        battle.active_turn_party_idx = Some(0);

        assert!(battle.can_cast_tech(0, "tech.legacy_dual", &db));
        assert!(!battle.can_cast_tech(1, "tech.legacy_dual", &db));

        let idx_a = battle
            .selectable_techs(0, &db)
            .iter()
            .position(|t| t == "tech.legacy_dual")
            .expect("legacy_dual selectable for slot 0");
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: idx_a });
        for _ in 0..2 {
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
        }
        assert_eq!(battle.party[0].mp, 0);
        assert_eq!(battle.party[1].mp, 1);
        assert_eq!(battle.party[0].atb, 0);
        assert_eq!(battle.party[1].atb, 0);

        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }

        // Case B: selecting actor is slot 1 (hero.tinkerer); slot 0 partner has 0 MP.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[1].atb = ATB_MAX;
        battle.party[0].mp = 0;
        battle.party[1].mp = 6;
        battle.active_turn_party_idx = Some(1);

        assert!(battle.can_cast_tech(1, "tech.legacy_dual", &db));
        assert!(!battle.can_cast_tech(0, "tech.legacy_dual", &db));

        let idx_b = battle
            .selectable_techs(1, &db)
            .iter()
            .position(|t| t == "tech.legacy_dual")
            .expect("legacy_dual selectable for slot 1");
        battle.menu = Some(BattleMenuFocus::TechSelect { selected: idx_b });
        for _ in 0..2 {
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
        }
        assert_eq!(battle.party[1].mp, 0);
        assert_eq!(battle.party[0].mp, 0);
        assert_eq!(battle.party[0].atb, 0);
        assert_eq!(battle.party[1].atb, 0);
    }

    #[test]
    fn all_ten_status_effects_and_panacea_and_ally_buffs_work_deterministically() {
        use pendulum_schema::StatusEffect;

        let db = sandbox_battle_db();
        let vitals = sandbox_vitals(&db, 4); // unlocks tech.aegis_ward for Kael!
        let mut inv = BTreeMap::new();
        inv.insert("item.panacea".to_string(), 1);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "status_test",
            &["enemy.clockwork_beetle".to_string()],
            BattleMode::Wait,
            &[
                "hero.traveler".to_string(),
                "hero.tinkerer".to_string(),
                "hero.warden".to_string(),
            ],
            &vitals,
            &BTreeMap::new(),
            &[
                (100 * 16, 100 * 16),
                (110 * 16, 110 * 16),
                (120 * 16, 120 * 16),
            ],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");
        battle.phase = BattlePhase::Active;

        // 1. Slow/Haste ATB scaling and mutual exclusion.
        let base_inc = status::atb_increment_for(&battle.party[0]);
        assert_eq!(base_inc, battle.party[0].speed);
        assert!(status::apply_status(
            &mut battle.party[0],
            StatusEffect::Slow
        ));
        assert_eq!(
            status::atb_increment_for(&battle.party[0]),
            (base_inc / 2).max(2)
        );
        assert!(status::apply_status(
            &mut battle.party[0],
            StatusEffect::Haste
        ));
        assert!(!battle.party[0].has_status(StatusEffect::Slow));
        assert_eq!(
            status::atb_increment_for(&battle.party[0]),
            base_inc.saturating_mul(2)
        );
        battle.party[0].statuses.clear();

        // 2. Sleep freezes ATB & wakes on physical hit; Stop freezes & ignores physical wake.
        status::apply_status(&mut battle.party[0], StatusEffect::Sleep);
        battle.party[0].atb = ATB_MAX;
        assert_eq!(status::atb_increment_for(&battle.party[0]), 0);
        assert!(!battle.party[0].is_ready());
        status::apply_offensive_hit(
            &mut battle.party[0],
            false,
            5,
            Element::Physical,
            &[],
            false,
            &mut battle.popups,
            &mut sfx,
        );
        assert!(!battle.party[0].has_status(StatusEffect::Sleep));
        assert!(battle.party[0].is_ready());

        status::apply_status(&mut battle.party[0], StatusEffect::Stop);
        assert_eq!(status::atb_increment_for(&battle.party[0]), 0);
        status::apply_offensive_hit(
            &mut battle.party[0],
            false,
            5,
            Element::Physical,
            &[],
            false,
            &mut battle.popups,
            &mut sfx,
        );
        assert!(battle.party[0].has_status(StatusEffect::Stop));
        for _ in 0..status::STOP_TICKS {
            status::tick_combatant_statuses(&mut battle.party[0], &mut battle.popups);
        }
        assert!(!battle.party[0].has_status(StatusEffect::Stop));

        // 3. Poison DoT ticks every POISON_PERIOD_TICKS and stops at 1 HP.
        battle.party[0].hp = battle.party[0].max_hp;
        let expected_dot = (battle.party[0].max_hp / 16).max(1);
        status::apply_status(&mut battle.party[0], StatusEffect::Poison);
        for _ in 0..status::POISON_PERIOD_TICKS {
            status::tick_combatant_statuses(&mut battle.party[0], &mut battle.popups);
        }
        assert_eq!(battle.party[0].hp, battle.party[0].max_hp - expected_dot);
        battle.party[0].hp = 2;
        for _ in 0..status::POISON_PERIOD_TICKS {
            status::tick_combatant_statuses(&mut battle.party[0], &mut battle.popups);
        }
        assert_eq!(battle.party[0].hp, 1);

        // 4. Protect halves Physical damage; Barrier halves non-Physical damage; Blind misses on odd turn.
        status::apply_status(&mut battle.party[1], StatusEffect::Protect);
        assert_eq!(
            status::resolve_elemental_damage(40, Element::Physical, &battle.party[1], false),
            status::ElementalOutcome::Damage(20)
        );
        assert_eq!(
            status::resolve_elemental_damage(40, Element::Lightning, &battle.party[1], false),
            status::ElementalOutcome::Damage(40)
        );
        status::apply_status(&mut battle.party[1], StatusEffect::Barrier);
        assert_eq!(
            status::resolve_elemental_damage(40, Element::Lightning, &battle.party[1], false),
            status::ElementalOutcome::Damage(20)
        );
        status::apply_status(&mut battle.party[0], StatusEffect::Blind);
        assert!(status::is_blind_miss(
            &battle.party[0],
            Element::Physical,
            1
        ));
        assert!(!status::apply_offensive_hit(
            &mut battle.enemies[0],
            false,
            20,
            Element::Physical,
            &[],
            true,
            &mut battle.popups,
            &mut sfx,
        ));
        assert!(matches!(
            battle.popups.last().map(|p| &p.kind),
            Some(PopupKind::Miss)
        ));

        // 5. Lock blocks Tech submenu; Panacea cures ailments and rejects when clean.
        status::apply_status(&mut battle.party[0], StatusEffect::Lock);
        battle.party[0].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::Command { selected: 1 });
        sfx.clear();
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
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert!(matches!(
            battle.menu,
            Some(BattleMenuFocus::Command { selected: 1 })
        ));

        // Use item.panacea on party[0] (currently Poison + Blind + Lock).
        battle.party[2].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(2);
        battle.execute_party_item_action(2, "item.panacea", 0, &db, &mut inv, &mut sfx);
        assert!(!battle.party[0].has_status(StatusEffect::Poison));
        assert!(!battle.party[0].has_status(StatusEffect::Blind));
        assert!(!battle.party[0].has_status(StatusEffect::Lock));
        assert!(!inv.contains_key("item.panacea"));
        assert!(matches!(
            battle.popups.last().map(|p| &p.kind),
            Some(PopupKind::Status(tag)) if tag == "CURED"
        ));

        // Wait through ActionAnim, then verify Panacea buzzes when target has no ailments.
        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        inv.insert("item.panacea".to_string(), 1);
        sfx.clear();
        battle.party[2].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(2);
        battle.execute_party_item_action(2, "item.panacea", 0, &db, &mut inv, &mut sfx);
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(inv.get("item.panacea"), Some(&1));

        // 6. Kael casts ally-buffing tech.aegis_ward on full-HP party[0]; repeat at full duration buzzes.
        battle.party[0].statuses.clear();
        battle.party[2].atb = ATB_MAX;
        let mp_before = battle.party[2].mp;
        battle.execute_party_heal_tech_action(2, "tech.aegis_ward", 0, &db, &mut sfx);
        assert_eq!(battle.party[2].mp, mp_before - 4);
        assert!(battle.party[0].has_status(StatusEffect::Protect));
        assert!(battle.party[0].has_status(StatusEffect::Barrier));
        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        sfx.clear();
        battle.party[2].atb = ATB_MAX;
        let mp_after_first = battle.party[2].mp;
        battle.execute_party_heal_tech_action(2, "tech.aegis_ward", 0, &db, &mut sfx);
        assert!(sfx.iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(battle.party[2].mp, mp_after_first);

        // 7. Chaos causes automatic confused strike against an ally when ATB fills.
        for member in &mut battle.party {
            member.atb = 0;
        }
        battle.party[0].statuses.clear();
        battle.active_turn_party_idx = None;
        battle.menu = None;
        status::apply_status(&mut battle.party[1], StatusEffect::Chaos);
        battle.party[1].atb = ATB_MAX;
        let ally_hp_before = battle.party[0].hp;
        battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Confused Strike"
        ));
        assert!(battle.party[0].hp < ally_hp_before);
    }

    #[test]
    fn elemental_affinities_apply_weak_resist_immune_and_absorb() {
        use pendulum_schema::ElementAffinity;

        let db = sandbox_battle_db();
        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut popups = Vec::new();
        let battle = BattleState::start(
            "element_test",
            &["enemy.clockwork_beetle".to_string()],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start");

        let mut target = battle.enemies[0].clone();
        target.max_hp = 200;
        target.hp = 150;
        target
            .elemental_affinities
            .insert(Element::Lightning, ElementAffinity::Weak);
        target
            .elemental_affinities
            .insert(Element::Water, ElementAffinity::Resist);
        target
            .elemental_affinities
            .insert(Element::Fire, ElementAffinity::Immune);
        target
            .elemental_affinities
            .insert(Element::Shadow, ElementAffinity::Absorb);

        assert_eq!(
            status::resolve_elemental_damage(30, Element::Lightning, &target, false),
            status::ElementalOutcome::Damage(60)
        );
        assert_eq!(
            status::resolve_elemental_damage(30, Element::Water, &target, false),
            status::ElementalOutcome::Damage(15)
        );
        assert_eq!(
            status::resolve_elemental_damage(30, Element::Fire, &target, false),
            status::ElementalOutcome::Immune
        );
        assert_eq!(
            status::resolve_elemental_damage(30, Element::Shadow, &target, false),
            status::ElementalOutcome::Absorb(30)
        );

        assert!(!status::apply_offensive_hit(
            &mut target,
            false,
            30,
            Element::Fire,
            &[],
            false,
            &mut popups,
            &mut sfx,
        ));
        assert_eq!(target.hp, 150);
        assert!(matches!(
            popups.last().map(|p| &p.kind),
            Some(PopupKind::Immune)
        ));

        assert!(!status::apply_offensive_hit(
            &mut target,
            false,
            30,
            Element::Shadow,
            &[],
            false,
            &mut popups,
            &mut sfx,
        ));
        assert_eq!(target.hp, 180);
        assert!(matches!(
            popups.last(),
            Some(DamagePopup {
                value: 30,
                kind: PopupKind::Heal,
                ..
            })
        ));
    }

    #[test]
    fn enemy_ai_rules_counters_cooldowns_and_multipart_boss_links() {
        use pendulum_schema::StatusEffect;

        let db = sandbox_battle_db();
        let vitals = sandbox_vitals(&db, 0);
        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "sentinel_test",
            &[
                "enemy.sentinel_node".to_string(),
                "enemy.sentinel_core".to_string(),
                "enemy.sentinel_node".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string(), "hero.tinkerer".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16), (110 * 16, 110 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start sentinel battle");
        battle.phase = BattlePhase::Active;

        // 1. Core is protected while Shield Rotors are alive (halves damage).
        assert!(battle.is_core_protected(1));
        assert_eq!(
            status::resolve_elemental_damage(40, Element::Physical, &battle.enemies[1], true),
            status::ElementalOutcome::Damage(20)
        );

        // 2. TurnModulo { every: 3, offset: 2 } triggers Aegis Calibration (Barrier) while Parts live.
        battle.enemies[1].ai_turns_taken = 2;
        battle.enemies[1].atb = ATB_MAX;
        battle.execute_enemy_turn(1, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Aegis Calibration"
        ));
        assert!(battle.enemies[1].has_status(StatusEffect::Barrier));
        battle.enemies[1].statuses.remove(&StatusEffect::Barrier);

        // 3. Lightning hit on Core triggers OnElementHit counter (Haste) once, then respects cooldown.
        battle.phase = BattlePhase::Active;
        battle.party[1].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            1,
            PendingPartyAction::Tech("tech.spark_bolt".to_string()),
            1,
            &db,
            &mut sfx,
        );
        assert!(battle.enemies[1].has_status(StatusEffect::Haste));
        battle.enemies[1].statuses.remove(&StatusEffect::Haste);
        battle.phase = BattlePhase::Active;
        battle.party[1].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            1,
            PendingPartyAction::Tech("tech.spark_bolt".to_string()),
            1,
            &db,
            &mut sfx,
        );
        assert!(
            !battle.enemies[1].has_status(StatusEffect::Haste),
            "counter cooldown should block back-to-back Haste"
        );

        // 4. Killing both Parts drops Core protection & triggers Rebuild Rotor on next Core turn.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].hp = 0;
        battle.enemies[2].hp = 0;
        assert!(!battle.is_core_protected(1));
        battle.enemies[1].atb = ATB_MAX;
        battle.execute_enemy_turn(1, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Rebuild Rotor"
        ));
        assert_eq!(battle.enemies[0].hp, 85 * 50 / 100);

        // 5. Defeating the Core collapses remaining alive Parts so Victory triggers.
        battle.phase = BattlePhase::Active;
        battle.enemies[1].hp = 1;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 1, &db, &mut sfx);
        assert!(!battle.enemies[1].is_alive());
        assert!(
            !battle.enemies[0].is_alive(),
            "orphan Part must collapse when Core falls"
        );
        for _ in 0..ACTION_ANIM_TICKS {
            battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx);
        }
        assert!(matches!(battle.phase, BattlePhase::Victory { .. }));
    }

    #[test]
    fn tp_tech_learning_unlocks_techs_on_victory_and_persists_in_save() {
        let db = sandbox_battle_db();
        let vitals = sandbox_vitals(&db, 2); // Beetle grants 2 TP -> total 4 TP crosses tp_required=4
        let battle = BattleState::start(
            "tp_learn_test",
            &["enemy.clockwork_beetle".to_string()],
            BattleMode::Wait,
            &[
                "hero.traveler".to_string(),
                "hero.tinkerer".to_string(),
                "hero.warden".to_string(),
            ],
            &vitals,
            &BTreeMap::new(),
            &[
                (100 * 16, 100 * 16),
                (110 * 16, 110 * 16),
                (120 * 16, 120 * 16),
            ],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start");
        let rewards = battle.compute_rewards(&db);
        assert_eq!(rewards.tech_points, 2);
        assert!(
            rewards
                .learned_techs
                .contains(&("Rowan".to_string(), "Chrono Slash".to_string()))
        );
        assert!(
            rewards
                .learned_techs
                .contains(&("Mina".to_string(), "Stasis Field".to_string()))
        );
        assert!(
            rewards
                .learned_techs
                .contains(&("Kael".to_string(), "Aegis Ward".to_string()))
        );

        let mut sim = crate::sim::WorldSim::new(db).expect("boot sim");
        assert!(
            !sim.character_techs("hero.traveler")
                .iter()
                .any(|t| t == "tech.chrono_slash")
        );
        let mut save = sim.to_save_data();
        save.party_vitals
            .get_mut("hero.traveler")
            .unwrap()
            .tech_points = 4;
        sim.restore_save(&save).expect("restore");
        assert!(
            sim.character_techs("hero.traveler")
                .iter()
                .any(|t| t == "tech.chrono_slash")
        );
    }

    #[test]
    fn enemy_ai_all_of_chance_pct_and_random_choice_evaluate_deterministically() {
        use pendulum_schema::{EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule};

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.composite_test".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::AllOf {
                            conditions: vec![
                                EnemyAiCondition::HpBelowPct { pct: 50 },
                                EnemyAiCondition::ChancePct { pct: 100 },
                            ],
                        },
                        action: EnemyAiAction::Attack {
                            label: "Desperate Strike".to_string(),
                            power_pct: 120,
                            element: Element::Physical,
                            target: Default::default(),
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::ChancePct { pct: 0 },
                        action: EnemyAiAction::Attack {
                            label: "Impossible Move".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: Default::default(),
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::ChancePct { pct: 50 },
                        action: EnemyAiAction::Attack {
                            label: "Coin Flip".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: Default::default(),
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::RandomChoice {
                            choices: vec![
                                EnemyAiAction::Attack {
                                    label: "Choice A".to_string(),
                                    power_pct: 100,
                                    element: Element::Physical,
                                    target: Default::default(),
                                    inflicts_status: Vec::new(),
                                },
                                EnemyAiAction::Attack {
                                    label: "Choice B".to_string(),
                                    power_pct: 110,
                                    element: Element::Physical,
                                    target: Default::default(),
                                    inflicts_status: Vec::new(),
                                },
                                EnemyAiAction::Attack {
                                    label: "Choice C".to_string(),
                                    power_pct: 115,
                                    element: Element::Physical,
                                    target: Default::default(),
                                    inflicts_status: Vec::new(),
                                },
                            ],
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: Vec::new(),
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.composite_test".to_string());

        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "composite_ai_test",
            &["enemy.clockwork_beetle".to_string()],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        let mut coin_flip_hits = 0usize;
        let mut choice_labels = std::collections::BTreeSet::new();
        for _ in 0..24 {
            battle.phase = BattlePhase::Active;
            battle.enemies[0].atb = ATB_MAX;
            battle.execute_enemy_turn(0, &db, &mut sfx);
            let BattlePhase::ActionAnim { label, .. } = &battle.phase else {
                panic!("expected ActionAnim");
            };
            assert_ne!(
                label, "Desperate Strike",
                "HP >= 50% must not trigger AllOf"
            );
            assert_ne!(label, "Impossible Move", "ChancePct(0) must never fire");
            if label == "Coin Flip" {
                coin_flip_hits += 1;
            } else {
                choice_labels.insert(label.clone());
            }
        }
        assert!(
            coin_flip_hits > 0 && coin_flip_hits < 24,
            "ChancePct(50) should fire on a strict subset of turns, got {coin_flip_hits}/24"
        );
        assert!(
            choice_labels.len() >= 2,
            "RandomChoice should select across distinct choices, saw {choice_labels:?}"
        );

        // Dropping enemy HP below 50% satisfies both clauses of AllOf.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].hp = 1;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Desperate Strike"
        ));
    }

    #[test]
    fn enemy_ai_on_defeated_final_attack_and_sequence_partner_rules() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyTargetPolicy,
            StatusEffect,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.death_and_partner".to_string(),
            EnemyAiDef {
                turn_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::Sequence {
                        steps: vec![
                            EnemyAiAction::Attack {
                                label: "Twin Tech".to_string(),
                                power_pct: 100,
                                element: Element::Physical,
                                target: EnemyTargetPolicy::Rotating,
                                inflicts_status: Vec::new(),
                            },
                            EnemyAiAction::Buff {
                                label: "Team Haste".to_string(),
                                statuses: vec![StatusEffect::Haste],
                                target: EnemyTargetPolicy::AllEnemies,
                            },
                        ],
                        min_alive_allies: 2,
                    },
                    cooldown_turns: 0,
                }],
                counter_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::OnDefeated,
                    action: EnemyAiAction::Attack {
                        label: "Final Strike".to_string(),
                        power_pct: 150,
                        element: Element::Physical,
                        target: EnemyTargetPolicy::Rotating,
                        inflicts_status: Vec::new(),
                    },
                    cooldown_turns: 0,
                }],
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.death_and_partner".to_string());

        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "death_partner_test",
            &[
                "enemy.clockwork_beetle".to_string(),
                "enemy.clockwork_beetle".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // With 2 alive enemies, Sequence executes Twin Tech AND grants Haste to both allies.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Twin Tech"
        ));
        assert!(battle.enemies[0].has_status(StatusEffect::Haste));
        assert!(battle.enemies[1].has_status(StatusEffect::Haste));

        // Non-lethal hit on enemy 0 must NOT trigger OnDefeated Final Strike.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].hp = 999;
        let hp_before_nonlethal = battle.party[0].hp;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 0, &db, &mut sfx);
        assert!(battle.enemies[0].is_alive());
        assert_eq!(battle.party[0].hp, hp_before_nonlethal);

        // Lethal hit defeating enemy 0 DOES trigger OnDefeated Final Strike.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].hp = 1;
        let hp_before_lethal = battle.party[0].hp;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 0, &db, &mut sfx);
        assert!(!battle.enemies[0].is_alive());
        assert!(
            battle.party[0].hp < hp_before_lethal,
            "OnDefeated Final Strike must damage party upon enemy defeat"
        );

        // Now only enemy 1 remains alive, so min_alive_allies=2 blocks Twin Tech -> fallback Strike.
        battle.enemies[1].statuses.remove(&StatusEffect::Haste);
        battle.phase = BattlePhase::Active;
        battle.enemies[1].atb = ATB_MAX;
        battle.execute_enemy_turn(1, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Strike"
        ));
        assert!(!battle.enemies[1].has_status(StatusEffect::Haste));
    }

    #[test]
    fn enemy_ai_wait_magic_tech_hit_enemy_presence_and_hit_count() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyTargetPolicy,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.wait_and_presence".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::AllOf {
                            conditions: vec![
                                EnemyAiCondition::EnemyPresent {
                                    enemy_id: "enemy.sentinel_node".to_string(),
                                },
                                EnemyAiCondition::TimesHitAtLeast { count: 2 },
                            ],
                        },
                        action: EnemyAiAction::Attack {
                            label: "Partner Vengeance".to_string(),
                            power_pct: 120,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::Rotating,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::EnemyAbsent {
                            enemy_id: "enemy.sentinel_node".to_string(),
                        },
                        action: EnemyAiAction::Attack {
                            label: "Solo Rage".to_string(),
                            power_pct: 120,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::Rotating,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::Wait {
                            label: "Wait".to_string(),
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::OnTechHit {
                            tech_id: "tech.chrono_slash".to_string(),
                        },
                        action: EnemyAiAction::Attack {
                            label: "Tech Riposte".to_string(),
                            power_pct: 130,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::Rotating,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::OnMagicHit,
                        action: EnemyAiAction::Wait {
                            label: "Wait".to_string(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::OnDamaged,
                        action: EnemyAiAction::Attack {
                            label: "Physical Riposte".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::Rotating,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                ],
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.wait_and_presence".to_string());

        let vitals = sandbox_vitals(&db, 4);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "wait_presence_test",
            &[
                "enemy.clockwork_beetle".to_string(),
                "enemy.sentinel_node".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string(), "hero.tinkerer".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16), (110 * 16, 110 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");
        battle.enemies[0].hp = 999;

        // Before 2 hits while partner lives, Always -> Wait executes silently without dealing Strike damage.
        let party_hp_initial = battle.party[0].hp;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Wait"
        ));
        assert_eq!(battle.party[0].hp, party_hp_initial);

        // Magic tech hit (spark_bolt, Element::Lightning) matches OnMagicHit -> Wait,
        // blocking OnDamaged -> Physical Riposte and incrementing times_hit to 1.
        battle.phase = BattlePhase::Active;
        battle.party[1].atb = ATB_MAX;
        let party_hp_sum_before_magic: u32 = battle.party.iter().map(|p| p.hp).sum();
        battle.execute_party_enemy_action(
            1,
            PendingPartyAction::Tech("tech.spark_bolt".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert_eq!(battle.enemies[0].times_hit, 1);
        assert_eq!(
            battle.party.iter().map(|p| p.hp).sum::<u32>(),
            party_hp_sum_before_magic
        );

        // Physical attack skips OnMagicHit and fires OnDamaged -> Physical Riposte, bumping times_hit to 2.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].times_hit, 2);
        assert!(
            battle.party.iter().map(|p| p.hp).sum::<u32>() < party_hp_sum_before_magic,
            "physical attack must bypass OnMagicHit Wait and trigger OnDamaged counter"
        );

        // With partner alive and times_hit == 2, turn evaluates Partner Vengeance.
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Partner Vengeance"
        ));

        // OnTechHit matches the named tech (chrono_slash) -> Tech Riposte.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        let hp_sum_before_tech: u32 = battle.party.iter().map(|p| p.hp).sum();
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.chrono_slash".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert!(battle.party.iter().map(|p| p.hp).sum::<u32>() < hp_sum_before_tech);

        // Defeating partner satisfies EnemyAbsent -> Solo Rage on next turn.
        battle.enemies[1].hp = 0;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Solo Rage"
        ));
    }

    #[test]
    fn enemy_ai_revive_ally_and_modify_stats_affect_combat() {
        use pendulum_schema::{
            ElementAffinity, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule,
            EnemyStatChange, EnemyStatOp, EnemyTargetPolicy, StatusEffect,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.support_and_stats".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::AliveAlliesLessThan { count: 3 },
                        action: EnemyAiAction::ReviveAlly {
                            label: "Revive AA".to_string(),
                            hp_pct: 50,
                            fixed_hp: None,
                            revive_all: true,
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::HpBelowPct { pct: 60 },
                        action: EnemyAiAction::ModifyStats {
                            label: "Stat Drop".to_string(),
                            changes: vec![
                                EnemyStatChange::Defense {
                                    op: EnemyStatOp::Sub,
                                    value: 40,
                                },
                                EnemyStatChange::ElementAffinity {
                                    element: Element::Lightning,
                                    affinity: ElementAffinity::Normal,
                                },
                            ],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::ModifyStats {
                            label: "Stat Shift".to_string(),
                            changes: vec![
                                EnemyStatChange::Power {
                                    op: EnemyStatOp::Add,
                                    value: 15,
                                },
                                EnemyStatChange::Speed {
                                    op: EnemyStatOp::Set,
                                    value: 20,
                                },
                                EnemyStatChange::Magic {
                                    op: EnemyStatOp::Add,
                                    value: 10,
                                },
                                EnemyStatChange::Defense {
                                    op: EnemyStatOp::Set,
                                    value: 60,
                                },
                                EnemyStatChange::MagicDefense {
                                    op: EnemyStatOp::Set,
                                    value: 55,
                                },
                                EnemyStatChange::ElementAffinity {
                                    element: Element::Lightning,
                                    affinity: ElementAffinity::Absorb,
                                },
                            ],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: Vec::new(),
            },
        );
        db.enemy_ai.insert(
            "ai.single_revive".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::ReviveAlly {
                            label: "Single Revive".to_string(),
                            hp_pct: 100,
                            fixed_hp: None,
                            revive_all: false,
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::Wait {
                            label: "All Alive Wait".to_string(),
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: Vec::new(),
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.support_and_stats".to_string());

        let vitals = sandbox_vitals(&db, 4);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "revive_stats_test",
            &[
                "enemy.clockwork_beetle".to_string(),
                "enemy.sentinel_node".to_string(),
                "enemy.sentinel_node".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string(), "hero.tinkerer".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16), (110 * 16, 110 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // All 3 allies alive -> AliveAlliesLessThan(3) is false and no dead allies anyway; executes Stat Shift.
        let orig_power = battle.enemies[0].power;
        let orig_magic = battle.enemies[0].magic;
        battle.enemies[0].hp = 1000;
        battle.enemies[0].max_hp = 1000;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Stat Shift"
        ));
        assert_eq!(battle.enemies[0].power, orig_power + 15);
        assert_eq!(battle.enemies[0].speed, 20);
        assert_eq!(battle.enemies[0].magic, orig_magic + 10);
        assert_eq!(battle.enemies[0].defense, 60);
        assert_eq!(battle.enemies[0].magic_defense, 55);
        assert_eq!(
            battle.enemies[0]
                .elemental_affinities
                .get(&Element::Lightning),
            Some(&ElementAffinity::Absorb)
        );

        // With Lightning Absorb, spark_bolt heals instead of dealing damage.
        battle.enemies[0].hp = 700;
        battle.phase = BattlePhase::Active;
        battle.party[1].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            1,
            PendingPartyAction::Tech("tech.spark_bolt".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert!(
            battle.enemies[0].hp > 700,
            "Absorb affinity applied by ModifyStats must heal from Lightning damage"
        );

        // With all allies alive, Always -> ReviveAlly is ineligible so rule selection falls through to All Alive Wait.
        battle.enemies[0].ai_script = Some("ai.single_revive".to_string());
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "All Alive Wait"
        ));
        battle.enemies[0].ai_script = Some("ai.support_and_stats".to_string());

        // Defeat both support enemies (leaving Poison, ATB, times_hit on them); ReviveAlly (revive_all=true) revives both to 50%.
        for ally_idx in [1usize, 2] {
            battle.enemies[ally_idx].hp = 0;
            battle.enemies[ally_idx].atb = 900;
            battle.enemies[ally_idx].times_hit = 4;
            battle.enemies[ally_idx]
                .statuses
                .insert(StatusEffect::Poison, 3);
        }
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Revive AA"
        ));
        for ally_idx in [1usize, 2] {
            let expected_hp = (battle.enemies[ally_idx].max_hp / 2).max(1);
            assert_eq!(battle.enemies[ally_idx].hp, expected_hp);
            assert_eq!(battle.enemies[ally_idx].atb, 0);
            assert_eq!(battle.enemies[ally_idx].times_hit, 0);
            assert!(!battle.enemies[ally_idx].has_status(StatusEffect::Poison));
        }

        // Drop caster HP below 60% -> Stat Drop subtracts Defense by 40 (60 -> 20) and clears Lightning Absorb to Normal.
        battle.enemies[0].hp = 500;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Stat Drop"
        ));
        assert_eq!(battle.enemies[0].defense, 20);
        assert!(
            !battle.enemies[0]
                .elemental_affinities
                .contains_key(&Element::Lightning)
        );

        // Lightning now damages the enemy again instead of healing it.
        battle.phase = BattlePhase::Active;
        battle.party[1].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            1,
            PendingPartyAction::Tech("tech.spark_bolt".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert!(battle.enemies[0].hp < 500);

        // Check revive_all = false revives only the first dead ally to 100%.
        battle.enemies[1].hp = 0;
        battle.enemies[2].hp = 0;
        battle.enemies[0].ai_script = Some("ai.single_revive".to_string());
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[1].hp, battle.enemies[1].max_hp);
        assert_eq!(battle.enemies[2].hp, 0);
    }

    #[test]
    fn enemy_ai_hp_below_exact_and_rand4_keeps_ineligible_branches_in_pool() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyTargetPolicy,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.exact_hp_and_rand4".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::HpBelow { hp: 250 },
                        action: EnemyAiAction::Attack {
                            label: "Threshold Strike".to_string(),
                            power_pct: 120,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::Rotating,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::RandomChoice {
                            choices: vec![
                                EnemyAiAction::Attack {
                                    label: "Slot Zero Attack".to_string(),
                                    power_pct: 100,
                                    element: Element::Physical,
                                    target: EnemyTargetPolicy::Rotating,
                                    inflicts_status: Vec::new(),
                                },
                                EnemyAiAction::Heal {
                                    label: "Mend Full".to_string(),
                                    power: 40,
                                    target: EnemyTargetPolicy::SelfTarget,
                                },
                                EnemyAiAction::Heal {
                                    label: "Mend Full".to_string(),
                                    power: 40,
                                    target: EnemyTargetPolicy::SelfTarget,
                                },
                                EnemyAiAction::Heal {
                                    label: "Mend Full".to_string(),
                                    power: 40,
                                    target: EnemyTargetPolicy::SelfTarget,
                                },
                            ],
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: Vec::new(),
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.exact_hp_and_rand4".to_string());

        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "exact_hp_rand4_test",
            &["enemy.clockwork_beetle".to_string()],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // At full HP (1001), 3 of 4 Rand4 Heal slots are ineligible, so rolling across all 4 slots must yield both Wait no-ops and Slot Zero Attack.
        battle.enemies[0].max_hp = 1001;
        battle.enemies[0].hp = 1001;
        let mut waits = 0usize;
        let mut attacks = 0usize;
        for _ in 0..16 {
            battle.phase = BattlePhase::Active;
            battle.enemies[0].atb = ATB_MAX;
            battle.execute_enemy_turn(0, &db, &mut sfx);
            match &battle.phase {
                BattlePhase::ActionAnim { label, .. } if label == "Wait" => waits += 1,
                BattlePhase::ActionAnim { label, .. } if label == "Slot Zero Attack" => {
                    attacks += 1;
                }
                other => panic!("unexpected action {other:?}"),
            }
        }
        assert!(
            waits > 0 && attacks > 0,
            "expected both Wait no-ops for ineligible Heal rolls and Attacks for slot 0, got waits={waits}, attacks={attacks}"
        );

        // At hp = 250 on max_hp = 1001 (above strict < 250), Threshold Strike must NOT fire.
        battle.enemies[0].hp = 250;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label != "Threshold Strike"
        ));

        // Dropping strictly below 250 (hp = 249, still > 24% floor) MUST trigger exact HpBelow { hp: 250 }.
        battle.enemies[0].hp = 249;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Threshold Strike"
        ));
    }

    #[test]
    fn enemy_ai_counter_cycle_and_revive_ally_fixed_one_hp() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyStatChange, EnemyStatOp,
            EnemyTargetPolicy,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.cycle_and_one_hp".to_string(),
            EnemyAiDef {
                turn_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::ReviveAlly {
                        label: "Revive One HP".to_string(),
                        hp_pct: 1,
                        fixed_hp: Some(1),
                        revive_all: true,
                    },
                    cooldown_turns: 0,
                }],
                counter_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::OnDamaged,
                    action: EnemyAiAction::Cycle {
                        steps: vec![
                            EnemyAiAction::ModifyStats {
                                label: "Phase A".to_string(),
                                changes: vec![EnemyStatChange::Defense {
                                    op: EnemyStatOp::Set,
                                    value: 80,
                                }],
                                target: EnemyTargetPolicy::SelfTarget,
                            },
                            EnemyAiAction::ModifyStats {
                                label: "Phase B".to_string(),
                                changes: vec![EnemyStatChange::Defense {
                                    op: EnemyStatOp::Set,
                                    value: 120,
                                }],
                                target: EnemyTargetPolicy::SelfTarget,
                            },
                        ],
                    },
                    cooldown_turns: 0,
                }],
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.cycle_and_one_hp".to_string());

        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "cycle_one_hp_test",
            &[
                "enemy.clockwork_beetle".to_string(),
                "enemy.sentinel_node".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // Consecutive counter hits cycle Phase A (def=80) -> Phase B (def=120) -> wraps to Phase A (def=80).
        battle.enemies[0].hp = 999;
        for expected_def in [80u16, 120, 80] {
            battle.phase = BattlePhase::Active;
            battle.party[0].atb = ATB_MAX;
            battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 0, &db, &mut sfx);
            assert_eq!(battle.enemies[0].defense, expected_def);
        }

        // Fixed 1 HP revive restores dead ally with max_hp=1000 to exact 1 HP.
        battle.enemies[1].max_hp = 1000;
        battle.enemies[1].hp = 0;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[1].hp, 1);
    }

    #[test]
    fn enemy_ai_flee_clears_rewards_and_revive_stat_sequence_runs_together() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyStatChange, EnemyStatOp,
            EnemyTargetPolicy, StatusEffect,
        };

        let mut db = sandbox_battle_db();
        db.enemy_ai.insert(
            "ai.revive_and_shift".to_string(),
            EnemyAiDef {
                turn_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::Sequence {
                        steps: vec![
                            EnemyAiAction::ReviveAlly {
                                label: "Revive 00".to_string(),
                                hp_pct: 50,
                                fixed_hp: None,
                                revive_all: true,
                            },
                            EnemyAiAction::ModifyStats {
                                label: "Shift 00".to_string(),
                                changes: vec![EnemyStatChange::Defense {
                                    op: EnemyStatOp::Set,
                                    value: 140,
                                }],
                                target: EnemyTargetPolicy::SelfTarget,
                            },
                        ],
                        min_alive_allies: 0,
                    },
                    cooldown_turns: 0,
                }],
                counter_rules: Vec::new(),
            },
        );
        db.enemy_ai.insert(
            "ai.run_away".to_string(),
            EnemyAiDef {
                turn_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::Always,
                    action: EnemyAiAction::Flee {
                        label: "Flee".to_string(),
                    },
                    cooldown_turns: 0,
                }],
                counter_rules: Vec::new(),
            },
        );
        db.enemies
            .get_mut("enemy.clockwork_beetle")
            .unwrap()
            .ai_script = Some("ai.revive_and_shift".to_string());
        db.enemies.get_mut("enemy.sentinel_node").unwrap().ai_script =
            Some("ai.run_away".to_string());

        let vitals = sandbox_vitals(&db, 0);
        let mut sfx = Vec::new();
        let mut battle = BattleState::start(
            "flee_revive_seq_test",
            &[
                "enemy.clockwork_beetle".to_string(),
                "enemy.sentinel_node".to_string(),
            ],
            BattleMode::Wait,
            &["hero.traveler".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(100 * 16, 100 * 16)],
            Direction::Right,
            &db.maps["fairground_plaza"],
            &db,
        )
        .expect("start battle");

        // When ally is dead, Sequence runs BOTH ReviveAlly (50%) and ModifyStats (Defense=140).
        battle.enemies[1].hp = 0;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[1].hp, (battle.enemies[1].max_hp / 2).max(1));
        assert_eq!(battle.enemies[0].defense, 140);

        // When all allies live, ReviveAlly is skipped inside Sequence, and ModifyStats STILL applies.
        battle.enemies[0].defense = 10;
        battle.phase = BattlePhase::Active;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].defense, 140);

        // Sentinel executes Flee: defeated with statuses/ATB cleared and yields 0 rewards.
        battle.enemies[1].statuses.insert(StatusEffect::Poison, 2);
        battle.enemies[1].drop_item = Some("item.tonic".to_string());
        battle.phase = BattlePhase::Active;
        battle.enemies[1].atb = ATB_MAX;
        battle.execute_enemy_turn(1, &db, &mut sfx);
        assert!(!battle.enemies[1].is_alive());
        assert_eq!(battle.enemies[1].atb, 0);
        assert!(battle.enemies[1].statuses.is_empty());

        // Non-fleeing enemy keeps its rewards; fleeing enemy adds nothing.
        let expected_exp = battle.enemies[0].exp_reward;
        let expected_gold = battle.enemies[0].gold_reward;
        let expected_tp = battle.enemies[0].tp_reward;
        let rewards = battle.compute_rewards(&db);
        assert_eq!(rewards.exp, expected_exp);
        assert_eq!(rewards.gold, expected_gold);
        assert_eq!(rewards.tech_points, expected_tp);
        assert_eq!(rewards.items, Vec::<String>::new());
    }

    #[test]
    fn physical_vs_magic_multi_hit_status_revive_and_party_items_work_in_battle() {
        use pendulum_schema::StatusEffect;

        let mut db = test_db();
        // Give hero.a strong Power (24) vs modest Magic (6) and hero.b strong Magic (24).
        let hero_a = db.characters.get_mut("hero.a").expect("hero.a");
        hero_a.base_stats.power = 24;
        hero_a.base_stats.magic = 6;
        hero_a.exp_to_next = vec![10, 30];
        hero_a.starting_techs = vec![
            "tech.phys_single".to_string(),
            "tech.phys_flurry".to_string(),
            "tech.mag_bolt".to_string(),
            "tech.sleep_wave".to_string(),
            "tech.raise".to_string(),
        ];

        // Enemy with high physical Defense (26) and low Magic Defense (2), plus Poison immunity.
        let enemy = db.enemies.get_mut("enemy.beetle").expect("enemy");
        enemy.stats.hp = 800;
        enemy.stats.defense = 26;
        enemy.stats.magic_defense = 2;
        enemy.exp = 15;
        enemy.status_immunities = vec![StatusEffect::Poison];

        db.techs.insert(
            "tech.phys_single".to_string(),
            TechDef {
                name: "Slash".to_string(),
                kind: TechKind::Single,
                mp_cost: 1,
                power: 10,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![1],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );
        db.techs.insert(
            "tech.phys_flurry".to_string(),
            TechDef {
                name: "Quad Slash".to_string(),
                kind: TechKind::Single,
                mp_cost: 2,
                power: 10,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![2],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: false,
                steals_item: false,
                hit_count: 4,
            },
        );
        db.techs.insert(
            "tech.mag_bolt".to_string(),
            TechDef {
                name: "Bolt".to_string(),
                kind: TechKind::Single,
                mp_cost: 1,
                power: 10,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![1],
                element: Element::Lightning,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: true,
                steals_item: false,
                hit_count: 1,
            },
        );
        db.techs.insert(
            "tech.sleep_wave".to_string(),
            TechDef {
                name: "Lullaby".to_string(),
                kind: TechKind::Single,
                mp_cost: 1,
                power: 0,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![1],
                element: Element::Physical,
                inflicts_status: vec![StatusEffect::Sleep],
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: true,
                steals_item: false,
                hit_count: 1,
            },
        );
        db.techs.insert(
            "tech.raise".to_string(),
            TechDef {
                name: "Life".to_string(),
                kind: TechKind::Single,
                mp_cost: 2,
                power: 60,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![2],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: true,
                revive: true,
                targets_allies: true,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );
        db.items.insert(
            "item.mega_elixir".to_string(),
            ItemDef {
                name: "Party Elixir".to_string(),
                kind: ItemKind::Consumable,
                power: 999,
                mp_restore: 99,
                targets_all_allies: true,
                ..ItemDef::default()
            },
        );
        db.items.insert(
            "item.aegis_orb".to_string(),
            ItemDef {
                name: "Aegis Orb".to_string(),
                kind: ItemKind::Consumable,
                grants_status: vec![StatusEffect::Protect, StatusEffect::Barrier],
                ..ItemDef::default()
            },
        );

        let mut vitals = BTreeMap::new();
        vitals.insert(
            "hero.a".to_string(),
            compute_party_vitals(&db.characters["hero.a"], None),
        );
        vitals.insert(
            "hero.b".to_string(),
            compute_party_vitals(&db.characters["hero.b"], None),
        );
        let mut sfx = Vec::new();
        let mut inv = BTreeMap::from([
            ("item.mega_elixir".to_string(), 1),
            ("item.aegis_orb".to_string(), 1),
        ]);
        let mut battle = BattleState::start(
            "slice3_combat",
            &["enemy.beetle".to_string()],
            BattleMode::Wait,
            &["hero.a".to_string(), "hero.b".to_string()],
            &vitals,
            &BTreeMap::new(),
            &[(1600, 1280), (1600, 1500)],
            Direction::Right,
            &db.maps["field"],
            &db,
        )
        .expect("start battle");

        // 1. Physical tech uses Power (24) vs 256-scale Defense (26): ((10*2 + 24 + 8) * (256 - 26)) >> 8 = 46.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.phys_single".to_string()),
            0,
            &db,
            &mut sfx,
        );
        let hp_after_phys = battle.enemies[0].hp;
        assert_eq!(800 - hp_after_phys, 46);

        // 2. Multi-hit (4x) physical tech deals 4 * 46 = 184.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.phys_flurry".to_string()),
            0,
            &db,
            &mut sfx,
        );
        let hp_after_flurry = battle.enemies[0].hp;
        assert_eq!(hp_after_phys - hp_after_flurry, 184);

        // 3. Magic tech uses Magic (6) vs 100-scale Magic Defense (2): ((10*2 + 6 + 2) * (100 - 2)) / 100 = 27.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.mag_bolt".to_string()),
            0,
            &db,
            &mut sfx,
        );
        let hp_after_mag = battle.enemies[0].hp;
        assert_eq!(hp_after_flurry - hp_after_mag, 27);

        // 4. Status-only tech (power=0) inflicts Sleep without dealing fake HP damage.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.sleep_wave".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert_eq!(battle.enemies[0].hp, hp_after_mag);
        assert!(battle.enemies[0].has_status(StatusEffect::Sleep));

        // 5. Revive tech revives KO'd ally hero.b and rejects living targets.
        battle.party[1].hp = 0;
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_heal_tech_action(0, "tech.raise", 0, &db, &mut sfx);
        assert_eq!(battle.party[1].hp, 0); // living target rejected
        battle.execute_party_heal_tech_action(0, "tech.raise", 1, &db, &mut sfx);
        assert_eq!(battle.party[1].hp, (60 + 6 * 2).min(battle.party[1].max_hp));

        // 6. Party-wide consumable restores both living party members' HP and MP.
        battle.party[0].hp = 10;
        battle.party[0].mp = 1;
        battle.party[1].hp = 10;
        battle.party[1].mp = 1;
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_item_action(0, "item.mega_elixir", 0, &db, &mut inv, &mut sfx);
        assert_eq!(battle.party[0].hp, battle.party[0].max_hp);
        assert_eq!(battle.party[0].mp, battle.party[0].max_mp);
        assert_eq!(battle.party[1].hp, battle.party[1].max_hp);
        assert_eq!(battle.party[1].mp, battle.party[1].max_mp);

        // 7. Buff consumable grants Protect and Barrier.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.execute_party_item_action(0, "item.aegis_orb", 0, &db, &mut inv, &mut sfx);
        assert!(battle.party[0].has_status(StatusEffect::Protect));
        assert!(battle.party[0].has_status(StatusEffect::Barrier));

        // 8. Guaranteed weapon crit doubles physical raw damage; retail exp_to_next triggers level up at 10 EXP.
        battle.party[0].crit_rate = 100;
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        let hp_before_crit = battle.enemies[0].hp;
        battle.execute_party_enemy_action(0, PendingPartyAction::Attack, 0, &db, &mut sfx);
        let expected_crit = physical_attack_raw_damage(24, 26) * 2;
        assert_eq!(hp_before_crit - battle.enemies[0].hp, expected_crit);

        let rewards = battle.compute_rewards(&db);
        // hero.a has exp_to_next = [10, 30] and enemy grants 15 EXP -> levels up to Lv 2 (hero.b uses legacy 20 EXP -> stays Lv 1).
        assert_eq!(rewards.level_ups, vec![("Rowan".to_string(), 2)]);
    }

    #[test]
    fn run_flee_ready_ally_switch_charm_steal_and_equipment_passives_work() {
        use pendulum_schema::{ElementAffinity, StatusEffect};
        let mut db = test_db();
        // Equipment with Fire Absorb, Sleep immunity, and Auto-Haste.
        db.items.insert(
            "item.flame_plate".to_string(),
            ItemDef {
                name: "Flame Plate".to_string(),
                kind: ItemKind::Armor,
                power: 20,
                elemental_affinities: BTreeMap::from([(Element::Fire, ElementAffinity::Absorb)]),
                status_immunities: vec![StatusEffect::Sleep],
                auto_statuses: vec![StatusEffect::Haste],
                ..ItemDef::default()
            },
        );
        db.items.insert(
            "item.stolen_gem".to_string(),
            ItemDef {
                name: "Stolen Gem".to_string(),
                kind: ItemKind::Consumable,
                power: 50,
                ..ItemDef::default()
            },
        );
        db.techs.insert(
            "tech.charm".to_string(),
            TechDef {
                name: "Charm".to_string(),
                kind: TechKind::Single,
                mp_cost: 4,
                power: 0,
                aoe: AoeGeometry::Single,
                participants: vec!["hero.a".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![4],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: String::new(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: false,
                steals_item: true,
                hit_count: 1,
            },
        );
        db.characters
            .get_mut("hero.a")
            .unwrap()
            .starting_techs
            .push("tech.charm".to_string());
        let enemy_id = db.enemies.keys().next().expect("test enemy").clone();
        db.enemies.get_mut(&enemy_id).unwrap().charm_item = Some("item.stolen_gem".to_string());

        let mut equip = BTreeMap::new();
        equip.insert(
            "hero.a".to_string(),
            EquipmentLoadout {
                armor: Some("item.flame_plate".to_string()),
                ..EquipmentLoadout::default()
            },
        );
        let map = db.maps.values().next().expect("test map").clone();
        let mut battle = BattleState::start(
            "phase6_test",
            std::slice::from_ref(&enemy_id),
            BattleMode::Wait,
            &["hero.a".to_string(), "hero.b".to_string()],
            &BTreeMap::new(),
            &equip,
            &[(40 * SUBPIXELS_PER_PIXEL, 40 * SUBPIXELS_PER_PIXEL)],
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");

        // 1. Equipment passives applied at battle start.
        assert_eq!(
            battle.party[0].elemental_affinities.get(&Element::Fire),
            Some(&ElementAffinity::Absorb)
        );
        assert!(
            battle.party[0]
                .status_immunities
                .contains(&StatusEffect::Sleep)
        );
        assert!(battle.party[0].has_status(StatusEffect::Haste));

        // 2. Switching between multiple ready party members via Left/Right & Cancel.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[1].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::Command { selected: 0 });
        assert_eq!(battle.ready_party_count(), 2);

        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        battle.tick_battle(
            InputFrame {
                move_x: 1,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        assert_eq!(battle.active_turn_party_idx, Some(1));
        battle.tick_battle(
            InputFrame {
                cancel_pressed: true,
                ..InputFrame::default()
            },
            0,
            0,
            &db,
            &mut inv,
            &mut sfx,
        );
        assert_eq!(battle.active_turn_party_idx, Some(0));

        // 3. Charm steals enemy charm_item into banked rewards once, misses second time.
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.charm".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert!(battle.enemies[0].charm_item.is_none());
        let rewards = battle.compute_rewards(&db);
        assert!(rewards.items.contains(&"item.stolen_gem".to_string()));
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.popups.clear();
        battle.execute_party_enemy_action(
            0,
            PendingPartyAction::Tech("tech.charm".to_string()),
            0,
            &db,
            &mut sfx,
        );
        assert!(battle.popups.iter().any(|p| p.kind == PopupKind::Miss));

        // 4. Boss enemy (`can_flee: false`) blocks Run; normal enemy allows Run -> FinishedFled.
        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::Command { selected: 3 });
        db.enemies.get_mut(&enemy_id).unwrap().can_flee = false;
        assert!(!battle.can_flee(&db));
        let blocked = battle.tick_battle(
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
        assert_eq!(blocked, BattleTickOutcome::Ongoing);
        assert!(matches!(battle.phase, BattlePhase::Active));

        db.enemies.get_mut(&enemy_id).unwrap().can_flee = true;
        assert!(battle.can_flee(&db));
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
        let mut fled = false;
        for _ in 0..ACTION_ANIM_TICKS + 2 {
            if battle.tick_battle(InputFrame::default(), 0, 0, &db, &mut inv, &mut sfx)
                == BattleTickOutcome::FinishedFled
            {
                fled = true;
                break;
            }
        }
        assert!(
            fled,
            "Run on fleeable encounter must finish with FinishedFled"
        );
    }

    #[test]
    fn critical_physical_hit_emits_critical_popup_and_wait_pause_tracks_submenu() {
        let db = test_db();
        let map = db.maps.values().next().expect("test map").clone();
        let enemy_id = db.enemies.keys().next().expect("test enemy").clone();
        let mut battle = BattleState::start(
            "crit_wait_check",
            std::slice::from_ref(&enemy_id),
            BattleMode::Wait,
            &["hero.a".to_string()],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[(40 * SUBPIXELS_PER_PIXEL, 40 * SUBPIXELS_PER_PIXEL)],
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");

        battle.phase = BattlePhase::Active;
        battle.party[0].atb = ATB_MAX;
        battle.party[0].hit = 99;
        battle.party[0].crit_rate = 100;
        battle.enemies[0].evade = 0;
        battle.enemies[0].hp = 999;
        battle.enemies[0].max_hp = 999;
        battle.active_turn_party_idx = Some(0);
        battle.menu = Some(BattleMenuFocus::Command { selected: 0 });
        assert!(
            !battle.is_wait_paused(),
            "top-level Command menu does not pause Wait ATB"
        );

        battle.menu = Some(BattleMenuFocus::TechSelect { selected: 0 });
        assert!(
            battle.is_wait_paused(),
            "TechSelect submenu pauses Wait ATB"
        );

        battle.menu = Some(BattleMenuFocus::TargetEnemy {
            action: PendingPartyAction::Attack,
            selected_enemy: 0,
        });
        assert!(
            battle.is_wait_paused(),
            "TargetEnemy submenu pauses Wait ATB"
        );

        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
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
        assert!(
            battle.popups.iter().any(|p| p.kind == PopupKind::Critical),
            "100% crit physical strike must emit PopupKind::Critical: {:?}",
            battle.popups
        );
    }

    #[test]
    fn specific_element_counter_beats_generic_magic_hit_and_clamps_defense_to_u8() {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyStatChange, EnemyStatOp,
            EnemyTargetPolicy,
        };

        let mut db = test_db();
        let map = db.maps.values().next().expect("test map").clone();
        let enemy_id = db.enemies.keys().next().expect("test enemy").clone();
        db.enemy_ai.insert(
            "ai_nizbel_like".to_string(),
            EnemyAiDef {
                turn_rules: Vec::new(),
                counter_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::OnMagicHit,
                        action: EnemyAiAction::ModifyStats {
                            label: "Shell Boost".to_string(),
                            changes: vec![EnemyStatChange::Defense {
                                op: EnemyStatOp::Add,
                                value: 48,
                            }],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::OnElementHit {
                            element: Element::Lightning,
                        },
                        action: EnemyAiAction::ModifyStats {
                            label: "Shock Drop".to_string(),
                            changes: vec![EnemyStatChange::Defense {
                                op: EnemyStatOp::Sub,
                                value: 160,
                            }],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                ],
            },
        );
        let enemy_def = db.enemies.get_mut(&enemy_id).unwrap();
        enemy_def.ai_script = Some("ai_nizbel_like".to_string());
        enemy_def.stats.defense = 240;
        enemy_def.stats.hp = 5_000;

        let mut battle = BattleState::start(
            "nizbel_counter_test",
            std::slice::from_ref(&enemy_id),
            BattleMode::Active,
            &["hero.a".to_string()],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[(40 * SUBPIXELS_PER_PIXEL, 40 * SUBPIXELS_PER_PIXEL)],
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");
        battle.phase = BattlePhase::Active;

        // Non-lightning magic hit triggers OnMagicHit (+48), clamped at SNES u8 max 255 (not 288).
        let mut sfx = Vec::new();
        battle.trigger_enemy_counter(0, Element::Fire, None, false, &db, &mut sfx);
        assert_eq!(battle.enemies[0].defense, 255);
        battle.trigger_enemy_counter(0, Element::Fire, None, false, &db, &mut sfx);
        assert_eq!(battle.enemies[0].defense, 255);

        // Lightning magic hit triggers the specific OnElementHit(Lightning) rule (-160 -> 95),
        // NOT the preceding generic OnMagicHit catch-all.
        battle.trigger_enemy_counter(0, Element::Lightning, None, false, &db, &mut sfx);
        assert_eq!(battle.enemies[0].defense, 95);
    }

    #[test]
    fn cartridge_ai_counters_stat_predicates_transform_and_target_selectors_execute_deterministically()
     {
        use pendulum_schema::{
            EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyStatChange,
            EnemyStatKind, EnemyStatOp, EnemyTargetPolicy,
        };

        let mut db = test_db();
        let map = db.maps.values().next().expect("test map").clone();
        let base_enemy = db.enemies["enemy.beetle"].clone();

        let mut form_b = base_enemy.clone();
        form_b.name = "Form B".to_string();
        form_b.stats.hp = 500;
        form_b.stats.power = 300;
        form_b.stamina = 42;
        form_b.ai_script = Some("ai.form_b".to_string());
        db.enemies.insert("enemy.form_b".to_string(), form_b);

        db.enemy_ai.insert(
            "ai.form_b".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    EnemyAiRule {
                        condition: EnemyAiCondition::TurnModulo {
                            every: 2,
                            offset: 0,
                        },
                        action: EnemyAiAction::ModifyStats {
                            label: "Form B Opener".to_string(),
                            changes: vec![EnemyStatChange::Power {
                                op: EnemyStatOp::Add,
                                value: 10,
                            }],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                    EnemyAiRule {
                        condition: EnemyAiCondition::TurnModulo {
                            every: 2,
                            offset: 1,
                        },
                        action: EnemyAiAction::Attack {
                            label: "Form B Followup".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::FarthestParty,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: Vec::new(),
            },
        );

        let mut boss_part = base_enemy.clone();
        boss_part.name = "Boss Bit".to_string();
        boss_part.stats.hp = 200;
        boss_part.multipart_group = Some("boss_grp".to_string());
        boss_part.multipart_role = MultipartRole::Part;
        db.enemies.insert("enemy.boss_part".to_string(), boss_part);

        let mut boss = base_enemy.clone();
        boss.name = "Boss A".to_string();
        boss.stats.hp = 600;
        boss.stamina = 10;
        boss.multipart_group = Some("boss_grp".to_string());
        boss.multipart_role = MultipartRole::Core;
        boss.protected_while_parts_alive = true;
        boss.ai_script = Some("ai.state_machine".to_string());
        db.enemies.insert("enemy.boss_a".to_string(), boss);

        db.enemy_ai.insert(
            "ai.state_machine".to_string(),
            EnemyAiDef {
                turn_rules: vec![
                    // Rule 0: once ai_counter >= 1 AND Stamina == 10 -> Transform into enemy.form_b preserving HP
                    EnemyAiRule {
                        condition: EnemyAiCondition::AllOf {
                            conditions: vec![
                                EnemyAiCondition::AiCounterAtLeast { count: 1 },
                                EnemyAiCondition::StatEquals {
                                    target: EnemyTargetPolicy::SelfTarget,
                                    stat: EnemyStatKind::Stamina,
                                    value: 10,
                                },
                            ],
                        },
                        action: EnemyAiAction::Transform {
                            label: "Shift B".to_string(),
                            enemy_id: "enemy.form_b".to_string(),
                            reset_hp: false,
                        },
                        cooldown_turns: 0,
                    },
                    // Rule 1: while AlivePartyLessThan 2 -> strike LastAttacker
                    EnemyAiRule {
                        condition: EnemyAiCondition::AlivePartyLessThan { count: 2 },
                        action: EnemyAiAction::Attack {
                            label: "Revenge".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::LastAttacker,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                    // Rule 2: when NearestAlly is enemy.beetle -> boost own Stamina via ModifyStats
                    EnemyAiRule {
                        condition: EnemyAiCondition::AllyTargetIs {
                            target: EnemyTargetPolicy::NearestAlly,
                            enemy_id: "enemy.beetle".to_string(),
                        },
                        action: EnemyAiAction::ModifyStats {
                            label: "Focus".to_string(),
                            changes: vec![EnemyStatChange::Stamina {
                                op: EnemyStatOp::Set,
                                value: 10,
                            }],
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                        cooldown_turns: 0,
                    },
                    // Rule 3: default -> strike FarthestParty
                    EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: EnemyAiAction::Attack {
                            label: "Snipe".to_string(),
                            power_pct: 100,
                            element: Element::Physical,
                            target: EnemyTargetPolicy::FarthestParty,
                            inflicts_status: Vec::new(),
                        },
                        cooldown_turns: 0,
                    },
                ],
                counter_rules: vec![EnemyAiRule {
                    condition: EnemyAiCondition::OnDamaged,
                    action: EnemyAiAction::AdjustAiCounter {
                        label: "Charge".to_string(),
                        delta: 1,
                        reset: false,
                    },
                    cooldown_turns: 0,
                }],
            },
        );

        let party = vec!["hero.a".to_string(), "hero.b".to_string()];
        let starts = vec![
            (30 * SUBPIXELS_PER_PIXEL, 40 * SUBPIXELS_PER_PIXEL),
            (120 * SUBPIXELS_PER_PIXEL, 40 * SUBPIXELS_PER_PIXEL),
        ];
        let mut battle = BattleState::start(
            "state_machine_test",
            &[
                "enemy.boss_a".to_string(),
                "enemy.beetle".to_string(),
                "enemy.boss_part".to_string(),
            ],
            BattleMode::Active,
            &party,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &starts,
            Direction::Right,
            &map,
            &db,
        )
        .expect("start battle");
        battle.phase = BattlePhase::Active;
        // Position hero.a far left (x=10) and hero.b near enemy (x=100), boss at x=110, beetle nearest ally (x=120), part farther (x=160).
        battle.party[0].x_subpx = 10 * SUBPIXELS_PER_PIXEL;
        battle.party[1].x_subpx = 100 * SUBPIXELS_PER_PIXEL;
        battle.enemies[0].x_subpx = 110 * SUBPIXELS_PER_PIXEL;
        battle.enemies[1].x_subpx = 120 * SUBPIXELS_PER_PIXEL;
        battle.enemies[2].x_subpx = 160 * SUBPIXELS_PER_PIXEL;
        battle.enemies[0].stamina = 5;

        let mut sfx = Vec::new();
        // Turn 1: NearestAlly is enemy.beetle -> Rule 2 sets boss stamina = 10.
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].stamina, 10);

        // Party slot 1 strikes boss while protected by boss_part -> attack hits (0 dmg immune) is not counted, so defeat protection is cleared when boss_part is dead, OR trigger counter on a non-protected hit; first test with protected_while_parts_alive = false on hit, keeping boss_part alive to verify orphan collapse on transform!
        battle.enemies[0].protected_while_parts_alive = false;
        battle.party[1].atb = ATB_MAX;
        battle.execute_party_enemy_action(1, PendingPartyAction::Attack, 0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].last_attacker_party_idx, Some(1));
        assert_eq!(battle.enemies[0].ai_counter, 1);
        assert!(
            battle.enemies[2].is_alive(),
            "boss_part stays alive before transform"
        );

        // Re-enable core protection before transform to verify Transform clears it AND collapses the orphaned living Part.
        battle.enemies[0].protected_while_parts_alive = true;
        let hp_before = battle.enemies[0].hp;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].def_id, "enemy.form_b");
        assert_eq!(battle.enemies[0].stamina, 42);
        assert_eq!(battle.enemies[0].hp, hp_before.min(500));
        assert_eq!(battle.enemies[0].ai_turns_taken, 0);
        assert_eq!(battle.enemies[0].ai_counter, 0);
        assert_eq!(battle.enemies[0].last_attacker_party_idx, None);
        assert_eq!(battle.enemies[0].multipart_group, None);
        assert_eq!(battle.enemies[0].multipart_role, MultipartRole::Standard);
        assert!(!battle.enemies[0].protected_while_parts_alive);
        assert!(
            !battle.enemies[2].is_alive(),
            "surviving Part must collapse when the sole Core transforms out of its group"
        );
        assert!(
            battle.enemies[1].is_alive(),
            "unrelated Standard ally must stay alive when boss_grp collapses"
        );

        // Form B's first turn runs TurnModulo(every: 2, offset: 0) opener (Power 300 + 10 -> 310, uncapped).
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert_eq!(battle.enemies[0].power, 310);
        assert!(matches!(
            &battle.phase,
            BattlePhase::ActionAnim { label, .. } if label == "Form B Opener"
        ));

        // Form B's second turn runs TurnModulo(every: 2, offset: 1) targeting FarthestParty (party[0] at x=10).
        let p0_hp_before = battle.party[0].hp;
        let p1_hp_before = battle.party[1].hp;
        battle.enemies[0].atb = ATB_MAX;
        battle.execute_enemy_turn(0, &db, &mut sfx);
        assert!(battle.party[0].hp < p0_hp_before);
        assert_eq!(battle.party[1].hp, p1_hp_before);
    }
}
