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
//!   `call_fuel` — including `$unset`/`null` removals of `call_fuel`) must come
//!   from a single pack layer.
//! - **Save-scope isolation:** `base` root packs cannot declare executable WASM
//!   providers (use `overlay`, `sandbox`, or `total_conversion` so saves stay
//!   isolated).
//! - **Strict owner-asset binding:** the referenced `.wasm` asset MUST be
//!   supplied by the exact same pack layer that declared the provider and read
//!   within hard byte caps before allocation.
//! - **Complete staging-time ABI verification:** `export` must be a WASM
//!   function with exact signature `(i32, i32) -> i32`, verified via
//!   `wasmparser` before any guest code runs.
//! - **Pure deterministic per-call execution:** each invocation instantiates a
//!   fresh sandboxed `WasmInstance` from the immutable staged `CompiledModule`
//!   so mutable guest globals/memory can never leak across calls, UI queries,
//!   clones, or save restores. Per-runtime poisoning is independent across
//!   clones and resets cleanly on save load / New Game, falling back straight
//!   to native compiled Rust vanilla defaults on fault.

mod host;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kit_diag::suggest::closest;
use kit_pack::error::Seg;
use kit_pack::key::Key;
use kit_pack::loader::{Content, FileRole, SemanticClaim};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use kit_runtime::{
    CapabilitySet, PackOrderGraph, ProviderRegistry, ProviderSlotId, ProviderSource,
};
use kit_wasm::{WasmEngine, WasmInstance, WasmLimits, WasmPolicy};
use pendulum_schema::RulesFileDef;

use crate::mod_runtime::{PROVIDER_BATTLE_DAMAGE, PROVIDER_PROGRESSION, PendulumProvider};
use crate::vfs::{MountedPack, family_docs};

pub use host::{StagedWasmProvider, WasmHostCtx, WasmProviderHandle};
use host::{build_pendulum_host_linker, verify_export_i32_pair_abi};

/// Capability required to register a WASM provider for `battle.damage_model`.
pub const CAP_WASM_BATTLE: &str = "wasm_battle";
/// Capability required to register a WASM provider for `progression.curve`.
pub const CAP_WASM_PROGRESSION: &str = "wasm_progression";
/// Sole allowlisted WASM host import namespace for Pendulum mods.
pub const WASM_HOST_MODULE: &str = "pendulum";

const MAX_PROVIDER_ID_BYTES: usize = 128;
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

fn wasm_field_ledger_writer(
    content: &Content,
    doc_name: &str,
    slot_id: &str,
    field: &str,
) -> Option<usize> {
    let ledger = content.ledger()?;
    let path = [
        Seg::Doc(doc_name.to_owned()),
        Seg::Field("wasm_providers".to_owned()),
        Seg::Key(Key::str(slot_id)),
        Seg::Field(field.to_owned()),
    ];
    ledger.last_writer(&path).map(|mod_ix| mod_ix as usize + 1)
}

fn wasm_field_owning_layer(content: &Content, doc_name: &str, slot_id: &str, field: &str) -> usize {
    wasm_field_ledger_writer(content, doc_name, slot_id, field)
        .unwrap_or_else(|| doc_introducing_layer(content, doc_name))
}

fn pack_label(packs: &[MountedPack], layer: usize) -> &str {
    packs
        .get(layer)
        .map_or("unknown", |p| p.manifest.id.as_str())
}

struct PendingWasmProvider {
    slot_id: String,
    provider_id: String,
    owner_layer: usize,
    owner_pack: PackId,
    doc_name: String,
    module_path: String,
    export: String,
    call_fuel: u64,
    granted: CapabilitySet,
    wasm_bytes: Vec<u8>,
}

/// Validates, conflict-classifies, ABI-checks, compiles, and verifies
/// provider-registry installation for all `wasm_providers` declared across
/// `rules/*.json` in `content`.
///
/// The returned [`StagedWasmProvider`] values retain the compiled modules so
/// boot activates the exact staged artifacts without re-reading disk.
///
/// # Errors
///
/// Collects all unknown slots, base-root prohibitions, split-ownership
/// provenance violations (including cross-pack `call_fuel` `$unset`/`null`),
/// missing capabilities, bounded asset read failures, cross-pack asset hijacks,
/// unordered semantic conflicts, ABI mismatches, and `kit-wasm` compile/init
/// errors in one pass.
pub fn stage_stack_wasm_providers(
    content: &Content,
    packs: &[MountedPack],
    host_caps: &BTreeSet<String>,
) -> Result<Vec<Arc<StagedWasmProvider>>, Vec<WasmProviderIssue>> {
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
            // Check ledger writer for `call_fuel` even when composed value is
            // `None`, catching cross-pack `$unset` or `null` fuel removals.
            let fuel_ledger_layer =
                wasm_field_ledger_writer(content, &doc_name, slot_id, "call_fuel");
            let fuel_layer = match (def.call_fuel, fuel_ledger_layer) {
                (_, Some(layer)) => Some(layer),
                (Some(_), None) => Some(doc_introducing_layer(content, &doc_name)),
                (None, None) => None,
            };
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
            let export_split = export_layer != module_layer;
            let fuel_split = fuel_layer.is_some_and(|layer| layer != module_layer);
            if export_split || fuel_split {
                let mut offenders = Vec::new();
                let mut offending_layer = module_layer;
                if export_split {
                    offending_layer = offending_layer.max(export_layer);
                    offenders.push(format!(
                        "`export` written by pack `{}` (layer {export_layer})",
                        pack_label(packs, export_layer)
                    ));
                }
                if let Some(fl) = fuel_layer
                    && fl != module_layer
                {
                    offending_layer = offending_layer.max(fl);
                    let action = if def.call_fuel.is_none() {
                        "cleared"
                    } else {
                        "written"
                    };
                    offenders.push(format!(
                        "`call_fuel` {action} by pack `{}` (layer {fl})",
                        pack_label(packs, fl)
                    ));
                }
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(offending_layer),
                    message: format!(
                        "WASM provider `{slot_id}` owned by pack `{owner_pack}` (layer {module_layer}) has split-layer field ownership ({}); executable provider declarations must be owned wholly by one pack (use `$replace`)",
                        offenders.join(", ")
                    ),
                });
                continue;
            }

            // 2. Forbid executable WASM in `base` roots (vanilla save isolation).
            if owner_pack_entry.manifest.kind == PackKind::Base {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "base root pack `{owner_pack}` cannot declare executable WASM provider `{slot_id}`; declare WASM providers in an overlay, sandbox, or total conversion pack so saves remain isolated"
                    ),
                });
                continue;
            }

            // 3. Known provider slot + capability requirement.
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

            // 4. Validate provider ID length, module path, strict owner-asset binding,
            //    and bounded pre-allocation asset read.
            let provider_id = format!("wasm:{}:{}", def.module, def.export);
            if provider_id.len() > MAX_PROVIDER_ID_BYTES {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(doc_name.clone()),
                    layer: Some(owner_layer),
                    message: format!(
                        "WASM provider `{slot_id}` identifier `{provider_id}` is {} bytes, exceeding maximum of {MAX_PROVIDER_ID_BYTES} bytes",
                        provider_id.len()
                    ),
                });
                continue;
            }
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
                let supplier = pack_label(packs, asset.layer);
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
                Ok(bytes) if bytes.len() > policy.max_module_bytes => {
                    issues.push(WasmProviderIssue {
                        code: "vfs.wasm",
                        doc: Some(doc_name.clone()),
                        layer: Some(owner_layer),
                        message: format!(
                            "WASM module `{}` for provider `{slot_id}` is {} bytes, exceeding maximum of {} bytes",
                            def.module,
                            bytes.len(),
                            policy.max_module_bytes
                        ),
                    });
                    continue;
                }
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

            // Canonical self-delimiting JSON header + exact length-prefixed payload.
            let mut claim_sig = serde_json::to_vec(&(
                def.module.as_str(),
                def.export.as_str(),
                call_fuel,
                wasm_bytes.len(),
            ))
            .unwrap_or_default();
            claim_sig.extend_from_slice(&wasm_bytes);

            claims.push(SemanticClaim::from_bytes(
                format!("wasm_provider:{slot_id}"),
                owner_layer,
                doc_name.clone(),
                &claim_sig,
            ));
            pending.push(Some(PendingWasmProvider {
                slot_id: slot_id.clone(),
                provider_id,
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

    // 5. Semantic conflict classification across overlays.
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

    // 6. Eagerly validate ABI, compile, dry-run instantiate, and dry-run
    //    ProviderRegistry registration for every winning WASM provider.
    let engine = WasmEngine::new(policy).map_err(|err| {
        vec![WasmProviderIssue {
            code: "vfs.wasm",
            doc: None,
            layer: None,
            message: format!("failed to initialize WASM sandbox engine: {err}"),
        }]
    })?;
    let linker = Arc::new(build_pendulum_host_linker(&engine).map_err(|msg| {
        vec![WasmProviderIssue {
            code: "vfs.wasm",
            doc: None,
            layer: None,
            message: format!("failed to configure WASM host ABI linker: {msg}"),
        }]
    })?);
    let order = PackOrderGraph::from_content(content).map_err(|err| {
        vec![WasmProviderIssue {
            code: "vfs.wasm",
            doc: None,
            layer: None,
            message: format!("failed to build pack order graph for WASM providers: {err}"),
        }]
    })?;

    let mut staged = Vec::new();
    let mut reg_builder = ProviderRegistry::<()>::builder();
    let mut winning_indices: BTreeMap<String, usize> = BTreeMap::new();
    for (resource, winner) in classified.winners {
        winning_indices.insert(resource, winner.claim_index);
    }

    for (_, idx) in winning_indices {
        let Some(spec) = pending[idx].take() else {
            continue;
        };
        let compiled_res =
            engine.compile(spec.owner_pack.clone(), spec.owner_layer, &spec.wasm_bytes);
        let compiled = match compiled_res {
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
        if let Err(abi_err) = verify_export_i32_pair_abi(&spec.wasm_bytes, &spec.export) {
            issues.push(WasmProviderIssue {
                code: "vfs.wasm",
                doc: Some(spec.doc_name),
                layer: Some(spec.owner_layer),
                message: format!(
                    "WASM module `{}` for provider `{}` failed export ABI check: {abi_err}",
                    spec.module_path, spec.slot_id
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
        if let Err(err) = WasmInstance::instantiate(
            &engine,
            &compiled,
            &linker,
            spec.granted.clone(),
            limits,
            WasmHostCtx::default(),
        ) {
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

        let slot = match ProviderSlotId::new(spec.slot_id.clone()) {
            Ok(slot) => slot,
            Err(err) => {
                issues.push(WasmProviderIssue {
                    code: "vfs.wasm",
                    doc: Some(spec.doc_name),
                    layer: Some(spec.owner_layer),
                    message: err.to_string(),
                });
                continue;
            }
        };
        reg_builder.register(
            slot,
            ProviderSource {
                layer: spec.owner_layer,
                pack: spec.owner_pack.clone(),
                provider_id: spec.provider_id.clone(),
            },
            (),
        );
        staged.push(Arc::new(StagedWasmProvider {
            engine: engine.clone(),
            linker: Arc::clone(&linker),
            compiled,
            owner: spec.owner_pack,
            layer: spec.owner_layer,
            slot_id: spec.slot_id,
            provider_id: spec.provider_id,
            export: spec.export,
            call_fuel: spec.call_fuel,
            granted: spec.granted,
            reads_mod_state,
        }));
    }

    if let Err(reg_errs) = reg_builder.build(&order) {
        for err in reg_errs {
            issues.push(WasmProviderIssue {
                code: "vfs.wasm",
                doc: None,
                layer: None,
                message: err.to_string(),
            });
        }
    }

    if !issues.is_empty() {
        return Err(issues);
    }
    Ok(staged)
}

/// Activates previously staged [`StagedWasmProvider`] modules into live
/// per-runtime [`WasmProviderHandle`] registrations without re-reading disk.
#[must_use]
pub(crate) fn instantiate_staged_wasm_providers(
    staged: &[Arc<StagedWasmProvider>],
) -> Vec<(ProviderSlotId, ProviderSource, PendulumProvider)> {
    let mut out = Vec::with_capacity(staged.len());
    for entry in staged {
        let Ok(slot) = ProviderSlotId::new(entry.slot_id.clone()) else {
            continue;
        };
        let source = ProviderSource {
            layer: entry.layer,
            pack: entry.owner.clone(),
            provider_id: entry.provider_id.clone(),
        };
        let handle = WasmProviderHandle::from_staged(Arc::clone(entry));
        let provider = match entry.slot_id.as_str() {
            PROVIDER_BATTLE_DAMAGE => PendulumProvider::WasmBattleDamage(handle),
            PROVIDER_PROGRESSION => PendulumProvider::WasmProgression(handle),
            _ => continue,
        };
        out.push((slot, source, provider));
    }
    out
}

/// Validates, compiles, and instantiates all `wasm_providers` declared across
/// `rules/*.json` in `content`.
pub fn compile_stack_wasm_providers(
    content: &Content,
    packs: &[MountedPack],
    host_caps: &BTreeSet<String>,
) -> Result<Vec<(ProviderSlotId, ProviderSource, PendulumProvider)>, Vec<WasmProviderIssue>> {
    let staged = stage_stack_wasm_providers(content, packs, host_caps)?;
    Ok(instantiate_staged_wasm_providers(&staged))
}

/// Validates all `wasm_providers` declared across `rules/*.json` without
/// keeping live instances.
pub fn validate_stack_wasm_providers(
    content: &Content,
    packs: &[MountedPack],
    host_caps: &BTreeSet<String>,
) -> Result<usize, Vec<WasmProviderIssue>> {
    stage_stack_wasm_providers(content, packs, host_caps).map(|v| v.len())
}
