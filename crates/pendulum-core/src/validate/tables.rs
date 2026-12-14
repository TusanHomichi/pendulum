use std::collections::BTreeSet;

use pendulum_schema::{
    CharacterDef, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef, MinigameDef,
    MinigameKind, ShopDef, TechDef, TechKind,
};

use crate::diagnostics::Diagnostic;
use crate::sim::can_character_equip;
use crate::vfs_validate::{
    collect_ending_rule_errors_with_fields, collect_enemy_ai_rules_errors,
    collect_enemy_phase_cycle_errors_by, collect_hdma_config_errors,
    collect_minigame_rule_errors_with_fields, validate_phase_trigger,
};

use super::locate::{AttrCandidate, JsonStep, SourceLocator, SpanTarget};
use super::{LoadedTable, suggest_help};

pub(super) fn validate_characters(
    locator: &SourceLocator<'_>,
    characters: &LoadedTable<'_, CharacterDef>,
    techs: &LoadedTable<'_, TechDef>,
    items: &LoadedTable<'_, ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (char_id, rec) in &characters.entries {
        let doc = rec.doc.as_ref();
        if techs.ok {
            for (idx, tech_id) in rec.value.starting_techs.iter().enumerate() {
                if !techs.entries.contains_key(tech_id) {
                    let help = suggest_help(tech_id, techs.entries.keys().map(String::as_str));
                    let steps = [JsonStep::Field("starting_techs"), JsonStep::Index(idx)];
                    let cands = [AttrCandidate::field_value(&["starting_techs"], &steps)];
                    diags.push(locator.diag_record(
                        doc,
                        char_id,
                        "vfs.missing_tech",
                        format!(
                            "character '{char_id}' references missing starting tech '{tech_id}'"
                        ),
                        &cands,
                        help,
                    ));
                }
            }
            for (idx, entry) in rec.value.learnable_techs.iter().enumerate() {
                let steps = [
                    JsonStep::Field("learnable_techs"),
                    JsonStep::Index(idx),
                    JsonStep::Field("tech_id"),
                ];
                let cands = [AttrCandidate::field_value(&["learnable_techs"], &steps)];
                let Some(tech) = techs.entries.get(&entry.tech_id) else {
                    let help =
                        suggest_help(&entry.tech_id, techs.entries.keys().map(String::as_str));
                    diags.push(locator.diag_record(
                        doc,
                        char_id,
                        "vfs.missing_tech",
                        format!(
                            "character '{char_id}' references missing learnable tech '{}'",
                            entry.tech_id
                        ),
                        &cands,
                        help,
                    ));
                    continue;
                };
                if tech.value.kind != TechKind::Single
                    || (!tech.value.participants.is_empty()
                        && !tech.value.participants.iter().any(|p| p == char_id))
                {
                    diags.push(locator.diag_record(
                        doc,
                        char_id,
                        "vfs.invalid_learnable_tech",
                        format!(
                            "character '{char_id}' cannot learn tech '{}' via TP progression",
                            entry.tech_id
                        ),
                        &cands,
                        None,
                    ));
                }
            }
        }
        if items.ok {
            for (idx, item_id) in rec.value.starting_equipment.iter().enumerate() {
                let steps = [JsonStep::Field("starting_equipment"), JsonStep::Index(idx)];
                let cands = [AttrCandidate::field_value(&["starting_equipment"], &steps)];
                let Some(item) = items.entries.get(item_id) else {
                    let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                    diags.push(locator.diag_record(
                        doc,
                        char_id,
                        "vfs.missing_item",
                        format!(
                            "character '{char_id}' references missing starting equipment '{item_id}'"
                        ),
                        &cands,
                        help,
                    ));
                    continue;
                };
                if !can_character_equip(&item.value, char_id) {
                    diags.push(locator.diag_record(
                        doc,
                        char_id,
                        "vfs.invalid_equipment",
                        format!(
                            "character '{char_id}' cannot equip starting equipment '{item_id}'"
                        ),
                        &cands,
                        None,
                    ));
                }
            }
        }
    }
}

pub(super) fn validate_techs(
    locator: &SourceLocator<'_>,
    techs: &LoadedTable<'_, TechDef>,
    characters: &LoadedTable<'_, CharacterDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (tech_id, rec) in &techs.entries {
        let doc = rec.doc.as_ref();
        if techs.ok {
            for (idx, req_id) in rec.value.required_techs.iter().enumerate() {
                if !techs.entries.contains_key(req_id) {
                    let help = suggest_help(req_id, techs.entries.keys().map(String::as_str));
                    let steps = [JsonStep::Field("required_techs"), JsonStep::Index(idx)];
                    let cands = [AttrCandidate::field_value(&["required_techs"], &steps)];
                    diags.push(locator.diag_record(
                        doc,
                        tech_id,
                        "vfs.missing_tech",
                        format!("tech '{tech_id}' requires missing tech '{req_id}'"),
                        &cands,
                        help,
                    ));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for (idx, participant) in rec.value.participants.iter().enumerate() {
            let steps = [JsonStep::Field("participants"), JsonStep::Index(idx)];
            let cands = [AttrCandidate::field_value(&["participants"], &steps)];
            if characters.ok && !characters.entries.contains_key(participant) {
                let help = suggest_help(participant, characters.entries.keys().map(String::as_str));
                diags.push(locator.diag_record(
                    doc,
                    tech_id,
                    "vfs.missing_character",
                    format!("tech '{tech_id}' references missing participant '{participant}'"),
                    &cands,
                    help,
                ));
            }
            if !seen.insert(participant.as_str()) {
                diags.push(locator.diag_record(
                    doc,
                    tech_id,
                    "vfs.duplicate_participant",
                    format!("tech '{tech_id}' lists duplicate participant '{participant}'"),
                    &cands,
                    None,
                ));
            }
        }
        if !rec.value.participant_mp_costs.is_empty()
            && rec.value.participant_mp_costs.len() != rec.value.participants.len()
        {
            let cands = [
                AttrCandidate::field_key(
                    &["participant_mp_costs"],
                    &[JsonStep::Field("participant_mp_costs")],
                ),
                AttrCandidate::field_key(&["participants"], &[JsonStep::Field("participants")]),
            ];
            diags.push(locator.diag_record(
                doc,
                tech_id,
                "vfs.invalid_tech_mp_costs",
                format!(
                    "tech '{tech_id}' participant_mp_costs length does not match participants length"
                ),
                &cands,
                None,
            ));
        }
    }
}

pub(super) fn validate_enemies(
    locator: &SourceLocator<'_>,
    enemies: &LoadedTable<'_, EnemyDef>,
    enemy_ai: &LoadedTable<'_, EnemyAiDef>,
    items: &LoadedTable<'_, ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (enemy_id, rec) in &enemies.entries {
        let doc = rec.doc.as_ref();
        if items.ok {
            for (field, item_opt) in [
                ("drop_item", &rec.value.drop_item),
                ("charm_item", &rec.value.charm_item),
            ] {
                if let Some(item_id) = item_opt
                    && !items.entries.contains_key(item_id)
                {
                    let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                    let fields = [field];
                    let steps = [JsonStep::Field(field)];
                    let cands = [AttrCandidate::field_value(&fields, &steps)];
                    diags.push(locator.diag_record(
                        doc,
                        enemy_id,
                        "vfs.missing_item",
                        format!("enemy '{enemy_id}' references missing item '{item_id}'"),
                        &cands,
                        help,
                    ));
                }
            }
        }
        if enemy_ai.ok
            && let Some(ai_id) = &rec.value.ai_script
            && !enemy_ai.entries.contains_key(ai_id)
        {
            let help = suggest_help(ai_id, enemy_ai.entries.keys().map(String::as_str));
            let cands = [AttrCandidate::field_value(
                &["ai_script"],
                &[JsonStep::Field("ai_script")],
            )];
            diags.push(locator.diag_record(
                doc,
                enemy_id,
                "vfs.missing_enemy_ai",
                format!("enemy '{enemy_id}' references missing AI script '{ai_id}'"),
                &cands,
                help,
            ));
        }
        for (idx, tr) in rec.value.phase_transitions.iter().enumerate() {
            if tr.banner.trim().is_empty() {
                let steps = [
                    JsonStep::Field("phase_transitions"),
                    JsonStep::Index(idx),
                    JsonStep::Field("banner"),
                ];
                let cands = [AttrCandidate::field_value(&["phase_transitions"], &steps)];
                diags.push(locator.diag_record(
                    doc,
                    enemy_id,
                    "vfs.invalid_enemy_phase",
                    format!("enemy '{enemy_id}' phase transition banner must not be empty"),
                    &cands,
                    None,
                ));
            }
            if tr.next_enemy_id == *enemy_id {
                let steps = [
                    JsonStep::Field("phase_transitions"),
                    JsonStep::Index(idx),
                    JsonStep::Field("next_enemy_id"),
                ];
                let cands = [AttrCandidate::field_value(&["phase_transitions"], &steps)];
                diags.push(locator.diag_record(
                    doc,
                    enemy_id,
                    "vfs.invalid_enemy_phase",
                    format!("enemy '{enemy_id}' phase transition next_enemy_id cannot self-loop"),
                    &cands,
                    None,
                ));
            } else if enemies.ok && !enemies.entries.contains_key(&tr.next_enemy_id) {
                let help = suggest_help(
                    &tr.next_enemy_id,
                    enemies.entries.keys().map(String::as_str),
                );
                let steps = [
                    JsonStep::Field("phase_transitions"),
                    JsonStep::Index(idx),
                    JsonStep::Field("next_enemy_id"),
                ];
                let cands = [AttrCandidate::field_value(&["phase_transitions"], &steps)];
                diags.push(locator.diag_record(
                    doc,
                    enemy_id,
                    "vfs.invalid_enemy_phase",
                    format!(
                        "enemy '{enemy_id}' phase transition references missing next_enemy_id '{}'",
                        tr.next_enemy_id
                    ),
                    &cands,
                    help,
                ));
            }
            if enemies.ok {
                for (spawn_idx, spawn_id) in tr.spawn_enemies.iter().enumerate() {
                    if !enemies.entries.contains_key(spawn_id) {
                        let help =
                            suggest_help(spawn_id, enemies.entries.keys().map(String::as_str));
                        let steps = [
                            JsonStep::Field("phase_transitions"),
                            JsonStep::Index(idx),
                            JsonStep::Field("spawn_enemies"),
                            JsonStep::Index(spawn_idx),
                        ];
                        let cands = [AttrCandidate::field_value(&["phase_transitions"], &steps)];
                        diags.push(locator.diag_record(
                            doc,
                            enemy_id,
                            "vfs.invalid_enemy_phase",
                            format!(
                                "enemy '{enemy_id}' phase transition references missing spawn enemy '{spawn_id}'"
                            ),
                            &cands,
                            help,
                        ));
                    }
                }
            }
            if let Err(err) = validate_phase_trigger(enemy_id, &tr.trigger) {
                let steps = [
                    JsonStep::Field("phase_transitions"),
                    JsonStep::Index(idx),
                    JsonStep::Field("trigger"),
                ];
                let cands = [AttrCandidate::field_key(&["phase_transitions"], &steps)];
                diags.push(locator.diag_record(
                    doc,
                    enemy_id,
                    "vfs.invalid_enemy_phase",
                    err.to_string(),
                    &cands,
                    None,
                ));
            }
            if let Some(hdma) = &tr.hdma_effect {
                let steps = [
                    JsonStep::Field("phase_transitions"),
                    JsonStep::Index(idx),
                    JsonStep::Field("hdma_effect"),
                ];
                let cands = [AttrCandidate::field_key(&["phase_transitions"], &steps)];
                for err in collect_hdma_config_errors(&format!("enemy:{enemy_id}"), hdma) {
                    diags.push(locator.diag_record(
                        doc,
                        enemy_id,
                        "vfs.invalid_hdma",
                        err.to_string(),
                        &cands,
                        None,
                    ));
                }
            }
        }
    }
    if enemies.ok
        && enemies
            .entries
            .values()
            .any(|rec| !rec.value.phase_transitions.is_empty())
    {
        for (enemy_id, err) in
            collect_enemy_phase_cycle_errors_by(enemies.entries.keys().map(String::as_str), |id| {
                enemies.entries.get(id).map(|rec| &rec.value)
            })
        {
            let diag = match enemies.entries.get(&enemy_id) {
                Some(rec) => {
                    let cands = [AttrCandidate::field_key(
                        &["phase_transitions"],
                        &[JsonStep::Field("phase_transitions")],
                    )];
                    locator.diag_record(
                        rec.doc.as_ref(),
                        &enemy_id,
                        "vfs.invalid_enemy_phase",
                        err.to_string(),
                        &cands,
                        None,
                    )
                }
                None => Diagnostic::error("vfs.invalid_enemy_phase", err.to_string()),
            };
            diags.push(diag);
        }
    }
}

pub(super) fn validate_enemy_ai(
    locator: &SourceLocator<'_>,
    enemy_ai: &LoadedTable<'_, EnemyAiDef>,
    enemies: &LoadedTable<'_, EnemyDef>,
    techs: &LoadedTable<'_, TechDef>,
    diags: &mut Vec<Diagnostic>,
) {
    let known_enemies: Option<BTreeSet<&str>> = enemies
        .ok
        .then(|| enemies.entries.keys().map(String::as_str).collect());
    let known_techs: Option<BTreeSet<&str>> = techs
        .ok
        .then(|| techs.entries.keys().map(String::as_str).collect());
    for (ai_id, rec) in &enemy_ai.entries {
        let doc = rec.doc.as_ref();
        for (field, rules) in [
            ("turn_rules", &rec.value.turn_rules),
            ("counter_rules", &rec.value.counter_rules),
        ] {
            let fields = [field];
            for (rule_idx, err) in collect_enemy_ai_rules_errors(
                ai_id,
                rules,
                known_enemies.as_ref(),
                known_techs.as_ref(),
            ) {
                let steps = [JsonStep::Field(field), JsonStep::Index(rule_idx)];
                let cands = [AttrCandidate::field_value(&fields, &steps)];
                diags.push(locator.diag_record(
                    doc,
                    ai_id,
                    "vfs.invalid_enemy_ai",
                    err.to_string(),
                    &cands,
                    None,
                ));
            }
        }
    }
}

pub(super) fn validate_shops(
    locator: &SourceLocator<'_>,
    shops: &LoadedTable<'_, ShopDef>,
    items: &LoadedTable<'_, ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    if !items.ok {
        return;
    }
    for (shop_id, rec) in &shops.entries {
        let doc = rec.doc.as_ref();
        for (idx, item_id) in rec.value.items.iter().enumerate() {
            if !items.entries.contains_key(item_id) {
                let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                let steps = [JsonStep::Field("items"), JsonStep::Index(idx)];
                let cands = [AttrCandidate::field_value(&["items"], &steps)];
                diags.push(locator.diag_record(
                    doc,
                    shop_id,
                    "vfs.missing_item",
                    format!("shop '{shop_id}' references missing item '{item_id}'"),
                    &cands,
                    help,
                ));
            }
        }
    }
}

pub(super) fn validate_eras(
    locator: &SourceLocator<'_>,
    eras: &LoadedTable<'_, EraDef>,
    maps: &LoadedTable<'_, MapDef>,
    diags: &mut Vec<Diagnostic>,
) {
    if !maps.ok {
        return;
    }
    for (era_id, rec) in &eras.entries {
        let doc = rec.doc.as_ref();
        let Some(map) = maps.entries.get(&rec.value.overworld_map) else {
            let help = suggest_help(
                &rec.value.overworld_map,
                maps.entries.keys().map(String::as_str),
            );
            let cands = [AttrCandidate::field_value(
                &["overworld_map"],
                &[JsonStep::Field("overworld_map")],
            )];
            diags.push(locator.diag_record(
                doc,
                era_id,
                "vfs.missing_map",
                format!(
                    "era '{era_id}' references missing overworld map '{}'",
                    rec.value.overworld_map
                ),
                &cands,
                help,
            ));
            continue;
        };
        if let Some(spawn_id) = &rec.value.default_spawn
            && !map.value.spawns.iter().any(|sp| sp.id == *spawn_id)
        {
            let help = suggest_help(spawn_id, map.value.spawns.iter().map(|sp| sp.id.as_str()));
            let cands = [
                AttrCandidate::field_value(&["default_spawn"], &[JsonStep::Field("default_spawn")]),
                AttrCandidate::field_value(&["overworld_map"], &[JsonStep::Field("overworld_map")]),
            ];
            diags.push(locator.diag_record(
                doc,
                era_id,
                "vfs.missing_spawn",
                format!(
                    "era '{era_id}' references missing default_spawn '{spawn_id}' on map '{}'",
                    rec.value.overworld_map
                ),
                &cands,
                help,
            ));
        }
    }
}

pub(super) fn validate_minigames_multi(
    locator: &SourceLocator<'_>,
    minigames: &LoadedTable<'_, MinigameDef>,
    items: &LoadedTable<'_, ItemDef>,
    maps: &LoadedTable<'_, MapDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (id, rec) in &minigames.entries {
        let doc = rec.doc.as_ref();
        if items.ok
            && let Some(item_id) = &rec.value.reward_item
            && !items.entries.contains_key(item_id)
        {
            let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
            let cands = [AttrCandidate::field_value(
                &["reward_item"],
                &[JsonStep::Field("reward_item")],
            )];
            diags.push(locator.diag_record(
                doc,
                id,
                "vfs.missing_item",
                format!("minigame '{id}' references missing reward_item '{item_id}'"),
                &cands,
                help,
            ));
        }

        let track = match &rec.value.kind {
            MinigameKind::Mode7Race(cfg) if maps.ok => {
                let found = maps.entries.get(&cfg.track_map).map(|m| &m.value);
                if found.is_none() {
                    let help =
                        suggest_help(&cfg.track_map, maps.entries.keys().map(String::as_str));
                    let steps = [JsonStep::Field("kind"), JsonStep::Field("track_map")];
                    let cands = [AttrCandidate {
                        ledger_fields: &["kind", "track_map"],
                        include_descendants: false,
                        json_steps: &steps,
                        span_target: SpanTarget::Value,
                    }];
                    diags.push(locator.diag_record(
                        doc,
                        id,
                        "vfs.missing_map",
                        format!(
                            "minigame '{id}' references missing track_map '{}'",
                            cfg.track_map
                        ),
                        &cands,
                        help,
                    ));
                }
                found
            }
            _ => None,
        };

        for (fields, subtree, err) in
            collect_minigame_rule_errors_with_fields(id, &rec.value, track)
        {
            let steps: Vec<[JsonStep<'_>; 1]> =
                fields.iter().map(|&f| [JsonStep::Field(f)]).collect();
            let cands: Vec<AttrCandidate<'_>> = fields
                .iter()
                .zip(&steps)
                .map(|(f, step)| AttrCandidate {
                    ledger_fields: std::slice::from_ref(f),
                    include_descendants: subtree,
                    json_steps: step,
                    span_target: SpanTarget::Key,
                })
                .collect();
            diags.push(locator.diag_record(
                doc,
                id,
                "vfs.invalid_minigame",
                err.to_string(),
                &cands,
                None,
            ));
        }
    }
}

pub(super) fn validate_endings_multi(
    locator: &SourceLocator<'_>,
    endings: &LoadedTable<'_, EndingDef>,
    characters: &LoadedTable<'_, CharacterDef>,
    flags: &LoadedTable<'_, FlagDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (id, rec) in &endings.entries {
        let doc = rec.doc.as_ref();
        for (fields, err) in collect_ending_rule_errors_with_fields(id, &rec.value) {
            let steps: Vec<[JsonStep<'_>; 1]> =
                fields.iter().map(|&f| [JsonStep::Field(f)]).collect();
            let cands: Vec<AttrCandidate<'_>> = fields
                .iter()
                .zip(&steps)
                .map(|(f, step)| AttrCandidate {
                    ledger_fields: std::slice::from_ref(f),
                    include_descendants: false,
                    json_steps: step,
                    span_target: SpanTarget::Key,
                })
                .collect();
            diags.push(locator.diag_record(
                doc,
                id,
                "vfs.invalid_ending",
                err.to_string(),
                &cands,
                None,
            ));
        }
        if characters.ok {
            for (idx, char_id) in rec.value.required_party.iter().enumerate() {
                if !characters.entries.contains_key(char_id) {
                    let help = suggest_help(char_id, characters.entries.keys().map(String::as_str));
                    let steps = [JsonStep::Field("required_party"), JsonStep::Index(idx)];
                    let cands = [AttrCandidate::field_value(&["required_party"], &steps)];
                    diags.push(locator.diag_record(
                        doc,
                        id,
                        "vfs.missing_character",
                        format!(
                            "ending '{id}' required_party references missing character '{char_id}'"
                        ),
                        &cands,
                        help,
                    ));
                }
            }
        }
        if flags.ok {
            for (field, list) in [
                ("required_flags", &rec.value.required_flags),
                ("forbidden_flags", &rec.value.forbidden_flags),
            ] {
                let fields = [field];
                for (idx, flag) in list.iter().enumerate() {
                    if !flags.entries.contains_key(flag) {
                        let help = suggest_help(flag, flags.entries.keys().map(String::as_str));
                        let steps = [JsonStep::Field(field), JsonStep::Index(idx)];
                        let cands = [AttrCandidate::field_value(&fields, &steps)];
                        diags.push(locator.diag_record(
                            doc,
                            id,
                            "vfs.unknown_flag",
                            format!("ending '{id}' {field} references undeclared flag '{flag}'"),
                            &cands,
                            help,
                        ));
                    }
                }
            }
        }
    }
}
