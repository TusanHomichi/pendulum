//! Integration between [`WorldSim`] and the optional Phase 2 [`PendulumModRuntime`].

use kit_runtime::HookId;
use kit_script::SchedulerBudget;
use kit_state::ModStateFile;
use pendulum_schema::CharacterDef;

use crate::battle::{BattleRewards, exp_for_next_level_with_runtime};
use crate::mod_runtime::{
    HOOK_BATTLE_START, HOOK_BATTLE_VICTORY, HOOK_FIELD_TICK, HOOK_MAP_ENTER, PendulumHookEvent,
    PendulumModRuntime,
};

use super::WorldSim;

impl WorldSim {
    /// Attaches a [`PendulumModRuntime`] to this world simulation.
    ///
    /// If the simulation already holds loaded per-mod save state and the
    /// attached runtime's state is empty, the simulation's state is moved into
    /// the runtime so it becomes the single source of truth.
    pub fn attach_mod_runtime(&mut self, mut runtime: PendulumModRuntime) {
        if runtime.mod_state().is_empty() && !self.mod_state.is_empty() {
            *runtime.mod_state_mut() = std::mem::take(&mut self.mod_state);
        } else {
            self.mod_state = ModStateFile::empty();
        }
        self.mod_runtime = Some(Box::new(runtime));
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

    /// EXP required for `def` to advance from `level`, honoring any attached
    /// `progression.curve` provider or pack `progression.exp_for_next_level` rule.
    pub(super) fn exp_for_next_level_for_char(&self, def: Option<&CharacterDef>, level: u8) -> u32 {
        exp_for_next_level_with_runtime(def, level, &self.db.rules, self.mod_runtime.as_deref())
    }

    /// Cumulative EXP for `char_id`, honoring mounted progression rules and
    /// any attached `progression.curve` provider.
    #[must_use]
    pub fn character_cumulative_exp(&self, char_id: &str) -> Option<u32> {
        let def = self.db.characters.get(char_id)?;
        let vitals = self.party_vitals.get(char_id)?;
        (1..vitals.level).try_fold(vitals.exp, |total, level| {
            total.checked_add(self.exp_for_next_level_for_char(Some(def), level))
        })
    }

    /// Dispatches `battle.start` hooks when an encounter starts and commits any
    /// resulting mod commands.
    pub(super) fn dispatch_battle_start_hook(&mut self, encounter_id: &str) {
        let Some(mut rt) = self.mod_runtime.take() else {
            return;
        };
        if let Ok(hook_id) = HookId::new(HOOK_BATTLE_START)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::BattleStart {
                encounter_id: encounter_id.to_string(),
            };
            let _ = rt.dispatch_with_default(&hook_id, &mut event, |_| {});
        }
        let _ = rt.commit_commands(Some(self));
        self.mod_runtime = Some(rt);
    }

    /// Dispatches `battle.victory` hooks before applying rewards to the party,
    /// allowing hooks to adjust EXP/gold or emit capability-gated commands.
    pub(super) fn dispatch_battle_victory_hook(&mut self, rewards: &mut BattleRewards) {
        let Some(mut rt) = self.mod_runtime.take() else {
            return;
        };
        if let Ok(hook_id) = HookId::new(HOOK_BATTLE_VICTORY)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::BattleVictory {
                exp: rewards.exp,
                gold: rewards.gold,
            };
            if let Ok(outcome) = rt.dispatch_with_default(&hook_id, &mut event, |_| {})
                && !outcome.canceled
                && let PendulumHookEvent::BattleVictory { exp, gold } = event
            {
                rewards.exp = exp;
                rewards.gold = gold;
            }
        }
        let _ = rt.commit_commands(Some(self));
        self.mod_runtime = Some(rt);
    }

    /// Advances attached mod runtime hooks (`field.map_enter` / `field.tick`),
    /// deterministic coroutines (`kit-script`), and commits pending mod commands.
    pub(super) fn step_field_mod_runtime(&mut self, map_changed: bool) {
        let Some(mut rt) = self.mod_runtime.take() else {
            return;
        };
        if map_changed
            && let Ok(hook_id) = HookId::new(HOOK_MAP_ENTER)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::MapEnter {
                map_id: self.map_id.clone(),
            };
            let _ = rt.dispatch_with_default(&hook_id, &mut event, |_| {});
        }
        if let Ok(hook_id) = HookId::new(HOOK_FIELD_TICK)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::FieldTick { tick: self.tick };
            let _ = rt.dispatch_with_default(&hook_id, &mut event, |_| {});
        }
        if rt.active_coroutines() > 0 {
            let _ = rt.tick_coroutines(self.tick, SchedulerBudget::default());
        }
        let _ = rt.commit_commands(Some(self));
        self.mod_runtime = Some(rt);
    }
}
