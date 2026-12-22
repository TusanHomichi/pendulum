use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{EraDef, MapDef, PaletteDef};

use crate::diagnostics::Diagnostic;
use crate::ppu_overlay::{collect_map_layer_config_errors, expected_layer_tile_count};
use crate::sim::collect_map_tile_copy_errors;
use crate::vfs_validate::{
    collect_map_bottom_blank_rows_errors, collect_map_hdma_errors, collect_map_mode7_errors,
    collect_map_tile_animation_errors, collect_map_wind_hazard_errors, missing_exit_target_error,
    missing_exit_targets, validate_single_map_wind_hazard_target,
};

use super::locate::{AttrCandidate, JsonStep, SourceLocator, SpanTarget};
use super::{LoadedTable, PackInput, ParsedScriptFile, suggest_help};

pub(super) fn validate_entry_points(
    locator: &SourceLocator<'_>,
    packs: &[PackInput<'_>],
    maps: &LoadedTable<'_, MapDef>,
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
            diags.push(locator.diag_entry(
                pack.manifest_file,
                "vfs.missing_entry_map",
                format!("entry_map '{map_id}' was not found in any mounted pack"),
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
        diags.push(locator.diag_entry(
            pack.manifest_file,
            "vfs.missing_entry_spawn",
            format!("entry_spawn '{spawn_id}' not found on entry_map '{map_id}'"),
            "entry_spawn",
            help,
        ));
    }
}

pub(super) fn validate_maps(
    locator: &SourceLocator<'_>,
    maps: &LoadedTable<'_, MapDef>,
    eras: &LoadedTable<'_, EraDef>,
    palettes: &LoadedTable<'_, PaletteDef>,
    scripts: &BTreeMap<String, ParsedScriptFile>,
    diags: &mut Vec<Diagnostic>,
) {
    let find_map = |id: &str| maps.entries.get(id).map(|rec| &rec.value);
    let width_cand = AttrCandidate::field_key(&["width"], &[JsonStep::Field("width")]);
    let height_cand = AttrCandidate::field_key(&["height"], &[JsonStep::Field("height")]);

    for (map_id, rec) in &maps.entries {
        let doc = rec.doc.as_ref();
        let map = &rec.value;
        if map.width == 0 || map.height == 0 || map.tile_size == 0 {
            let field = if map.width == 0 {
                "width"
            } else if map.height == 0 {
                "height"
            } else {
                "tile_size"
            };
            let fields = [field];
            let steps = [JsonStep::Field(field)];
            let cands = [AttrCandidate::field_key(&fields, &steps)];
            diags.push(locator.diag_document(
                doc,
                "vfs.invalid_map",
                format!(
                    "map '{map_id}' dimensions ({}x{} @ {}px) must all be >= 1",
                    map.width, map.height, map.tile_size
                ),
                &cands,
                None,
            ));
        }
        let expected_cells = usize::from(map.width).saturating_mul(usize::from(map.height));
        if map.collision.len() != expected_cells {
            let cands = [
                AttrCandidate::field_key(&["collision"], &[JsonStep::Field("collision")]),
                width_cand,
                height_cand,
            ];
            diags.push(locator.diag_document(
                doc,
                "vfs.invalid_map",
                format!(
                    "map '{map_id}' collision grid length {} does not match {}x{} ({expected_cells})",
                    map.collision.len(),
                    map.width,
                    map.height
                ),
                &cands,
                None,
            ));
        }
        if let Some(m7) = &map.mode7
            && !m7.landable.is_empty()
            && m7.landable.len() != expected_cells
        {
            let cands = [
                AttrCandidate::field_key(
                    &["mode7"],
                    &[JsonStep::Field("mode7"), JsonStep::Field("landable")],
                ),
                width_cand,
                height_cand,
            ];
            diags.push(locator.diag_document(
                doc,
                "vfs.invalid_map",
                format!(
                    "map '{map_id}' mode7.landable grid length {} does not match {}x{} ({expected_cells})",
                    m7.landable.len(),
                    map.width,
                    map.height
                ),
                &cands,
                None,
            ));
        }
        for (layer_idx, layer) in map.layers.iter().enumerate() {
            let layer_expected = expected_layer_tile_count(map, layer);
            if layer.overlay.is_none() && layer.tiles.len() != layer_expected {
                let steps = [
                    JsonStep::Field("layers"),
                    JsonStep::Index(layer_idx),
                    JsonStep::Field("name"),
                ];
                let cands = [
                    AttrCandidate::field_value(&["layers"], &steps),
                    width_cand,
                    height_cand,
                ];
                diags.push(locator.diag_document(
                    doc,
                    "vfs.invalid_map",
                    format!(
                        "map '{map_id}' layer '{}' length {} does not match {}x{} ({layer_expected})",
                        layer.name,
                        layer.tiles.len(),
                        map.width,
                        map.height
                    ),
                    &cands,
                    None,
                ));
            }
        }
        if map.width > 0 && map.height > 0 {
            let mut seen_spawns: BTreeSet<&str> = BTreeSet::new();
            for (spawn_idx, spawn) in map.spawns.iter().enumerate() {
                let id_steps = [
                    JsonStep::Field("spawns"),
                    JsonStep::Index(spawn_idx),
                    JsonStep::Field("id"),
                ];
                if !seen_spawns.insert(spawn.id.as_str()) {
                    let cands = [AttrCandidate::field_value(&["spawns"], &id_steps)];
                    diags.push(locator.diag_document(
                        doc,
                        "vfs.duplicate_id",
                        format!("map '{map_id}' defines duplicate spawn '{}'", spawn.id),
                        &cands,
                        None,
                    ));
                }
                if !spawn.fits(map.width, map.height) {
                    let cands = [
                        AttrCandidate::field_value(&["spawns"], &id_steps),
                        width_cand,
                        height_cand,
                    ];
                    diags.push(locator.diag_document(
                        doc,
                        "vfs.invalid_spawn",
                        format!(
                            "map '{map_id}' spawn '{}' at ({}, {}) extends outside map bounds ({}x{})",
                            spawn.id, spawn.tile_x, spawn.tile_y, map.width, map.height
                        ),
                        &cands,
                        None,
                    ));
                }
                if !matches!(spawn.facing.as_str(), "up" | "down" | "left" | "right") {
                    let help = suggest_help(&spawn.facing, ["up", "down", "left", "right"]);
                    let facing_steps = [
                        JsonStep::Field("spawns"),
                        JsonStep::Index(spawn_idx),
                        JsonStep::Field("facing"),
                    ];
                    let cands = [AttrCandidate::field_value(&["spawns"], &facing_steps)];
                    diags.push(locator.diag_document(
                        doc,
                        "vfs.invalid_spawn",
                        format!(
                            "map '{map_id}' spawn '{}' has invalid facing '{}'",
                            spawn.id, spawn.facing
                        ),
                        &cands,
                        help,
                    ));
                }
            }
            for (exit_idx, exit) in map.exits.iter().enumerate() {
                if exit.width == 0
                    || exit.height == 0
                    || usize::from(exit.tile_x).saturating_add(usize::from(exit.width))
                        > usize::from(map.width)
                    || usize::from(exit.tile_y).saturating_add(usize::from(exit.height))
                        > usize::from(map.height)
                {
                    let id_steps = [
                        JsonStep::Field("exits"),
                        JsonStep::Index(exit_idx),
                        JsonStep::Field("id"),
                    ];
                    let cands = [
                        AttrCandidate::field_value(&["exits"], &id_steps),
                        width_cand,
                        height_cand,
                    ];
                    diags.push(locator.diag_document(
                        doc,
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
                        &cands,
                        None,
                    ));
                }
            }
            let mut seen_actors: BTreeSet<&str> = BTreeSet::new();
            for (actor_idx, actor) in map.actors.iter().enumerate() {
                let id_steps = [
                    JsonStep::Field("actors"),
                    JsonStep::Index(actor_idx),
                    JsonStep::Field("id"),
                ];
                if !seen_actors.insert(actor.id.as_str()) {
                    let cands = [AttrCandidate::field_value(&["actors"], &id_steps)];
                    diags.push(locator.diag_document(
                        doc,
                        "vfs.duplicate_id",
                        format!("map '{map_id}' defines duplicate actor '{}'", actor.id),
                        &cands,
                        None,
                    ));
                }
                if actor.tile_x >= map.width || actor.tile_y >= map.height {
                    let cands = [
                        AttrCandidate::field_value(&["actors"], &id_steps),
                        width_cand,
                        height_cand,
                    ];
                    diags.push(locator.diag_document(
                        doc,
                        "vfs.invalid_actor",
                        format!(
                            "map '{map_id}' actor '{}' at ({}, {}) is outside map bounds ({}x{})",
                            actor.id, actor.tile_x, actor.tile_y, map.width, map.height
                        ),
                        &cands,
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
            let cands = [AttrCandidate::field_key(
                &["era"],
                &[JsonStep::Field("era")],
            )];
            diags.push(locator.diag_document(
                doc,
                "vfs.missing_era",
                format!("map '{map_id}' references unknown era '{era_id}'"),
                &cands,
                help,
            ));
        }
        if palettes.ok
            && let Some(pal_id) = &map.palette
            && !palettes.entries.contains_key(pal_id)
        {
            let help = suggest_help(pal_id, palettes.entries.keys().map(String::as_str));
            let cands = [AttrCandidate::field_key(
                &["palette"],
                &[JsonStep::Field("palette")],
            )];
            diags.push(locator.diag_document(
                doc,
                "vfs.missing_palette",
                format!("map '{map_id}' references missing palette '{pal_id}'"),
                &cands,
                help,
            ));
        }
        if let Some(script_id) = &map.script
            && !scripts.contains_key(script_id)
        {
            let help = suggest_help(script_id, scripts.keys().map(String::as_str));
            let cands = [AttrCandidate::field_key(
                &["script"],
                &[JsonStep::Field("script")],
            )];
            diags.push(locator.diag_document(
                doc,
                "vfs.missing_script",
                format!("map '{map_id}' references missing script '{script_id}'"),
                &cands,
                help,
            ));
        }
        if maps.ok {
            for (exit, target) in missing_exit_targets(map, find_map) {
                let exit_idx = map
                    .exits
                    .iter()
                    .position(|e| std::ptr::eq(e, exit))
                    .unwrap_or(0);
                let message = missing_exit_target_error(map, exit, target).to_string();
                let (code, field, help) = match target {
                    None => (
                        "vfs.missing_map",
                        "target_map",
                        suggest_help(&exit.target_map, maps.entries.keys().map(String::as_str)),
                    ),
                    Some(target) => (
                        "vfs.missing_spawn",
                        "target_spawn",
                        suggest_help(
                            &exit.target_spawn,
                            target.spawns.iter().map(|sp| sp.id.as_str()),
                        ),
                    ),
                };
                let steps = [
                    JsonStep::Field("exits"),
                    JsonStep::Index(exit_idx),
                    JsonStep::Field(field),
                ];
                let cands = [AttrCandidate::field_value(&["exits"], &steps)];
                diags.push(locator.diag_document(doc, code, message, &cands, help));
            }
        }
        for (field, subtree, errs) in [
            (
                "bottom_blank_rows",
                false,
                collect_map_bottom_blank_rows_errors(map),
            ),
            ("mode7", true, collect_map_mode7_errors(map)),
            ("wind_hazard", true, collect_map_wind_hazard_errors(map)),
            ("hdma", true, collect_map_hdma_errors(map)),
            (
                "tile_animations",
                false,
                collect_map_tile_animation_errors(map),
            ),
            ("layers", false, collect_map_layer_config_errors(map)),
            ("tile_copy", true, collect_map_tile_copy_errors(map)),
        ] {
            let fields = [field];
            let steps = [JsonStep::Field(field)];
            let cand = if subtree {
                AttrCandidate::subtree_key(&fields, &steps)
            } else {
                AttrCandidate::field_key(&fields, &steps)
            };
            for err in errs {
                diags.push(locator.diag_document(
                    doc,
                    "vfs.invalid_map_config",
                    err.to_string(),
                    &[cand],
                    None,
                ));
            }
        }
        if let Err(err) = validate_single_map_wind_hazard_target(map, find_map) {
            let wh_steps = [JsonStep::Field("wind_hazard")];
            let cands = [
                AttrCandidate {
                    ledger_fields: &["wind_hazard", "slip_reset_map"],
                    include_descendants: false,
                    json_steps: &wh_steps,
                    span_target: SpanTarget::Key,
                },
                AttrCandidate {
                    ledger_fields: &["wind_hazard", "slip_reset_spawn"],
                    include_descendants: false,
                    json_steps: &wh_steps,
                    span_target: SpanTarget::Key,
                },
            ];
            diags.push(locator.diag_document(
                doc,
                "vfs.invalid_map_config",
                err.to_string(),
                &cands,
                None,
            ));
        }
    }
}
