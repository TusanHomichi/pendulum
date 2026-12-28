//! Per-call sandboxed WASM provider handle, `"pendulum"` host ABI linker, and
//! staging-time `wasmparser` export ABI verification.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex};

use kit_pack::manifest::PackId;
use kit_runtime::CapabilitySet;
use kit_state::ModStateFile;
use kit_wasm::{
    CompiledModule, HostCaller, HostLinker, WasmEngine, WasmHostTrap, WasmInstance, WasmLimits,
};
use wasmparser::{CompositeInnerType, ExternalKind, Parser, Payload, TypeRef, ValType};

use super::{WASM_HOST_MODULE, pendulum_wasm_limits};
use crate::mod_runtime::{CAP_MOD_STATE_READ, ProviderEvalOutcome, authorize_read_state_key};

const MAX_WASM_NOTICES: usize = 64;
const SLOT_KIND_BATTLE_DAMAGE: i32 = 1;
const SLOT_KIND_PROGRESSION: i32 = 2;

/// Per-call host context stored inside a fresh [`WasmInstance`] for Pendulum's
/// `"pendulum"` host ABI.
#[derive(Debug, Default)]
pub struct WasmHostCtx {
    pub(crate) arg0: i32,
    pub(crate) arg1: i32,
    pub(crate) slot_kind: i32,
    pub(crate) mod_state: Option<ModStateFile>,
}

/// Immutable verified & compiled WASM provider retained from validation
/// through runtime activation (never re-read from disk on boot).
pub struct StagedWasmProvider {
    pub(crate) engine: WasmEngine,
    pub(crate) linker: Arc<HostLinker<WasmHostCtx>>,
    pub(crate) compiled: CompiledModule,
    pub(crate) owner: PackId,
    pub(crate) layer: usize,
    pub(crate) slot_id: String,
    pub(crate) provider_id: String,
    pub(crate) export: String,
    pub(crate) call_fuel: u64,
    pub(crate) granted: CapabilitySet,
    pub(crate) reads_mod_state: bool,
}

impl fmt::Debug for StagedWasmProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedWasmProvider")
            .field("owner", &self.owner)
            .field("layer", &self.layer)
            .field("slot_id", &self.slot_id)
            .field("provider_id", &self.provider_id)
            .field("export", &self.export)
            .field("call_fuel", &self.call_fuel)
            .finish()
    }
}

#[derive(Debug, Default, Clone)]
struct WasmRuntimeState {
    poisoned: bool,
    notices: BTreeSet<String>,
}

/// Live sandboxed WASM provider bound to one Pendulum provider slot.
///
/// Shares the immutable compiled module via `Arc<StagedWasmProvider>` while
/// maintaining independent per-runtime poisoning/notices and instantiating a
/// fresh deterministic `WasmInstance` per invocation.
pub struct WasmProviderHandle {
    staged: Arc<StagedWasmProvider>,
    state: Mutex<WasmRuntimeState>,
}

impl fmt::Debug for WasmProviderHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmProviderHandle")
            .field("owner", &self.staged.owner)
            .field("layer", &self.staged.layer)
            .field("slot_id", &self.staged.slot_id)
            .field("provider_id", &self.staged.provider_id)
            .field("export", &self.staged.export)
            .field("call_fuel", &self.staged.call_fuel)
            .field("poisoned", &self.is_poisoned())
            .finish()
    }
}

impl WasmProviderHandle {
    pub(crate) fn from_staged(staged: Arc<StagedWasmProvider>) -> Arc<Self> {
        Arc::new(Self {
            staged,
            state: Mutex::new(WasmRuntimeState::default()),
        })
    }

    /// Creates an independent handle for a cloned runtime sharing the same
    /// immutable staged module. When `reset_transient` is true, poisoning and
    /// notices start clean; otherwise the current runtime's poison/notice state
    /// is snapshotted independently so future faults in one clone never affect
    /// the other.
    #[must_use]
    pub fn fork_for_clone(&self, reset_transient: bool) -> Arc<Self> {
        let cloned_state = if reset_transient {
            WasmRuntimeState::default()
        } else {
            self.state
                .lock()
                .map_or_else(|_| WasmRuntimeState::default(), |guard| guard.clone())
        };
        Arc::new(Self {
            staged: Arc::clone(&self.staged),
            state: Mutex::new(cloned_state),
        })
    }

    /// Clears transient per-runtime fault poisoning and notices (called on save
    /// load, New Game, and incompatible hot reload).
    pub fn reset_transient(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.poisoned = false;
            guard.notices.clear();
        }
    }

    /// Owning pack id of this WASM provider.
    #[must_use]
    pub fn owner(&self) -> &PackId {
        &self.staged.owner
    }

    /// Mounted load-order layer index of this WASM provider.
    #[must_use]
    pub fn layer(&self) -> usize {
        self.staged.layer
    }

    /// Provider slot id this verified handle is bound to.
    #[must_use]
    pub fn slot_id(&self) -> &str {
        &self.staged.slot_id
    }

    /// Verified provider identifier (`wasm:<module>:<export>`).
    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.staged.provider_id
    }

    /// Capability set bound into this verified WASM handle.
    #[must_use]
    pub fn granted(&self) -> &CapabilitySet {
        &self.staged.granted
    }

    /// Whether this WASM handle has been poisoned after a trap or fuel
    /// exhaustion in the owning runtime.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.state.lock().map_or(true, |guard| guard.poisoned)
    }

    /// Bounded deduplicated runtime notices recorded when this provider trapped
    /// or exhausted fuel.
    #[must_use]
    pub fn notices(&self) -> Vec<String> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |guard| guard.notices.iter().cloned().collect(),
        )
    }

    fn record_fault(&self, detail: &str) {
        if let Ok(mut guard) = self.state.lock() {
            guard.poisoned = true;
            if guard.notices.len() < MAX_WASM_NOTICES {
                guard.notices.insert(format!(
                    "wasm provider `{}` (pack `{}`) disabled after runtime fault; falling back to default: {detail}",
                    self.staged.slot_id, self.staged.owner
                ));
            }
        }
    }

    /// Invokes the WASM battle damage provider `(power, defense) -> damage`.
    /// Returns [`ProviderEvalOutcome::Faulted`] if poisoned, trapping, or out
    /// of fuel (caller falls back straight to native compiled Rust vanilla).
    #[must_use]
    pub fn invoke_battle_damage(
        &self,
        power: u16,
        defense: u16,
        mod_state: &ModStateFile,
    ) -> ProviderEvalOutcome<u32> {
        self.invoke_i32_pair(
            i32::from(power),
            i32::from(defense),
            SLOT_KIND_BATTLE_DAMAGE,
            mod_state,
            true,
        )
    }

    /// Invokes the WASM progression provider `(level, table_exp) -> exp_for_next_level`
    /// during authoritative gameplay mutations (poisoning on fault).
    #[must_use]
    pub fn invoke_progression_exp(
        &self,
        level: u8,
        table_exp: u32,
        mod_state: &ModStateFile,
    ) -> ProviderEvalOutcome<u32> {
        let clamped_table = i32::try_from(table_exp).unwrap_or(i32::MAX);
        self.invoke_i32_pair(
            i32::from(level),
            clamped_table,
            SLOT_KIND_PROGRESSION,
            mod_state,
            true,
        )
    }

    /// Read-only observational evaluation of the WASM progression provider for
    /// UI snapshots (`character_status`) and oracle checkpoints.
    ///
    /// Honors any existing gameplay poison flag, but a trap or out-of-fuel
    /// encountered during an observational query NEVER mutates `poisoned` or
    /// `notices`, keeping gameplay 100% invariant to UI or oracle inspection.
    #[must_use]
    pub fn invoke_progression_exp_observational(
        &self,
        level: u8,
        table_exp: u32,
        mod_state: &ModStateFile,
    ) -> ProviderEvalOutcome<u32> {
        let clamped_table = i32::try_from(table_exp).unwrap_or(i32::MAX);
        self.invoke_i32_pair(
            i32::from(level),
            clamped_table,
            SLOT_KIND_PROGRESSION,
            mod_state,
            false,
        )
    }

    fn invoke_i32_pair(
        &self,
        arg0: i32,
        arg1: i32,
        slot_kind: i32,
        mod_state: &ModStateFile,
        record_fault: bool,
    ) -> ProviderEvalOutcome<u32> {
        if self.is_poisoned() {
            return ProviderEvalOutcome::Faulted;
        }
        let limits = WasmLimits {
            call_fuel: self.staged.call_fuel,
            ..pendulum_wasm_limits()
        };
        let host_ctx = WasmHostCtx {
            arg0,
            arg1,
            slot_kind,
            mod_state: self.staged.reads_mod_state.then(|| mod_state.clone()),
        };
        let mut instance = match WasmInstance::instantiate(
            &self.staged.engine,
            &self.staged.compiled,
            &self.staged.linker,
            self.staged.granted.clone(),
            limits,
            host_ctx,
        ) {
            Ok(inst) => inst,
            Err(err) => {
                if record_fault {
                    self.record_fault(&err.to_string());
                }
                return ProviderEvalOutcome::Faulted;
            }
        };
        match instance.call_with_fuel::<(i32, i32), i32>(
            &self.staged.export,
            (arg0, arg1),
            self.staged.call_fuel,
        ) {
            Ok(outcome) => ProviderEvalOutcome::Value(outcome.value.max(1) as u32),
            Err(err) => {
                if record_fault {
                    self.record_fault(&err.to_string());
                }
                ProviderEvalOutcome::Faulted
            }
        }
    }
}

pub(crate) fn build_pendulum_host_linker(
    engine: &WasmEngine,
) -> Result<HostLinker<WasmHostCtx>, String> {
    let mut linker = HostLinker::<WasmHostCtx>::new(engine);

    linker
        .func_wrap(
            WASM_HOST_MODULE,
            "read_context_field",
            1,
            |caller: HostCaller<'_, WasmHostCtx>, field_id: i32| -> Result<i32, WasmHostTrap> {
                let ctx = caller.user();
                Ok(match field_id {
                    0 => ctx.arg0,
                    1 => ctx.arg1,
                    2 => ctx.slot_kind,
                    _ => 0,
                })
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap_capable(
            WASM_HOST_MODULE,
            "read_flag",
            CAP_MOD_STATE_READ,
            4,
            |mut caller: HostCaller<'_, WasmHostCtx>,
             ptr: i32,
             len: i32|
             -> Result<i32, WasmHostTrap> {
                let (Ok(ptr_u32), Ok(len_u32)) = (u32::try_from(ptr), u32::try_from(len)) else {
                    return Err(WasmHostTrap::Message(
                        "negative pointer or length in read_flag".to_owned(),
                    ));
                };
                let key = caller.read_utf8("memory", ptr_u32, len_u32)?;
                let parsed = authorize_read_state_key(caller.owner(), caller.granted(), &key)
                    .map_err(WasmHostTrap::Message)?;
                let val = caller
                    .user()
                    .mod_state
                    .as_ref()
                    .is_some_and(|st| st.flag(&parsed));
                Ok(i32::from(val))
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap_capable(
            WASM_HOST_MODULE,
            "read_var",
            CAP_MOD_STATE_READ,
            4,
            |mut caller: HostCaller<'_, WasmHostCtx>,
             ptr: i32,
             len: i32|
             -> Result<i32, WasmHostTrap> {
                let (Ok(ptr_u32), Ok(len_u32)) = (u32::try_from(ptr), u32::try_from(len)) else {
                    return Err(WasmHostTrap::Message(
                        "negative pointer or length in read_var".to_owned(),
                    ));
                };
                let key = caller.read_utf8("memory", ptr_u32, len_u32)?;
                let parsed = authorize_read_state_key(caller.owner(), caller.granted(), &key)
                    .map_err(WasmHostTrap::Message)?;
                let val = caller
                    .user()
                    .mod_state
                    .as_ref()
                    .map_or(0, |st| st.var(&parsed));
                Ok(val.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
            },
        )
        .map_err(|e| e.to_string())?;

    Ok(linker)
}

/// Verifies at staging time via `wasmparser` that `export_name` is an exported
/// function with exact ABI `(i32, i32) -> i32`, without executing guest code.
pub(crate) fn verify_export_i32_pair_abi(
    wasm_bytes: &[u8],
    export_name: &str,
) -> Result<(), String> {
    let mut types: Vec<Option<(Vec<ValType>, Vec<ValType>)>> = Vec::new();
    let mut func_type_indices: Vec<u32> = Vec::new();
    let mut found_export: Option<(ExternalKind, u32)> = None;

    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|err| format!("failed to parse WASM sections: {err}"))?;
        match payload {
            Payload::TypeSection(reader) => {
                for rec_group in reader {
                    let rec_group =
                        rec_group.map_err(|err| format!("invalid WASM type section: {err}"))?;
                    for sub_ty in rec_group.into_types() {
                        match sub_ty.composite_type.inner {
                            CompositeInnerType::Func(func_ty) => {
                                types.push(Some((
                                    func_ty.params().to_vec(),
                                    func_ty.results().to_vec(),
                                )));
                            }
                            _ => types.push(None),
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader {
                    let import =
                        import.map_err(|err| format!("invalid WASM import section: {err}"))?;
                    if let TypeRef::Func(type_idx) = import.ty {
                        func_type_indices.push(type_idx);
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for type_idx in reader {
                    let type_idx =
                        type_idx.map_err(|err| format!("invalid WASM function section: {err}"))?;
                    func_type_indices.push(type_idx);
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export =
                        export.map_err(|err| format!("invalid WASM export section: {err}"))?;
                    if export.name == export_name {
                        found_export = Some((export.kind, export.index));
                    }
                }
            }
            _ => {}
        }
    }

    let Some((kind, idx)) = found_export else {
        return Err(format!("module does not export function `{export_name}`"));
    };
    if kind != ExternalKind::Func {
        return Err(format!(
            "export `{export_name}` must be a function, found {kind:?}"
        ));
    }
    let Some(&type_idx) = func_type_indices.get(idx as usize) else {
        return Err(format!(
            "export `{export_name}` references out-of-range function index {idx}"
        ));
    };
    let Some(Some((params, results))) = types.get(type_idx as usize) else {
        return Err(format!(
            "export `{export_name}` does not resolve to a valid function signature"
        ));
    };
    let expected_params = [ValType::I32, ValType::I32];
    let expected_results = [ValType::I32];
    if params.as_slice() != expected_params || results.as_slice() != expected_results {
        return Err(format!(
            "export `{export_name}` has signature ({params:?}) -> ({results:?}); expected ([I32, I32]) -> ([I32])"
        ));
    }
    Ok(())
}
