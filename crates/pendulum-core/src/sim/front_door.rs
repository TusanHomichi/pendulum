//! Player naming overrides, New Game reset, and Game Over recovery on [`WorldSim`].

use std::collections::BTreeMap;

use crate::battle::{BattleRewards, BattleState, compute_party_vitals, max_level_for};

use super::types::PartyVitals;
use super::{GameOverState, SimError, SpecialScreen, WorldSim};

impl WorldSim {
    /// Returns the active display name for `character_id`, honoring player naming overrides.
    pub fn character_name(&self, character_id: &str) -> String {
        if let Some(custom) = self.custom_names.get(character_id) {
            return custom.clone();
        }
        self.db
            .characters
            .get(character_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| character_id.to_string())
    }

    /// Sets or clears a player-chosen display name for `character_id`.
    pub fn set_character_name(&mut self, character_id: impl Into<String>, name: impl Into<String>) {
        let character_id = character_id.into();
        let cleaned = sanitize_custom_name(&name.into());
        let matches_default = self
            .db
            .characters
            .get(&character_id)
            .is_some_and(|def| def.name == cleaned);
        if cleaned.is_empty() || matches_default {
            self.custom_names.remove(&character_id);
        } else {
            self.custom_names.insert(character_id, cleaned);
        }
    }

    /// Player-chosen character name overrides keyed by character ID.
    pub fn custom_names(&self) -> &BTreeMap<String, String> {
        &self.custom_names
    }

    /// Returns the active display name for the party's time/flight vehicle.
    pub fn vehicle_name(&self) -> String {
        if let Some(custom) = &self.vehicle_name_override {
            return custom.clone();
        }
        self.current_map()
            .mode7
            .as_ref()
            .and_then(|cfg| cfg.vehicle_name.clone())
            .or_else(|| {
                self.db
                    .maps
                    .values()
                    .find_map(|m| m.mode7.as_ref()?.vehicle_name.clone())
            })
            .unwrap_or_else(|| "Craft".to_string())
    }

    /// Sets or clears a player-chosen name for the party's vehicle.
    pub fn set_vehicle_name(&mut self, name: impl Into<String>) {
        let cleaned = sanitize_custom_name(&name.into());
        if cleaned.is_empty() {
            self.vehicle_name_override = None;
        } else {
            self.vehicle_name_override = Some(cleaned);
        }
    }

    /// Returns the active script-triggered special screen (party switch, save menu, or rename).
    pub fn active_special_screen(&self) -> Option<&SpecialScreen> {
        self.active_special_screen.as_ref()
    }

    /// Dismisses the active script-triggered special screen and resumes queued script ops.
    pub fn close_special_screen(&mut self) {
        if self.active_special_screen.take().is_some() {
            self.drain_script_queue();
        }
    }

    pub(super) fn tick_special_screen(&mut self, input: crate::InputFrame) -> bool {
        if self.active_special_screen.is_none() {
            return false;
        }
        if input.confirm_pressed || input.cancel_pressed {
            self.close_special_screen();
        }
        true
    }

    /// Applies a player-chosen name for an active rename special screen and resumes scripting.
    pub fn confirm_rename_special_screen(&mut self, name: &str) {
        match self.active_special_screen.take() {
            Some(SpecialScreen::RenameCharacter(character_id)) => {
                self.set_character_name(character_id, name);
                self.drain_script_queue();
            }
            Some(SpecialScreen::RenameVehicle) => {
                self.set_vehicle_name(name);
                self.drain_script_queue();
            }
            Some(other) => {
                self.active_special_screen = Some(other);
            }
            None => {}
        }
    }

    /// Returns the active Game Over snapshot when the party was defeated in battle.
    pub fn active_game_over(&self) -> Option<&GameOverState> {
        self.active_game_over.as_ref()
    }

    /// Whether simulation is paused at Game Over awaiting retry, load, or return to title.
    pub fn is_game_over(&self) -> bool {
        self.active_game_over.is_some()
    }

    /// Resets the simulation to a fresh New Game while preserving battle mode
    /// preference and any attached mod runtime (with transient and mod state cleared).
    pub fn reset_new_game(&mut self) -> Result<(), SimError> {
        let battle_mode = self.battle_mode;
        let mut fresh = WorldSim::new(self.db.clone())?;
        fresh.set_battle_mode(battle_mode);
        if let Some(mut rt) = self.mod_runtime.take() {
            rt.reset_transient_state();
            *rt.mod_state_mut() = kit_state::ModStateFile::empty();
            fresh.attach_mod_runtime(*rt);
        }
        *self = fresh;
        Ok(())
    }

    /// Recovers from Game Over by restoring defeated party vitals to half HP/MP and
    /// re-entering the current map at its default spawn.
    pub fn retry_after_game_over(&mut self) -> Result<(), SimError> {
        if self.active_game_over.take().is_none() {
            return Ok(());
        }
        for char_id in self.party.clone() {
            if let Some(def) = self.db.characters.get(&char_id) {
                let mut vitals = compute_party_vitals(def, self.party_vitals.get(&char_id));
                vitals.hp = (vitals.max_hp / 2).max(1);
                vitals.mp = vitals.mp.max(vitals.max_mp / 2);
                self.party_vitals.insert(char_id, vitals);
            }
        }
        let map_id = self.map_id.clone();
        let fallback_music = self.pre_battle_music.take();
        self.enter_map(&map_id, None)?;
        if self.active_music.is_none() {
            self.active_music = fallback_music;
        }
        Ok(())
    }

    /// Writes the `$FD:AAB0` 8-bit removed-slot mask (`$7F:01EE`) to the active field battle's
    /// bound variable on every battle exit (`$C1:845A`: victory, flee, or defeat).
    fn commit_battle_removed_slots(&mut self, battle: &BattleState) {
        if let Some(var_name) = self.active_battle_removed_slots_var.take() {
            self.set_var_value(&var_name, u16::from(battle.removed_slots_mask()));
        }
    }

    pub(super) fn apply_battle_victory(&mut self, battle: &BattleState, rewards: &BattleRewards) {
        // Retail Bank $7F:01EC battle outcome byte (`0` = victory or flee at $C1:817A/$C1:81F9,
        // `1` = defeat at $C1:813F).
        self.set_var_value("rom_7f01ec", 0);
        self.commit_battle_removed_slots(battle);
        self.gold = self.gold.saturating_add(rewards.gold);
        for item_id in &rewards.items {
            let entry = self.inventory.entry(item_id.clone()).or_insert(0);
            *entry = entry.saturating_add(1).min(99);
        }

        for member in &battle.party {
            let def = self.db.characters.get(&member.def_id);
            let max_level = max_level_for(def);
            let mut level = member.level.max(1);
            let mut exp = member.exp.saturating_add(rewards.exp);
            while level < max_level {
                let req = self.exp_for_next_level_for_char(def, level);
                if exp < req {
                    break;
                }
                exp -= req;
                level += 1;
            }
            let base_vitals = PartyVitals {
                level,
                hp: member.hp.max(1),
                max_hp: member.max_hp,
                mp: member.mp,
                max_mp: member.max_mp,
                exp,
                tech_points: member.tech_points.saturating_add(rewards.tech_points),
            };
            if let Some(def) = def {
                let mut updated = compute_party_vitals(def, Some(&base_vitals));
                if level > member.level {
                    updated.hp = updated.max_hp;
                    updated.mp = updated.max_mp;
                }
                self.party_vitals.insert(member.def_id.clone(), updated);
            }
        }

        // Authentic reserve-party EXP share: recruited allies outside the active party
        // earn 75% of encounter EXP (and level up cleanly) without receiving TP.
        let reserve_exp = (rewards.exp.saturating_mul(3)) / 4;
        if reserve_exp > 0 {
            let reserve_ids: Vec<String> = self
                .roster
                .iter()
                .filter(|id| !battle.party.iter().any(|m| &m.def_id == *id))
                .cloned()
                .collect();
            for char_id in reserve_ids {
                let Some(def) = self.db.characters.get(&char_id) else {
                    continue;
                };
                let prev = compute_party_vitals(def, self.party_vitals.get(&char_id));
                let max_level = max_level_for(Some(def));
                let mut level = prev.level.max(1);
                let mut exp = prev.exp.saturating_add(reserve_exp);
                while level < max_level {
                    let req = self.exp_for_next_level_for_char(Some(def), level);
                    if exp < req {
                        break;
                    }
                    exp -= req;
                    level += 1;
                }
                let base_vitals = PartyVitals { level, exp, ..prev };
                let mut updated = compute_party_vitals(def, Some(&base_vitals));
                if level > prev.level {
                    updated.hp = updated.max_hp;
                    updated.mp = updated.max_mp;
                }
                self.party_vitals.insert(char_id, updated);
            }
        }
    }

    pub(super) fn apply_battle_flee(&mut self, battle: &BattleState) {
        // Retail $C1:81F9 writes `$7F:01EC = 0` on party escape and runs `$C1:845A` -> `$FD:AAB0`
        // to store only enemy slots removed before fleeing into `$7F:01EE`.
        self.set_var_value("rom_7f01ec", 0);
        self.commit_battle_removed_slots(battle);
        for member in &battle.party {
            let Some(def) = self.db.characters.get(&member.def_id) else {
                continue;
            };
            let prev = compute_party_vitals(def, self.party_vitals.get(&member.def_id));
            let synced = PartyVitals {
                hp: member.hp.max(1).min(prev.max_hp),
                mp: member.mp.min(prev.max_mp),
                ..prev
            };
            self.party_vitals.insert(member.def_id.clone(), synced);
        }
        self.active_music = self.pre_battle_music.take();
    }

    pub(super) fn apply_battle_defeat(&mut self, battle: &BattleState) {
        // Retail $C1:813F writes `$7F:01EC = 1` on party defeat and runs `$C1:845A` -> `$FD:AAB0`
        // to store enemy slots removed before defeat into `$7F:01EE`.
        self.set_var_value("rom_7f01ec", 1);
        self.commit_battle_removed_slots(battle);
        self.active_shop = None;
        self.active_special_screen = None;
        self.active_dialogue = None;
        self.active_choice = None;
        self.active_choice_branches.clear();
        let party_names = battle
            .party
            .iter()
            .map(|member| self.character_name(&member.def_id))
            .collect();
        self.active_game_over = Some(GameOverState {
            map_id: self.map_id.clone(),
            map_name: self.current_map().name.clone(),
            party_names,
            gold: self.gold,
            tick: self.tick,
        });
    }
}

fn sanitize_custom_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| ch.is_ascii_graphic() || *ch == ' ')
        .take(crate::session::MAX_CHARACTER_NAME_LEN)
        .collect::<String>()
        .trim()
        .to_string()
}
