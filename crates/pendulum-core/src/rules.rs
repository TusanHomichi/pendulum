//! Pack-authored `kit-expr` formula overrides and conditional rule tables.
//!
//! Packs may declare optional `rules/<name>.json` documents (or overlays under
//! `patches/rules/<name>.json`) containing formula overrides and ordered
//! decision rule tables. Every expression is parsed, type-checked, and lowered
//! to bounded bytecode at mount/validate time, and cross-overlay claims on the
//! same formula slot or rule table are conflict-classified via
//! [`Content::classify_semantic_resources`].
//!
//! Unoverridden slots stay `None`, letting Pendulum execute its native compiled
//! Rust defaults with zero VM overhead and bit-for-bit vanilla parity.

use std::collections::BTreeMap;
use std::sync::Arc;

use kit_diag::suggest::closest;
use kit_expr::{
    CompileLimits, CompiledOverrides, CompiledRuleTable, EvalBudget, FormulaCatalog, HostRegistry,
    NoHost, RuleTableLimits, Signature, Val, ValTy, eval,
};
use kit_pack::loader::{Content, FileRole, SemanticClaim};
use kit_pack::report::KitPackErrorKind;
use pendulum_schema::{
    Element, ElementAffinity, EnemyAiAction, EnemyTargetPolicy, RuleEntryDef, RulesFileDef,
};

use crate::vfs::{GameDatabase, family_docs};

/// Formula slot: raw physical attack damage `(power: int, defense: int) -> int`.
pub const SLOT_PHYSICAL_DAMAGE: &str = "battle.physical_damage";
/// Formula slot: physical tech raw damage `(tech_power: int, sum_power: int, target_defense: int, hit_count: int) -> int`.
pub const SLOT_TECH_PHYSICAL_DAMAGE: &str = "battle.tech_physical_damage";
/// Formula slot: magic tech raw damage `(tech_power: int, sum_magic: int, target_magic_defense: int, hit_count: int) -> int`.
pub const SLOT_TECH_MAGIC_DAMAGE: &str = "battle.tech_magic_damage";
/// Formula slot: healing tech amount `(power: int, caster_magic: int) -> int`.
pub const SLOT_TECH_HEAL: &str = "battle.tech_heal";
/// Formula slot: critical physical hit damage `(raw_damage: int, attacker_power: int, attacker_crit_rate: int) -> int`.
pub const SLOT_CRIT_DAMAGE: &str = "battle.crit_damage";
/// Formula slot: physical evade percentage `(attacker_hit: int, target_evade: int) -> int`.
pub const SLOT_EVADE_CHANCE_PCT: &str = "battle.evade_chance_pct";
/// Formula slot: per-tick ATB increment `(speed: int, is_slow: bool, is_haste: bool) -> int`.
pub const SLOT_ATB_INCREMENT: &str = "battle.atb_increment";
/// Formula slot: EXP required for next level `(level: int, table_exp: int) -> int`.
pub const SLOT_EXP_FOR_NEXT_LEVEL: &str = "progression.exp_for_next_level";

/// Rule table: elemental + Protect/Barrier/Core damage percentage modifier
/// `(affinity: str, has_protect: bool, has_barrier: bool, is_physical: bool, core_protected: bool) -> int`.
/// Returns `0` for immune, negative for absorb (`-pct`), positive for damage percentage (`100` = 1.0x).
pub const RULE_TABLE_ELEMENTAL_MODIFIER_PCT: &str = "battle.elemental_modifier_pct";
/// Rule table: enemy AI action policy override
/// `(hp_pct: int, turn: int, times_hit: int, alive_allies: int, alive_party: int, has_status: bool) -> str`.
/// Returns `"attack"`, `"wait"`, `"tech:<id>"`, or `""` to defer to `data/enemy_ai.json`.
pub const RULE_TABLE_AI_POLICY: &str = "battle.ai_policy";

/// Builds Pendulum's declared [`FormulaCatalog`].
#[must_use]
pub fn formula_catalog() -> FormulaCatalog {
    let mut catalog = FormulaCatalog::new();
    catalog.register(
        SLOT_PHYSICAL_DAMAGE,
        Signature::new(ValTy::Int)
            .param("power", ValTy::Int)
            .param("defense", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_TECH_PHYSICAL_DAMAGE,
        Signature::new(ValTy::Int)
            .param("tech_power", ValTy::Int)
            .param("sum_power", ValTy::Int)
            .param("target_defense", ValTy::Int)
            .param("hit_count", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_TECH_MAGIC_DAMAGE,
        Signature::new(ValTy::Int)
            .param("tech_power", ValTy::Int)
            .param("sum_magic", ValTy::Int)
            .param("target_magic_defense", ValTy::Int)
            .param("hit_count", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_TECH_HEAL,
        Signature::new(ValTy::Int)
            .param("power", ValTy::Int)
            .param("caster_magic", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_CRIT_DAMAGE,
        Signature::new(ValTy::Int)
            .param("raw_damage", ValTy::Int)
            .param("attacker_power", ValTy::Int)
            .param("attacker_crit_rate", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_EVADE_CHANCE_PCT,
        Signature::new(ValTy::Int)
            .param("attacker_hit", ValTy::Int)
            .param("target_evade", ValTy::Int),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_ATB_INCREMENT,
        Signature::new(ValTy::Int)
            .param("speed", ValTy::Int)
            .param("is_slow", ValTy::Bool)
            .param("is_haste", ValTy::Bool),
        HostRegistry::new(),
    );
    catalog.register(
        SLOT_EXP_FOR_NEXT_LEVEL,
        Signature::new(ValTy::Int)
            .param("level", ValTy::Int)
            .param("table_exp", ValTy::Int),
        HostRegistry::new(),
    );
    catalog
}

/// Builds the typed signatures for all declared Pendulum rule tables.
#[must_use]
pub fn rule_table_signatures() -> BTreeMap<&'static str, Signature> {
    let mut sigs = BTreeMap::new();
    sigs.insert(
        RULE_TABLE_ELEMENTAL_MODIFIER_PCT,
        Signature::new(ValTy::Int)
            .param("affinity", ValTy::Str)
            .param("has_protect", ValTy::Bool)
            .param("has_barrier", ValTy::Bool)
            .param("is_physical", ValTy::Bool)
            .param("core_protected", ValTy::Bool),
    );
    sigs.insert(
        RULE_TABLE_AI_POLICY,
        Signature::new(ValTy::Str)
            .param("hp_pct", ValTy::Int)
            .param("turn", ValTy::Int)
            .param("times_hit", ValTy::Int)
            .param("alive_allies", ValTy::Int)
            .param("alive_party", ValTy::Int)
            .param("has_status", ValTy::Bool),
    );
    sigs
}

/// One compilation, validation, or semantic-conflict failure in a pack's
/// `rules/*.json` documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesIssue {
    /// Stable diagnostic code (`vfs.rules`, `vfs.conflict`, `vfs.duplicate_id`, or `vfs.schema`).
    pub code: &'static str,
    /// Composed pack document path (e.g. `rules/combat.json`), when known.
    pub doc: Option<String>,
    /// Human-readable error explanation.
    pub message: String,
}

/// Compiled `kit-expr` formula overrides and decision rule tables mounted for
/// one pack stack.
#[derive(Debug, Clone, Default)]
pub struct CompiledRules {
    formulas: Arc<CompiledOverrides>,
    rule_tables: Arc<BTreeMap<String, CompiledRuleTable>>,
}

impl CompiledRules {
    /// Whether no formula slots or rule tables are overridden.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.formulas.is_empty() && self.rule_tables.is_empty()
    }

    /// Number of active formula slot overrides.
    #[must_use]
    pub fn formula_count(&self) -> usize {
        self.formulas.len()
    }

    /// Number of active conditional rule table overrides.
    #[must_use]
    pub fn rule_table_count(&self) -> usize {
        self.rule_tables.len()
    }

    /// Whether `slot` is overridden by a mounted pack.
    #[must_use]
    pub fn has_formula(&self, slot: &str) -> bool {
        self.formulas.get(slot).is_some()
    }

    /// Whether rule table `table` is overridden by a mounted pack.
    #[must_use]
    pub fn has_rule_table(&self, table: &str) -> bool {
        self.rule_tables.contains_key(table)
    }

    fn eval_int(&self, slot: &str, inputs: &[Val]) -> Option<i64> {
        let program = self.formulas.get(slot)?;
        eval(program, inputs, EvalBudget::default())
            .ok()
            .and_then(|v| v.as_int())
    }

    /// Raw physical strike damage (`battle.physical_damage`), falling back to
    /// the compiled Rust SNES 256-scale default when unoverridden.
    #[must_use]
    pub fn physical_damage(&self, power: u16, defense: u16) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_PHYSICAL_DAMAGE,
            &[Val::Int(i64::from(power)), Val::Int(i64::from(defense))],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        let base = u32::from(power).saturating_mul(3);
        let mitigation = 256u32.saturating_sub(u32::from(defense).min(255));
        ((base.saturating_mul(mitigation)) >> 8).max(1)
    }

    /// Physical offensive tech raw damage (`battle.tech_physical_damage`).
    #[must_use]
    pub fn tech_physical_damage(
        &self,
        tech_power: u16,
        sum_power: u32,
        target_defense: u16,
        hit_count: u32,
    ) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_TECH_PHYSICAL_DAMAGE,
            &[
                Val::Int(i64::from(tech_power)),
                Val::Int(i64::from(sum_power)),
                Val::Int(i64::from(target_defense)),
                Val::Int(i64::from(hit_count)),
            ],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        let offense = u32::from(tech_power).saturating_mul(2) + sum_power + sum_power / 3;
        let mit = 256u32.saturating_sub(u32::from(target_defense).min(255));
        (((offense.saturating_mul(mit)) >> 8).max(2)).saturating_mul(hit_count)
    }

    /// Magic offensive tech raw damage (`battle.tech_magic_damage`).
    #[must_use]
    pub fn tech_magic_damage(
        &self,
        tech_power: u16,
        sum_magic: u32,
        target_magic_defense: u16,
        hit_count: u32,
    ) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_TECH_MAGIC_DAMAGE,
            &[
                Val::Int(i64::from(tech_power)),
                Val::Int(i64::from(sum_magic)),
                Val::Int(i64::from(target_magic_defense)),
                Val::Int(i64::from(hit_count)),
            ],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        let offense = u32::from(tech_power).saturating_mul(2) + sum_magic + sum_magic / 3;
        let mit = 100u32.saturating_sub(u32::from(target_magic_defense).min(99));
        (((offense.saturating_mul(mit)) / 100).max(2)).saturating_mul(hit_count)
    }

    /// Healing tech HP amount (`battle.tech_heal`).
    #[must_use]
    pub fn tech_heal(&self, power: u16, caster_magic: u16) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_TECH_HEAL,
            &[
                Val::Int(i64::from(power)),
                Val::Int(i64::from(caster_magic)),
            ],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        if power >= 999 {
            999
        } else {
            (u32::from(power) + u32::from(caster_magic) * 2).max(1)
        }
    }

    /// Critical physical strike damage (`battle.crit_damage`).
    #[must_use]
    pub fn crit_damage(&self, raw_damage: u32, attacker_power: u16, attacker_crit_rate: u8) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_CRIT_DAMAGE,
            &[
                Val::Int(i64::from(raw_damage)),
                Val::Int(i64::from(attacker_power)),
                Val::Int(i64::from(attacker_crit_rate)),
            ],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        raw_damage.saturating_mul(2)
    }

    /// Physical evade percentage (`0..=100`, `battle.evade_chance_pct`).
    #[must_use]
    pub fn evade_chance_pct(&self, attacker_hit: u16, target_evade: u16) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_EVADE_CHANCE_PCT,
            &[
                Val::Int(i64::from(attacker_hit)),
                Val::Int(i64::from(target_evade)),
            ],
        ) {
            return val.clamp(0, 100) as u32;
        }
        if attacker_hit == 0 || target_evade <= attacker_hit {
            0
        } else {
            u32::from(target_evade.saturating_sub(attacker_hit)).min(50)
        }
    }

    /// Per-tick ATB increment for a living, non-incapacitated combatant
    /// (`battle.atb_increment`).
    #[must_use]
    pub fn atb_increment(&self, speed: u16, is_slow: bool, is_haste: bool) -> u16 {
        if let Some(val) = self.eval_int(
            SLOT_ATB_INCREMENT,
            &[
                Val::Int(i64::from(speed)),
                Val::Bool(is_slow),
                Val::Bool(is_haste),
            ],
        ) {
            return val.clamp(0, i64::from(u16::MAX)) as u16;
        }
        let base = speed.max(4);
        if is_slow {
            (base / 2).max(2)
        } else if is_haste {
            base.saturating_mul(2)
        } else {
            base
        }
    }

    /// EXP required to reach the next level (`progression.exp_for_next_level`).
    #[must_use]
    pub fn exp_for_next_level(&self, level: u8, table_exp: u32) -> u32 {
        if let Some(val) = self.eval_int(
            SLOT_EXP_FOR_NEXT_LEVEL,
            &[Val::Int(i64::from(level)), Val::Int(i64::from(table_exp))],
        ) {
            return val.clamp(1, i64::from(u32::MAX)) as u32;
        }
        if table_exp > 0 {
            table_exp
        } else {
            20 * u32::from(level.max(1)).pow(2)
        }
    }

    /// Evaluates the optional `battle.elemental_modifier_pct` rule table.
    #[must_use]
    pub fn eval_elemental_modifier_pct(
        &self,
        affinity: ElementAffinity,
        has_protect: bool,
        has_barrier: bool,
        is_physical: bool,
        core_protected: bool,
    ) -> Option<i64> {
        let table = self.rule_tables.get(RULE_TABLE_ELEMENTAL_MODIFIER_PCT)?;
        let affinity_str = match affinity {
            ElementAffinity::Weak => "weak",
            ElementAffinity::Normal => "normal",
            ElementAffinity::Resist => "resist",
            ElementAffinity::Immune => "immune",
            ElementAffinity::Absorb => "absorb",
        };
        let inputs = [
            Val::Str(affinity_str.to_owned()),
            Val::Bool(has_protect),
            Val::Bool(has_barrier),
            Val::Bool(is_physical),
            Val::Bool(core_protected),
        ];
        table
            .eval_first(&inputs, &mut NoHost, EvalBudget::default())
            .ok()
            .flatten()
            .and_then(|(_, v)| v.as_int())
    }

    /// Evaluates the optional `battle.ai_policy` rule table.
    #[must_use]
    pub fn eval_ai_policy(
        &self,
        hp_pct: u32,
        turn: u32,
        times_hit: u32,
        alive_allies: usize,
        alive_party: usize,
        has_status: bool,
    ) -> Option<String> {
        let table = self.rule_tables.get(RULE_TABLE_AI_POLICY)?;
        let inputs = [
            Val::Int(i64::from(hp_pct)),
            Val::Int(i64::from(turn)),
            Val::Int(i64::from(times_hit)),
            Val::Int(alive_allies as i64),
            Val::Int(alive_party as i64),
            Val::Bool(has_status),
        ];
        table
            .eval_first(&inputs, &mut NoHost, EvalBudget::default())
            .ok()
            .flatten()
            .and_then(|(_, v)| match v {
                Val::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            })
    }
}

/// Converts a `battle.ai_policy` rule table action tag (`"wait"`, `"attack"`,
/// or `"tech:<id>"`) into an [`EnemyAiAction`].
pub(crate) fn parse_ai_policy_tag(tag: &str, db: &GameDatabase) -> Option<EnemyAiAction> {
    if tag == "wait" {
        return Some(EnemyAiAction::Wait {
            label: "Wait".to_string(),
        });
    }
    if tag == "attack" {
        return Some(EnemyAiAction::Attack {
            label: "Strike".to_string(),
            power_pct: 100,
            element: Element::Physical,
            target: EnemyTargetPolicy::Rotating,
            inflicts_status: Vec::new(),
        });
    }
    if let Some(tech_id) = tag.strip_prefix("tech:")
        && let Some(tech) = db.techs.get(tech_id)
    {
        return Some(EnemyAiAction::Skill {
            label: tech.name.clone(),
            power: tech.power,
            element: tech.element,
            aoe: tech.aoe,
            target: EnemyTargetPolicy::Rotating,
            inflicts_status: tech.inflicts_status.clone(),
        });
    }
    None
}

/// Finds the highest mounted layer that contributed `doc_name`.
fn doc_owning_layer(content: &Content, doc_name: &str) -> usize {
    for (layer, pack_files) in content.packs.iter().enumerate().rev() {
        if pack_files.files.iter().any(|file| {
            file.target.as_str() == doc_name
                && matches!(file.role, FileRole::Doc | FileRole::Added | FileRole::Patch)
        }) {
            return layer;
        }
    }
    0
}

/// Decodes, conflict-classifies, validates, and compiles all `rules/*.json`
/// documents in `content`.
///
/// # Errors
///
/// Collects all decode errors, cross-overlay unordered conflicts, intra-pack
/// duplicates, unknown formula/table slots (with closest-match hints), and
/// expression compilation failures in one pass.
pub fn compile_stack_rules(content: &Content) -> Result<CompiledRules, Vec<RulesIssue>> {
    let docs = family_docs::<RulesFileDef>(content, "rules").map_err(|err| {
        vec![RulesIssue {
            code: "vfs.schema",
            doc: None,
            message: err.to_string(),
        }]
    })?;
    if docs.is_empty() {
        return Ok(CompiledRules::default());
    }

    let catalog = formula_catalog();
    let table_sigs = rule_table_signatures();
    let compile_limits = CompileLimits::default();
    let table_limits = RuleTableLimits::default();
    let hosts = HostRegistry::new();

    let mut issues = Vec::new();
    let mut claims = Vec::new();
    let mut formula_claims: Vec<(String, String)> = Vec::new();
    let mut table_claims: Vec<(String, Option<CompiledRuleTable>)> = Vec::new();

    for (doc_name, rules_file) in docs {
        let layer = doc_owning_layer(content, &doc_name);

        if let Err(errs) = catalog.compile_overrides(&rules_file.formulas, &compile_limits) {
            for err in errs {
                issues.push(RulesIssue {
                    code: "vfs.rules",
                    doc: Some(doc_name.clone()),
                    message: err.to_string(),
                });
            }
        }
        for (slot_id, expr_src) in &rules_file.formulas {
            let resource = format!("formula:{slot_id}");
            claims.push(SemanticClaim::from_bytes(
                resource,
                layer,
                doc_name.clone(),
                expr_src.as_bytes(),
            ));
            formula_claims.push((slot_id.clone(), expr_src.clone()));
            table_claims.push((String::new(), None));
        }

        for (table_id, entries) in &rules_file.rule_tables {
            let compiled = compile_one_rule_table(
                table_id,
                entries,
                &table_sigs,
                &hosts,
                &table_limits,
                &doc_name,
                &mut issues,
            );
            let canonical_bytes =
                serde_json::to_vec(entries).unwrap_or_else(|_| table_id.as_bytes().to_vec());
            let resource = format!("rule_table:{table_id}");
            claims.push(SemanticClaim::from_bytes(
                resource,
                layer,
                doc_name.clone(),
                &canonical_bytes,
            ));
            formula_claims.push((String::new(), String::new()));
            table_claims.push((table_id.clone(), compiled));
        }
    }

    let resolution = content.classify_semantic_resources(&claims);
    if !resolution.is_ok() {
        for err in resolution.errors {
            let (code, doc) = match &*err.kind {
                KitPackErrorKind::SemanticDuplicate(dup) => {
                    ("vfs.duplicate_id", Some(dup.later_source.clone()))
                }
                KitPackErrorKind::SemanticConflict(conflict) => {
                    ("vfs.conflict", Some(conflict.later_source.clone()))
                }
                _ => ("vfs.rules", None),
            };
            issues.push(RulesIssue {
                code,
                doc,
                message: err.to_string(),
            });
        }
    }

    if !issues.is_empty() {
        return Err(issues);
    }

    let mut winning_formulas = BTreeMap::new();
    let mut winning_tables = BTreeMap::new();
    for (resource, winner) in resolution.winners {
        if resource.starts_with("formula:") {
            let (slot_id, expr_src) = &formula_claims[winner.claim_index];
            winning_formulas.insert(slot_id.clone(), expr_src.clone());
        } else if resource.starts_with("rule_table:")
            && let Some(compiled) = table_claims[winner.claim_index].1.take()
        {
            let table_id = &table_claims[winner.claim_index].0;
            winning_tables.insert(table_id.clone(), compiled);
        }
    }

    let formulas = catalog
        .compile_overrides(&winning_formulas, &compile_limits)
        .map_err(|errs| {
            errs.into_iter()
                .map(|err| RulesIssue {
                    code: "vfs.rules",
                    doc: None,
                    message: err.to_string(),
                })
                .collect::<Vec<_>>()
        })?;

    Ok(CompiledRules {
        formulas: Arc::new(formulas),
        rule_tables: Arc::new(winning_tables),
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_one_rule_table(
    table_id: &str,
    entries: &[RuleEntryDef],
    table_sigs: &BTreeMap<&'static str, Signature>,
    hosts: &HostRegistry,
    table_limits: &RuleTableLimits,
    doc_name: &str,
    issues: &mut Vec<RulesIssue>,
) -> Option<CompiledRuleTable> {
    let Some(sig) = table_sigs.get(table_id) else {
        let hint = closest(table_id, table_sigs.keys().copied());
        let message = match hint {
            Some(suggest) => {
                format!("unknown rule table `{table_id}` (did you mean `{suggest}`?)")
            }
            None => format!("unknown rule table `{table_id}`"),
        };
        issues.push(RulesIssue {
            code: "vfs.rules",
            doc: Some(doc_name.to_owned()),
            message,
        });
        return None;
    };

    let kit_entries: Vec<kit_expr::RuleEntry> =
        entries.iter().map(RuleEntryDef::to_kit_entry).collect();
    match CompiledRuleTable::compile_with_limits(&kit_entries, sig, hosts, table_limits) {
        Ok(table) => Some(table),
        Err(errs) => {
            for err in errs {
                issues.push(RulesIssue {
                    code: "vfs.rules",
                    doc: Some(doc_name.to_owned()),
                    message: format!("rule table `{table_id}`: {err}"),
                });
            }
            None
        }
    }
}
