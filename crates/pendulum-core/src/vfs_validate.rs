use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    CharacterDef, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, HdmaEffectConfig, ItemDef,
    MapDef, MapExit, MinigameDef, MinigameKind, ShopDef, TechDef, TechKind,
};

use crate::script::{ScriptCondition, ScriptHandlerKind, ScriptOp};
use crate::sim::{can_character_equip, validate_tile_copy_op_for_map};
use crate::vfs::ContentError;
use crate::viewport::MAX_BOTTOM_BLANK_ROWS;

pub(crate) use crate::vfs_validate_enemy::{
    collect_enemy_ai_rules_errors, collect_enemy_phase_cycle_errors_by, validate_enemy_phases,
    validate_phase_trigger, validate_single_enemy_ai,
};

pub(crate) fn first_error(errors: Vec<ContentError>) -> Result<(), ContentError> {
    match errors.into_iter().next() {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

pub(crate) fn validate_eras_and_maps(
    eras: &BTreeMap<String, EraDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for (era_id, era) in eras {
        let Some(map) = maps.get(&era.overworld_map) else {
            return Err(ContentError::MissingEraMap {
                era: era_id.clone(),
                map: era.overworld_map.clone(),
            });
        };
        if let Some(spawn_id) = &era.default_spawn
            && !map.spawns.iter().any(|sp| sp.id == *spawn_id)
        {
            return Err(ContentError::MissingEraSpawn {
                era: era_id.clone(),
                map: era.overworld_map.clone(),
                spawn: spawn_id.clone(),
            });
        }
    }
    for map in maps.values() {
        if let Some(era_id) = &map.era
            && !eras.contains_key(era_id)
        {
            return Err(ContentError::UnknownMapEra {
                map: map.id.clone(),
                era: era_id.clone(),
            });
        }
    }
    Ok(())
}

/// Boot and script diagnostics check the same references in source order.
/// Keep the argument index so diagnostics can point to the individual ID.
pub(crate) fn battle_reference_errors(
    script_id: &str,
    op: &ScriptOp,
    has_enemy: impl Fn(&str) -> bool,
    has_actor: impl Fn(&str) -> bool,
) -> Vec<(usize, ContentError)> {
    let mut errors = Vec::new();
    let missing_enemy = |encounter: &str, enemy: &str| ContentError::MissingEnemy {
        script: script_id.to_string(),
        encounter: encounter.to_string(),
        enemy: enemy.to_string(),
    };
    match op {
        ScriptOp::StartBattle {
            encounter_id,
            enemies,
        } => {
            for (i, enemy) in enemies.iter().enumerate() {
                if !has_enemy(enemy) {
                    errors.push((i + 1, missing_enemy(encounter_id, enemy)));
                }
            }
        }
        ScriptOp::StartFieldBattle {
            encounter_id,
            candidates,
            ..
        } => {
            for (i, candidate) in candidates.iter().enumerate() {
                let arg = 1 + 3 * i;
                if !has_actor(&candidate.actor_id) {
                    errors.push((
                        arg,
                        ContentError::MissingFieldActor {
                            script: script_id.to_string(),
                            encounter: encounter_id.clone(),
                            actor: candidate.actor_id.clone(),
                        },
                    ));
                }
                if !has_enemy(&candidate.enemy_id) {
                    errors.push((arg + 1, missing_enemy(encounter_id, &candidate.enemy_id)));
                }
            }
        }
        _ => {}
    }
    errors
}

pub(crate) struct ScriptTables<'a> {
    pub(crate) enemies: &'a BTreeMap<String, EnemyDef>,
    pub(crate) shops: &'a BTreeMap<String, ShopDef>,
    pub(crate) eras: &'a BTreeMap<String, EraDef>,
    pub(crate) minigames: &'a BTreeMap<String, MinigameDef>,
    pub(crate) maps: &'a BTreeMap<String, MapDef>,
    pub(crate) endings: &'a BTreeMap<String, EndingDef>,
}

pub(crate) fn validate_script_references(
    script_id: &str,
    handler: &(ScriptHandlerKind, String),
    ops: &[ScriptOp],
    tables: &ScriptTables<'_>,
) -> Result<(), ContentError> {
    let ScriptTables {
        enemies,
        shops,
        eras,
        minigames,
        maps,
        endings,
    } = tables;
    // A script can be shared across maps. An unbound script has no actor
    // constraint, while a bound map with zero actors admits none.
    let bound_actors = std::cell::LazyCell::new(|| {
        let mut actors: Option<BTreeSet<&str>> = None;
        for map in maps
            .values()
            .filter(|map| map.script.as_deref() == Some(script_id))
        {
            actors
                .get_or_insert_with(BTreeSet::new)
                .extend(map.actors.iter().map(|actor| actor.id.as_str()));
        }
        actors
    });
    for op in ops {
        match op {
            ScriptOp::StartBattle { .. } | ScriptOp::StartFieldBattle { .. } => {
                let errors = battle_reference_errors(
                    script_id,
                    op,
                    |id| enemies.contains_key(id),
                    |id| bound_actors.as_ref().is_none_or(|ids| ids.contains(id)),
                );
                if let Some((_, error)) = errors.into_iter().next() {
                    return Err(error);
                }
            }
            ScriptOp::StartMinigame { minigame_id } => {
                if !minigames.contains_key(minigame_id) {
                    return Err(ContentError::MissingMinigame {
                        script: script_id.to_string(),
                        minigame: minigame_id.clone(),
                    });
                }
            }
            ScriptOp::OpenShop { shop_id } => {
                if !shops.contains_key(shop_id) {
                    return Err(ContentError::MissingShop {
                        script: script_id.to_string(),
                        shop: shop_id.clone(),
                    });
                }
            }
            ScriptOp::TriggerEnding {
                ending_id: Some(ending_id),
            } => {
                if !endings.contains_key(ending_id) {
                    return Err(ContentError::MissingEnding {
                        script: script_id.to_string(),
                        ending: ending_id.clone(),
                    });
                }
            }
            ScriptOp::SetEra { era_id } => {
                if !eras.contains_key(era_id) {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                }
            }
            ScriptOp::TravelEra { era_id, spawn_id } => {
                let Some(era) = eras.get(era_id) else {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                };
                if let Some(sid) = spawn_id
                    && let Some(map) = maps.get(&era.overworld_map)
                    && !map.spawns.iter().any(|sp| sp.id == *sid)
                {
                    return Err(ContentError::MissingEraSpawn {
                        era: era_id.clone(),
                        map: era.overworld_map.clone(),
                        spawn: sid.clone(),
                    });
                }
            }
            ScriptOp::CopyTiles(copy) => {
                for map in maps.values().filter(|map| {
                    map.script.as_deref() == Some(script_id)
                        && handler.0.applies_to(&handler.1, map)
                }) {
                    if let Err(reason) = validate_tile_copy_op_for_map(map, copy) {
                        return Err(ContentError::InvalidScriptTileCopy {
                            script: script_id.to_owned(),
                            map: map.id.clone(),
                            reason: reason.to_string(),
                        });
                    }
                }
            }
            ScriptOp::If {
                condition,
                then_ops,
                else_ops,
                ..
            } => {
                if let ScriptCondition::Era(era_id) = condition
                    && !eras.contains_key(era_id)
                {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                }
                validate_script_references(script_id, handler, then_ops, tables)?;
                validate_script_references(script_id, handler, else_ops, tables)?;
            }
            ScriptOp::Choice { options, .. } => {
                for option in options {
                    validate_script_references(script_id, handler, &option.ops, tables)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn validate_database_tables(
    characters: &BTreeMap<String, CharacterDef>,
    enemies: &BTreeMap<String, EnemyDef>,
    enemy_ai: &BTreeMap<String, EnemyAiDef>,
    techs: &BTreeMap<String, TechDef>,
    items: &BTreeMap<String, ItemDef>,
    shops: &BTreeMap<String, ShopDef>,
) -> Result<(), ContentError> {
    for (char_id, character) in characters {
        for tech_id in &character.starting_techs {
            if !techs.contains_key(tech_id) {
                return Err(ContentError::MissingTech {
                    character: char_id.clone(),
                    tech: tech_id.clone(),
                });
            }
        }
        for entry in &character.learnable_techs {
            let Some(tech) = techs.get(&entry.tech_id) else {
                return Err(ContentError::MissingTech {
                    character: char_id.clone(),
                    tech: entry.tech_id.clone(),
                });
            };
            if tech.kind != TechKind::Single
                || (!tech.participants.is_empty()
                    && !tech.participants.iter().any(|p| p == char_id))
            {
                return Err(ContentError::InvalidLearnableTech {
                    character: char_id.clone(),
                    tech: entry.tech_id.clone(),
                });
            }
        }
        for item_id in &character.starting_equipment {
            let Some(item) = items.get(item_id) else {
                return Err(ContentError::MissingStartingEquipment {
                    character: char_id.clone(),
                    item: item_id.clone(),
                });
            };
            if !can_character_equip(item, char_id) {
                return Err(ContentError::InvalidStartingEquipment {
                    character: char_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
    }
    for (tech_id, tech) in techs {
        for req_id in &tech.required_techs {
            if !techs.contains_key(req_id) {
                return Err(ContentError::MissingRequiredTech {
                    tech: tech_id.clone(),
                    required: req_id.clone(),
                });
            }
        }
        let mut seen_participants = Vec::with_capacity(tech.participants.len());
        for participant in &tech.participants {
            if !characters.contains_key(participant) {
                return Err(ContentError::MissingTechParticipant {
                    tech: tech_id.clone(),
                    character: participant.clone(),
                });
            }
            if seen_participants.contains(&participant) {
                return Err(ContentError::DuplicateTechParticipant {
                    tech: tech_id.clone(),
                    character: participant.clone(),
                });
            }
            seen_participants.push(participant);
        }
        if !tech.participant_mp_costs.is_empty()
            && tech.participant_mp_costs.len() != tech.participants.len()
        {
            return Err(ContentError::InvalidTechMpCosts {
                tech: tech_id.clone(),
            });
        }
    }
    for (enemy_id, enemy) in enemies {
        for item_id in [&enemy.drop_item, &enemy.charm_item].into_iter().flatten() {
            if !items.contains_key(item_id) {
                return Err(ContentError::MissingDropItem {
                    enemy: enemy_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
        if let Some(ai_id) = &enemy.ai_script
            && !enemy_ai.contains_key(ai_id)
        {
            return Err(ContentError::MissingEnemyAi {
                enemy: enemy_id.clone(),
                ai_script: ai_id.clone(),
            });
        }
    }
    validate_enemy_phases(enemies)?;
    let known_enemies: BTreeSet<&str> = enemies.keys().map(String::as_str).collect();
    let known_techs: BTreeSet<&str> = techs.keys().map(String::as_str).collect();
    for (ai_id, ai_def) in enemy_ai {
        validate_single_enemy_ai(ai_id, ai_def, Some(&known_enemies), Some(&known_techs))?;
    }
    for (shop_id, shop) in shops {
        for item_id in &shop.items {
            if !items.contains_key(item_id) {
                return Err(ContentError::MissingShopItem {
                    shop: shop_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn collect_hdma_config_errors(
    target: &str,
    cfg: &HdmaEffectConfig,
) -> Vec<ContentError> {
    let err = |reason: String| ContentError::InvalidHdmaConfig {
        target: target.to_string(),
        reason,
    };
    let mut errors = Vec::new();
    if !cfg.wave_amplitude_px.is_finite() || !(0.0..=16.0).contains(&cfg.wave_amplitude_px) {
        errors.push(err(format!(
            "wave_amplitude_px {} must be in 0.0..=16.0",
            cfg.wave_amplitude_px
        )));
    }
    if !cfg.wave_frequency.is_finite() || !(0.5..=24.0).contains(&cfg.wave_frequency) {
        errors.push(err(format!(
            "wave_frequency {} must be in 0.5..=24.0",
            cfg.wave_frequency
        )));
    }
    if !cfg.wave_speed.is_finite() || !(0.0..=20.0).contains(&cfg.wave_speed) {
        errors.push(err(format!(
            "wave_speed {} must be in 0.0..=20.0",
            cfg.wave_speed
        )));
    }
    if !cfg.tint_strength.is_finite() || !(0.0..=1.0).contains(&cfg.tint_strength) {
        errors.push(err(format!(
            "tint_strength {} must be in 0.0..=1.0",
            cfg.tint_strength
        )));
    }
    if !cfg.window_radius.is_finite() || !(0.05..=1.0).contains(&cfg.window_radius) {
        errors.push(err(format!(
            "window_radius {} must be in 0.05..=1.0",
            cfg.window_radius
        )));
    }
    if !cfg.window_softness.is_finite() || !(0.01..=0.5).contains(&cfg.window_softness) {
        errors.push(err(format!(
            "window_softness {} must be in 0.01..=0.5",
            cfg.window_softness
        )));
    }
    errors
}

pub(crate) fn validate_hdma_config(
    target: &str,
    cfg: &HdmaEffectConfig,
) -> Result<(), ContentError> {
    first_error(collect_hdma_config_errors(target, cfg))
}

pub(crate) fn collect_map_bottom_blank_rows_errors(map: &MapDef) -> Vec<ContentError> {
    if map.bottom_blank_rows > MAX_BOTTOM_BLANK_ROWS {
        vec![ContentError::InvalidBottomBlankRows {
            map: map.id.clone(),
            rows: map.bottom_blank_rows,
            max: MAX_BOTTOM_BLANK_ROWS,
        }]
    } else {
        Vec::new()
    }
}

pub(crate) fn validate_map_bottom_blank_rows(map: &MapDef) -> Result<(), ContentError> {
    first_error(collect_map_bottom_blank_rows_errors(map))
}

pub(crate) fn collect_map_hdma_errors(map: &MapDef) -> Vec<ContentError> {
    match &map.hdma {
        Some(cfg) => collect_hdma_config_errors(&format!("map:{}", map.id), cfg),
        None => Vec::new(),
    }
}

pub(crate) fn validate_map_hdma(map: &MapDef) -> Result<(), ContentError> {
    first_error(collect_map_hdma_errors(map))
}

pub(crate) fn collect_map_tile_animation_errors(map: &MapDef) -> Vec<ContentError> {
    let err = |reason: String| ContentError::InvalidTileAnimation {
        map: map.id.clone(),
        reason,
    };
    let mut errors = Vec::new();
    let mut seen: BTreeSet<(Option<&str>, u16)> = BTreeSet::new();
    for anim in &map.tile_animations {
        if anim.tile_id == 0 {
            errors.push(err(
                "tile animation tile_id 0 is invalid (tiles are 1-based)".to_string(),
            ));
        }
        let target_ts = anim.tileset.as_deref().or(map.tileset.as_deref());
        if !seen.insert((target_ts, anim.tile_id)) {
            errors.push(err(format!(
                "duplicate tile animation for tile_id {} on tileset '{}'",
                anim.tile_id,
                target_ts.unwrap_or("<primary>")
            )));
        }
        if anim.frames.is_empty() {
            errors.push(err(format!(
                "tile_id {} animation frames must not be empty",
                anim.tile_id
            )));
        }
        for (idx, frame) in anim.frames.iter().enumerate() {
            if frame.tile == 0 {
                errors.push(err(format!(
                    "tile_id {} frame[{idx}] replacement tile 0 is invalid",
                    anim.tile_id
                )));
            }
            if frame.duration_ticks == 0 {
                errors.push(err(format!(
                    "tile_id {} frame[{idx}] duration_ticks must be >= 1",
                    anim.tile_id
                )));
            }
        }
    }
    errors
}

pub(crate) fn validate_map_tile_animations(map: &MapDef) -> Result<(), ContentError> {
    first_error(collect_map_tile_animation_errors(map))
}

pub(crate) fn collect_map_mode7_errors(map: &MapDef) -> Vec<ContentError> {
    let Some(cfg) = &map.mode7 else {
        return Vec::new();
    };
    let err = |reason: String| ContentError::InvalidMode7Config {
        map: map.id.clone(),
        reason,
    };
    let mut errors = Vec::new();
    if !cfg.horizon_fraction.is_finite() || !(0.05..=0.75).contains(&cfg.horizon_fraction) {
        errors.push(err(format!(
            "horizon_fraction {} must be in 0.05..=0.75",
            cfg.horizon_fraction
        )));
    }
    if !cfg.focal_length.is_finite() || cfg.focal_length <= 0.0 {
        errors.push(err(format!(
            "focal_length {} must be positive and finite",
            cfg.focal_length
        )));
    }
    if !cfg.cruise_altitude_px.is_finite() || cfg.cruise_altitude_px <= 0.0 {
        errors.push(err(format!(
            "cruise_altitude_px {} must be positive and finite",
            cfg.cruise_altitude_px
        )));
    }
    if !cfg.fog_strength.is_finite() || !(0.0..=1.0).contains(&cfg.fog_strength) {
        errors.push(err(format!(
            "fog_strength {} must be in 0.0..=1.0",
            cfg.fog_strength
        )));
    }
    if let Some([vx, vy]) = cfg.vehicle_spawn
        && (vx >= map.width || vy >= map.height)
    {
        errors.push(err(format!(
            "vehicle_spawn [{vx}, {vy}] exceeds map bounds {}x{}",
            map.width, map.height
        )));
    }
    for zone in &cfg.landing_zones {
        if zone.width == 0
            || zone.height == 0
            || u32::from(zone.tile_x) + u32::from(zone.width) > u32::from(map.width)
            || u32::from(zone.tile_y) + u32::from(zone.height) > u32::from(map.height)
        {
            errors.push(err(format!(
                "landing zone '{}' at ({}, {}) {}x{} exceeds map bounds {}x{}",
                zone.id, zone.tile_x, zone.tile_y, zone.width, zone.height, map.width, map.height
            )));
        }
    }
    errors
}

pub(crate) fn validate_map_mode7(map: &MapDef) -> Result<(), ContentError> {
    first_error(collect_map_mode7_errors(map))
}

pub(crate) fn collect_map_wind_hazard_errors(map: &MapDef) -> Vec<ContentError> {
    let Some(cfg) = &map.wind_hazard else {
        return Vec::new();
    };
    let err = |reason: String| ContentError::InvalidWindHazardConfig {
        map: map.id.clone(),
        reason,
    };
    let mut errors = Vec::new();
    if cfg.gust_ticks == 0 {
        errors.push(err("gust_ticks must be >= 1".to_string()));
    }
    if cfg.push_x_subpx == 0 && cfg.push_y_subpx == 0 {
        errors.push(err(
            "push_x_subpx and push_y_subpx cannot both be zero".to_string()
        ));
    }
    for (label, zone) in cfg
        .shelter_zones
        .iter()
        .map(|z| ("shelter_zone", z))
        .chain(cfg.slip_zones.iter().map(|z| ("slip_zone", z)))
    {
        if zone.width == 0
            || zone.height == 0
            || u32::from(zone.tile_x) + u32::from(zone.width) > u32::from(map.width)
            || u32::from(zone.tile_y) + u32::from(zone.height) > u32::from(map.height)
        {
            errors.push(err(format!(
                "{label} '{}' at ({}, {}) {}x{} exceeds map bounds {}x{}",
                zone.id, zone.tile_x, zone.tile_y, zone.width, zone.height, map.width, map.height
            )));
        }
    }
    if !cfg.slip_zones.is_empty() && cfg.slip_reset_spawn.is_none() {
        errors.push(err(
            "slip_zones requires slip_reset_spawn to be specified".to_string()
        ));
    }
    errors
}

pub(crate) fn validate_map_wind_hazard(map: &MapDef) -> Result<(), ContentError> {
    first_error(collect_map_wind_hazard_errors(map))
}

pub(crate) fn validate_single_map_wind_hazard_target<'a>(
    map: &'a MapDef,
    find_map: impl Fn(&str) -> Option<&'a MapDef>,
) -> Result<(), ContentError> {
    let Some(cfg) = &map.wind_hazard else {
        return Ok(());
    };
    let err = |reason: String| ContentError::InvalidWindHazardConfig {
        map: map.id.clone(),
        reason,
    };
    let target_map = match &cfg.slip_reset_map {
        Some(target_id) => find_map(target_id).ok_or_else(|| {
            err(format!(
                "slip_reset_map '{target_id}' does not exist in loaded maps"
            ))
        })?,
        None => map,
    };
    if let Some(spawn_id) = &cfg.slip_reset_spawn
        && !target_map.spawns.iter().any(|sp| sp.id == *spawn_id)
    {
        return Err(err(format!(
            "slip_reset_spawn '{spawn_id}' not found on map '{}'",
            target_map.id
        )));
    }
    Ok(())
}

/// Every exit of `map` whose target is missing from `maps`, with the target
/// map when only its spawn is missing (`None`: no map has the target id).
/// Boot ([`validate_map_exits`]) and `validate` both read this, so they
/// refuse the same exits.
pub(crate) fn missing_exit_targets<'a>(
    map: &'a MapDef,
    find_map: impl Fn(&str) -> Option<&'a MapDef>,
) -> Vec<(&'a MapExit, Option<&'a MapDef>)> {
    map.exits
        .iter()
        .filter_map(|exit| match find_map(&exit.target_map) {
            None => Some((exit, None)),
            Some(target) if !target.spawns.iter().any(|sp| sp.id == exit.target_spawn) => {
                Some((exit, Some(target)))
            }
            Some(_) => None,
        })
        .collect()
}

/// The error for an exit [`missing_exit_targets`] found.
pub(crate) fn missing_exit_target_error(
    map: &MapDef,
    exit: &MapExit,
    target: Option<&MapDef>,
) -> ContentError {
    match target {
        None => ContentError::MissingExitMap {
            map: map.id.clone(),
            exit: exit.id.clone(),
            target: exit.target_map.clone(),
        },
        Some(_) => ContentError::MissingExitSpawn {
            map: map.id.clone(),
            exit: exit.id.clone(),
            target: exit.target_map.clone(),
            spawn: exit.target_spawn.clone(),
        },
    }
}

/// Refuses the first map exit whose target map or spawn is missing.
pub(crate) fn validate_map_exits(maps: &BTreeMap<String, MapDef>) -> Result<(), ContentError> {
    for map in maps.values() {
        if let Some((exit, target)) = missing_exit_targets(map, |id| maps.get(id))
            .into_iter()
            .next()
        {
            return Err(missing_exit_target_error(map, exit, target));
        }
    }
    Ok(())
}

pub(crate) fn validate_map_wind_hazard_targets(
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for map in maps.values() {
        validate_single_map_wind_hazard_target(map, |id| maps.get(id))?;
    }
    Ok(())
}

pub(crate) fn collect_minigame_rule_errors_with_fields(
    id: &str,
    mg: &MinigameDef,
    track: Option<&MapDef>,
) -> Vec<(&'static [&'static str], bool, ContentError)> {
    let err = |reason: String| ContentError::InvalidMinigame {
        minigame: id.to_string(),
        reason,
    };
    let mut errors = Vec::new();
    if mg.reward_item.is_some() && mg.reward_item_count == 0 {
        errors.push((
            &["reward_item_count", "reward_item"][..],
            false,
            err("reward_item_count must be >= 1".to_string()),
        ));
    }
    if mg.first_win_only_item && mg.win_flag.is_none() {
        errors.push((
            &["first_win_only_item", "win_flag"][..],
            false,
            err("first_win_only_item requires win_flag to be set".to_string()),
        ));
    }

    let push_kind = |errors: &mut Vec<(&'static [&'static str], bool, ContentError)>, e| {
        errors.push((&["kind"][..], true, e));
    };
    match &mg.kind {
        MinigameKind::Mode7Race(cfg) => {
            if let Some(track) = track {
                if track.mode7.is_none() {
                    push_kind(
                        &mut errors,
                        err(format!(
                            "track_map '{}' must define mode7 settings",
                            cfg.track_map
                        )),
                    );
                }
                if cfg.start_tile_x >= track.width || cfg.start_tile_y >= track.height {
                    push_kind(
                        &mut errors,
                        err(format!(
                            "start_tile ({}, {}) exceeds track_map '{}' bounds {}x{}",
                            cfg.start_tile_x,
                            cfg.start_tile_y,
                            cfg.track_map,
                            track.width,
                            track.height
                        )),
                    );
                }
            }
            if cfg.road_half_width_px < 16 {
                push_kind(
                    &mut errors,
                    err("road_half_width_px must be >= 16".to_string()),
                );
            }
            if cfg.course_length_px < 64 {
                push_kind(
                    &mut errors,
                    err("course_length_px must be >= 64".to_string()),
                );
            }
            if cfg.base_speed_subpx == 0
                || cfg.boost_speed_subpx < cfg.base_speed_subpx
                || cfg.steer_speed_subpx == 0
                || cfg.rival_speed_subpx == 0
            {
                push_kind(
                    &mut errors,
                    err(
                        "race speeds and steer_speed_subpx must be positive (and boost >= base)"
                            .to_string(),
                    ),
                );
            }
            if cfg.time_limit_ticks < 60 {
                push_kind(
                    &mut errors,
                    err("time_limit_ticks must be >= 60".to_string()),
                );
            }
            if cfg.boost_charges > 0 && cfg.boost_duration_ticks == 0 {
                push_kind(
                    &mut errors,
                    err("boost_duration_ticks must be >= 1 when boost_charges > 0".to_string()),
                );
            }
        }
        MinigameKind::TimedReflex(cfg) => {
            if cfg.rounds == 0 {
                push_kind(&mut errors, err("rounds must be >= 1".to_string()));
            }
            if cfg.cursor_speed == 0 || cfg.cursor_speed > 500 {
                push_kind(
                    &mut errors,
                    err("cursor_speed must be in 1..=500".to_string()),
                );
            }
            if cfg.perfect_half_width > cfg.good_half_width || cfg.good_half_width > 500 {
                push_kind(
                    &mut errors,
                    err("sweet spot widths must satisfy perfect <= good <= 500".to_string()),
                );
            }
            if cfg.round_time_ticks < 30 {
                push_kind(
                    &mut errors,
                    err("round_time_ticks must be >= 30".to_string()),
                );
            }
            if cfg.good_points == 0 || cfg.perfect_points < cfg.good_points {
                push_kind(
                    &mut errors,
                    err("good_points must be > 0 and perfect_points >= good_points".to_string()),
                );
            }
            let max_score = u32::from(cfg.rounds).saturating_mul(cfg.perfect_points);
            if cfg.target_score == 0 || cfg.target_score > max_score {
                push_kind(
                    &mut errors,
                    err(format!(
                        "target_score {} must be in 1..={max_score}",
                        cfg.target_score
                    )),
                );
            }
        }
    }
    errors
}

pub(crate) fn collect_minigame_rule_errors(
    id: &str,
    mg: &MinigameDef,
    track: Option<&MapDef>,
) -> Vec<ContentError> {
    collect_minigame_rule_errors_with_fields(id, mg, track)
        .into_iter()
        .map(|(_, _, err)| err)
        .collect()
}

pub(crate) fn validate_minigame_rules(
    id: &str,
    mg: &MinigameDef,
    track: Option<&MapDef>,
) -> Result<(), ContentError> {
    first_error(collect_minigame_rule_errors(id, mg, track))
}

pub(crate) fn validate_single_minigame(
    id: &str,
    mg: &MinigameDef,
    items: &BTreeMap<String, ItemDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    let err = |reason: String| ContentError::InvalidMinigame {
        minigame: id.to_string(),
        reason,
    };
    if let Some(item_id) = &mg.reward_item
        && !items.contains_key(item_id)
    {
        return Err(err(format!("reward_item '{item_id}' does not exist")));
    }
    let track = match &mg.kind {
        MinigameKind::Mode7Race(cfg) => Some(
            maps.get(&cfg.track_map)
                .ok_or_else(|| err(format!("track_map '{}' does not exist", cfg.track_map)))?,
        ),
        MinigameKind::TimedReflex(_) => None,
    };
    validate_minigame_rules(id, mg, track)
}

pub(crate) fn validate_minigames(
    minigames: &BTreeMap<String, MinigameDef>,
    items: &BTreeMap<String, ItemDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for (id, mg) in minigames {
        validate_single_minigame(id, mg, items, maps)?;
    }
    Ok(())
}

pub(crate) fn collect_ending_rule_errors_with_fields(
    id: &str,
    ending: &EndingDef,
) -> Vec<(&'static [&'static str], ContentError)> {
    let err = |reason: String| ContentError::InvalidEnding {
        ending: id.to_string(),
        reason,
    };
    let mut errors = Vec::new();
    if ending.title.trim().is_empty() {
        errors.push((
            &["title"][..],
            err("ending title must not be empty".to_string()),
        ));
    }
    if ending.epilogue_lines.is_empty() {
        errors.push((
            &["epilogue_lines"][..],
            err("ending epilogue_lines must contain at least one line".to_string()),
        ));
    }
    for flag in &ending.required_flags {
        if ending.forbidden_flags.contains(flag) {
            errors.push((
                &["required_flags", "forbidden_flags"][..],
                err(format!(
                    "flag '{flag}' appears in both required_flags and forbidden_flags"
                )),
            ));
        }
    }
    errors
}

pub(crate) fn collect_ending_rule_errors(id: &str, ending: &EndingDef) -> Vec<ContentError> {
    collect_ending_rule_errors_with_fields(id, ending)
        .into_iter()
        .map(|(_, err)| err)
        .collect()
}

pub(crate) fn validate_ending_rules(id: &str, ending: &EndingDef) -> Result<(), ContentError> {
    first_error(collect_ending_rule_errors(id, ending))
}

pub(crate) fn validate_single_ending(
    id: &str,
    ending: &EndingDef,
    characters: &BTreeMap<String, CharacterDef>,
    flags: &BTreeMap<String, FlagDef>,
) -> Result<(), ContentError> {
    let err = |reason: String| ContentError::InvalidEnding {
        ending: id.to_string(),
        reason,
    };
    validate_ending_rules(id, ending)?;
    for char_id in &ending.required_party {
        if !characters.contains_key(char_id) {
            return Err(err(format!(
                "required_party references missing character '{char_id}'"
            )));
        }
    }
    for flag in &ending.required_flags {
        if !flags.contains_key(flag) {
            return Err(err(format!(
                "required_flags references undeclared flag '{flag}'"
            )));
        }
    }
    for flag in &ending.forbidden_flags {
        if !flags.contains_key(flag) {
            return Err(err(format!(
                "forbidden_flags references undeclared flag '{flag}'"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_endings(
    endings: &BTreeMap<String, EndingDef>,
    characters: &BTreeMap<String, CharacterDef>,
    flags: &BTreeMap<String, FlagDef>,
) -> Result<(), ContentError> {
    for (id, ending) in endings {
        validate_single_ending(id, ending, characters, flags)?;
    }
    Ok(())
}
