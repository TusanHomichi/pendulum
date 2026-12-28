//! Deterministic mod runtime composition for Pendulum (`kit-runtime`,
//! `kit-script`, and `kit-state`).
//!
//! Bridges mounted `kit-pack` load order (`PackOrderGraph`) to:
//! - 5-phase ordered event hooks (`HookRegistry` + `DispatchTracker`) with
//!   sealed [`PendulumHookContext`] and transactional rollback on dispatch error,
//! - replaceable subsystem providers (`ProviderRegistry`) with capability and
//!   slot-variant enforcement,
//! - capability-gated, `<pack_id>:`-namespaced commands (`CommandBuffer` +
//!   `CapabilitySet`),
//! - persistent namespaced mod state (`kit_state::ModStateFile`), and
//! - deterministic cooperative mod coroutines (`ScriptScheduler` +
//!   [`PendulumScriptOp`]).

mod hooks;
mod script_host;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandEnvelope, CommandPolicy, DispatchTracker, HookId,
    HookMeta, HookPhase, HookRegistry, OrderGraphError, PackOrderGraph, ProviderRegistration,
    ProviderRegistry, ProviderSlotId, ProviderSource, RuntimeBudget,
};
use kit_script::{
    CoroutineId, SchedulerBudget, SchedulerError, SchedulerLimits, ScriptBudget, ScriptProgram,
    ScriptScheduler, ScriptVal, SignalReport, TickReport,
};
use kit_state::{ModStateFile, StateError, StateKey, StateLimits};

use crate::sim::WorldSim;
use crate::vfs::ContentStack;
use crate::wasm_providers::{
    CAP_WASM_BATTLE, CAP_WASM_PROGRESSION, WasmProviderHandle, WasmProviderIssue,
    compile_stack_wasm_providers,
};

pub(crate) use hooks::authorize_read_state_key;
pub use hooks::{
    HookDispatchError, HookDispatchOutcome, HookInstallError, PendulumHook, PendulumHookContext,
    PendulumHookEvent, ProviderInstallError, PushCommandError, provider_matches_slot,
    required_hook_capability, required_provider_capability, required_provider_capability_for,
};
pub use script_host::{PendulumScriptHost, PendulumScriptOp};

/// Capability required to read own `<pack_id>:` mod state.
pub const CAP_MOD_STATE_READ: &str = "mod_state.read";
/// Opt-in capability permitting read-only access to foreign `<pack_id>:` namespaces.
pub const CAP_MOD_STATE_READ_ANY: &str = "mod_state.read_any";
/// Capability required to write own `<pack_id>:` mod state.
pub const CAP_MOD_STATE_WRITE: &str = "mod_state.write";
/// Opt-in capability permitting writes to foreign `<pack_id>:` namespaces.
pub const CAP_MOD_STATE_CROSS_PACK: &str = "mod_state.cross_pack";
/// Capability required to emit in-game notices / dialogue banners from hooks or scripts.
pub const CAP_SIM_DIALOGUE: &str = "sim.dialogue";
/// Capability required to queue SFX cues from hooks or scripts.
pub const CAP_SIM_AUDIO: &str = "sim.audio";
/// Capability required to grant gold or items from hooks or scripts.
pub const CAP_SIM_ECONOMY: &str = "sim.economy";
/// Capability required to register battle hooks or battle subsystem providers.
pub const CAP_SIM_BATTLE: &str = "sim.battle";
/// Capability required to register field hooks.
pub const CAP_SIM_FIELD: &str = "sim.field";
/// Capability required to register progression hooks or progression providers.
pub const CAP_SIM_PROGRESSION: &str = "sim.progression";

const DEFAULT_COMMAND_LIMIT: usize = 256;

/// Default host capabilities offered by Pendulum to packs declaring them in `mod.json`.
///
/// Cross-pack read/write capabilities (`CAP_MOD_STATE_READ_ANY`,
/// `CAP_MOD_STATE_CROSS_PACK`) are intentionally excluded by default so mods
/// stay isolated to their own `<pack_id>:` namespace unless explicitly opted in.
#[must_use]
pub fn pendulum_host_capabilities() -> BTreeSet<String> {
    [
        CAP_MOD_STATE_READ,
        CAP_MOD_STATE_WRITE,
        CAP_SIM_DIALOGUE,
        CAP_SIM_AUDIO,
        CAP_SIM_ECONOMY,
        CAP_SIM_BATTLE,
        CAP_SIM_FIELD,
        CAP_SIM_PROGRESSION,
        CAP_WASM_BATTLE,
        CAP_WASM_PROGRESSION,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Hook point fired each 60Hz field simulation tick.
pub const HOOK_FIELD_TICK: &str = "field.tick";
/// Hook point fired on map entry.
pub const HOOK_MAP_ENTER: &str = "field.map_enter";
/// Hook point fired when a battle encounter starts.
pub const HOOK_BATTLE_START: &str = "battle.start";
/// Hook point fired when a combatant takes a battle turn.
pub const HOOK_BATTLE_TURN: &str = "battle.turn";
/// Hook point fired when calculating or applying battle damage.
pub const HOOK_BATTLE_DAMAGE: &str = "battle.damage";
/// Hook point fired on battle victory reward calculation.
pub const HOOK_BATTLE_VICTORY: &str = "battle.victory";

/// Subsystem provider slot for custom battle damage calculation.
pub const PROVIDER_BATTLE_DAMAGE: &str = "battle.damage_model";
/// Subsystem provider slot for custom enemy AI action selection.
pub const PROVIDER_AI_POLICY: &str = "battle.ai_policy";
/// Subsystem provider slot for custom EXP / progression curve calculation.
pub const PROVIDER_PROGRESSION: &str = "progression.curve";
/// Alias for [`PROVIDER_PROGRESSION`] (`"progression.curve"`).
pub const PROVIDER_PROGRESSION_EXP: &str = PROVIDER_PROGRESSION;

/// Typed, capability-gated commands emitted by mod hooks and coroutines before
/// atomic commit to [`ModStateFile`] and [`WorldSim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendulumModCommand {
    /// Writes a `<pack_id>:<name>` boolean flag in [`ModStateFile`].
    SetFlag { key: String, value: bool },
    /// Writes a `<pack_id>:<name>` integer counter in [`ModStateFile`].
    SetVar { key: String, value: i64 },
    /// Queues an SFX cue ID on [`WorldSim`].
    QueueSfx { sfx_id: String },
    /// Emits a deterministic mod status/dialogue notice.
    EmitNotice { text: String },
    /// Grants gold to the party on [`WorldSim`].
    GrantGold { amount: u32 },
    /// Grants an item stack to the party inventory on [`WorldSim`].
    GrantItem { item_id: String, count: u16 },
}

impl CommandPolicy for PendulumModCommand {
    fn required_capability(&self) -> Option<&str> {
        match self {
            Self::SetFlag { .. } | Self::SetVar { .. } => Some(CAP_MOD_STATE_WRITE),
            Self::QueueSfx { .. } => Some(CAP_SIM_AUDIO),
            Self::EmitNotice { .. } => Some(CAP_SIM_DIALOGUE),
            Self::GrantGold { .. } | Self::GrantItem { .. } => Some(CAP_SIM_ECONOMY),
        }
    }

    fn state_key(&self) -> Option<&str> {
        match self {
            Self::SetFlag { key, .. } | Self::SetVar { key, .. } => Some(key.as_str()),
            _ => None,
        }
    }

    fn cross_pack_state_capability(&self) -> Option<&str> {
        match self {
            Self::SetFlag { .. } | Self::SetVar { .. } => Some(CAP_MOD_STATE_CROSS_PACK),
            _ => None,
        }
    }
}

type BattleDamageProviderFn = Arc<dyn Fn(u16, u16) -> u32 + Send + Sync>;
type ProgressionProviderFn = Arc<dyn Fn(u8, u32) -> u32 + Send + Sync>;
type AiPolicyProviderFn = Arc<dyn Fn(u32, u32) -> Option<String> + Send + Sync>;

/// Replaceable subsystem provider registered into [`ProviderRegistry`].
#[derive(Clone)]
pub enum PendulumProvider {
    /// Replaces raw physical battle damage calculation `(power, defense) -> damage`.
    BattleDamage(BattleDamageProviderFn),
    /// Sandboxed `kit-wasm` battle damage provider `(power, defense) -> damage`.
    WasmBattleDamage(Arc<WasmProviderHandle>),
    /// Replaces EXP-to-next-level calculation `(level, table_exp) -> exp`.
    Progression(ProgressionProviderFn),
    /// Sandboxed `kit-wasm` progression curve provider `(level, table_exp) -> exp`.
    WasmProgression(Arc<WasmProviderHandle>),
    /// Replaces enemy AI policy decision `(hp_pct, turn) -> Option<action>`.
    AiPolicy(AiPolicyProviderFn),
}

impl fmt::Debug for PendulumProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BattleDamage(_) => f.write_str("PendulumProvider::BattleDamage(..)"),
            Self::WasmBattleDamage(h) => f.debug_tuple("WasmBattleDamage").field(h).finish(),
            Self::Progression(_) => f.write_str("PendulumProvider::Progression(..)"),
            Self::WasmProgression(h) => f.debug_tuple("WasmProgression").field(h).finish(),
            Self::AiPolicy(_) => f.write_str("PendulumProvider::AiPolicy(..)"),
        }
    }
}

/// Error returned while initializing [`PendulumModRuntime`] from a mounted
/// [`ContentStack`].
#[derive(Debug, thiserror::Error)]
pub enum ModRuntimeInitError {
    /// Mounted pack stack failed load-order graph construction.
    #[error(transparent)]
    OrderGraph(#[from] OrderGraphError),
    /// One or more `wasm_providers` declarations failed validation/compilation.
    #[error("WASM provider initialization failed ({} issue(s))", issues.len())]
    Wasm { issues: Vec<WasmProviderIssue> },
    /// Installing compiled WASM providers into the provider registry failed.
    #[error("failed to install WASM providers ({} error(s))", errors.len())]
    Provider { errors: Vec<ProviderInstallError> },
}

/// Error returned when cloning a [`PendulumModRuntime`] would drop active
/// `kit-script` coroutine state or silently reset monotonic `CoroutineId`
/// allocation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeCloneError {
    /// Active coroutines exist in `kit-script::ScriptScheduler` (which cannot
    /// be cloned); reset transient state first or use
    /// [`PendulumModRuntime::clone_with_reset_transient`].
    #[error("cannot clone mod runtime while {active_coroutines} coroutine(s) are active")]
    ActiveCoroutines { active_coroutines: usize },
    /// Coroutines have previously been spawned in this scheduler; creating a
    /// fresh `ScriptScheduler` would silently reset monotonic `CoroutineId`
    /// allocation. Call [`PendulumModRuntime::reset_transient_state`] or
    /// [`PendulumModRuntime::clone_with_reset_transient`] explicitly instead.
    #[error(
        "cannot clone mod runtime after coroutines have been spawned without resetting transient state"
    )]
    CoroutineHistoryCannotBeCloned,
}

/// Deterministic mod runtime coordinating `kit-runtime`, `kit-script`, and
/// `kit-state` over one mounted Pendulum pack stack.
#[derive(Debug)]
pub struct PendulumModRuntime {
    order: PackOrderGraph,
    grants: BTreeMap<PackId, CapabilitySet>,
    hooks: Arc<HookRegistry<PendulumHook>>,
    providers: Arc<ProviderRegistry<PendulumProvider>>,
    commands: CommandBuffer<PendulumModCommand>,
    command_limit: usize,
    tracker: DispatchTracker,
    budget: RuntimeBudget,
    state_limits: StateLimits,
    scheduler: ScriptScheduler<PendulumScriptOp>,
    coroutines_spawned: bool,
    mod_state: ModStateFile,
    notices: Vec<String>,
}

impl PendulumModRuntime {
    /// Clones this runtime while preserving pending commands, dispatch
    /// tracker, mod state, notices, hooks, and providers.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeCloneError::ActiveCoroutines`] if any `kit-script`
    /// coroutines are currently active, or
    /// [`RuntimeCloneError::CoroutineHistoryCannotBeCloned`] if coroutines were
    /// previously spawned since the last transient reset (preventing silent
    /// `CoroutineId` sequence reset).
    pub fn try_clone(&self) -> Result<Self, RuntimeCloneError> {
        let active = self.scheduler.active_count();
        if active > 0 {
            return Err(RuntimeCloneError::ActiveCoroutines {
                active_coroutines: active,
            });
        }
        if self.coroutines_spawned {
            return Err(RuntimeCloneError::CoroutineHistoryCannotBeCloned);
        }
        Ok(Self {
            order: self.order.clone(),
            grants: self.grants.clone(),
            hooks: Arc::clone(&self.hooks),
            providers: Arc::clone(&self.providers),
            commands: self.commands.clone(),
            command_limit: self.command_limit,
            tracker: self.tracker,
            budget: self.budget,
            state_limits: self.state_limits,
            scheduler: ScriptScheduler::new(SchedulerLimits::default()),
            coroutines_spawned: false,
            mod_state: self.mod_state.clone(),
            notices: self.notices.clone(),
        })
    }

    /// Clones this runtime with an explicit reset of transient execution state
    /// (empty command queue, empty coroutine scheduler, fresh dispatch tracker,
    /// cleared notices), preserving hooks, providers, order, grants, and
    /// persistent `mod_state`.
    #[must_use]
    pub fn clone_with_reset_transient(&self) -> Self {
        Self {
            order: self.order.clone(),
            grants: self.grants.clone(),
            hooks: Arc::clone(&self.hooks),
            providers: Arc::clone(&self.providers),
            commands: CommandBuffer::new(self.command_limit),
            command_limit: self.command_limit,
            tracker: DispatchTracker::new(),
            budget: self.budget,
            state_limits: self.state_limits,
            scheduler: ScriptScheduler::new(SchedulerLimits::default()),
            coroutines_spawned: false,
            mod_state: self.mod_state.clone(),
            notices: Vec::new(),
        }
    }

    /// Clears transient execution state (active coroutines, coroutine ID
    /// history, pending commands, dispatch tracker, and transient notices)
    /// while preserving registered hooks, providers, pack order, capability
    /// grants, and persistent `mod_state`.
    pub fn reset_transient_state(&mut self) {
        self.commands.clear();
        self.tracker = DispatchTracker::new();
        self.scheduler = ScriptScheduler::new(SchedulerLimits::default());
        self.coroutines_spawned = false;
        self.notices.clear();
    }

    /// Discards all pending uncommitted commands without resetting coroutines.
    pub fn clear_pending_commands(&mut self) {
        self.commands.clear();
    }

    /// Overrides the [`StateLimits`] enforced when committing `ModStateFile`
    /// writes.
    pub fn set_state_limits(&mut self, limits: StateLimits) {
        self.state_limits = limits;
    }
    /// Builds a runtime directly from a mounted [`ContentStack`], granting each
    /// pack the intersection of `host_caps` and its declared `mod.json`
    /// capabilities, and compiling/installing any declared `wasm_providers`.
    ///
    /// # Errors
    ///
    /// Returns [`ModRuntimeInitError`] if pack ordering, WASM provider
    /// compilation/validation, or provider installation fails.
    pub fn from_content_stack(
        stack: &ContentStack,
        host_caps: &BTreeSet<String>,
    ) -> Result<Self, ModRuntimeInitError> {
        let order = PackOrderGraph::from_content(stack.content())?;
        let mut grants = BTreeMap::new();
        for pack in stack.packs() {
            grants.insert(
                pack.manifest.id.clone(),
                CapabilitySet::granted(host_caps, &pack.manifest.capabilities),
            );
        }
        let mut runtime = Self::from_order_and_grants(order, grants);
        let wasm_entries = compile_stack_wasm_providers(stack.content(), stack.packs(), host_caps)
            .map_err(|issues| ModRuntimeInitError::Wasm { issues })?;
        if !wasm_entries.is_empty() {
            runtime
                .install_providers(wasm_entries)
                .map_err(|errors| ModRuntimeInitError::Provider { errors })?;
        }
        Ok(runtime)
    }

    /// Builds a runtime from an explicit [`PackOrderGraph`] and per-pack
    /// [`CapabilitySet`] map.
    #[must_use]
    pub fn from_order_and_grants(
        order: PackOrderGraph,
        grants: BTreeMap<PackId, CapabilitySet>,
    ) -> Self {
        Self {
            order,
            grants,
            hooks: Arc::new(HookRegistry::new()),
            providers: Arc::new(ProviderRegistry::new()),
            commands: CommandBuffer::new(DEFAULT_COMMAND_LIMIT),
            command_limit: DEFAULT_COMMAND_LIMIT,
            tracker: DispatchTracker::new(),
            budget: RuntimeBudget::default(),
            state_limits: StateLimits::default(),
            scheduler: ScriptScheduler::new(SchedulerLimits::default()),
            coroutines_spawned: false,
            mod_state: ModStateFile::empty(),
            notices: Vec::new(),
        }
    }

    /// Active pack load-order graph.
    #[must_use]
    pub fn order(&self) -> &PackOrderGraph {
        &self.order
    }

    /// Effective capability set granted to `pack`.
    #[must_use]
    pub fn capabilities_for(&self, pack: &PackId) -> CapabilitySet {
        self.grants.get(pack).cloned().unwrap_or_default()
    }

    /// Sets the [`RuntimeBudget`] enforced during hook dispatch.
    pub fn set_budget(&mut self, budget: RuntimeBudget) {
        self.budget = budget;
    }

    /// Validates domain capabilities and installs hooks against [`Self::order`].
    ///
    /// # Errors
    ///
    /// Returns all [`HookInstallError`]s (missing domain capability, invalid
    /// layers, duplicate or unordered `Replace` conflicts) without mutating the
    /// active hook registry.
    pub fn install_hooks<I>(&mut self, entries: I) -> Result<(), Vec<HookInstallError>>
    where
        I: IntoIterator<Item = (HookId, HookMeta, PendulumHook)>,
    {
        let mut errors = Vec::new();
        let mut builder = HookRegistry::builder();
        for (hook_id, meta, handler) in entries {
            if let Some(req_cap) = required_hook_capability(&hook_id)
                && !self
                    .grants
                    .get(&meta.pack)
                    .is_some_and(|caps| caps.contains(req_cap))
            {
                errors.push(HookInstallError::MissingCapability {
                    hook: hook_id,
                    pack: meta.pack,
                    handler_id: meta.handler_id,
                    capability: req_cap,
                });
                continue;
            }
            builder.register(hook_id, meta, handler);
        }
        let built = builder.build(&self.order);
        if let Err(kit_errs) = built {
            errors.extend(kit_errs.into_iter().map(HookInstallError::Kit));
            return Err(errors);
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        self.hooks = Arc::new(built.expect("checked ok"));
        Ok(())
    }

    /// Validates domain capabilities, slot-variant compatibility, and ordering
    /// before installing subsystem providers against [`Self::order`].
    ///
    /// # Errors
    ///
    /// Returns all [`ProviderInstallError`]s without mutating the active
    /// provider registry.
    pub fn install_providers<I>(&mut self, entries: I) -> Result<(), Vec<ProviderInstallError>>
    where
        I: IntoIterator<Item = (ProviderSlotId, ProviderSource, PendulumProvider)>,
    {
        let mut errors = Vec::new();
        let mut builder = ProviderRegistry::builder();
        for (slot, source, provider) in entries {
            if let Some(req_cap) = required_provider_capability_for(&slot, &provider)
                && !self
                    .grants
                    .get(&source.pack)
                    .is_some_and(|caps| caps.contains(req_cap))
            {
                errors.push(ProviderInstallError::MissingCapability {
                    slot,
                    pack: source.pack,
                    provider_id: source.provider_id,
                    capability: req_cap,
                });
                continue;
            }
            if !provider_matches_slot(&slot, &provider) {
                errors.push(ProviderInstallError::SlotMismatch {
                    slot,
                    pack: source.pack,
                    provider_id: source.provider_id,
                });
                continue;
            }
            builder.register(slot, source, provider);
        }
        let built = builder.build(&self.order);
        if let Err(kit_errs) = built {
            errors.extend(kit_errs.into_iter().map(ProviderInstallError::Kit));
            return Err(errors);
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        self.providers = Arc::new(built.expect("checked ok"));
        Ok(())
    }

    /// Looks up the active winning provider for `slot`, or `None` when
    /// unoverridden (use compiled Rust defaults).
    #[must_use]
    pub fn provider(
        &self,
        slot: &ProviderSlotId,
    ) -> Option<&ProviderRegistration<PendulumProvider>> {
        self.providers.get(slot)
    }

    /// Invokes a registered `battle.damage_model` provider (Rust or sandboxed
    /// `kit-wasm`), returning `None` if unoverridden or if a WASM provider
    /// trapped/exhausted fuel (triggering clean fallback to rules/vanilla).
    #[must_use]
    pub fn battle_damage_override(&self, power: u16, defense: u16) -> Option<u32> {
        let slot = ProviderSlotId::new(PROVIDER_BATTLE_DAMAGE).ok()?;
        let reg = self.providers.get(&slot)?;
        match &reg.provider {
            PendulumProvider::BattleDamage(calc) => Some(calc(power, defense).max(1)),
            PendulumProvider::WasmBattleDamage(handle) => {
                handle.invoke_battle_damage(power, defense, &self.mod_state)
            }
            _ => None,
        }
    }

    /// Invokes a registered `progression.curve` provider (Rust or sandboxed
    /// `kit-wasm`), returning `None` if unoverridden or if a WASM provider
    /// trapped/exhausted fuel (triggering clean fallback to rules/vanilla).
    #[must_use]
    pub fn progression_exp_override(&self, level: u8, table_exp: u32) -> Option<u32> {
        let slot = ProviderSlotId::new(PROVIDER_PROGRESSION).ok()?;
        let reg = self.providers.get(&slot)?;
        match &reg.provider {
            PendulumProvider::Progression(calc) => Some(calc(level, table_exp).max(1)),
            PendulumProvider::WasmProgression(handle) => {
                handle.invoke_progression_exp(level, table_exp, &self.mod_state)
            }
            _ => None,
        }
    }

    /// Bounded deduplicated runtime notices emitted by poisoned or faulted
    /// WASM providers.
    #[must_use]
    pub fn wasm_notices(&self) -> Vec<String> {
        let mut out = Vec::new();
        for slot_name in [PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION] {
            if let Ok(slot) = ProviderSlotId::new(slot_name)
                && let Some(reg) = self.providers.get(&slot)
            {
                match &reg.provider {
                    PendulumProvider::WasmBattleDamage(h)
                    | PendulumProvider::WasmProgression(h) => out.extend(h.notices()),
                    _ => {}
                }
            }
        }
        out
    }

    /// Invokes a registered `battle.ai_policy` provider, if any.
    #[must_use]
    pub fn ai_policy_override(&self, hp_pct: u32, turn: u32) -> Option<String> {
        let slot = ProviderSlotId::new(PROVIDER_AI_POLICY).ok()?;
        let reg = self.providers.get(&slot)?;
        match &reg.provider {
            PendulumProvider::AiPolicy(calc) => calc(hp_pct, turn).filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    /// Whether any hook handlers are registered on `hook_id`.
    #[must_use]
    pub fn has_hooks_for(&self, hook_id: &HookId) -> bool {
        !self.hooks.handlers(hook_id, HookPhase::Observe).is_empty()
            || !self.hooks.handlers(hook_id, HookPhase::Before).is_empty()
            || self.hooks.replace_for(hook_id).is_some()
            || !self.hooks.handlers(hook_id, HookPhase::After).is_empty()
            || !self.hooks.handlers(hook_id, HookPhase::Register).is_empty()
    }

    /// Dispatches all `Register` phase hooks on `hook_id` transactionally
    /// (discarding staged commands if any handler fails or exceeds budget).
    ///
    /// # Errors
    ///
    /// Returns [`HookDispatchError`] on budget violation or handler error.
    pub fn dispatch_register_hooks(
        &mut self,
        hook_id: &HookId,
    ) -> Result<Vec<String>, HookDispatchError> {
        let mut staged_event = PendulumHookEvent::Register;
        let remaining_cap = self.command_limit.saturating_sub(self.commands.len());
        let mut staged_commands = CommandBuffer::new(remaining_cap);
        let grants = &self.grants;
        let hooks = &self.hooks;
        let mod_state = &self.mod_state;
        let budget = self.budget;

        let executed = self
            .tracker
            .enter(budget, |scope| {
                let mut executed = Vec::new();
                for reg in hooks.handlers(hook_id, HookPhase::Register) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext::new(
                        &reg.meta,
                        HookPhase::Register,
                        &mut staged_event,
                        false,
                        mod_state,
                        &granted,
                        scope,
                        &mut staged_commands,
                    );
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    executed.push(reg.meta.handler_id.clone());
                }
                Ok(executed)
            })
            .map_err(HookDispatchError::Budget)??;

        self.merge_staged_commands(staged_commands);
        Ok(executed)
    }

    /// Dispatches one event through `Observe -> Before -> (Replace | default_action) -> After`
    /// with transactional rollback: if any handler fails or exceeds budget,
    /// `event` and pending commands are left completely unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`HookDispatchError`] on budget violation or handler error.
    pub fn dispatch_with_default(
        &mut self,
        hook_id: &HookId,
        event: &mut PendulumHookEvent,
        default_action: impl FnOnce(&mut PendulumHookEvent),
    ) -> Result<HookDispatchOutcome, HookDispatchError> {
        let mut staged_event = event.clone();
        let remaining_cap = self.command_limit.saturating_sub(self.commands.len());
        let mut staged_commands = CommandBuffer::new(remaining_cap);
        let grants = &self.grants;
        let hooks = &self.hooks;
        let mod_state = &self.mod_state;
        let budget = self.budget;

        let outcome = self
            .tracker
            .enter(budget, |scope| {
                let mut executed_handlers = Vec::new();
                let mut canceled = false;
                let mut replaced = false;

                for reg in hooks.handlers(hook_id, HookPhase::Observe) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext::new(
                        &reg.meta,
                        HookPhase::Observe,
                        &mut staged_event,
                        false,
                        mod_state,
                        &granted,
                        scope,
                        &mut staged_commands,
                    );
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    executed_handlers.push(reg.meta.handler_id.clone());
                }

                for reg in hooks.handlers(hook_id, HookPhase::Before) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext::new(
                        &reg.meta,
                        HookPhase::Before,
                        &mut staged_event,
                        canceled,
                        mod_state,
                        &granted,
                        scope,
                        &mut staged_commands,
                    );
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    canceled = ctx.is_canceled();
                    executed_handlers.push(reg.meta.handler_id.clone());
                    if canceled {
                        return Ok(HookDispatchOutcome {
                            canceled: true,
                            replaced: false,
                            executed_handlers,
                        });
                    }
                }

                if let Some(reg) = hooks.replace_for(hook_id) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext::new(
                        &reg.meta,
                        HookPhase::Replace,
                        &mut staged_event,
                        false,
                        mod_state,
                        &granted,
                        scope,
                        &mut staged_commands,
                    );
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    replaced = true;
                    executed_handlers.push(reg.meta.handler_id.clone());
                } else {
                    default_action(&mut staged_event);
                }

                for reg in hooks.handlers(hook_id, HookPhase::After) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext::new(
                        &reg.meta,
                        HookPhase::After,
                        &mut staged_event,
                        false,
                        mod_state,
                        &granted,
                        scope,
                        &mut staged_commands,
                    );
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    executed_handlers.push(reg.meta.handler_id.clone());
                }

                Ok(HookDispatchOutcome {
                    canceled: false,
                    replaced,
                    executed_handlers,
                })
            })
            .map_err(HookDispatchError::Budget)??;

        *event = staged_event;
        self.merge_staged_commands(staged_commands);
        Ok(outcome)
    }

    /// Dispatches one event through `Observe -> Before -> Replace -> After`
    /// with a no-op default action.
    ///
    /// # Errors
    ///
    /// Returns [`HookDispatchError`] on budget violation or handler error.
    pub fn dispatch_hook(
        &mut self,
        hook_id: &HookId,
        event: &mut PendulumHookEvent,
    ) -> Result<HookDispatchOutcome, HookDispatchError> {
        self.dispatch_with_default(hook_id, event, |_| {})
    }

    fn merge_staged_commands(&mut self, mut staged: CommandBuffer<PendulumModCommand>) {
        for env in staged.drain() {
            let granted = self.capabilities_for(&env.pack);
            let _ = self
                .commands
                .push(env.layer, &env.pack, &granted, env.command);
        }
    }

    /// Directly pushes one capability-gated command into the pending command
    /// buffer on behalf of `(layer, pack)`, validating that `layer` matches
    /// `pack` in [`Self::order`].
    ///
    /// # Errors
    ///
    /// Returns [`PushCommandError::InvalidLayer`] if `(layer, pack)` does not
    /// match [`Self::order`], or [`PushCommandError::Command`] if capability,
    /// namespace, or capacity checks fail.
    pub fn push_command(
        &mut self,
        layer: usize,
        pack: &PackId,
        command: PendulumModCommand,
    ) -> Result<(), PushCommandError> {
        if self.order.pack_id(layer) != Some(pack) {
            return Err(PushCommandError::InvalidLayer {
                layer,
                pack: pack.clone(),
            });
        }
        let granted = self.capabilities_for(pack);
        self.commands
            .push(layer, pack, &granted, command)
            .map_err(PushCommandError::Command)
    }

    /// Pending queued commands not yet committed.
    #[must_use]
    pub fn pending_commands(&self) -> &[CommandEnvelope<PendulumModCommand>] {
        self.commands.entries()
    }

    /// Atomically stages and validates `SetFlag` / `SetVar` against
    /// [`StateLimits`] before draining pending commands, publishing updated
    /// [`ModStateFile`], recording `EmitNotice`, and forwarding simulation
    /// commands (`QueueSfx`, `GrantGold`, `GrantItem`) to `sim` when provided.
    ///
    /// On error, [`ModStateFile`], notices, pending commands, and `sim` remain
    /// unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] if any state key is invalid or the resulting
    /// `ModStateFile` would exceed [`StateLimits`].
    pub fn commit_commands(
        &mut self,
        sim: Option<&mut WorldSim>,
    ) -> Result<Vec<CommandEnvelope<PendulumModCommand>>, StateError> {
        if self.commands.is_empty() {
            return Ok(Vec::new());
        }
        let mut staged_state: Option<ModStateFile> = None;
        for env in self.commands.entries() {
            match &env.command {
                PendulumModCommand::SetFlag { key, value } => {
                    let parsed = StateKey::parse(key).map_err(|reason| StateError::InvalidKey {
                        key: key.clone(),
                        reason,
                    })?;
                    staged_state
                        .get_or_insert_with(|| self.mod_state.clone())
                        .set_flag(&parsed, *value);
                }
                PendulumModCommand::SetVar { key, value } => {
                    let parsed = StateKey::parse(key).map_err(|reason| StateError::InvalidKey {
                        key: key.clone(),
                        reason,
                    })?;
                    staged_state
                        .get_or_insert_with(|| self.mod_state.clone())
                        .set_var(&parsed, *value);
                }
                PendulumModCommand::EmitNotice { .. }
                | PendulumModCommand::QueueSfx { .. }
                | PendulumModCommand::GrantGold { .. }
                | PendulumModCommand::GrantItem { .. } => {}
            }
        }
        if let Some(ref staged) = staged_state {
            staged.validate(&self.state_limits)?;
        }

        let drained = self.commands.drain();
        if let Some(staged) = staged_state {
            self.mod_state = staged;
        }
        for env in &drained {
            if let PendulumModCommand::EmitNotice { text } = &env.command {
                self.notices.push(text.clone());
            }
        }
        if let Some(sim) = sim {
            sim.apply_mod_commands(&drained);
        }
        Ok(drained)
    }

    /// Spawns a validated `kit-script` coroutine owned by `(layer, owner)`.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerError`] if validation fails, `layer` does not match
    /// `owner` in [`Self::order`], or coroutine limits are exceeded.
    pub fn spawn_coroutine(
        &mut self,
        layer: usize,
        owner: PackId,
        program: Arc<ScriptProgram<PendulumScriptOp>>,
    ) -> Result<CoroutineId, SchedulerError> {
        if self.order.pack_id(layer) != Some(&owner) {
            return Err(SchedulerError::Script(kit_script::ScriptError::HostError {
                pc: 0,
                message: format!("pack `{owner}` does not match layer {layer}"),
            }));
        }
        let id = self.scheduler.spawn(layer, owner, program)?;
        self.coroutines_spawned = true;
        Ok(id)
    }

    /// Steps all active mod coroutines once in ascending [`CoroutineId`] order.
    pub fn tick_coroutines(&mut self, sim_tick: u64, budget: SchedulerBudget) -> TickReport {
        let mut host =
            PendulumScriptHost::new(&self.grants, &self.mod_state, &mut self.commands, sim_tick);
        self.scheduler.tick_all(&mut host, budget)
    }

    /// Delivers a named signal to all waiting coroutines.
    pub fn deliver_signal(
        &mut self,
        signal: &str,
        value: &ScriptVal,
        budget: ScriptBudget,
    ) -> SignalReport {
        self.scheduler.deliver_signal(signal, value, budget)
    }

    /// Resumes one coroutine waiting on an opaque host token.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerError`] if the coroutine is unknown, not waiting on
    /// `token`, or faults on resumption.
    pub fn resume_host(
        &mut self,
        id: CoroutineId,
        token: u64,
        value: ScriptVal,
        budget: ScriptBudget,
    ) -> Result<(), SchedulerError> {
        self.scheduler.resume_host(id, token, value, budget)
    }

    /// Number of currently active coroutines.
    #[must_use]
    pub fn active_coroutines(&self) -> usize {
        self.scheduler.active_count()
    }

    /// Persistent namespaced mod state (`kit-state::ModStateFile`).
    #[must_use]
    pub fn mod_state(&self) -> &ModStateFile {
        &self.mod_state
    }

    /// Mutable access to persistent mod state (for save/load integration).
    pub fn mod_state_mut(&mut self) -> &mut ModStateFile {
        &mut self.mod_state
    }

    /// Notices emitted via `PendulumModCommand::EmitNotice`.
    #[must_use]
    pub fn notices(&self) -> &[String] {
        &self.notices
    }
}
