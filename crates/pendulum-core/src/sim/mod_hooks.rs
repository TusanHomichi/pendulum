//! Integration between [`WorldSim`] and the optional Phase 2 [`PendulumModRuntime`].

use kit_runtime::HookId;
use kit_script::SchedulerBudget;
use kit_state::ModStateFile;
use pendulum_schema::CharacterDef;

use crate::battle::{exp_for_next_level_observational, exp_for_next_level_with_runtime};
use crate::mod_runtime::{
    HOOK_BATTLE_START, HOOK_FIELD_TICK, HOOK_MAP_ENTER, PendulumHookEvent, PendulumModRuntime,
};

use super::WorldSim;

impl Clone for WorldSim {
    fn clone(&self) -> Self {
        let mod_runtime = self.mod_runtime.as_deref().map(|rt| {
            Box::new(rt.try_clone().expect(
                "cannot clone WorldSim while kit-script coroutines are active; reset transient state or use hot_reload_snapshot first",
            ))
        });
        Self {
            db: self.db.clone(),
            tick: self.tick,
            map_tick: self.map_tick,
            map_entry_generation: self.map_entry_generation,
            overlay_cam_delta_px: self.overlay_cam_delta_px,
            overlay_last_cam_px: self.overlay_last_cam_px,
            map_id: self.map_id.clone(),
            active_map: self.active_map.clone(),
            active_tile_canvas: self.active_tile_canvas.clone(),
            map_tile_revision: self.map_tile_revision,
            map_tile_copies: self.map_tile_copies.clone(),
            map_tile_copy_provenance: self.map_tile_copy_provenance,
            in_init_drain: self.in_init_drain,
            current_era: self.current_era.clone(),
            player_x_subpx: self.player_x_subpx,
            player_y_subpx: self.player_y_subpx,
            prev_player_x_subpx: self.prev_player_x_subpx,
            prev_player_y_subpx: self.prev_player_y_subpx,
            facing: self.facing,
            actors: self.actors.clone(),
            party: self.party.clone(),
            roster: self.roster.clone(),
            followers: self.followers.clone(),
            trail: self.trail.clone(),
            flags: self.flags.clone(),
            vars: self.vars.clone(),
            opening_story: self.opening_story.clone(),
            inventory: self.inventory.clone(),
            gold: self.gold,
            party_vitals: self.party_vitals.clone(),
            equipment: self.equipment.clone(),
            custom_names: self.custom_names.clone(),
            vehicle_name_override: self.vehicle_name_override.clone(),
            active_music: self.active_music.clone(),
            pre_battle_music: self.pre_battle_music.clone(),
            music_volume_scale: self.music_volume_scale,
            music_volume_tween: self.music_volume_tween,
            active_dialogue: self.active_dialogue.clone(),
            active_choice: self.active_choice.clone(),
            active_choice_branches: self.active_choice_branches.clone(),
            active_shop: self.active_shop.clone(),
            active_special_screen: self.active_special_screen.clone(),
            active_battle: self.active_battle.clone(),
            active_battle_removed_slots_var: self.active_battle_removed_slots_var.clone(),
            active_game_over: self.active_game_over.clone(),
            battle_mode: self.battle_mode,
            pending_ops: self.pending_ops.clone(),
            wait_ticks: self.wait_ticks,
            active_move: self.active_move.clone(),
            camera_override: self.camera_override,
            camera_pan: self.camera_pan,
            screen_effect: self.screen_effect,
            fade_tween: self.fade_tween,
            queued_sfx: self.queued_sfx.clone(),
            last_touched_actor: self.last_touched_actor.clone(),
            latched_doorway_guards: self.latched_doorway_guards.clone(),
            suppressed_exit_ids: self.suppressed_exit_ids.clone(),
            prev_move_x: self.prev_move_x,
            prev_move_y: self.prev_move_y,
            prev_input: self.prev_input,
            last_input: self.last_input,
            parked_vehicles: self.parked_vehicles.clone(),
            overworld_flight: self.overworld_flight.clone(),
            wind_hazard: self.wind_hazard,
            active_minigame: self.active_minigame.clone(),
            pre_minigame_music: self.pre_minigame_music.clone(),
            clear_count: self.clear_count,
            unlocked_endings: self.unlocked_endings.clone(),
            active_ending: self.active_ending.clone(),
            pre_ending_music: self.pre_ending_music.clone(),
            mod_state: self.mod_state.clone(),
            mod_runtime,
        }
    }
}

impl WorldSim {
    /// Attaches a [`PendulumModRuntime`] to this world simulation.
    ///
    /// If the simulation (or a previously attached runtime) already holds
    /// persistent per-mod save state and the newly attached runtime's state is
    /// empty, the existing state is transferred into the new runtime so it
    /// remains the single source of truth.
    pub fn attach_mod_runtime(&mut self, mut runtime: PendulumModRuntime) {
        let existing_state = match self.mod_runtime.as_deref_mut() {
            Some(old_rt) => std::mem::take(old_rt.mod_state_mut()),
            None => std::mem::take(&mut self.mod_state),
        };
        if runtime.mod_state().is_empty() && !existing_state.is_empty() {
            *runtime.mod_state_mut() = existing_state;
        }
        self.mod_state = ModStateFile::empty();
        self.mod_runtime = Some(Box::new(runtime));
    }

    /// Validates `save`, resets transient mod runtime state, installs
    /// `mod_state`, and then restores `save` so map initialization and entry
    /// hooks observe the incoming slot's state with no leaked transient state.
    pub fn restore_save_with_mod_state(
        &mut self,
        save: &super::SaveData,
        mod_state: ModStateFile,
    ) -> Result<(), super::SimError> {
        super::validate_save_for_db(save, &self.db)?;
        self.reset_mod_runtime_transient_state();
        let prev_state = std::mem::replace(self.mod_state_mut(), mod_state);
        if let Err(err) = self.restore_save(save) {
            *self.mod_state_mut() = prev_state;
            return Err(err);
        }
        Ok(())
    }

    /// Returns a reference to the attached [`PendulumModRuntime`], if any.
    #[must_use]
    pub fn mod_runtime(&self) -> Option<&PendulumModRuntime> {
        self.mod_runtime.as_deref()
    }

    /// Returns a mutable reference to the attached [`PendulumModRuntime`], if any.
    pub fn mod_runtime_mut(&mut self) -> Option<&mut PendulumModRuntime> {
        self.mod_runtime.as_deref_mut()
    }

    /// Resets transient execution state (active coroutines, pending commands,
    /// notices) on the attached mod runtime, if any. Called on save load, New
    /// Game, and New Game+ so stale coroutines/commands never cross save slots.
    pub fn reset_mod_runtime_transient_state(&mut self) {
        if let Some(rt) = self.mod_runtime.as_deref_mut() {
            rt.reset_transient_state();
        }
    }

    /// Returns the authoritative per-mod save state for this simulation.
    #[must_use]
    pub fn mod_state(&self) -> &ModStateFile {
        self.mod_runtime
            .as_deref()
            .map_or(&self.mod_state, PendulumModRuntime::mod_state)
    }

    /// Returns a mutable reference to the authoritative per-mod save state.
    pub fn mod_state_mut(&mut self) -> &mut ModStateFile {
        match self.mod_runtime.as_deref_mut() {
            Some(rt) => rt.mod_state_mut(),
            None => &mut self.mod_state,
        }
    }

    /// EXP required for `def` to advance from `level` during authoritative
    /// gameplay (may poison a faulting WASM provider).
    pub(super) fn exp_for_next_level_for_char(&self, def: Option<&CharacterDef>, level: u8) -> u32 {
        exp_for_next_level_with_runtime(def, level, &self.db.rules, self.mod_runtime.as_deref())
    }

    /// Read-only observational EXP required for `def` to advance from `level`
    /// (for UI status views and oracle checkpoints; never poisons gameplay WASM).
    pub(super) fn exp_for_next_level_for_char_observational(
        &self,
        def: Option<&CharacterDef>,
        level: u8,
    ) -> u32 {
        exp_for_next_level_observational(def, level, &self.db.rules, self.mod_runtime.as_deref())
    }

    /// Cumulative EXP for `char_id`, honoring mounted progression rules and
    /// any attached `progression.curve` provider observationally (without
    /// mutating gameplay WASM poison state).
    #[must_use]
    pub fn character_cumulative_exp(&self, char_id: &str) -> Option<u32> {
        let def = self.db.characters.get(char_id)?;
        let vitals = self.party_vitals.get(char_id)?;
        (1..vitals.level).try_fold(vitals.exp, |total, level| {
            total.checked_add(self.exp_for_next_level_for_char_observational(Some(def), level))
        })
    }

    /// Dispatches `battle.start` hooks before starting an encounter and commits
    /// any resulting mod commands. Returns `true` if a `Before` hook canceled
    /// starting the battle.
    pub(super) fn dispatch_battle_start_hook(&mut self, encounter_id: &str) -> bool {
        let Some(mut rt) = self.mod_runtime.take() else {
            return false;
        };
        let mut canceled = false;
        if let Ok(hook_id) = HookId::new(HOOK_BATTLE_START)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::BattleStart {
                encounter_id: encounter_id.to_string(),
            };
            if let Ok(outcome) = rt.dispatch_with_default(&hook_id, &mut event, |_| {}) {
                canceled = outcome.canceled;
            }
        }
        if rt.commit_commands(Some(self)).is_err() {
            rt.clear_pending_commands();
        }
        self.mod_runtime = Some(rt);
        canceled
    }

    /// Dispatches `field.map_enter` hooks on every successful map entry and
    /// commits any resulting mod commands.
    pub(super) fn dispatch_map_enter_hook(&mut self) {
        let Some(mut rt) = self.mod_runtime.take() else {
            return;
        };
        if let Ok(hook_id) = HookId::new(HOOK_MAP_ENTER)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::MapEnter {
                map_id: self.map_id.clone(),
            };
            let _ = rt.dispatch_with_default(&hook_id, &mut event, |_| {});
        }
        if rt.commit_commands(Some(self)).is_err() {
            rt.clear_pending_commands();
        }
        self.mod_runtime = Some(rt);
    }

    /// Advances attached mod runtime `field.tick` hooks, deterministic
    /// coroutines (`kit-script`), and commits pending mod commands.
    pub(super) fn step_field_mod_runtime(&mut self) {
        let Some(mut rt) = self.mod_runtime.take() else {
            return;
        };
        if let Ok(hook_id) = HookId::new(HOOK_FIELD_TICK)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::FieldTick { tick: self.tick };
            let _ = rt.dispatch_with_default(&hook_id, &mut event, |_| {});
        }
        if rt.active_coroutines() > 0 {
            let _ = rt.tick_coroutines(self.tick, SchedulerBudget::default());
        }
        if rt.commit_commands(Some(self)).is_err() {
            rt.clear_pending_commands();
        }
        self.mod_runtime = Some(rt);
    }
}
