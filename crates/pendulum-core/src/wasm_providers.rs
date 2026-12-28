//! Phase 3 (`kit-wasm`): sandboxed, deterministic WebAssembly providers for
//! replaceable battle-damage and progression subsystems.
//!
//! Packs declare WASM providers inside `rules/*.json` (`wasm_providers` map):
//!
//! ```json
//! {
//!   "wasm_providers": {
//!     "battle.damage_model": {
//!       "module": "wasm/custom_damage.wasm",
//!       "export": "physical_damage",
//!       "call_fuel": 25000
//!     }
//!   }
//! }
//! ```
//!
//! Security & determinism invariants enforced fail-closed at mount/validate time:
//! - **Single-owner executable provenance:** every field (`module`, `export`,
//!   `call_fuel`) of a `wasm_providers[slot]` entry must come from a single pack
//!   layer (no partial cross-pack field hijacking).
//! - **Strict owner-asset binding:** the referenced `.wasm` asset MUST be
//!   supplied by the exact same pack layer that declared the provider (no
//!   cross-pack asset shadowing or hijacking).
//! - **Capability gating:** `battle.damage_model` requires `wasm_battle` and
//!   `progression.curve` requires `wasm_progression` in `mod.json` `capabilities`.
//! - **Semantic conflict classification:** cross-overlay claims on the same
//!   provider slot require explicit `load_after` ordering; unordered claims fail.
//! - **Deterministic sandbox:** no floats, no `start` function, no WASI,
//!   allowlisted `"pendulum"` import namespace, mandatory non-zero host call
//!   fuel costs, bounded memory/fuel/IO, and fail-closed trap poisoning with
//!   bounded deduplicated runtime notices and safe fallback to vanilla defaults.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use kit_diag::suggest::closest;
use kit_pack::error::Seg;
use kit_pack::key::Key;
use kit_pack::loader::{Content, FileRole, SemanticClaim};
use kit_pack::manifest::PackId;
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use kit_runtime::{CapabilitySet, ProviderSlotId, ProviderSource};
use kit_state::ModStateFile;
use kit_wasm::{
    HostCaller, HostLinker, WasmEngine, WasmHostTrap, WasmInstance, WasmLimits, WasmPolicy,
};
use pendulum_schema::RulesFileDef;

use crate::mod_runtime::{
    CAP_MOD_STATE_READ, PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION, PendulumProvider,
    authorize_read_state_key,
};
use crate::vfs::{MountedPack, family_docs};

/// Capability required to register a WASM provider for `battle.damage_model`.
pub const CAP_WASM_BATTLE: &str = "wasm_battle";
/// Capability required to register a WASM provider for `progression.curve`.
pub const CAP_WASM_PROGRESSION: &str = "wasm_progression";
/// Sole allowlisted WASM host import namespace for Pendulum mods.
pub const WASM_HOST_MODULE: &str = "pendulum";

const MAX_WASM_NOTICES: usize = 64;
const SLOT_KIND_BATTLE_DAMAGE: i32 = 1;
const SLOT_KIND_PROGRESSION: i32 = 2;

const KNOWN_WASM_SLOTS: &[&str] = &[PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION];

/// Returns Pendulum's deterministic [`WasmPolicy`]: no floats, no `start` fn,
/// no WASI, allowlisted `"pendulum"` host import namespace.
#[must_use]
pub fn pendulum_wasm_policy() -> WasmPolicy {
    WasmPolicy::default().allow_import_module(WASM_HOST_MODULE)
}

/// Returns Pendulum's default per-instance [`WasmLimits`].
#[must_use]
pub fn pendulum_wasm_limits() -> WasmLimits {
    WasmLimits::default()
}

/// Required `mod.json` capability for a WASM provider on `slot_id`.
#[must_use]
pub fn required_wasm_provider_capability(slot_id: &str) -> Option<&'static str> {
    match slot_id {
        PROVIDER_BATTLE_DAMAGE => Some(CAP_WASM_BATTLE),
        PROVIDER_PROGRESSION => Some(CAP_WASM_PROGRESSION),
        _ => None,
    }
}

/// One validation, provenance, capability, conflict, or compilation failure on
/// a pack's `rules/*.json` `wasm_providers` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmProviderIssue {
    /// Diagnostic code (e.g. `"vfs.wasm"`, `"vfs.conflict"`, `"vfs.duplicate_id"`).
    pub code: &'static str,
    /// Logical `rules/<name>.json` document path, when attributed to a file.
    pub doc: Option<String>,
    /// Winning layer index (0 = root, 1+ = overlays) responsible for this issue.
    pub layer: Option<usize>,
    /// Human-readable error message.
    pub message: String,
}

/// Per-call host context stored inside [`WasmInstance`] for Pendulum's
/// `"pendulum"` host ABI.
#[derive(Debug, Default)]
pub struct WasmHostCtx {
    arg0: i32,
    arg1: i32,
    slot_kind: i32,
    mod_state: Option<ModStateFile>,
}

struct WasmProviderCell {
    instance: WasmInstance<WasmHostCtx>,
    disabled: bool,
}

/// Live sandboxed WASM provider bound to one Pendulum provider slot.
pub struct WasmProviderHandle {
    owner: PackId,
    layer: usize,
    slot_id: String,
    export: String,
    call_fuel: u64,
    reads_mod_state: bool,
    cell: Mutex<WasmProviderCell>,
    notices: Mutex<BTreeSet<String>>,
}

impl fmt::Debug for WasmProviderHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmProviderHandle")
            .field("owner", &self.owner)
            .field("layer", &self.layer)
            .field("slot_id", &self.slot_id)
            .field("export", &self.export)
            .field("call_fuel", &self.call_fuel)
            .field("poisoned", &self.is_poisoned())
            .finish()
    }
}

impl WasmProviderHandle {
    /// Owning pack id of this WASM provider.
    #[must_use]
    pub fn owner(&self) -> &PackId {
        &self.owner
    }

    /// Mounted load-order layer index of this WASM provider.
    #[must_use]
    pub const fn layer(&self) -> usize {
        self.layer
    }

    /// Whether this WASM instance has been poisoned or disabled after a trap,
    /// fuel exhaustion, or signature mismatch.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.cell
            .lock()
            .map_or(true, |guard| guard.disabled || guard.instance.is_poisoned())
    }

    /// Bounded deduplicated runtime notices recorded when this provider trapped,
    /// exhausted fuel, or failed signature checking.
    #[must_use]
    pub fn notices(&self) -> Vec<String> {
        self.notices
            .lock()
            .map_or_else(|_| Vec::new(), |set| set.iter().cloned().collect())
    }

    fn record_notice(&self, detail: &str) {
        if let Ok(mut set) = self.notices.lock()
            && set.len() < MAX_WASM_NOTICES
        {
            set.insert(format!(
                "wasm provider `{}` (pack `{}`) disabled after runtime fault; falling back to default: {detail}",
                self.slot_id, self.owner
            ));
        }
    }

    /// Invokes the WASM battle damage provider `(power, defense) -> damage`.
    /// Returns `None` if the instance is poisoned or traps (caller falls back to
    /// rules/vanilla default).
    #[must_use]
    pub fn invoke_battle_damage(
        &self,
        power: u16,
        defense: u16,
        mod_state: &ModStateFile,
    ) -> Option<u32> {
        self.invoke_i32_pair(
            i32::from(power),
            i32::from(defense),
            SLOT_KIND_BATTLE_DAMAGE,
            mod_state,
        )
    }

    /// Invokes the WASM progression provider `(level, table_exp) -> exp_for_next_level`.
    /// Returns `None` if the instance is poisoned or traps (caller falls back to
    /// rules/vanilla default).
    #[must_use]
    pub fn invoke_progression_exp(
        &self,
        level: u8,
        table_exp: u32,
        mod_state: &ModStateFile,
    ) -> Option<u32> {
        let clamped_table = i32::try_from(table_exp).unwrap_or(i32::MAX);
        self.invoke_i32_pair(
            i32::from(level),
            clamped_table,
            SLOT_KIND_PROGRESSION,
            mod_state,
        )
    }

    fn invoke_i32_pair(
        &self,
        arg0: i32,
        arg1: i32,
        slot_kind: i32,
        mod_state: &ModStateFile,
    ) -> Option<u32> {
        let Ok(mut guard) = self.cell.lock() else {
            self.record_notice("instance lock poisoned");
            return None;
        };
        if guard.disabled || guard.instance.is_poisoned() {
            return None;
        }
        {
            let ctx = guard.instance.user_mut();
            ctx.arg0 = arg0;
            ctx.arg1 = arg1;
            ctx.slot_kind = slot_kind;
            ctx.mod_state = self.reads_mod_state.then(|| mod_state.clone());
        }
        let result = guard.instance.call_with_fuel::<(i32, i32), i32>(
            &self.export,
            (arg0, arg1),
            self.call_fuel,
        );
        guard.instance.user_mut().mod_state = None;
        match result {
            Ok(outcome) => Some(outcome.value.max(1) as u32),
            Err(err) => {
                guard.disabled = true;
                self.record_notice(&err.to_string());
                None
            }
        }
    }
}

fn build_pendulum_host_linker(engine: &WasmEngine) -> Result<HostLinker<WasmHostCtx>, String> {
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

fn doc_introducing_layer(content: &Content, doc_name: &str) -> usize {
    for (layer, pack_files) in content.packs.iter().enumerate() {
        if pack_files.files.iter().any(|file| {
            file.target.as_str() == doc_name && matches!(file.role, FileRole::Doc | FileRole::Added)
        }) {
            return layer;
        }
    }
    0
}

fn wasm_field_owning_layer(content: &Content, doc_name: &str, slot_id: &str, field: &str) -> usize {
    if let Some(ledger) = content.ledger() {
        let path = [
            Seg::Doc(doc_name.to_owned()),
            Seg::Field("wasm_providers".to_owned()),
            Seg::Key(Key::str(slot_id)),
            Seg::Field(field.to_owned()),
        ];
        if let Some(mod_ix) = ledger.last_writer(&path) {
            return mod_ix as usize + 1;
        }
    }
    doc_introducing_layer(content, doc_name)
}

struct PendingWasmProvider {
    slot_id: String,
    owner_layer: usize,
    owner_pack: PackId,
    doc_name: String,
    module_path: String,
    export: String,
    call_fuel: u64,
    granted: CapabilitySet,
    wasm_bytes: Vec<u8>,
}

/// Validates, conflict-classifies, compiles, and instantiates all
/// `wasm_providers` declared across `rules/*.json` in `content`.
///
/// # Errors
///
/// Collects all unknown slots, split-ownership provenance violations, missing
/// capabilities, cross-pack asset hijacks, unordered semantic conflicts, and
/// `kit-wasm` compile/instantiation errors in one pass.
pub fn compile_stack_wasm_providers(
    content: &Content,
    packs: &[MountedPack],
    host_caps: &BTreeSet<String>,
) -> Result<Vec<(ProviderSlotId, ProviderSource, PendulumProvider)>, Vec<WasmProviderIssue>> {
    let docs = family_docs::<RulesFileDef>(content, "rules").map_err(|err| {
        vec![WasmProviderIssue {
            code: "vfs.schema",
            doc: None,
            layer: None,
            message: err.to_string(),
        }]
    })?;
    if docs.is_empty() {
        return Ok(Vec::new());
    }

    let policy = pendulum_wasm_policy();
    let default_limits = pendulum_wasm_limits();
    let mut issues = Vec::new();
    let mut claims = Vec::new();
    let mut pending: Vec<Option<PendingWasmProvider>> = Vec::new();

    for (doc_name, rules_file) in docs {
        for (slot_id, def) in &rules_file.wasm_providers {
            let module_layer = wasm_field_owning_layer(content, &doc_name, slot_id, "module");
            let export_layer = wasm_field_owning_layer(content, &doc_name, slot_id, "export");
            let fuel_layer = def
                .call_fuel
                .map(|_| wasm_field_owning_layer(content, &doc_name, slot_id, "call_fuel"));
            let owner_layer = module_layer;

            let Some(owner_pack_entry) = packs.get(owner_layer) else {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "invalid owning layer {owner_layer} for WASM provider `{slot_id}`"
                    ),
                });
                continue;
            };
            let owner_pack = owner_pack_entry.manifest.id.clone();

            // 1. Single-owner executable provenance across every declaration field.
            let split_owner = module_layer != export_layer
                || fuel_layer.is_some_and(|layer| layer != module_layer);
            if split_owner {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(export_layer.max(module_layer)),
                    message: format!(
                        "WASM provider `{slot_id}` has split-layer field ownership (module layer {module_layer}, export layer {export_layer}); executable provider declarations must be owned wholly by one pack (use `$replace`)"
                    ),
                });
                continue;
            }

            // 2. Known provider slot + capability requirement.
            let Some(req_cap) = required_wasm_provider_capability(slot_id) else {
                let mut msg = format!(
                    "unknown WASM provider slot `{slot_id}` (supported: {})",
                    KNOWN_WASM_SLOTS.join(", ")
                );
                if let Some(hint) = closest(slot_id, KNOWN_WASM_SLOTS.iter().copied()) {
                    msg.push_str(&format!("; did you mean `{hint}`?"));
                }
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: msg,
                });
                continue;
            };

            let granted =
                CapabilitySet::granted(host_caps, &owner_pack_entry.manifest.capabilities);
            if !granted.contains(req_cap) {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "pack `{owner_pack}` declares WASM provider `{slot_id}` without required capability `{req_cap}` in mod.json"
                    ),
                });
                continue;
            }

            // 3. Validate module path + strict owner-asset binding.
            if !def.module.ends_with(".wasm") {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "WASM provider `{slot_id}` module path `{}` must end with `.wasm`",
                        def.module
                    ),
                });
                continue;
            }
            let Ok(module_rel) = RelPath::parse(&def.module) else {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "WASM provider `{slot_id}` has invalid pack-relative module path `{}`",
                        def.module
                    ),
                });
                continue;
            };
            let Some(asset) = content.asset(&module_rel) else {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "WASM provider `{slot_id}` references missing module asset `{}`",
                        def.module
                    ),
                });
                continue;
            };
            if asset.layer != owner_layer {
                let supplier = packs
                    .get(asset.layer)
                    .map_or("unknown", |p| p.manifest.id.as_str());
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(asset.layer),
                    message: format!(
                        "WASM module `{}` for provider `{slot_id}` declared by pack `{owner_pack}` was supplied by pack `{supplier}`; cross-pack executable asset hijacking is forbidden",
                        def.module
                    ),
                });
                continue;
            }
            let wasm_bytes = match asset.read() {
                Ok(bytes) => bytes,
                Err(err) => {
                    issues.push(WasmProviderIssue {
                        code: "vfs.wasm",
                        doc: Some(doc_name.clone()),
                        layer: Some(owner_layer),
                        message: format!(
                            "failed to read WASM module `{}` for provider `{slot_id}`: {err}",
                            def.module
                        ),
                    });
                    continue;
                }
            };

            let call_fuel = def.call_fuel.map_or(default_limits.call_fuel, |f| {
                f.clamp(1, default_limits.call_fuel)
            });

            let mut claim_sig = Vec::new();
            claim_sig.extend_from_slice(def.module.as_bytes());
            claim_sig.push(0);
            claim_sig.extend_from_slice(def.export.as_bytes());
            claim_sig.push(0);
            claim_sig.extend_from_slice(&call_fuel.to_le_bytes());
            claim_sig.push(0);
            claim_sig.extend_from_slice(&wasm_bytes);

            claims.push(SemanticClaim::from_bytes(
                format!("wasm_provider:{slot_id}"),
                owner_layer,
                doc_name.clone(),
                &claim_sig,
            ));
            pending.push(Some(PendingWasmProvider {
                slot_id: slot_id.clone(),
                owner_layer,
                owner_pack,
                doc_name: doc_name.clone(),
                module_path: def.module.clone(),
                export: def.export.clone(),
                call_fuel,
                granted,
                wasm_bytes,
            }));
        }
    }

    // 4. Semantic conflict classification across overlays.
    let classified = content.classify_semantic_resources(&claims);
    for err in classified.errors {
        let (code, doc, layer) = match &*err.kind {
            KitPackErrorKind::SemanticDuplicate(dup) => {
                let layer = content.packs.iter().position(|p| p.id == dup.pack);
                ("vfs.duplicate_id", Some(dup.later_source.clone()), layer)
            }
            KitPackErrorKind::SemanticConflict(conflict) => {
                let layer = content.packs.iter().position(|p| p.id == conflict.later);
                ("vfs.conflict", Some(conflict.later_source.clone()), layer)
            }
            _ => ("vfs.wasm", None, None),
        };
        issues.push(WasmProviderIssue {
            code,
            doc,
            layer,
            message: err.to_string(),
        });
    }

    if !issues.is_empty() {
        return Err(issues);
    }

    if classified.winners.is_empty() {
        return Ok(Vec::new());
    }

    // 5. Eagerly compile and instantiate every winning WASM provider under strict policy.
    let engine = WasmEngine::new(policy).map_err(|err| {
        vec![WasmProviderIssue {
            code: "vfs.wasm",
            doc: None,
            layer: None,
            message: format!("failed to initialize WASM sandbox engine: {err}"),
        }]
    })?;
    let linker = build_pendulum_host_linker(&engine).map_err(|msg| {
        vec![WasmProviderIssue {
            code: "vfs.wasm",
            doc: None,
            layer: None,
            message: format!("failed to configure WASM host ABI linker: {msg}"),
        }]
    })?;

    let mut installed = Vec::new();
    let mut winning_indices: BTreeMap<String, usize> = BTreeMap::new();
    for (resource, winner) in classified.winners {
        winning_indices.insert(resource, winner.claim_index);
    }

    for (_, idx) in winning_indices {
        let Some(spec) = pending[idx].take() else {
            continue;
        };
        let compiled =
            match engine.compile(spec.owner_pack.clone(), spec.owner_layer, &spec.wasm_bytes) {
                Ok(m) => m,
                Err(err) => {
                    issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(spec.doc_name),
                    layer: Some(spec.owner_layer),
                    message: format!(
                        "WASM module `{}` for provider `{}` failed validation/compilation: {err}",
                        spec.module_path, spec.slot_id
                    ),
                });
                    continue;
                }
            };
        if !compiled.has_export(&spec.export) {
            issues.push(WasmProviderIssue {
                code: "vfs.wasm",
                doc: Some(spec.doc_name),
                layer: Some(spec.owner_layer),
                message: format!(
                    "WASM module `{}` for provider `{}` does not export function `{}`",
                    spec.module_path, spec.slot_id, spec.export
                ),
            });
            continue;
        }
        let reads_mod_state = compiled.imports().iter().any(|imp| {
            imp.module == WASM_HOST_MODULE && matches!(imp.name.as_str(), "read_flag" | "read_var")
        });
        let limits = WasmLimits {
            call_fuel: spec.call_fuel,
            ..default_limits
        };
        let instance = match WasmInstance::instantiate(
            &engine,
            &compiled,
            &linker,
            spec.granted,
            limits,
            WasmHostCtx::default(),
        ) {
            Ok(inst) => inst,
            Err(err) => {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(spec.doc_name),
                    layer: Some(spec.owner_layer),
                    message: format!(
                        "WASM module `{}` for provider `{}` failed instantiation: {err}",
                        spec.module_path, spec.slot_id
                    ),
                });
                continue;
            }
        };

        let slot = ProviderSlotId::new(spec.slot_id.clone()).map_err(|err| {
            vec![WasmProviderIssue {
                code: "vfs.wasm",
                doc: Some(spec.doc_name.clone()),
                layer: Some(spec.owner_layer),
                message: err.to_string(),
            }]
        })?;
        let source = ProviderSource {
            layer: spec.owner_layer,
            pack: spec.owner_pack.clone(),
            provider_id: format!("wasm:{}:{}", spec.module_path, spec.export),
        };
        let handle = Arc::new(WasmProviderHandle {
            owner: spec.owner_pack,
            layer: spec.owner_layer,
            slot_id: spec.slot_id.clone(),
            export: spec.export,
            call_fuel: spec.call_fuel,
            reads_mod_state,
            cell: Mutex::new(WasmProviderCell {
                instance,
                disabled: false,
            }),
            notices: Mutex::new(BTreeSet::new()),
        });
        let provider = match spec.slot_id.as_str() {
            PROVIDER_BATTLE_DAMAGE => PendulumProvider::WasmBattleDamage(handle),
            PROVIDER_PROGRESSION => PendulumProvider::WasmProgression(handle),
            _ => continue,
        };
        installed.push((slot, source, provider));
    }

    if !issues.is_empty() {
        return Err(issues);
    }
    Ok(installed)
}

/// Validates all `wasm_providers` declared across `rules/*.json` without
/// keeping live instances.
pub fn validate_stack_wasm_providers(
    content: &Content,
    packs: &[MountedPack],
    host_caps: &BTreeSet<String>,
) -> Result<usize, Vec<WasmProviderIssue>> {
    compile_stack_wasm_providers(content, packs, host_caps).map(|v| v.len())
}
