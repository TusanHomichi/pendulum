//! Sealed hook execution context, 5-phase dispatch types, and registration
//! authorization helpers for Pendulum's mod runtime.

use std::fmt;
use std::sync::Arc;

use kit_pack::manifest::PackId;
use kit_runtime::{
    CapabilitySet, CommandBuffer, CommandError, DispatchScope, HookError, HookId, HookMeta,
    HookPhase, ProviderError, ProviderSlotId, RuntimeBudgetError,
};
use kit_state::{ModStateFile, StateKey};

use super::{
    CAP_MOD_STATE_CROSS_PACK, CAP_MOD_STATE_READ, CAP_MOD_STATE_READ_ANY, CAP_SIM_BATTLE,
    CAP_SIM_FIELD, CAP_SIM_PROGRESSION, PROVIDER_AI_POLICY, PROVIDER_BATTLE_DAMAGE,
    PROVIDER_PROGRESSION, PendulumModCommand, PendulumProvider,
};
use crate::wasm_providers::{CAP_WASM_BATTLE, CAP_WASM_PROGRESSION};

/// Shared read authorization for `<pack_id>:<name>` mod state keys across both
/// hook contexts and `kit-script` coroutines.
pub(crate) fn authorize_read_state_key(
    owner: &PackId,
    granted: &CapabilitySet,
    key: &str,
) -> Result<StateKey, String> {
    if !granted.contains(CAP_MOD_STATE_READ) {
        return Err(format!(
            "pack `{owner}` lacks required capability `{CAP_MOD_STATE_READ}`"
        ));
    }
    let parsed = StateKey::parse(key).map_err(|err| format!("invalid state key `{key}`: {err}"))?;
    if parsed.pack_id() != owner.as_str()
        && !granted.contains(CAP_MOD_STATE_READ_ANY)
        && !granted.contains(CAP_MOD_STATE_CROSS_PACK)
    {
        return Err(format!(
            "pack `{owner}` cannot read foreign state namespace `{}` (`{key}`)",
            parsed.pack_id()
        ));
    }
    Ok(parsed)
}

/// Capability required to register a hook on `hook_id`.
#[must_use]
pub fn required_hook_capability(hook_id: &HookId) -> Option<&'static str> {
    let s = hook_id.as_str();
    if s.starts_with("battle.") {
        Some(CAP_SIM_BATTLE)
    } else if s.starts_with("field.") {
        Some(CAP_SIM_FIELD)
    } else if s.starts_with("progression.") {
        Some(CAP_SIM_PROGRESSION)
    } else {
        None
    }
}

/// Capability required to register a subsystem provider on `slot`.
#[must_use]
pub fn required_provider_capability(slot: &ProviderSlotId) -> Option<&'static str> {
    let s = slot.as_str();
    if s.starts_with("battle.") {
        Some(CAP_SIM_BATTLE)
    } else if s.starts_with("progression.") {
        Some(CAP_SIM_PROGRESSION)
    } else if s.starts_with("field.") {
        Some(CAP_SIM_FIELD)
    } else {
        None
    }
}

/// Capability required to register `provider` on `slot`.
#[must_use]
pub fn required_provider_capability_for(
    slot: &ProviderSlotId,
    provider: &PendulumProvider,
) -> Option<&'static str> {
    match provider {
        PendulumProvider::WasmBattleDamage(_) => Some(CAP_WASM_BATTLE),
        PendulumProvider::WasmProgression(_) => Some(CAP_WASM_PROGRESSION),
        _ => required_provider_capability(slot),
    }
}

/// Whether `provider`'s concrete enum variant matches `slot`.
#[must_use]
pub fn provider_matches_slot(slot: &ProviderSlotId, provider: &PendulumProvider) -> bool {
    matches!(
        (slot.as_str(), provider),
        (
            PROVIDER_BATTLE_DAMAGE,
            PendulumProvider::BattleDamage(_) | PendulumProvider::WasmBattleDamage(_)
        ) | (PROVIDER_AI_POLICY, PendulumProvider::AiPolicy(_))
            | (
                PROVIDER_PROGRESSION,
                PendulumProvider::Progression(_) | PendulumProvider::WasmProgression(_)
            )
    )
}

/// Typed event payload dispatched through Pendulum's 5-phase [`kit_runtime::HookRegistry`].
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

/// Sealed execution context passed to each [`PendulumHook`] callback.
///
/// All internal handles (`meta`, `phase`, `event`, `scope`, `commands`,
/// `mod_state`) are private so callbacks cannot bypass `Observe`-phase
/// immutability, capability gates, or `<pack_id>:` namespace isolation.
pub struct PendulumHookContext<'a, 's> {
    meta: &'a HookMeta,
    phase: HookPhase,
    event: &'a mut PendulumHookEvent,
    canceled: bool,
    mod_state: &'a ModStateFile,
    granted: &'a CapabilitySet,
    scope: &'a mut DispatchScope<'s>,
    commands: &'a mut CommandBuffer<PendulumModCommand>,
}

impl<'a, 's> PendulumHookContext<'a, 's> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        meta: &'a HookMeta,
        phase: HookPhase,
        event: &'a mut PendulumHookEvent,
        canceled: bool,
        mod_state: &'a ModStateFile,
        granted: &'a CapabilitySet,
        scope: &'a mut DispatchScope<'s>,
        commands: &'a mut CommandBuffer<PendulumModCommand>,
    ) -> Self {
        Self {
            meta,
            phase,
            event,
            canceled,
            mod_state,
            granted,
            scope,
            commands,
        }
    }

    /// Active execution phase of this hook callback.
    #[must_use]
    pub const fn phase(&self) -> HookPhase {
        self.phase
    }

    /// Authoritative provenance metadata for the currently executing hook.
    #[must_use]
    pub const fn meta(&self) -> &HookMeta {
        self.meta
    }

    /// Read-only view of the dispatched event payload.
    #[must_use]
    pub fn event(&self) -> &PendulumHookEvent {
        self.event
    }

    /// Whether a `Before` hook has canceled default execution.
    #[must_use]
    pub const fn is_canceled(&self) -> bool {
        self.canceled
    }

    /// Mutable access to the dispatched event payload.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError::MissingCapability`] if called during
    /// [`HookPhase::Observe`].
    pub fn event_mut(&mut self) -> Result<&mut PendulumHookEvent, CommandError> {
        if self.phase == HookPhase::Observe {
            return Err(CommandError::MissingCapability {
                pack: self.meta.pack.clone(),
                capability: "hook.mutate_outside_observe".to_owned(),
            });
        }
        Ok(self.event)
    }

    /// Cancels default execution and subsequent `Replace`/`After` phases.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError::MissingCapability`] if called outside
    /// [`HookPhase::Before`].
    pub fn cancel(&mut self) -> Result<(), CommandError> {
        if self.phase != HookPhase::Before {
            return Err(CommandError::MissingCapability {
                pack: self.meta.pack.clone(),
                capability: "hook.cancel_in_before_only".to_owned(),
            });
        }
        self.canceled = true;
        Ok(())
    }

    /// Emits a capability-gated, namespace-checked command on behalf of the
    /// currently executing hook's authoritative `(layer, pack)`.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] if called during [`HookPhase::Observe`], if the
    /// pack lacks the required capability, attempts to write a foreign
    /// `<pack_id>:` namespace, or exceeds buffer / per-event command limits.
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

    /// Reads a `<pack_id>:<name>` flag from mod state, enforcing
    /// [`CAP_MOD_STATE_READ`] and own-namespace isolation (unless
    /// [`CAP_MOD_STATE_READ_ANY`] or [`CAP_MOD_STATE_CROSS_PACK`] is granted).
    ///
    /// # Errors
    ///
    /// Returns a human-readable authorization or key-validation error.
    pub fn read_mod_flag(&self, key: &str) -> Result<bool, String> {
        let parsed = authorize_read_state_key(&self.meta.pack, self.granted, key)?;
        Ok(self.mod_state.flag(&parsed))
    }

    /// Reads a `<pack_id>:<name>` variable from mod state, enforcing
    /// [`CAP_MOD_STATE_READ`] and own-namespace isolation (unless
    /// [`CAP_MOD_STATE_READ_ANY`] or [`CAP_MOD_STATE_CROSS_PACK`] is granted).
    ///
    /// # Errors
    ///
    /// Returns a human-readable authorization or key-validation error.
    pub fn read_mod_var(&self, key: &str) -> Result<i64, String> {
        let parsed = authorize_read_state_key(&self.meta.pack, self.granted, key)?;
        Ok(self.mod_state.var(&parsed))
    }
}

type HookCallback =
    Arc<dyn for<'a, 's> Fn(&mut PendulumHookContext<'a, 's>) -> Result<(), String> + Send + Sync>;

/// Deterministic hook callback stored inside [`kit_runtime::HookRegistry`].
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

    pub(crate) fn call(&self, ctx: &mut PendulumHookContext<'_, '_>) -> Result<(), String> {
        (self.0)(ctx)
    }
}

impl fmt::Debug for PendulumHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendulumHook(..)")
    }
}

/// Outcome of one 5-phase hook dispatch invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDispatchOutcome {
    /// Whether a `Before` hook canceled default execution.
    pub canceled: bool,
    /// Whether a `Replace` hook ran instead of the default Rust implementation.
    pub replaced: bool,
    /// Ordered handler IDs that executed during this dispatch.
    pub executed_handlers: Vec<String>,
}

/// Failure installing hooks into [`super::PendulumModRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookInstallError {
    /// Pack lacked the required capability for this hook domain.
    MissingCapability {
        hook: HookId,
        pack: PackId,
        handler_id: String,
        capability: &'static str,
    },
    /// Underlying `kit-runtime` hook registry error (invalid layer, conflict, duplicate).
    Kit(HookError),
}

impl fmt::Display for HookInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCapability {
                hook,
                pack,
                handler_id,
                capability,
            } => write!(
                f,
                "pack `{pack}` lacks required capability `{capability}` to register hook `{handler_id}` on `{hook}`"
            ),
            Self::Kit(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for HookInstallError {}

/// Failure installing subsystem providers into [`super::PendulumModRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderInstallError {
    /// Pack lacked the required capability for this provider slot.
    MissingCapability {
        slot: ProviderSlotId,
        pack: PackId,
        provider_id: String,
        capability: &'static str,
    },
    /// Provider variant did not match the declared subsystem slot.
    SlotMismatch {
        slot: ProviderSlotId,
        pack: PackId,
        provider_id: String,
    },
    /// Underlying `kit-runtime` provider registry error.
    Kit(ProviderError),
}

impl fmt::Display for ProviderInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCapability {
                slot,
                pack,
                provider_id,
                capability,
            } => write!(
                f,
                "pack `{pack}` lacks required capability `{capability}` to register provider `{provider_id}` on `{slot}`"
            ),
            Self::SlotMismatch {
                slot,
                pack,
                provider_id,
            } => write!(
                f,
                "provider `{provider_id}` in pack `{pack}` does not match slot `{slot}`"
            ),
            Self::Kit(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ProviderInstallError {}

/// Failure dispatching a hook through [`super::PendulumModRuntime`].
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

/// Failure pushing a direct command into [`super::PendulumModRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushCommandError {
    /// Supplied `(layer, pack)` does not match the active [`kit_runtime::PackOrderGraph`].
    InvalidLayer { layer: usize, pack: PackId },
    /// Command policy or buffer check failed.
    Command(CommandError),
}

impl fmt::Display for PushCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLayer { layer, pack } => {
                write!(f, "pack `{pack}` does not match mounted layer {layer}")
            }
            Self::Command(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PushCommandError {}
