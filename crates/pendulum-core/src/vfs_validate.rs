use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    CharacterDef, EndingDef, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyDef,
    EnemyPhaseTrigger, EraDef, FlagDef, HdmaEffectConfig, ItemDef, MapDef, MinigameDef,
    MinigameKind, ShopDef, TechDef, TechKind,
};

use crate::script::{ScriptCondition, ScriptOp};
use crate::sim::can_character_equip;
use crate::vfs::ContentError;

fn first_error(errors: Vec<ContentError>) -> Result<(), ContentError> {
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_script_references(
    script_id: &str,
    ops: &[ScriptOp],
    enemies: &BTreeMap<String, EnemyDef>,
    shops: &BTreeMap<String, ShopDef>,
    eras: &BTreeMap<String, EraDef>,
    minigames: &BTreeMap<String, MinigameDef>,
    maps: &BTreeMap<String, MapDef>,
    endings: &BTreeMap<String, EndingDef>,
) -> Result<(), ContentError> {
    for op in ops {
        match op {
            ScriptOp::StartBattle {
                encounter_id,
                enemies: encounter_enemies,
            } => {
                for enemy_id in encounter_enemies {
                    if !enemies.contains_key(enemy_id) {
                        return Err(ContentError::MissingEnemy {
                            script: script_id.to_string(),
                            encounter: encounter_id.clone(),
                            enemy: enemy_id.clone(),
                        });
                    }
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
                validate_script_references(
                    script_id, then_ops, enemies, shops, eras, minigames, maps, endings,
                )?;
                validate_script_references(
                    script_id, else_ops, enemies, shops, eras, minigames, maps, endings,
                )?;
            }
            ScriptOp::Choice { options, .. } => {
                for option in options {
                    validate_script_references(
                        script_id,
                        &option.ops,
                        enemies,
                        shops,
                        eras,
                        minigames,
                        maps,
                        endings,
                    )?;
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
    for (ai_id, ai_def) in enemy_ai {
        validate_single_enemy_ai(ai_id, ai_def)?;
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

const MAX_AI_NESTING_DEPTH: usize = 4;

fn push_ai_error(errors: &mut Vec<ContentError>, ai_id: &str, reason: impl Into<String>) {
    errors.push(ContentError::InvalidEnemyAi {
        ai_script: ai_id.to_string(),
        reason: reason.into(),
    });
}

pub(crate) fn collect_enemy_ai_errors(ai_id: &str, ai_def: &EnemyAiDef) -> Vec<ContentError> {
    let mut errors = Vec::new();
    for rule in ai_def.turn_rules.iter().chain(ai_def.counter_rules.iter()) {
        collect_ai_condition_errors(ai_id, &rule.condition, 0, &mut errors);
        collect_ai_action_errors(ai_id, &rule.action, 0, &mut errors);
    }
    errors
}

fn collect_ai_condition_errors(
    ai_id: &str,
    condition: &EnemyAiCondition,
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
        EnemyAiCondition::AllOf { conditions } => {
            if conditions.is_empty() {
                push_ai_error(errors, ai_id, "all_of must contain at least one condition");
            }
            for child in conditions {
                collect_ai_condition_errors(ai_id, child, depth + 1, errors);
            }
        }
        _ => {}
    }
}

fn collect_ai_action_errors(
    ai_id: &str,
    action: &EnemyAiAction,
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
                collect_ai_action_errors(ai_id, child, depth + 1, errors);
            }
        }
        _ => {}
    }
}

pub(crate) fn validate_single_enemy_ai(
    ai_id: &str,
    ai_def: &EnemyAiDef,
) -> Result<(), ContentError> {
    first_error(collect_enemy_ai_errors(ai_id, ai_def))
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

pub(crate) fn collect_enemy_phase_cycle_errors(
    enemies: &BTreeMap<String, EnemyDef>,
) -> Vec<(String, ContentError)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Visit {
        Visiting,
        Visited,
    }
    fn dfs_cycle(
        id: &str,
        enemies: &BTreeMap<String, EnemyDef>,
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
        if let Some(enemy) = enemies.get(id) {
            for tr in &enemy.phase_transitions {
                dfs_cycle(&tr.next_enemy_id, enemies, state, reported, errors);
            }
        }
        state.insert(id.to_string(), Visit::Visited);
    }

    let mut visit_state = BTreeMap::new();
    let mut reported = BTreeSet::new();
    let mut errors = Vec::new();
    for enemy_id in enemies.keys() {
        dfs_cycle(
            enemy_id,
            enemies,
            &mut visit_state,
            &mut reported,
            &mut errors,
        );
    }
    errors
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

fn validate_enemy_phases(enemies: &BTreeMap<String, EnemyDef>) -> Result<(), ContentError> {
    for (enemy_id, enemy) in enemies {
        validate_single_enemy_phase_transitions(enemy_id, enemy, enemies)?;
    }
    validate_enemy_phase_cycles(enemies)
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

pub(crate) fn validate_single_map_wind_hazard_target(
    map: &MapDef,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    let Some(cfg) = &map.wind_hazard else {
        return Ok(());
    };
    let err = |reason: String| ContentError::InvalidWindHazardConfig {
        map: map.id.clone(),
        reason,
    };
    let target_map = match &cfg.slip_reset_map {
        Some(target_id) => maps.get(target_id).ok_or_else(|| {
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

pub(crate) fn validate_map_wind_hazard_targets(
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for map in maps.values() {
        validate_single_map_wind_hazard_target(map, maps)?;
    }
    Ok(())
}

pub(crate) fn collect_minigame_rule_errors(
    id: &str,
    mg: &MinigameDef,
    track: Option<&MapDef>,
) -> Vec<ContentError> {
    let err = |reason: String| ContentError::InvalidMinigame {
        minigame: id.to_string(),
        reason,
    };
    let mut errors = Vec::new();
    if mg.reward_item.is_some() && mg.reward_item_count == 0 {
        errors.push(err("reward_item_count must be >= 1".to_string()));
    }
    if mg.first_win_only_item && mg.win_flag.is_none() {
        errors.push(err(
            "first_win_only_item requires win_flag to be set".to_string()
        ));
    }

    match &mg.kind {
        MinigameKind::Mode7Race(cfg) => {
            if let Some(track) = track {
                if track.mode7.is_none() {
                    errors.push(err(format!(
                        "track_map '{}' must define mode7 settings",
                        cfg.track_map
                    )));
                }
                if cfg.start_tile_x >= track.width || cfg.start_tile_y >= track.height {
                    errors.push(err(format!(
                        "start_tile ({}, {}) exceeds track_map '{}' bounds {}x{}",
                        cfg.start_tile_x,
                        cfg.start_tile_y,
                        cfg.track_map,
                        track.width,
                        track.height
                    )));
                }
            }
            if cfg.road_half_width_px < 16 {
                errors.push(err("road_half_width_px must be >= 16".to_string()));
            }
            if cfg.course_length_px < 64 {
                errors.push(err("course_length_px must be >= 64".to_string()));
            }
            if cfg.base_speed_subpx == 0
                || cfg.boost_speed_subpx < cfg.base_speed_subpx
                || cfg.steer_speed_subpx == 0
                || cfg.rival_speed_subpx == 0
            {
                errors.push(err(
                    "race speeds and steer_speed_subpx must be positive (and boost >= base)"
                        .to_string(),
                ));
            }
            if cfg.time_limit_ticks < 60 {
                errors.push(err("time_limit_ticks must be >= 60".to_string()));
            }
            if cfg.boost_charges > 0 && cfg.boost_duration_ticks == 0 {
                errors.push(err(
                    "boost_duration_ticks must be >= 1 when boost_charges > 0".to_string(),
                ));
            }
        }
        MinigameKind::TimedReflex(cfg) => {
            if cfg.rounds == 0 {
                errors.push(err("rounds must be >= 1".to_string()));
            }
            if cfg.cursor_speed == 0 || cfg.cursor_speed > 500 {
                errors.push(err("cursor_speed must be in 1..=500".to_string()));
            }
            if cfg.perfect_half_width > cfg.good_half_width || cfg.good_half_width > 500 {
                errors.push(err(
                    "sweet spot widths must satisfy perfect <= good <= 500".to_string()
                ));
            }
            if cfg.round_time_ticks < 30 {
                errors.push(err("round_time_ticks must be >= 30".to_string()));
            }
            if cfg.good_points == 0 || cfg.perfect_points < cfg.good_points {
                errors.push(err(
                    "good_points must be > 0 and perfect_points >= good_points".to_string(),
                ));
            }
            let max_score = u32::from(cfg.rounds).saturating_mul(cfg.perfect_points);
            if cfg.target_score == 0 || cfg.target_score > max_score {
                errors.push(err(format!(
                    "target_score {} must be in 1..={max_score}",
                    cfg.target_score
                )));
            }
        }
    }
    errors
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

pub(crate) fn collect_ending_rule_errors(id: &str, ending: &EndingDef) -> Vec<ContentError> {
    let err = |reason: String| ContentError::InvalidEnding {
        ending: id.to_string(),
        reason,
    };
    let mut errors = Vec::new();
    if ending.title.trim().is_empty() {
        errors.push(err("ending title must not be empty".to_string()));
    }
    if ending.epilogue_lines.is_empty() {
        errors.push(err(
            "ending epilogue_lines must contain at least one line".to_string()
        ));
    }
    for flag in &ending.required_flags {
        if ending.forbidden_flags.contains(flag) {
            errors.push(err(format!(
                "flag '{flag}' appears in both required_flags and forbidden_flags"
            )));
        }
    }
    errors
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
