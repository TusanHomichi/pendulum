//! Player naming overrides, New Game reset, and Game Over recovery on [`WorldSim`].

use std::collections::BTreeMap;

use crate::battle::{BattleState, compute_party_vitals};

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

    /// Resets the simulation to a fresh New Game while preserving battle mode preference.
    pub fn reset_new_game(&mut self) -> Result<(), SimError> {
        let battle_mode = self.battle_mode;
        let mut fresh = WorldSim::new(self.db.clone())?;
        fresh.set_battle_mode(battle_mode);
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

    pub(super) fn apply_battle_defeat(&mut self, battle: &BattleState) {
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
