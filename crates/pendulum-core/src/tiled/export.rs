use pendulum_schema::{MapDef, TileCell, TileZone};

use crate::sim::validate_map_tile_copy;
use crate::vfs_validate::validate_map_bottom_blank_rows;

use super::{
    TILED_FLIP_H, TILED_FLIP_V, TiledError, TiledLayer, TiledLayerData, TiledMap, TiledObject,
    TiledProperty, TiledTileAnimationFrame, TiledTileMeta, TiledTileset, blend_name,
    default_compressionlevel, default_map_type, default_orientation, default_renderorder,
    default_tiledversion, default_version, map_kind_name, prop_bool, prop_color, prop_int,
    prop_str, spawn_anchor_name, validate_map_id,
};

fn push_json_prop<T: serde::Serialize>(
    properties: &mut Vec<TiledProperty>,
    name: &str,
    value: &T,
) -> Result<(), TiledError> {
    let json =
        serde_json::to_string(value).map_err(|err| TiledError::InvalidMapDef(err.to_string()))?;
    properties.push(prop_str(name, json));
    Ok(())
}

fn find_tileset_spec_index(
    tileset_specs: &[(Option<String>, u16)],
    map_tileset: Option<&str>,
    layer_tileset: Option<&str>,
) -> usize {
    match layer_tileset {
        Some(ts_id) if map_tileset != Some(ts_id) => tileset_specs
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, (id, _))| (id.as_deref() == Some(ts_id)).then_some(i))
            .unwrap_or(0),
        _ => 0,
    }
}

fn encode_cell_gid(cell: TileCell, firstgid: u32) -> u32 {
    if cell.tile == 0 {
        return 0;
    }
    let mut gid = firstgid + u32::from(cell.tile) - 1;
    if cell.flip_x {
        gid |= TILED_FLIP_H;
    }
    if cell.flip_y {
        gid |= TILED_FLIP_V;
    }
    gid
}

fn default_tileset_image_path(tileset_id: Option<&str>, map_id: &str, index: usize) -> String {
    match tileset_id {
        Some(ts) if ts.ends_with(".png") => ts.to_string(),
        Some(ts) => format!("tilesets/{ts}.png"),
        None if index == 0 => format!("{map_id}_tileset.png"),
        None => format!("{map_id}_tileset_{index}.png"),
    }
}

fn make_objectgroup(
    layer_id: &mut u32,
    name: &str,
    role: &str,
    objects: Vec<TiledObject>,
) -> TiledLayer {
    let id = *layer_id;
    *layer_id += 1;
    TiledLayer {
        id,
        name: name.to_string(),
        layer_type: "objectgroup".to_string(),
        visible: true,
        opacity: 1.0,
        tintcolor: None,
        x: 0,
        y: 0,
        offsetx: 0.0,
        offsety: 0.0,
        width: None,
        height: None,
        parallaxx: None,
        parallaxy: None,
        encoding: None,
        compression: None,
        data: None,
        objects,
        layers: Vec::new(),
        properties: vec![prop_str("pendulum_role", role)],
    }
}

fn zone_objects(
    zones: &[TileZone],
    tile_px: f64,
    next_object_id: &mut u32,
    obj_type: &str,
) -> Vec<TiledObject> {
    zones
        .iter()
        .map(|z| {
            let id = *next_object_id;
            *next_object_id += 1;
            TiledObject {
                id,
                name: z.id.clone(),
                object_type: obj_type.to_string(),
                x: f64::from(z.tile_x) * tile_px,
                y: f64::from(z.tile_y) * tile_px,
                width: f64::from(z.width) * tile_px,
                height: f64::from(z.height) * tile_px,
                gid: None,
                point: false,
                rotation: 0.0,
                ellipse: false,
                polygon: None,
                polyline: None,
                text: None,
                template: None,
                visible: true,
                properties: Vec::new(),
            }
        })
        .collect()
}

/// Converts a [`MapDef`] into a Tiled `.tmj` 1.10 [`TiledMap`] preserving all layers, flags, objects, and engine metadata.
pub fn map_def_to_tiled(map: &MapDef) -> Result<TiledMap, TiledError> {
    validate_map_id(&map.id)?;
    if map.width == 0 || map.height == 0 || map.tile_size == 0 {
        return Err(TiledError::InvalidMapDef(format!(
            "map '{}' dimensions ({}x{} @ {}px) must all be > 0",
            map.id, map.width, map.height, map.tile_size
        )));
    }
    let expected_len = usize::from(map.width)
        .checked_mul(usize::from(map.height))
        .ok_or_else(|| {
            TiledError::InvalidMapDef(format!(
                "map '{}' dimensions ({}x{}) overflow usize",
                map.id, map.width, map.height
            ))
        })?;
    if map.collision.len() != expected_len {
        return Err(TiledError::InvalidMapDef(format!(
            "map '{}' collision length {} does not match {}x{} ({expected_len})",
            map.id,
            map.collision.len(),
            map.width,
            map.height
        )));
    }

    let width = u32::from(map.width);
    let height = u32::from(map.height);
    let tile_size = u32::from(map.tile_size);
    let tile_px = f64::from(map.tile_size);

    let mut properties = vec![
        prop_str("id", &map.id),
        prop_str("name", &map.name),
        prop_str("kind", map_kind_name(map.kind)),
    ];
    validate_map_bottom_blank_rows(map)?;
    if map.bottom_blank_rows > 0 {
        properties.push(prop_int(
            "bottom_blank_rows",
            i64::from(map.bottom_blank_rows),
        ));
    }
    for (key, val) in [
        ("era", &map.era),
        ("tileset", &map.tileset),
        ("palette", &map.palette),
        ("music", &map.music),
        ("script", &map.script),
    ] {
        if let Some(v) = val {
            properties.push(prop_str(key, v));
        }
    }
    if let Some(m7) = &map.mode7 {
        let mut stripped = m7.clone();
        stripped.landing_zones.clear();
        push_json_prop(&mut properties, "mode7_json", &stripped)?;
    }
    if let Some(wh) = &map.wind_hazard {
        let mut stripped = wh.clone();
        stripped.shelter_zones.clear();
        stripped.slip_zones.clear();
        push_json_prop(&mut properties, "wind_hazard_json", &stripped)?;
    }
    if let Some(hdma) = &map.hdma {
        push_json_prop(&mut properties, "hdma_json", hdma)?;
    }
    if let Some(tile_copy) = &map.tile_copy {
        validate_map_tile_copy(map)?;
        push_json_prop(&mut properties, "tile_copy_json", tile_copy)?;
    }

    let mut ordered_layers: Vec<(usize, &pendulum_schema::MapLayer)> =
        map.layers.iter().enumerate().collect();
    ordered_layers.sort_by_key(|(idx, layer)| (layer.z_order, *idx));

    let mut tileset_specs: Vec<(Option<String>, u16)> = vec![(map.tileset.clone(), 1)];
    for (_, layer) in &ordered_layers {
        let layer_expected = layer.overlay.as_ref().map_or(expected_len, |o| {
            usize::from(o.width_tiles).saturating_mul(usize::from(o.height_tiles))
        });
        if layer.tiles.len() != layer_expected {
            return Err(TiledError::DimensionMismatch {
                layer: layer.name.clone(),
                expected: layer_expected,
                actual: layer.tiles.len(),
            });
        }
        let layer_max = layer.tiles.iter().map(|c| c.tile).max().unwrap_or(0).max(1);
        let ts_idx = match &layer.tileset {
            Some(ts_id) if map.tileset.as_deref() != Some(ts_id.as_str()) => {
                if let Some(pos) = tileset_specs
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(i, (id, _))| (id.as_deref() == Some(ts_id.as_str())).then_some(i))
                {
                    pos
                } else {
                    tileset_specs.push((Some(ts_id.clone()), layer_max));
                    tileset_specs.len() - 1
                }
            }
            _ => 0,
        };
        tileset_specs[ts_idx].1 = tileset_specs[ts_idx].1.max(layer_max);
    }

    if let Some(tile_copy) = &map.tile_copy {
        for patch in &tile_copy.patches {
            for patch_layer in &patch.layers {
                let patch_max = patch_layer.tiles.iter().map(|c| c.tile).max().unwrap_or(0);
                if patch_max == 0 {
                    continue;
                }
                let layer_ts = map
                    .layers
                    .iter()
                    .find(|l| l.name == patch_layer.name)
                    .and_then(|l| l.tileset.as_deref());
                let ts_idx =
                    find_tileset_spec_index(&tileset_specs, map.tileset.as_deref(), layer_ts);
                tileset_specs[ts_idx].1 = tileset_specs[ts_idx].1.max(patch_max);
            }
        }
    }

    let mut tileset_anims: Vec<Vec<TiledTileMeta>> = vec![Vec::new(); tileset_specs.len()];
    for anim in &map.tile_animations {
        if anim.tile_id == 0 || anim.frames.is_empty() {
            return Err(TiledError::InvalidMapDef(format!(
                "map '{}' contains invalid tile animation for tile_id {}",
                map.id, anim.tile_id
            )));
        }
        let mut max_anim_tile = anim.tile_id;
        let mut frames = Vec::with_capacity(anim.frames.len());
        for frame in &anim.frames {
            if frame.tile == 0 || frame.duration_ticks == 0 {
                return Err(TiledError::InvalidMapDef(format!(
                    "map '{}' animation for tile_id {} has invalid frame (tile={}, ticks={})",
                    map.id, anim.tile_id, frame.tile, frame.duration_ticks
                )));
            }
            max_anim_tile = max_anim_tile.max(frame.tile);
            frames.push(TiledTileAnimationFrame {
                tileid: u32::from(frame.tile - 1),
                duration: ((u32::from(frame.duration_ticks) * 1000 + 30) / 60).max(1),
            });
        }
        let ts_idx = match &anim.tileset {
            Some(ts_id) if map.tileset.as_deref() != Some(ts_id.as_str()) => {
                if let Some(pos) = tileset_specs
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(i, (id, _))| (id.as_deref() == Some(ts_id.as_str())).then_some(i))
                {
                    pos
                } else {
                    tileset_specs.push((Some(ts_id.clone()), max_anim_tile));
                    tileset_anims.push(Vec::new());
                    tileset_specs.len() - 1
                }
            }
            _ => 0,
        };
        tileset_specs[ts_idx].1 = tileset_specs[ts_idx].1.max(max_anim_tile);
        tileset_anims[ts_idx].push(TiledTileMeta {
            id: u32::from(anim.tile_id - 1),
            animation: frames,
        });
    }
    for metas in &mut tileset_anims {
        metas.sort_by_key(|m| m.id);
    }

    let mut tilesets = Vec::with_capacity(tileset_specs.len());
    let mut next_firstgid = 1u32;
    for (idx, (ts_opt, max_tile)) in tileset_specs.iter().enumerate() {
        let name = ts_opt
            .clone()
            .unwrap_or_else(|| format!("{}_tileset", map.id));
        let tilecount = u32::from((*max_tile).max(1));
        let columns = tilecount.clamp(1, 16);
        let rows = tilecount.div_ceil(columns);
        let imagewidth = columns.checked_mul(tile_size).ok_or_else(|| {
            TiledError::InvalidMapDef(format!(
                "tileset '{name}' width overflows u32 ({columns} * {tile_size})"
            ))
        })?;
        let imageheight = rows.checked_mul(tile_size).ok_or_else(|| {
            TiledError::InvalidMapDef(format!(
                "tileset '{name}' height overflows u32 ({rows} * {tile_size})"
            ))
        })?;
        let next_gid = next_firstgid.checked_add(tilecount).ok_or_else(|| {
            TiledError::InvalidMapDef("tileset GID range overflows u32".to_string())
        })?;
        if next_gid > super::TILED_FLIP_D {
            return Err(TiledError::InvalidMapDef(
                "tileset GID range collides with Tiled flip flag bits".to_string(),
            ));
        }
        let ts_props = if idx == 0 && map.tileset.is_none() {
            vec![prop_bool("pendulum_procedural", true)]
        } else {
            Vec::new()
        };
        let ts_tiles = std::mem::take(&mut tileset_anims[idx]);
        tilesets.push(TiledTileset {
            firstgid: next_firstgid,
            name,
            source: None,
            tilewidth: tile_size,
            tileheight: tile_size,
            margin: 0,
            spacing: 0,
            tileoffset: None,
            tilecount,
            columns,
            image: Some(default_tileset_image_path(ts_opt.as_deref(), &map.id, idx)),
            imagewidth: Some(imagewidth),
            imageheight: Some(imageheight),
            tiles: ts_tiles,
            properties: ts_props,
        });
        next_firstgid = next_gid;
    }

    let mut layers = Vec::new();
    let mut priority_layers = Vec::new();
    let mut next_layer_id = 1u32;

    for (_, layer) in &ordered_layers {
        let (layer_w, layer_h) = layer.overlay.as_ref().map_or((width, height), |o| {
            (u32::from(o.width_tiles), u32::from(o.height_tiles))
        });
        let layer_len = (layer_w as usize).saturating_mul(layer_h as usize);
        let ts_idx = find_tileset_spec_index(
            &tileset_specs,
            map.tileset.as_deref(),
            layer.tileset.as_deref(),
        );
        let firstgid = tilesets[ts_idx].firstgid;
        let mut base_data = Vec::with_capacity(layer_len);
        let mut prio_data = vec![0u32; layer_len];
        let mut has_prio = false;
        let mut palette_pairs = Vec::new();

        for (idx, &cell) in layer.tiles.iter().enumerate() {
            if cell.palette != 0 {
                palette_pairs.push(format!("{idx}:{}", cell.palette));
            }
            if cell.tile > 0 && cell.high_priority {
                has_prio = true;
                base_data.push(0);
                prio_data[idx] = encode_cell_gid(cell, firstgid);
            } else {
                base_data.push(encode_cell_gid(cell, firstgid));
            }
        }

        let mut layer_props = vec![
            prop_str("pendulum_role", "visual"),
            prop_int("z_order", i64::from(layer.z_order)),
            prop_str("blend", blend_name(layer.blend)),
        ];
        if let Some(ts) = &layer.tileset {
            layer_props.push(prop_str("tileset", ts));
        }
        if let Some(bpp) = layer.tileset_bpp {
            layer_props.push(prop_int("tileset_bpp", i64::from(bpp)));
        }
        if let Some(overlay) = &layer.overlay {
            push_json_prop(&mut layer_props, "overlay_json", overlay)?;
        }
        if !palette_pairs.is_empty() {
            layer_props.push(prop_str("palettes", palette_pairs.join(",")));
        }

        let base_layer_id = next_layer_id;
        layers.push(TiledLayer {
            id: base_layer_id,
            name: layer.name.clone(),
            layer_type: "tilelayer".to_string(),
            visible: true,
            opacity: layer.opacity,
            tintcolor: None,
            x: 0,
            y: 0,
            offsetx: 0.0,
            offsety: 0.0,
            width: Some(layer_w),
            height: Some(layer_h),
            parallaxx: Some(layer.parallax_x),
            parallaxy: Some(layer.parallax_y),
            encoding: None,
            compression: None,
            data: Some(TiledLayerData::Array(base_data)),
            objects: Vec::new(),
            layers: Vec::new(),
            properties: layer_props,
        });
        next_layer_id += 1;

        if has_prio {
            priority_layers.push(TiledLayer {
                id: 0,
                name: format!("{}:priority", layer.name),
                layer_type: "tilelayer".to_string(),
                visible: true,
                opacity: layer.opacity,
                tintcolor: None,
                x: 0,
                y: 0,
                offsetx: 0.0,
                offsety: 0.0,
                width: Some(layer_w),
                height: Some(layer_h),
                parallaxx: Some(layer.parallax_x),
                parallaxy: Some(layer.parallax_y),
                encoding: None,
                compression: None,
                data: Some(TiledLayerData::Array(prio_data)),
                objects: Vec::new(),
                layers: Vec::new(),
                properties: vec![
                    prop_str("pendulum_role", "priority"),
                    prop_int("target_layer_id", i64::from(base_layer_id)),
                    prop_str("target_layer", &layer.name),
                ],
            });
        }
    }

    for mut prio_layer in priority_layers {
        prio_layer.id = next_layer_id;
        next_layer_id += 1;
        layers.push(prio_layer);
    }

    let collision_data: Vec<u32> = map
        .collision
        .iter()
        .map(|&solid| u32::from(solid))
        .collect();
    layers.push(TiledLayer {
        id: next_layer_id,
        name: "collision".to_string(),
        layer_type: "tilelayer".to_string(),
        visible: false,
        opacity: 1.0,
        tintcolor: None,
        x: 0,
        y: 0,
        offsetx: 0.0,
        offsety: 0.0,
        width: Some(width),
        height: Some(height),
        parallaxx: None,
        parallaxy: None,
        encoding: None,
        compression: None,
        data: Some(TiledLayerData::Array(collision_data)),
        objects: Vec::new(),
        layers: Vec::new(),
        properties: vec![prop_str("pendulum_role", "collision")],
    });
    next_layer_id += 1;

    let mut next_object_id = 1u32;
    let spawn_objs = map
        .spawns
        .iter()
        .map(|sp| {
            let id = next_object_id;
            next_object_id += 1;
            let mut properties = vec![prop_str("facing", &sp.facing)];
            if !sp.anchor.is_center() {
                properties.push(prop_str("anchor", spawn_anchor_name(sp.anchor)));
            }
            TiledObject {
                id,
                name: sp.id.clone(),
                object_type: "spawn".to_string(),
                x: f64::from(sp.tile_x) * tile_px,
                y: f64::from(sp.tile_y) * tile_px,
                width: tile_px,
                height: tile_px,
                gid: None,
                point: false,
                rotation: 0.0,
                ellipse: false,
                polygon: None,
                polyline: None,
                text: None,
                template: None,
                visible: true,
                properties,
            }
        })
        .collect();
    layers.push(make_objectgroup(
        &mut next_layer_id,
        "spawns",
        "spawns",
        spawn_objs,
    ));

    let exit_objs = map
        .exits
        .iter()
        .map(|ex| {
            let id = next_object_id;
            next_object_id += 1;
            TiledObject {
                id,
                name: ex.id.clone(),
                object_type: "exit".to_string(),
                x: f64::from(ex.tile_x) * tile_px,
                y: f64::from(ex.tile_y) * tile_px,
                width: f64::from(ex.width) * tile_px,
                height: f64::from(ex.height) * tile_px,
                gid: None,
                point: false,
                rotation: 0.0,
                ellipse: false,
                polygon: None,
                polyline: None,
                text: None,
                template: None,
                visible: true,
                properties: vec![
                    prop_str("target_map", &ex.target_map),
                    prop_str("target_spawn", &ex.target_spawn),
                ],
            }
        })
        .collect();
    layers.push(make_objectgroup(
        &mut next_layer_id,
        "exits",
        "exits",
        exit_objs,
    ));

    let actor_objs = map
        .actors
        .iter()
        .map(|act| {
            let id = next_object_id;
            next_object_id += 1;
            TiledObject {
                id,
                name: act.id.clone(),
                object_type: "actor".to_string(),
                x: f64::from(act.tile_x) * tile_px,
                y: f64::from(act.tile_y) * tile_px,
                width: tile_px,
                height: tile_px,
                gid: None,
                point: false,
                rotation: 0.0,
                ellipse: false,
                polygon: None,
                polyline: None,
                text: None,
                template: None,
                visible: true,
                properties: vec![
                    prop_str("display_name", &act.name),
                    prop_str("sprite", &act.sprite),
                    prop_bool("solid", act.solid),
                    prop_color("tint", act.tint),
                ],
            }
        })
        .collect();
    layers.push(make_objectgroup(
        &mut next_layer_id,
        "actors",
        "actors",
        actor_objs,
    ));

    if let Some(m7) = &map.mode7 {
        let lz_objs = m7
            .landing_zones
            .iter()
            .map(|lz| {
                let id = next_object_id;
                next_object_id += 1;
                TiledObject {
                    id,
                    name: lz.id.clone(),
                    object_type: "landing_zone".to_string(),
                    x: f64::from(lz.tile_x) * tile_px,
                    y: f64::from(lz.tile_y) * tile_px,
                    width: f64::from(lz.width) * tile_px,
                    height: f64::from(lz.height) * tile_px,
                    gid: None,
                    point: false,
                    rotation: 0.0,
                    ellipse: false,
                    polygon: None,
                    polyline: None,
                    text: None,
                    template: None,
                    visible: true,
                    properties: Vec::new(),
                }
            })
            .collect();
        layers.push(make_objectgroup(
            &mut next_layer_id,
            "landing_zones",
            "landing_zones",
            lz_objs,
        ));
    }

    if let Some(wh) = &map.wind_hazard {
        let shelter_objs = zone_objects(
            &wh.shelter_zones,
            tile_px,
            &mut next_object_id,
            "shelter_zone",
        );
        layers.push(make_objectgroup(
            &mut next_layer_id,
            "wind_shelters",
            "wind_shelters",
            shelter_objs,
        ));
        let slip_objs = zone_objects(&wh.slip_zones, tile_px, &mut next_object_id, "slip_zone");
        layers.push(make_objectgroup(
            &mut next_layer_id,
            "wind_slips",
            "wind_slips",
            slip_objs,
        ));
    }

    Ok(TiledMap {
        map_type: default_map_type(),
        version: default_version(),
        tiledversion: default_tiledversion(),
        orientation: default_orientation(),
        renderorder: default_renderorder(),
        compressionlevel: default_compressionlevel(),
        infinite: false,
        width,
        height,
        tilewidth: tile_size,
        tileheight: tile_size,
        nextlayerid: next_layer_id,
        nextobjectid: next_object_id,
        parallaxoriginx: 0.0,
        parallaxoriginy: 0.0,
        tilesets,
        layers,
        properties,
    })
}
