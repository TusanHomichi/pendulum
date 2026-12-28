//! Pack-authored `kit-expr` formula overrides and conditional rule tables
//! (`rules/<name>.json` in roots, `patches/rules/<name>.json` in overlays).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One ordered conditional rule entry matching `kit_expr::RuleEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleEntryDef {
    /// Optional human-readable identifier for diagnostics and provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Evaluation priority (higher runs earlier; ties keep declaration order).
    #[serde(default)]
    pub priority: i32,
    /// Optional boolean `kit-expr` predicate; omitted means unconditional match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// `kit-expr` value expression evaluated when `when` matches.
    pub value: String,
}

impl RuleEntryDef {
    /// Converts this wire definition into a `kit_expr::RuleEntry` for compilation.
    #[must_use]
    pub fn to_kit_entry(&self) -> kit_expr::RuleEntry {
        kit_expr::RuleEntry {
            id: self.id.clone(),
            priority: self.priority,
            when: self.when.clone(),
            value: self.value.clone(),
        }
    }
}

/// One sandboxed WebAssembly provider binding inside `rules/*.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WasmProviderDef {
    /// Pack-relative `.wasm` asset path (e.g. `"wasm/battle_damage.wasm"`).
    /// Must be supplied by the same pack layer that declares this provider.
    pub module: String,
    /// Exported WASM function name (e.g. `"physical_damage"` or `"exp_for_next_level"`).
    pub export: String,
    /// Optional per-call fuel budget (clamped to Pendulum's host limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_fuel: Option<u64>,
}

/// Optional pack document overriding Pendulum formula slots, rule tables, and
/// sandboxed WebAssembly providers.
///
/// Unoverridden slots always execute Pendulum's native compiled Rust defaults
/// with zero VM overhead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesFileDef {
    /// Formula slot overrides (`<slot_id>` -> `kit-expr` expression string).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub formulas: BTreeMap<String, String>,
    /// Conditional rule table overrides (`<table_id>` -> ordered rule entries).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rule_tables: BTreeMap<String, Vec<RuleEntryDef>>,
    /// Sandboxed WebAssembly provider bindings (`<provider_slot_id>` -> module + export).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub wasm_providers: BTreeMap<String, WasmProviderDef>,
}
