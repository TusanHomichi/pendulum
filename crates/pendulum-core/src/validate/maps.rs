use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{EraDef, MapDef, PaletteDef};

use crate::diagnostics::Diagnostic;
use crate::vfs_validate::{
    collect_map_hdma_errors, collect_map_mode7_errors, collect_map_tile_animation_errors,
    collect_map_wind_hazard_errors, validate_single_map_wind_hazard_target,
};

use super::{LoadedTable, PackInput, ParsedScriptFile, diag_at_json_key, suggest_help};

pub(super) fn validate_entry_points(
    packs: &[PackInput],
    maps: &LoadedTable<MapDef>,
    diags: &mut Vec<Diagnostic>,
) {
    if !maps.ok {
        return;
    }
    let explicit_map = packs
        .iter()
        .rev()
        .find_map(|p| p.manifest.game.entry_map.as_ref().map(|m| (p, m)));
    let entry_map_id = explicit_map
        .map(|(_, m)| m.clone())
        .or_else(|| maps.entries.keys().next().cloned());

    let Some(map_id) = entry_map_id else {
        let last = &packs[packs.len() - 1];
        diags.push(
            Diagnostic::error("vfs.missing_entry_map", "no maps found in mounted packs")
                .with_file(&last.manifest_path),
        );
        return;
    };

    let Some(map) = maps.entries.get(&map_id) else {
        if let Some((pack, _)) = explicit_map {
            let help = suggest_help(&map_id, maps.entries.keys().map(String::as_str));
            diags.push(diag_at_json_key(
                "vfs.missing_entry_map",
                format!("entry_map '{map_id}' was not found in any mounted pack"),
                &pack.manifest_path,
                &pack.manifest_text,
                "entry_map",
                help,
            ));
        }
        return;
    };

    if let Some((pack, spawn_id)) = packs
        .iter()
        .rev()
        .find_map(|p| p.manifest.game.entry_spawn.as_ref().map(|s| (p, s)))
        && !map.value.spawns.iter().any(|sp| sp.id == *spawn_id)
    {
        let help = suggest_help(spawn_id, map.value.spawns.iter().map(|sp| sp.id.as_str()));
        diags.push(diag_at_json_key(
            "vfs.missing_entry_spawn",
            format!("entry_spawn '{spawn_id}' not found on entry_map '{map_id}'"),
            &pack.manifest_path,
            &pack.manifest_text,
            "entry_spawn",
            help,
        ));
    }
}

pub(super) fn validate_maps(
    maps: &LoadedTable<MapDef>,
    eras: &LoadedTable<EraDef>,
    palettes: &LoadedTable<PaletteDef>,
    scripts: &BTreeMap<String, ParsedScriptFile>,
    diags: &mut Vec<Diagnostic>,
) {
    let plain_maps: BTreeMap<String, MapDef> = maps
        .entries
        .iter()
        .map(|(k, r)| (k.clone(), r.value.clone()))
        .collect();
    for (map_id, rec) in &maps.entries {
        let map = &rec.value;
        if map.width == 0 || map.height == 0 || map.tile_size == 0 {
            diags.push(diag_at_json_key(
                "vfs.invalid_map",
                format!(
                    "map '{map_id}' dimensions ({}x{} @ {}px) must all be >= 1",
                    map.width, map.height, map.tile_size
                ),
                &rec.file,
                &rec.text,
                "width",
                None,
            ));
        }
        let expected_cells = usize::from(map.width).saturating_mul(usize::from(map.height));
        if map.collision.len() != expected_cells {
            diags.push(diag_at_json_key(
                "vfs.invalid_map",
                format!(
                    "map '{map_id}' collision grid length {} does not match {}x{} ({expected_cells})",
                    map.collision.len(),
                    map.width,
                    map.height
                ),
                &rec.file,
                &rec.text,
                "collision",
                None,
            ));
        }
        for layer in &map.layers {
            if layer.tiles.len() != expected_cells {
                diags.push(diag_at_json_key(
                    "vfs.invalid_map",
                    format!(
                        "map '{map_id}' layer '{}' length {} does not match {}x{} ({expected_cells})",
                        layer.name,
                        layer.tiles.len(),
                        map.width,
                        map.height
                    ),
                    &rec.file,
                    &rec.text,
                    &layer.name,
                    None,
                ));
            }
        }
        if map.width > 0 && map.height > 0 {
            let mut seen_spawns: BTreeSet<&str> = BTreeSet::new();
            for spawn in &map.spawns {
                if !seen_spawns.insert(spawn.id.as_str()) {
                    diags.push(diag_at_json_key(
                        "vfs.duplicate_id",
                        format!("map '{map_id}' defines duplicate spawn '{}'", spawn.id),
                        &rec.file,
                        &rec.text,
                        &spawn.id,
                        None,
                    ));
                }
                if spawn.tile_x >= map.width || spawn.tile_y >= map.height {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_spawn",
                        format!(
                            "map '{map_id}' spawn '{}' at ({}, {}) is outside map bounds ({}x{})",
                            spawn.id, spawn.tile_x, spawn.tile_y, map.width, map.height
                        ),
                        &rec.file,
                        &rec.text,
                        &spawn.id,
                        None,
                    ));
                }
                if !matches!(spawn.facing.as_str(), "up" | "down" | "left" | "right") {
                    let help = suggest_help(&spawn.facing, ["up", "down", "left", "right"]);
                    diags.push(diag_at_json_key(
                        "vfs.invalid_spawn",
                        format!(
                            "map '{map_id}' spawn '{}' has invalid facing '{}'",
                            spawn.id, spawn.facing
                        ),
                        &rec.file,
                        &rec.text,
                        &spawn.facing,
                        help,
                    ));
                }
            }
            for exit in &map.exits {
                if exit.width == 0
                    || exit.height == 0
                    || usize::from(exit.tile_x).saturating_add(usize::from(exit.width))
                        > usize::from(map.width)
                    || usize::from(exit.tile_y).saturating_add(usize::from(exit.height))
                        > usize::from(map.height)
                {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_exit",
                        format!(
                            "map '{map_id}' exit '{}' ({}x{} at {}, {}) is outside map bounds ({}x{})",
                            exit.id,
                            exit.width,
                            exit.height,
                            exit.tile_x,
                            exit.tile_y,
                            map.width,
                            map.height
                        ),
                        &rec.file,
                        &rec.text,
                        &exit.id,
                        None,
                    ));
                }
            }
            let mut seen_actors: BTreeSet<&str> = BTreeSet::new();
            for actor in &map.actors {
                if !seen_actors.insert(actor.id.as_str()) {
                    diags.push(diag_at_json_key(
                        "vfs.duplicate_id",
                        format!("map '{map_id}' defines duplicate actor '{}'", actor.id),
                        &rec.file,
                        &rec.text,
                        &actor.id,
                        None,
                    ));
                }
                if actor.tile_x >= map.width || actor.tile_y >= map.height {
                    diags.push(diag_at_json_key(
                        "vfs.invalid_actor",
                        format!(
                            "map '{map_id}' actor '{}' at ({}, {}) is outside map bounds ({}x{})",
                            actor.id, actor.tile_x, actor.tile_y, map.width, map.height
                        ),
                        &rec.file,
                        &rec.text,
                        &actor.id,
                        None,
                    ));
                }
            }
        }
        if eras.ok
            && let Some(era_id) = &map.era
            && !eras.entries.contains_key(era_id)
        {
            let help = suggest_help(era_id, eras.entries.keys().map(String::as_str));
            diags.push(diag_at_json_key(
                "vfs.missing_era",
                format!("map '{map_id}' references unknown era '{era_id}'"),
                &rec.file,
                &rec.text,
                "era",
                help,
            ));
        }
        if palettes.ok
            && let Some(pal_id) = &map.palette
            && !palettes.entries.contains_key(pal_id)
        {
            let help = suggest_help(pal_id, palettes.entries.keys().map(String::as_str));
            diags.push(diag_at_json_key(
                "vfs.missing_palette",
                format!("map '{map_id}' references missing palette '{pal_id}'"),
                &rec.file,
                &rec.text,
                "palette",
                help,
            ));
        }
        if let Some(script_id) = &map.script
            && !scripts.contains_key(script_id)
        {
            let help = suggest_help(script_id, scripts.keys().map(String::as_str));
            diags.push(diag_at_json_key(
                "vfs.missing_script",
                format!("map '{map_id}' references missing script '{script_id}'"),
                &rec.file,
                &rec.text,
                "script",
                help,
            ));
        }
        if maps.ok {
            for exit in &map.exits {
                let Some(target) = maps.entries.get(&exit.target_map) else {
                    let help =
                        suggest_help(&exit.target_map, maps.entries.keys().map(String::as_str));
                    diags.push(diag_at_json_key(
                        "vfs.missing_map",
                        format!(
                            "map '{map_id}' exit '{}' targets missing map '{}'",
                            exit.id, exit.target_map
                        ),
                        &rec.file,
                        &rec.text,
                        &exit.target_map,
                        help,
                    ));
                    continue;
                };
                if !target
                    .value
                    .spawns
                    .iter()
                    .any(|sp| sp.id == exit.target_spawn)
                {
                    let help = suggest_help(
                        &exit.target_spawn,
                        target.value.spawns.iter().map(|sp| sp.id.as_str()),
                    );
                    diags.push(diag_at_json_key(
                        "vfs.missing_spawn",
                        format!(
                            "map '{map_id}' exit '{}' targets missing spawn '{}' on map '{}'",
                            exit.id, exit.target_spawn, exit.target_map
                        ),
                        &rec.file,
                        &rec.text,
                        &exit.target_spawn,
                        help,
                    ));
                }
            }
        }
        for (key, errs) in [
            ("mode7", collect_map_mode7_errors(map)),
            ("wind_hazard", collect_map_wind_hazard_errors(map)),
            (
                "wind_hazard",
                validate_single_map_wind_hazard_target(map, &plain_maps)
                    .err()
                    .into_iter()
                    .collect(),
            ),
            ("hdma", collect_map_hdma_errors(map)),
            ("tile_animations", collect_map_tile_animation_errors(map)),
        ] {
            for err in errs {
                diags.push(diag_at_json_key(
                    "vfs.invalid_map_config",
                    err.to_string(),
                    &rec.file,
                    &rec.text,
                    key,
                    None,
                ));
            }
        }
    }
}
