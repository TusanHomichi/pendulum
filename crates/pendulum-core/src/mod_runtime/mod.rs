//! Deterministic mod runtime composition for Pendulum (`kit-runtime`,
//! `kit-script`, and `kit-state`).
//!
//! Bridges mounted `kit-pack` load order (`PackOrderGraph`) to:
//! - 5-phase ordered event hooks (`HookRegistry` + `DispatchTracker`),
//! - replaceable subsystem providers (`ProviderRegistry`),
//! - capability-gated, `<pack_id>:`-namespaced commands (`CommandBuffer` +
//!   `CapabilitySet`),
//! - persistent namespaced mod state (`kit_state::ModStateFile`), and
//! - deterministic cooperative mod coroutines (`ScriptScheduler` +
//!   [`PendulumScriptOp`]).

mod script_host;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandEnvelope, CommandError, CommandPolicy, DispatchScope,
    DispatchTracker, HookError, HookId, HookMeta, HookPhase, HookRegistry, OrderGraphError,
    PackOrderGraph, ProviderError, ProviderRegistration, ProviderRegistry, ProviderSlotId,
    ProviderSource, RuntimeBudget, RuntimeBudgetError,
};
use kit_script::{
    CoroutineId, SchedulerBudget, SchedulerError, SchedulerLimits, ScriptBudget, ScriptProgram,
    ScriptScheduler, ScriptVal, SignalReport, TickReport,
};
use kit_state::{ModStateFile, StateError, StateKey};

use crate::sim::WorldSim;
use crate::vfs::ContentStack;

pub use script_host::{PendulumScriptHost, PendulumScriptOp};

/// Capability required to read namespaced `<pack_id>:` mod state.
pub const CAP_MOD_STATE_READ: &str = "mod_state.read";
/// Capability required to write namespaced `<pack_id>:` mod state.
pub const CAP_MOD_STATE_WRITE: &str = "mod_state.write";
/// Opt-in capability permitting writes to another pack's `<pack_id>:` namespace.
pub const CAP_MOD_STATE_CROSS_PACK: &str = "mod_state.cross_pack";
/// Capability required to emit in-game notices / dialogue banners from hooks or scripts.
pub const CAP_SIM_DIALOGUE: &str = "sim.dialogue";
/// Capability required to queue SFX cues from hooks or scripts.
pub const CAP_SIM_AUDIO: &str = "sim.audio";
/// Capability required to grant gold or items from hooks or scripts.
pub const CAP_SIM_ECONOMY: &str = "sim.economy";
/// Capability required to register battle-modifying hooks or commands.
pub const CAP_SIM_BATTLE: &str = "sim.battle";

/// Default host capabilities offered by Pendulum to packs declaring them in `mod.json`.
///
/// `CAP_MOD_STATE_CROSS_PACK` is intentionally excluded by default so mods stay
/// isolated to their own `<pack_id>:` state namespace unless explicitly opted in.
#[must_use]
pub fn pendulum_host_capabilities() -> BTreeSet<String> {
    [
        CAP_MOD_STATE_READ,
        CAP_MOD_STATE_WRITE,
        CAP_SIM_DIALOGUE,
        CAP_SIM_AUDIO,
        CAP_SIM_ECONOMY,
        CAP_SIM_BATTLE,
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

/// Typed event payload dispatched through Pendulum's 5-phase [`HookRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendulumHookEvent {
    /// Startup / mount-time registration event.
    Register,
    /// One 60Hz field tick.
    FieldTick { tick: u64 },
    /// Entered a map.
    MapEnter { map_id: String },
    /// A battle started.
    BattleStart { encounter_id: String },
    /// A combatant's battle turn.
    BattleTurn { turn_counter: u32, actor_id: String },
    /// Physical or tech battle damage calculation (handlers in `Before` /
    /// `Replace` may adjust `damage`).
    BattleDamage {
        attacker_id: String,
        target_id: String,
        damage: u32,
    },
    /// Battle victory reward distribution (handlers may adjust `exp` / `gold`).
    BattleVictory { exp: u32, gold: u32 },
}

/// Execution context passed to each [`PendulumHook`] callback during dispatch.
pub struct PendulumHookContext<'a, 's> {
    /// Authoritative provenance metadata for the currently executing hook.
    pub meta: &'a HookMeta,
    /// Active phase of the current hook.
    pub phase: HookPhase,
    /// Mutable event payload (read-only by convention during `Observe`).
    pub event: &'a mut PendulumHookEvent,
    /// Set by `Before` handlers to cancel default execution and `Replace`/`After`.
    pub vetoed: bool,
    /// Read-only view of persistent mod state.
    pub mod_state: &'a ModStateFile,
    granted: &'a CapabilitySet,
    scope: &'a mut DispatchScope<'s>,
    commands: &'a mut CommandBuffer<PendulumModCommand>,
}

impl PendulumHookContext<'_, '_> {
    /// Emits a capability-gated, namespace-checked command on behalf of the
    /// currently executing hook's authoritative `(layer, pack)`.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] if the pack lacks the required capability,
    /// attempts to write a foreign `<pack_id>:` namespace, or exceeds buffer /
    /// per-event command limits.
    pub fn emit(&mut self, command: PendulumModCommand) -> Result<(), CommandError> {
        if self.phase == HookPhase::Observe {
            return Err(CommandError::MissingCapability {
                pack: self.meta.pack.clone(),
                capability: "hook.mutate_outside_observe".to_owned(),
            });
        }
        self.scope.push_command(
            self.commands,
            self.meta.layer,
            &self.meta.pack,
            self.granted,
            command,
        )
    }

    /// Reads a `<pack_id>:<name>` flag from mod state, returning `false` if unset.
    #[must_use]
    pub fn flag(&self, key: &StateKey) -> bool {
        self.mod_state.flag(key)
    }

    /// Reads a `<pack_id>:<name>` variable from mod state, returning `0` if unset.
    #[must_use]
    pub fn var(&self, key: &StateKey) -> i64 {
        self.mod_state.var(key)
    }
}

type HookCallback =
    Arc<dyn for<'a, 's> Fn(&mut PendulumHookContext<'a, 's>) -> Result<(), String> + Send + Sync>;

/// Deterministic hook callback stored inside [`HookRegistry`].
#[derive(Clone)]
pub struct PendulumHook(HookCallback);

impl PendulumHook {
    /// Wraps a `Send + Sync` closure as a [`PendulumHook`].
    #[must_use]
    pub fn new(
        f: impl for<'a, 's> Fn(&mut PendulumHookContext<'a, 's>) -> Result<(), String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(f))
    }

    fn call(&self, ctx: &mut PendulumHookContext<'_, '_>) -> Result<(), String> {
        (self.0)(ctx)
    }
}

impl fmt::Debug for PendulumHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendulumHook(..)")
    }
}

/// Outcome of one 5-phase [`PendulumModRuntime::dispatch_hook`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDispatchOutcome {
    /// Whether a `Before` hook vetoed default execution.
    pub vetoed: bool,
    /// Whether a `Replace` hook ran instead of the default Rust implementation.
    pub replaced: bool,
    /// Ordered handler IDs that executed during this dispatch.
    pub executed_handlers: Vec<String>,
}

/// Failure dispatching a hook through [`PendulumModRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDispatchError {
    /// Budget exceeded (re-entry depth or hooks per event).
    Budget(RuntimeBudgetError),
    /// A hook callback returned an error.
    Handler {
        pack: PackId,
        handler_id: String,
        message: String,
    },
}

impl fmt::Display for HookDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Budget(err) => write!(f, "{err}"),
            Self::Handler {
                pack,
                handler_id,
                message,
            } => write!(f, "hook `{handler_id}` in pack `{pack}` failed: {message}"),
        }
    }
}

impl std::error::Error for HookDispatchError {}

type BattleDamageProviderFn = Arc<dyn Fn(u16, u16) -> u32 + Send + Sync>;
type ProgressionProviderFn = Arc<dyn Fn(u8, u32) -> u32 + Send + Sync>;
type AiPolicyProviderFn = Arc<dyn Fn(u32, u32) -> Option<String> + Send + Sync>;

/// Replaceable subsystem provider registered into [`ProviderRegistry`].
#[derive(Clone)]
pub enum PendulumProvider {
    /// Replaces raw physical battle damage calculation `(power, defense) -> damage`.
    BattleDamage(BattleDamageProviderFn),
    /// Replaces EXP-to-next-level calculation `(level, table_exp) -> exp`.
    Progression(ProgressionProviderFn),
    /// Replaces enemy AI policy decision `(hp_pct, turn) -> Option<action>`.
    AiPolicy(AiPolicyProviderFn),
}

impl fmt::Debug for PendulumProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BattleDamage(_) => f.write_str("PendulumProvider::BattleDamage(..)"),
            Self::Progression(_) => f.write_str("PendulumProvider::Progression(..)"),
            Self::AiPolicy(_) => f.write_str("PendulumProvider::AiPolicy(..)"),
        }
    }
}

/// Deterministic mod runtime coordinating `kit-runtime`, `kit-script`, and
/// `kit-state` over one mounted Pendulum pack stack.
#[derive(Debug)]
pub struct PendulumModRuntime {
    order: PackOrderGraph,
    grants: BTreeMap<PackId, CapabilitySet>,
    hooks: HookRegistry<PendulumHook>,
    providers: ProviderRegistry<PendulumProvider>,
    commands: CommandBuffer<PendulumModCommand>,
    tracker: DispatchTracker,
    budget: RuntimeBudget,
    scheduler: ScriptScheduler<PendulumScriptOp>,
    mod_state: ModStateFile,
    notices: Vec<String>,
}

impl PendulumModRuntime {
    /// Builds a runtime directly from a mounted [`ContentStack`], granting each
    /// pack the intersection of `host_caps` and its declared `mod.json`
    /// capabilities.
    ///
    /// # Errors
    ///
    /// Returns [`OrderGraphError`] if the mounted stack contains duplicate pack IDs.
    pub fn from_content_stack(
        stack: &ContentStack,
        host_caps: &BTreeSet<String>,
    ) -> Result<Self, OrderGraphError> {
        let order = PackOrderGraph::from_content(stack.content())?;
        let mut grants = BTreeMap::new();
        for pack in stack.packs() {
            grants.insert(
                pack.manifest.id.clone(),
                CapabilitySet::granted(host_caps, &pack.manifest.capabilities),
            );
        }
        Ok(Self::from_order_and_grants(order, grants))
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
            hooks: HookRegistry::new(),
            providers: ProviderRegistry::new(),
            commands: CommandBuffer::new(256),
            tracker: DispatchTracker::new(),
            budget: RuntimeBudget::default(),
            scheduler: ScriptScheduler::new(SchedulerLimits::default()),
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

    /// Validates and installs a set of hooks against [`Self::order`].
    ///
    /// # Errors
    ///
    /// Returns all [`HookError`]s (invalid layers, duplicate or unordered
    /// `Replace` conflicts).
    pub fn install_hooks<I>(&mut self, entries: I) -> Result<(), Vec<HookError>>
    where
        I: IntoIterator<Item = (HookId, HookMeta, PendulumHook)>,
    {
        let mut builder = HookRegistry::builder();
        for (hook_id, meta, handler) in entries {
            builder.register(hook_id, meta, handler);
        }
        self.hooks = builder.build(&self.order)?;
        Ok(())
    }

    /// Validates and installs a set of subsystem providers against [`Self::order`].
    ///
    /// # Errors
    ///
    /// Returns all [`ProviderError`]s (invalid layers, duplicates, or unordered
    /// overlay conflicts).
    pub fn install_providers<I>(&mut self, entries: I) -> Result<(), Vec<ProviderError>>
    where
        I: IntoIterator<Item = (ProviderSlotId, ProviderSource, PendulumProvider)>,
    {
        let mut builder = ProviderRegistry::builder();
        for (slot, source, provider) in entries {
            builder.register(slot, source, provider);
        }
        self.providers = builder.build(&self.order)?;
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

    /// Dispatches all `Register` phase hooks on `hook_id`.
    ///
    /// # Errors
    ///
    /// Returns [`HookDispatchError`] on budget violation or handler error.
    pub fn dispatch_register_hooks(
        &mut self,
        hook_id: &HookId,
    ) -> Result<Vec<String>, HookDispatchError> {
        let mut event = PendulumHookEvent::Register;
        let grants = &self.grants;
        let hooks = &self.hooks;
        let mod_state = &self.mod_state;
        let commands = &mut self.commands;
        let budget = self.budget;

        self.tracker
            .enter(budget, |scope| {
                let mut executed = Vec::new();
                for reg in hooks.handlers(hook_id, HookPhase::Register) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext {
                        meta: &reg.meta,
                        phase: HookPhase::Register,
                        event: &mut event,
                        vetoed: false,
                        mod_state,
                        granted: &granted,
                        scope,
                        commands,
                    };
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
            .map_err(HookDispatchError::Budget)?
    }

    /// Dispatches one event through `Observe -> Before -> Replace -> After`.
    ///
    /// # Errors
    ///
    /// Returns [`HookDispatchError`] on budget violation or handler error.
    pub fn dispatch_hook(
        &mut self,
        hook_id: &HookId,
        event: &mut PendulumHookEvent,
    ) -> Result<HookDispatchOutcome, HookDispatchError> {
        let grants = &self.grants;
        let hooks = &self.hooks;
        let mod_state = &self.mod_state;
        let commands = &mut self.commands;
        let budget = self.budget;

        self.tracker
            .enter(budget, |scope| {
                let mut executed_handlers = Vec::new();
                let mut vetoed = false;
                let mut replaced = false;

                for reg in hooks.handlers(hook_id, HookPhase::Observe) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext {
                        meta: &reg.meta,
                        phase: HookPhase::Observe,
                        event,
                        vetoed: false,
                        mod_state,
                        granted: &granted,
                        scope,
                        commands,
                    };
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
                    let mut ctx = PendulumHookContext {
                        meta: &reg.meta,
                        phase: HookPhase::Before,
                        event,
                        vetoed,
                        mod_state,
                        granted: &granted,
                        scope,
                        commands,
                    };
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    vetoed = ctx.vetoed;
                    executed_handlers.push(reg.meta.handler_id.clone());
                    if vetoed {
                        return Ok(HookDispatchOutcome {
                            vetoed: true,
                            replaced: false,
                            executed_handlers,
                        });
                    }
                }

                if let Some(reg) = hooks.replace_for(hook_id) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext {
                        meta: &reg.meta,
                        phase: HookPhase::Replace,
                        event,
                        vetoed: false,
                        mod_state,
                        granted: &granted,
                        scope,
                        commands,
                    };
                    reg.handler
                        .call(&mut ctx)
                        .map_err(|message| HookDispatchError::Handler {
                            pack: reg.meta.pack.clone(),
                            handler_id: reg.meta.handler_id.clone(),
                            message,
                        })?;
                    replaced = true;
                    executed_handlers.push(reg.meta.handler_id.clone());
                }

                for reg in hooks.handlers(hook_id, HookPhase::After) {
                    scope.record_hook().map_err(HookDispatchError::Budget)?;
                    let granted = grants.get(&reg.meta.pack).cloned().unwrap_or_default();
                    let mut ctx = PendulumHookContext {
                        meta: &reg.meta,
                        phase: HookPhase::After,
                        event,
                        vetoed: false,
                        mod_state,
                        granted: &granted,
                        scope,
                        commands,
                    };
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
                    vetoed: false,
                    replaced,
                    executed_handlers,
                })
            })
            .map_err(HookDispatchError::Budget)?
    }

    /// Directly pushes one capability-gated command into the pending command
    /// buffer on behalf of `(layer, pack)`.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] if capability, namespace, or capacity checks fail.
    pub fn push_command(
        &mut self,
        layer: usize,
        pack: &PackId,
        command: PendulumModCommand,
    ) -> Result<(), CommandError> {
        let granted = self.capabilities_for(pack);
        self.commands.push(layer, pack, &granted, command)
    }

    /// Pending queued commands not yet committed.
    #[must_use]
    pub fn pending_commands(&self) -> &[CommandEnvelope<PendulumModCommand>] {
        self.commands.entries()
    }

    /// Atomically drains pending commands, applies `SetFlag` / `SetVar` to
    /// [`ModStateFile`], records `EmitNotice`, and forwards simulation commands
    /// (`QueueSfx`, `GrantGold`, `GrantItem`) to `sim` when provided.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] if any state key is invalid.
    pub fn commit_commands(
        &mut self,
        sim: Option<&mut WorldSim>,
    ) -> Result<Vec<CommandEnvelope<PendulumModCommand>>, StateError> {
        let drained = self.commands.drain();
        for env in &drained {
            match &env.command {
                PendulumModCommand::SetFlag { key, value } => {
                    let parsed = StateKey::parse(key).map_err(|reason| StateError::InvalidKey {
                        key: key.clone(),
                        reason,
                    })?;
                    self.mod_state.set_flag(&parsed, *value);
                }
                PendulumModCommand::SetVar { key, value } => {
                    let parsed = StateKey::parse(key).map_err(|reason| StateError::InvalidKey {
                        key: key.clone(),
                        reason,
                    })?;
                    self.mod_state.set_var(&parsed, *value);
                }
                PendulumModCommand::EmitNotice { text } => {
                    self.notices.push(text.clone());
                }
                PendulumModCommand::QueueSfx { .. }
                | PendulumModCommand::GrantGold { .. }
                | PendulumModCommand::GrantItem { .. } => {}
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
        self.scheduler.spawn(layer, owner, program)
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
