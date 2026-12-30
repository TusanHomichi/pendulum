use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyDef, EnemyPhaseTrigger};

use crate::vfs::ContentError;
use crate::vfs_validate::{first_error, validate_hdma_config};

const MAX_AI_NESTING_DEPTH: usize = 4;

fn push_ai_error(errors: &mut Vec<ContentError>, ai_id: &str, reason: impl Into<String>) {
    errors.push(ContentError::InvalidEnemyAi {
        ai_script: ai_id.to_string(),
        reason: reason.into(),
    });
}

pub(crate) fn collect_enemy_ai_rules_errors(
    ai_id: &str,
    rules: &[pendulum_schema::EnemyAiRule],
    known_enemies: Option<&BTreeSet<&str>>,
    known_techs: Option<&BTreeSet<&str>>,
) -> Vec<(usize, ContentError)> {
    let mut out = Vec::new();
    for (rule_idx, rule) in rules.iter().enumerate() {
        let mut errors = Vec::new();
        collect_ai_condition_errors(
            ai_id,
            &rule.condition,
            known_enemies,
            known_techs,
            0,
            &mut errors,
        );
        collect_ai_action_errors(ai_id, &rule.action, known_enemies, 0, &mut errors);
        out.extend(errors.into_iter().map(|err| (rule_idx, err)));
    }
    out
}

pub(crate) fn collect_enemy_ai_errors(
    ai_id: &str,
    ai_def: &EnemyAiDef,
    known_enemies: Option<&BTreeSet<&str>>,
    known_techs: Option<&BTreeSet<&str>>,
) -> Vec<ContentError> {
    let mut errors =
        collect_enemy_ai_rules_errors(ai_id, &ai_def.turn_rules, known_enemies, known_techs)
            .into_iter()
            .map(|(_, err)| err)
            .collect::<Vec<_>>();
    errors.extend(
        collect_enemy_ai_rules_errors(ai_id, &ai_def.counter_rules, known_enemies, known_techs)
            .into_iter()
            .map(|(_, err)| err),
    );
    errors
}

fn collect_ai_condition_errors(
    ai_id: &str,
    condition: &EnemyAiCondition,
    known_enemies: Option<&BTreeSet<&str>>,
    known_techs: Option<&BTreeSet<&str>>,
    depth: usize,
    errors: &mut Vec<ContentError>,
) {
    if depth > MAX_AI_NESTING_DEPTH {
        push_ai_error(
            errors,
            ai_id,
            "enemy AI condition nesting exceeds maximum depth",
        );
        return;
    }
    match condition {
        EnemyAiCondition::HpBelow { hp: 0 } => {
            push_ai_error(errors, ai_id, "hp_below.hp must be >= 1");
        }
        EnemyAiCondition::TurnModulo { every: 0, .. } => {
            push_ai_error(errors, ai_id, "turn_modulo.every must be >= 1");
        }
        EnemyAiCondition::HpBelowPct { pct } | EnemyAiCondition::HpAtOrAbovePct { pct }
            if *pct > 100 =>
        {
            push_ai_error(errors, ai_id, format!("HP percentage {pct} exceeds 100"));
        }
        EnemyAiCondition::ChancePct { pct } if *pct > 100 => {
            push_ai_error(
                errors,
                ai_id,
                format!("chance percentage {pct} exceeds 100"),
            );
        }
        EnemyAiCondition::AlivePartyLessThan { count: 0 } => {
            push_ai_error(errors, ai_id, "alive_party_less_than.count must be >= 1");
        }
        EnemyAiCondition::EnemyPresent { enemy_id }
        | EnemyAiCondition::EnemyAbsent { enemy_id }
        | EnemyAiCondition::AllEnemiesOfKind { enemy_id }
        | EnemyAiCondition::AnyEnemyNotOfKind { enemy_id, .. }
        | EnemyAiCondition::AllyTargetIs { enemy_id, .. } => {
            if enemy_id.trim().is_empty() {
                push_ai_error(errors, ai_id, "enemy_id must not be empty");
            } else if let Some(enemies) = known_enemies
                && !enemies.contains(enemy_id.as_str())
            {
                push_ai_error(
                    errors,
                    ai_id,
                    format!("references missing enemy '{enemy_id}'"),
                );
            }
        }
        EnemyAiCondition::OnTechHit { tech_id } => {
            if tech_id.trim().is_empty() {
                push_ai_error(errors, ai_id, "on_tech_hit.tech_id must not be empty");
            } else if let Some(techs) = known_techs
                && !techs.contains(tech_id.as_str())
            {
                push_ai_error(
                    errors,
                    ai_id,
                    format!("references missing tech '{tech_id}'"),
                );
            }
        }
        EnemyAiCondition::AllOf { conditions } => {
            if conditions.is_empty() {
                push_ai_error(errors, ai_id, "all_of must contain at least one condition");
            }
            for child in conditions {
                collect_ai_condition_errors(
                    ai_id,
                    child,
                    known_enemies,
                    known_techs,
                    depth + 1,
                    errors,
                );
            }
        }
        _ => {}
    }
}

fn collect_ai_action_errors(
    ai_id: &str,
    action: &EnemyAiAction,
    known_enemies: Option<&BTreeSet<&str>>,
    depth: usize,
    errors: &mut Vec<ContentError>,
) {
    if depth > MAX_AI_NESTING_DEPTH {
        push_ai_error(
            errors,
            ai_id,
            "enemy AI action nesting exceeds maximum depth",
        );
        return;
    }
    match action {
        EnemyAiAction::ModifyStats { changes, .. } => {
            if changes.is_empty() {
                push_ai_error(
                    errors,
                    ai_id,
                    "modify_stats must contain at least one stat change",
                );
            }
        }
        EnemyAiAction::AdjustAiCounter {
            delta: 0,
            reset: false,
            ..
        } => {
            push_ai_error(
                errors,
                ai_id,
                "adjust_ai_counter must either reset or specify a non-zero delta",
            );
        }
        EnemyAiAction::Transform { enemy_id, .. } => {
            if enemy_id.trim().is_empty() {
                push_ai_error(errors, ai_id, "transform.enemy_id must not be empty");
            } else if let Some(enemies) = known_enemies
                && !enemies.contains(enemy_id.as_str())
            {
                push_ai_error(
                    errors,
                    ai_id,
                    format!("transform references missing enemy '{enemy_id}'"),
                );
            }
        }
        EnemyAiAction::ReviveAlly {
            hp_pct, fixed_hp, ..
        } => {
            if *hp_pct == 0 || *hp_pct > 100 {
                push_ai_error(
                    errors,
                    ai_id,
                    format!("revive_ally hp_pct {hp_pct} must be in 1..=100"),
                );
            }
            if *fixed_hp == Some(0) {
                push_ai_error(errors, ai_id, "revive_ally fixed_hp must be >= 1");
            }
        }
        EnemyAiAction::Cycle { steps } => {
            if steps.is_empty() {
                push_ai_error(errors, ai_id, "cycle must contain at least one action");
            }
            for child in steps {
                collect_ai_action_errors(ai_id, child, known_enemies, depth + 1, errors);
            }
        }
        EnemyAiAction::ReviveMultipartPart { hp_pct, .. } if *hp_pct == 0 || *hp_pct > 100 => {
            push_ai_error(
                errors,
                ai_id,
                format!("revive_multipart_part hp_pct {hp_pct} must be in 1..=100"),
            );
        }
        EnemyAiAction::RandomChoice { choices } => {
            if choices.is_empty() {
                push_ai_error(
                    errors,
                    ai_id,
                    "random_choice must contain at least one action",
                );
            }
            for child in choices {
                collect_ai_action_errors(ai_id, child, known_enemies, depth + 1, errors);
            }
        }
        EnemyAiAction::Sequence { steps, .. } => {
            if steps.is_empty() {
                push_ai_error(errors, ai_id, "sequence must contain at least one action");
            }
            for child in steps {
                collect_ai_action_errors(ai_id, child, known_enemies, depth + 1, errors);
            }
        }
        _ => {}
    }
}

pub(crate) fn validate_single_enemy_ai(
    ai_id: &str,
    ai_def: &EnemyAiDef,
    known_enemies: Option<&BTreeSet<&str>>,
    known_techs: Option<&BTreeSet<&str>>,
) -> Result<(), ContentError> {
    first_error(collect_enemy_ai_errors(
        ai_id,
        ai_def,
        known_enemies,
        known_techs,
    ))
}

pub(crate) fn validate_phase_trigger(
    enemy_id: &str,
    trigger: &EnemyPhaseTrigger,
) -> Result<(), ContentError> {
    let err = |reason: String| ContentError::InvalidEnemyPhase {
        enemy: enemy_id.to_string(),
        reason,
    };
    match trigger {
        EnemyPhaseTrigger::HpAtOrBelowPct { pct } if !(1..=99).contains(pct) => {
            Err(err(format!("hp_at_or_below_pct {pct} must be in 1..=99")))
        }
        EnemyPhaseTrigger::AfterTurns { turns: 0 } => {
            Err(err("after_turns must be >= 1".to_string()))
        }
        _ => Ok(()),
    }
}

pub(crate) fn validate_single_enemy_phase_transitions(
    enemy_id: &str,
    enemy: &EnemyDef,
    enemies: &BTreeMap<String, EnemyDef>,
) -> Result<(), ContentError> {
    let err = |reason: String| ContentError::InvalidEnemyPhase {
        enemy: enemy_id.to_string(),
        reason,
    };
    for tr in &enemy.phase_transitions {
        if tr.banner.trim().is_empty() {
            return Err(err("phase transition banner must not be empty".to_string()));
        }
        if tr.next_enemy_id == enemy_id {
            return Err(err(format!(
                "phase transition next_enemy_id '{enemy_id}' cannot self-loop"
            )));
        }
        if !enemies.contains_key(&tr.next_enemy_id) {
            return Err(err(format!(
                "phase transition references missing next_enemy_id '{}'",
                tr.next_enemy_id
            )));
        }
        for spawn_id in &tr.spawn_enemies {
            if !enemies.contains_key(spawn_id) {
                return Err(err(format!(
                    "phase transition references missing spawn enemy '{spawn_id}'"
                )));
            }
        }
        validate_phase_trigger(enemy_id, &tr.trigger)?;
        if let Some(hdma) = &tr.hdma_effect {
            validate_hdma_config(&format!("enemy:{enemy_id}"), hdma)?;
        }
    }
    Ok(())
}

pub(crate) fn collect_enemy_phase_cycle_errors_by<'a>(
    enemy_ids: impl IntoIterator<Item = &'a str>,
    lookup: impl Fn(&str) -> Option<&'a EnemyDef>,
) -> Vec<(String, ContentError)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Visit {
        Visiting,
        Visited,
    }
    fn dfs_cycle<'a>(
        id: &str,
        lookup: &impl Fn(&str) -> Option<&'a EnemyDef>,
        state: &mut BTreeMap<String, Visit>,
        reported: &mut BTreeSet<String>,
        errors: &mut Vec<(String, ContentError)>,
    ) {
        match state.get(id).copied() {
            Some(Visit::Visiting) => {
                if reported.insert(id.to_string()) {
                    errors.push((
                        id.to_string(),
                        ContentError::InvalidEnemyPhase {
                            enemy: id.to_string(),
                            reason: format!(
                                "phase_transitions graph contains a cycle involving '{id}'"
                            ),
                        },
                    ));
                }
                return;
            }
            Some(Visit::Visited) => return,
            None => {}
        }
        state.insert(id.to_string(), Visit::Visiting);
        if let Some(enemy) = lookup(id) {
            for tr in &enemy.phase_transitions {
                dfs_cycle(&tr.next_enemy_id, lookup, state, reported, errors);
            }
        }
        state.insert(id.to_string(), Visit::Visited);
    }

    let mut visit_state = BTreeMap::new();
    let mut reported = BTreeSet::new();
    let mut errors = Vec::new();
    for enemy_id in enemy_ids {
        dfs_cycle(
            enemy_id,
            &lookup,
            &mut visit_state,
            &mut reported,
            &mut errors,
        );
    }
    errors
}

pub(crate) fn collect_enemy_phase_cycle_errors(
    enemies: &BTreeMap<String, EnemyDef>,
) -> Vec<(String, ContentError)> {
    collect_enemy_phase_cycle_errors_by(enemies.keys().map(String::as_str), |id| enemies.get(id))
}

pub(crate) fn validate_enemy_phase_cycles(
    enemies: &BTreeMap<String, EnemyDef>,
) -> Result<(), ContentError> {
    first_error(
        collect_enemy_phase_cycle_errors(enemies)
            .into_iter()
            .map(|(_, err)| err)
            .collect(),
    )
}

pub(crate) fn validate_enemy_phases(
    enemies: &BTreeMap<String, EnemyDef>,
) -> Result<(), ContentError> {
    for (enemy_id, enemy) in enemies {
        validate_single_enemy_phase_transitions(enemy_id, enemy, enemies)?;
    }
    validate_enemy_phase_cycles(enemies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pendulum_schema::{EnemyAiRule, EnemyTargetPolicy};

    #[test]
    fn validates_new_enemy_ai_conditions_and_actions() {
        let known = BTreeSet::from(["enemy_001"]);

        let bad_party_count = EnemyAiDef {
            turn_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::AlivePartyLessThan { count: 0 },
                action: EnemyAiAction::Wait {
                    label: "Wait".to_string(),
                },
                cooldown_turns: 0,
            }],
            counter_rules: Vec::new(),
        };
        assert!(
            validate_single_enemy_ai("ai_bad_cnt", &bad_party_count, Some(&known), None).is_err()
        );

        let bad_transform = EnemyAiDef {
            turn_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::Always,
                action: EnemyAiAction::Transform {
                    label: "Shift".to_string(),
                    enemy_id: "enemy_999".to_string(),
                    reset_hp: false,
                },
                cooldown_turns: 0,
            }],
            counter_rules: Vec::new(),
        };
        assert!(
            validate_single_enemy_ai("ai_bad_xform", &bad_transform, Some(&known), None).is_err()
        );

        let bad_counter = EnemyAiDef {
            turn_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::Always,
                action: EnemyAiAction::AdjustAiCounter {
                    label: "Noop".to_string(),
                    delta: 0,
                    reset: false,
                },
                cooldown_turns: 0,
            }],
            counter_rules: Vec::new(),
        };
        assert!(validate_single_enemy_ai("ai_bad_adj", &bad_counter, Some(&known), None).is_err());

        let bad_ally_cond = EnemyAiDef {
            turn_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::AllyTargetIs {
                    target: EnemyTargetPolicy::NearestAlly,
                    enemy_id: "enemy_999".to_string(),
                },
                action: EnemyAiAction::Wait {
                    label: "Wait".to_string(),
                },
                cooldown_turns: 0,
            }],
            counter_rules: Vec::new(),
        };
        assert!(
            validate_single_enemy_ai("ai_bad_ally", &bad_ally_cond, Some(&known), None).is_err()
        );

        let valid = EnemyAiDef {
            turn_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::AllOf {
                    conditions: vec![
                        EnemyAiCondition::AlivePartyLessThan { count: 2 },
                        EnemyAiCondition::AllEnemiesOfKind {
                            enemy_id: "enemy_001".to_string(),
                        },
                    ],
                },
                action: EnemyAiAction::Transform {
                    label: "Shift".to_string(),
                    enemy_id: "enemy_001".to_string(),
                    reset_hp: true,
                },
                cooldown_turns: 0,
            }],
            counter_rules: vec![EnemyAiRule {
                condition: EnemyAiCondition::OnDamaged,
                action: EnemyAiAction::AdjustAiCounter {
                    label: "Charge".to_string(),
                    delta: 1,
                    reset: false,
                },
                cooldown_turns: 0,
            }],
        };
        assert!(validate_single_enemy_ai("ai_ok", &valid, Some(&known), None).is_ok());
    }
}
