use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    CharacterDef, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef, MinigameDef,
    MinigameKind, ShopDef, TechDef, TechKind,
};

use crate::diagnostics::Diagnostic;
use crate::sim::can_character_equip;
use crate::vfs_validate::{
    collect_ending_rule_errors, collect_enemy_ai_errors, collect_enemy_phase_cycle_errors,
    collect_hdma_config_errors, collect_minigame_rule_errors, validate_phase_trigger,
};

use super::{LoadedTable, diag_at_json_key, suggest_help};

pub(super) fn validate_characters(
    characters: &LoadedTable<CharacterDef>,
    techs: &LoadedTable<TechDef>,
    items: &LoadedTable<ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (char_id, rec) in &characters.entries {
        if techs.ok {
            for tech_id in &rec.value.starting_techs {
                if !techs.entries.contains_key(tech_id) {
                    let help = suggest_help(tech_id, techs.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_tech",
                        format!(
                            "character '{char_id}' references missing starting tech '{tech_id}'"
                        ),
                        &rec.file,
                        &rec.text,
                        char_id,
                        help,
                    ));
                }
            }
            for entry in &rec.value.learnable_techs {
                let Some(tech) = techs.entries.get(&entry.tech_id) else {
                    let help =
                        suggest_help(&entry.tech_id, techs.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_tech",
                        format!(
                            "character '{char_id}' references missing learnable tech '{}'",
                            entry.tech_id
                        ),
                        &rec.file,
                        &rec.text,
                        char_id,
                        help,
                    ));
                    continue;
                };
                if tech.value.kind != TechKind::Single
                    || (!tech.value.participants.is_empty()
                        && !tech.value.participants.iter().any(|p| p == char_id))
                {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_learnable_tech",
                        format!(
                            "character '{char_id}' cannot learn tech '{}' via TP progression",
                            entry.tech_id
                        ),
                        &rec.file,
                        &rec.text,
                        char_id,
                        None,
                    ));
                }
            }
        }
        if items.ok {
            for item_id in &rec.value.starting_equipment {
                let Some(item) = items.entries.get(item_id) else {
                    let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_item",
                        format!(
                            "character '{char_id}' references missing starting equipment '{item_id}'"
                        ),
                        &rec.file,
                        &rec.text,
                        char_id,
                        help,
                    ));
                    continue;
                };
                if !can_character_equip(&item.value, char_id) {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_equipment",
                        format!(
                            "character '{char_id}' cannot equip starting equipment '{item_id}'"
                        ),
                        &rec.file,
                        &rec.text,
                        char_id,
                        None,
                    ));
                }
            }
        }
    }
}

pub(super) fn validate_techs(
    techs: &LoadedTable<TechDef>,
    characters: &LoadedTable<CharacterDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (tech_id, rec) in &techs.entries {
        if techs.ok {
            for req_id in &rec.value.required_techs {
                if !techs.entries.contains_key(req_id) {
                    let help = suggest_help(req_id, techs.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_tech",
                        format!("tech '{tech_id}' requires missing tech '{req_id}'"),
                        &rec.file,
                        &rec.text,
                        tech_id,
                        help,
                    ));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for participant in &rec.value.participants {
            if characters.ok && !characters.entries.contains_key(participant) {
                let help = suggest_help(participant, characters.entries.keys().map(String::as_str));
                diags.push(diag_at_json_key(
                    "vfs.missing_character",
                    format!("tech '{tech_id}' references missing participant '{participant}'"),
                    &rec.file,
                    &rec.text,
                    tech_id,
                    help,
                ));
            }
            if !seen.insert(participant.as_str()) {
                diags.push(diag_at_json_key(
                    "vfs.duplicate_participant",
                    format!("tech '{tech_id}' lists duplicate participant '{participant}'"),
                    &rec.file,
                    &rec.text,
                    tech_id,
                    None,
                ));
            }
        }
        if !rec.value.participant_mp_costs.is_empty()
            && rec.value.participant_mp_costs.len() != rec.value.participants.len()
        {
            diags.push(diag_at_json_key(
                "vfs.invalid_tech_mp_costs",
                format!(
                    "tech '{tech_id}' participant_mp_costs length does not match participants length"
                ),
                &rec.file,
                &rec.text,
                tech_id,
                None,
            ));
        }
    }
}

pub(super) fn validate_enemies(
    enemies: &LoadedTable<EnemyDef>,
    enemy_ai: &LoadedTable<EnemyAiDef>,
    items: &LoadedTable<ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (enemy_id, rec) in &enemies.entries {
        if items.ok {
            for item_id in [&rec.value.drop_item, &rec.value.charm_item]
                .into_iter()
                .flatten()
            {
                if !items.entries.contains_key(item_id) {
                    let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_item",
                        format!("enemy '{enemy_id}' references missing item '{item_id}'"),
                        &rec.file,
                        &rec.text,
                        enemy_id,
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
            diags.push(diag_at_json_key(
                "vfs.missing_enemy_ai",
                format!("enemy '{enemy_id}' references missing AI script '{ai_id}'"),
                &rec.file,
                &rec.text,
                enemy_id,
                help,
            ));
        }
        for tr in &rec.value.phase_transitions {
            if tr.banner.trim().is_empty() {
                diags.push(diag_at_json_key(
                    "vfs.invalid_enemy_phase",
                    format!("enemy '{enemy_id}' phase transition banner must not be empty"),
                    &rec.file,
                    &rec.text,
                    enemy_id,
                    None,
                ));
            }
            if tr.next_enemy_id == *enemy_id {
                diags.push(diag_at_json_key(
                    "vfs.invalid_enemy_phase",
                    format!("enemy '{enemy_id}' phase transition next_enemy_id cannot self-loop"),
                    &rec.file,
                    &rec.text,
                    enemy_id,
                    None,
                ));
            } else if enemies.ok && !enemies.entries.contains_key(&tr.next_enemy_id) {
                let help = suggest_help(
                    &tr.next_enemy_id,
                    enemies.entries.keys().map(String::as_str),
                );
                diags.push(diag_at_json_key(
                    "vfs.invalid_enemy_phase",
                    format!(
                        "enemy '{enemy_id}' phase transition references missing next_enemy_id '{}'",
                        tr.next_enemy_id
                    ),
                    &rec.file,
                    &rec.text,
                    enemy_id,
                    help,
                ));
            }
            if enemies.ok {
                for spawn_id in &tr.spawn_enemies {
                    if !enemies.entries.contains_key(spawn_id) {
                        let help =
                            suggest_help(spawn_id, enemies.entries.keys().map(String::as_str));
                        diags.push(diag_at_json_key(
                            "vfs.invalid_enemy_phase",
                            format!(
                                "enemy '{enemy_id}' phase transition references missing spawn enemy '{spawn_id}'"
                            ),
                            &rec.file,
                            &rec.text,
                            enemy_id,
                            help,
                        ));
                    }
                }
            }
            if let Err(err) = validate_phase_trigger(enemy_id, &tr.trigger) {
                diags.push(diag_at_json_key(
                    "vfs.invalid_enemy_phase",
                    err.to_string(),
                    &rec.file,
                    &rec.text,
                    enemy_id,
                    None,
                ));
            }
            if let Some(hdma) = &tr.hdma_effect {
                for err in collect_hdma_config_errors(&format!("enemy:{enemy_id}"), hdma) {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_hdma",
                        err.to_string(),
                        &rec.file,
                        &rec.text,
                        enemy_id,
                        None,
                    ));
                }
            }
        }
    }
    if enemies.ok {
        let plain: BTreeMap<String, EnemyDef> = enemies
            .entries
            .iter()
            .map(|(k, r)| (k.clone(), r.value.clone()))
            .collect();
        for (enemy_id, err) in collect_enemy_phase_cycle_errors(&plain) {
            let diag = match enemies.entries.get(&enemy_id) {
                Some(rec) => diag_at_json_key(
                    "vfs.invalid_enemy_phase",
                    err.to_string(),
                    &rec.file,
                    &rec.text,
                    &enemy_id,
                    None,
                ),
                None => Diagnostic::error("vfs.invalid_enemy_phase", err.to_string()),
            };
            diags.push(diag);
        }
    }
}

pub(super) fn validate_enemy_ai(
    enemy_ai: &LoadedTable<EnemyAiDef>,
    enemies: &LoadedTable<EnemyDef>,
    techs: &LoadedTable<TechDef>,
    diags: &mut Vec<Diagnostic>,
) {
    let known_enemies: Option<BTreeSet<&str>> = enemies
        .ok
        .then(|| enemies.entries.keys().map(String::as_str).collect());
    let known_techs: Option<BTreeSet<&str>> = techs
        .ok
        .then(|| techs.entries.keys().map(String::as_str).collect());
    for (ai_id, rec) in &enemy_ai.entries {
        for err in collect_enemy_ai_errors(
            ai_id,
            &rec.value,
            known_enemies.as_ref(),
            known_techs.as_ref(),
        ) {
            diags.push(diag_at_json_key(
                "vfs.invalid_enemy_ai",
                err.to_string(),
                &rec.file,
                &rec.text,
                ai_id,
                None,
            ));
        }
    }
}

pub(super) fn validate_shops(
    shops: &LoadedTable<ShopDef>,
    items: &LoadedTable<ItemDef>,
    diags: &mut Vec<Diagnostic>,
) {
    if !items.ok {
        return;
    }
    for (shop_id, rec) in &shops.entries {
        for item_id in &rec.value.items {
            if !items.entries.contains_key(item_id) {
                let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
                diags.push(diag_at_json_key(
                    "vfs.missing_item",
                    format!("shop '{shop_id}' references missing item '{item_id}'"),
                    &rec.file,
                    &rec.text,
                    shop_id,
                    help,
                ));
            }
        }
    }
}

pub(super) fn validate_eras(
    eras: &LoadedTable<EraDef>,
    maps: &LoadedTable<MapDef>,
    diags: &mut Vec<Diagnostic>,
) {
    if !maps.ok {
        return;
    }
    for (era_id, rec) in &eras.entries {
        let Some(map) = maps.entries.get(&rec.value.overworld_map) else {
            let help = suggest_help(
                &rec.value.overworld_map,
                maps.entries.keys().map(String::as_str),
            );
            diags.push(diag_at_json_key(
                "vfs.missing_map",
                format!(
                    "era '{era_id}' references missing overworld map '{}'",
                    rec.value.overworld_map
                ),
                &rec.file,
                &rec.text,
                era_id,
                help,
            ));
            continue;
        };
        if let Some(spawn_id) = &rec.value.default_spawn
            && !map.value.spawns.iter().any(|sp| sp.id == *spawn_id)
        {
            let help = suggest_help(spawn_id, map.value.spawns.iter().map(|sp| sp.id.as_str()));
            diags.push(diag_at_json_key(
                "vfs.missing_spawn",
                format!(
                    "era '{era_id}' references missing default_spawn '{spawn_id}' on map '{}'",
                    rec.value.overworld_map
                ),
                &rec.file,
                &rec.text,
                era_id,
                help,
            ));
        }
    }
}

pub(super) fn validate_minigames_multi(
    minigames: &LoadedTable<MinigameDef>,
    items: &LoadedTable<ItemDef>,
    maps: &LoadedTable<MapDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (id, rec) in &minigames.entries {
        if items.ok
            && let Some(item_id) = &rec.value.reward_item
            && !items.entries.contains_key(item_id)
        {
            let help = suggest_help(item_id, items.entries.keys().map(String::as_str));
            diags.push(diag_at_json_key(
                "vfs.missing_item",
                format!("minigame '{id}' references missing reward_item '{item_id}'"),
                &rec.file,
                &rec.text,
                id,
                help,
            ));
        }

        let track = match &rec.value.kind {
            MinigameKind::Mode7Race(cfg) if maps.ok => {
                let found = maps.entries.get(&cfg.track_map).map(|m| &m.value);
                if found.is_none() {
                    let help =
                        suggest_help(&cfg.track_map, maps.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_map",
                        format!(
                            "minigame '{id}' references missing track_map '{}'",
                            cfg.track_map
                        ),
                        &rec.file,
                        &rec.text,
                        id,
                        help,
                    ));
                }
                found
            }
            _ => None,
        };

        for err in collect_minigame_rule_errors(id, &rec.value, track) {
            diags.push(diag_at_json_key(
                "vfs.invalid_minigame",
                err.to_string(),
                &rec.file,
                &rec.text,
                id,
                None,
            ));
        }
    }
}

pub(super) fn validate_endings_multi(
    endings: &LoadedTable<EndingDef>,
    characters: &LoadedTable<CharacterDef>,
    flags: &LoadedTable<FlagDef>,
    diags: &mut Vec<Diagnostic>,
) {
    for (id, rec) in &endings.entries {
        for err in collect_ending_rule_errors(id, &rec.value) {
            diags.push(diag_at_json_key(
                "vfs.invalid_ending",
                err.to_string(),
                &rec.file,
                &rec.text,
                id,
                None,
            ));
        }
        if characters.ok {
            for char_id in &rec.value.required_party {
                if !characters.entries.contains_key(char_id) {
                    let help = suggest_help(char_id, characters.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_character",
                        format!(
                            "ending '{id}' required_party references missing character '{char_id}'"
                        ),
                        &rec.file,
                        &rec.text,
                        id,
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
                for flag in list {
                    if !flags.entries.contains_key(flag) {
                        let help = suggest_help(flag, flags.entries.keys().map(String::as_str));
                        diags.push(diag_at_json_key(
                            "vfs.unknown_flag",
                            format!("ending '{id}' {field} references undeclared flag '{flag}'"),
                            &rec.file,
                            &rec.text,
                            id,
                            help,
                        ));
                    }
                }
            }
        }
    }
}
