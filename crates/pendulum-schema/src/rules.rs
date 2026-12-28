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

/// Optional pack document overriding Pendulum formula slots and rule tables via
/// deterministic `kit-expr` expressions.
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
}
