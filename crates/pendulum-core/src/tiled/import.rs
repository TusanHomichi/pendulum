use std::borrow::Cow;
use std::collections::BTreeMap;

use pendulum_schema::{
    BlendMode, HdmaEffectConfig, MapDef, MapKind, MapLayer, Mode7Config, TileCell, WindHazardConfig,
};

use crate::vfs_validate::{validate_map_hdma, validate_map_mode7, validate_map_wind_hazard};

use super::objects::{ObjectGrid, ParsedObjects, import_objectgroup};
use super::{
    TILED_FLIP_ALL, TILED_FLIP_D, TILED_FLIP_H, TILED_FLIP_V, TiledError, TiledLayer,
    TiledLayerData, TiledMap, TiledProperty, TiledTileset, parse_blend, parse_map_kind,
    parse_tiled_color, validate_map_id,
};

pub(super) const MAX_MAP_CELLS: usize = 4 * 1024 * 1024;

fn find_prop<'a>(props: &'a [TiledProperty], name: &str) -> Option<&'a TiledProperty> {
    props.iter().find(|p| p.name == name)
}

fn get_string_prop(props: &[TiledProperty], name: &str) -> Option<String> {
    find_prop(props, name).and_then(|p| p.value.as_str().map(str::to_string))
}

pub(super) fn get_non_empty_string_prop(props: &[TiledProperty], name: &str) -> Option<String> {
    get_string_prop(props, name).filter(|s| !s.trim().is_empty())
}

pub(super) fn get_bool_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<bool>, TiledError> {
    let Some(prop) = find_prop(props, name) else {
        return Ok(None);
    };
    prop.value
        .as_bool()
        .map(Some)
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected boolean value".to_string(),
        })
}

fn get_i16_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<i16>, TiledError> {
    let Some(prop) = find_prop(props, name) else {
        return Ok(None);
    };
    let val = prop
        .value
        .as_i64()
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected integer value".to_string(),
        })?;
    i16::try_from(val)
        .map(Some)
        .map_err(|_| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: format!("integer {val} outside i16 range"),
        })
}

fn get_u32_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<u32>, TiledError> {
    let Some(prop) = find_prop(props, name) else {
        return Ok(None);
    };
    let val = prop
        .value
        .as_u64()
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected positive integer value".to_string(),
        })?;
    let parsed = u32::try_from(val).map_err(|_| TiledError::InvalidProperty {
        context: context.to_string(),
        property: name.to_string(),
        reason: format!("integer {val} outside u32 range"),
    })?;
    if parsed == 0 {
        return Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "target layer id must be >= 1".to_string(),
        });
    }
    Ok(Some(parsed))
}

struct FlattenedLayer<'a> {
    layer: &'a TiledLayer,
    offset_x: f64,
    offset_y: f64,
    visible: bool,
    opacity: f32,
    parallax_x: f32,
    parallax_y: f32,
}

#[derive(Clone, Copy)]
struct LayerContext {
    offset_x: f64,
    offset_y: f64,
    visible: bool,
    opacity: f32,
    parallax_x: f32,
    parallax_y: f32,
}

fn flatten_layers<'a>(
    layers: &'a [TiledLayer],
    parent: LayerContext,
    out: &mut Vec<FlattenedLayer<'a>>,
) -> Result<(), TiledError> {
    for layer in layers {
        if layer.x != 0 || layer.y != 0 {
            return Err(TiledError::UnsupportedLayerOffset {
                layer: layer.name.clone(),
                offset_x: f64::from(layer.x),
                offset_y: f64::from(layer.y),
            });
        }
        if !layer.offsetx.is_finite() || !layer.offsety.is_finite() {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{}'", layer.name),
                property: "offsetx/offsety".to_string(),
                reason: "layer offsets must be finite".to_string(),
            });
        }
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{}'", layer.name),
                property: "opacity".to_string(),
                reason: format!("opacity {} must be in 0.0..=1.0", layer.opacity),
            });
        }
        if let Some(raw_tint) = layer.tintcolor.as_deref() {
            let rgba =
                parse_tiled_color(raw_tint, &format!("layer '{}'", layer.name), "tintcolor")?;
            if rgba != [255, 255, 255, 255] {
                return Err(TiledError::UnsupportedLayerTint {
                    layer: layer.name.clone(),
                    tintcolor: raw_tint.to_string(),
                });
            }
        }
        let px = layer.parallaxx.unwrap_or(1.0);
        let py = layer.parallaxy.unwrap_or(1.0);
        if !px.is_finite() || !py.is_finite() {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{}'", layer.name),
                property: "parallax".to_string(),
                reason: "parallax values must be finite".to_string(),
            });
        }
        let child_ctx = LayerContext {
            offset_x: parent.offset_x + layer.offsetx,
            offset_y: parent.offset_y + layer.offsety,
            visible: parent.visible && layer.visible,
            opacity: parent.opacity * layer.opacity,
            parallax_x: parent.parallax_x * px,
            parallax_y: parent.parallax_y * py,
        };
        if !child_ctx.offset_x.is_finite() || !child_ctx.offset_y.is_finite() {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{}'", layer.name),
                property: "offsetx/offsety".to_string(),
                reason: "accumulated layer offsets must be finite".to_string(),
            });
        }
        if !child_ctx.parallax_x.is_finite() || !child_ctx.parallax_y.is_finite() {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{}'", layer.name),
                property: "parallax".to_string(),
                reason: "accumulated parallax values must be finite".to_string(),
            });
        }
        if layer.layer_type == "group" {
            flatten_layers(&layer.layers, child_ctx, out)?;
        } else {
            out.push(FlattenedLayer {
                layer,
                offset_x: child_ctx.offset_x,
                offset_y: child_ctx.offset_y,
                visible: child_ctx.visible,
                opacity: child_ctx.opacity,
                parallax_x: child_ctx.parallax_x,
                parallax_y: child_ctx.parallax_y,
            });
        }
    }
    Ok(())
}

fn validate_tilesets(
    tilesets: &[TiledTileset],
    map_tile_size: u32,
) -> Result<Vec<TiledTileset>, TiledError> {
    let mut sorted = tilesets.to_vec();
    sorted.sort_by_key(|ts| ts.firstgid);
    let mut prev_firstgid = 0u32;
    for ts in &sorted {
        if let Some(tileset_source) = &ts.source {
            return Err(TiledError::UnsupportedExternalTileset {
                tileset_source: tileset_source.clone(),
            });
        }
        if let Some(off) = ts.tileoffset
            && (off.x != 0 || off.y != 0)
        {
            return Err(TiledError::InvalidMapHeader(format!(
                "tileset '{}' has unsupported non-zero tileoffset ({}, {})",
                ts.name, off.x, off.y
            )));
        }
        if ts.margin != 0 || ts.spacing != 0 {
            return Err(TiledError::InvalidMapHeader(format!(
                "tileset '{}' has unsupported margin/spacing ({}, {})",
                ts.name, ts.margin, ts.spacing
            )));
        }
        if (ts.tilewidth != 0 && ts.tilewidth != map_tile_size)
            || (ts.tileheight != 0 && ts.tileheight != map_tile_size)
        {
            return Err(TiledError::InvalidMapHeader(format!(
                "tileset '{}' tile size {}x{} does not match map tile size {map_tile_size}px",
                ts.name, ts.tilewidth, ts.tileheight
            )));
        }
        if ts.firstgid == 0 {
            return Err(TiledError::InvalidMapHeader(format!(
                "tileset '{}' has invalid firstgid 0 (must be >= 1)",
                ts.name
            )));
        }
        if ts.firstgid == prev_firstgid {
            return Err(TiledError::InvalidMapHeader(format!(
                "duplicate tileset firstgid {}",
                ts.firstgid
            )));
        }
        prev_firstgid = ts.firstgid;
    }
    Ok(sorted)
}

fn decode_gid(
    raw_gid: u32,
    layer: &str,
    tilesets: &[TiledTileset],
    high_priority: bool,
) -> Result<(TileCell, Option<usize>), TiledError> {
    if raw_gid & TILED_FLIP_D != 0 {
        return Err(TiledError::UnsupportedDiagonalFlip {
            layer: layer.to_string(),
        });
    }
    let gid = raw_gid & !TILED_FLIP_ALL;
    if gid == 0 {
        return Ok((TileCell::default(), None));
    }
    let (ts_idx, local) = if tilesets.is_empty() {
        (None, gid)
    } else {
        let idx = tilesets
            .partition_point(|ts| ts.firstgid <= gid)
            .checked_sub(1)
            .ok_or(TiledError::TileIdOverflow {
                layer: layer.to_string(),
                gid,
            })?;
        let local = gid - tilesets[idx].firstgid + 1;
        (Some(idx), local)
    };
    let tile = u16::try_from(local).map_err(|_| TiledError::TileIdOverflow {
        layer: layer.to_string(),
        gid,
    })?;
    Ok((
        TileCell {
            tile,
            palette: 0,
            flip_x: raw_gid & TILED_FLIP_H != 0,
            flip_y: raw_gid & TILED_FLIP_V != 0,
            high_priority,
        },
        ts_idx,
    ))
}

pub(super) fn check_tilelayer_data(
    layer: &TiledLayer,
    map_w: u32,
    map_h: u32,
) -> Result<Cow<'_, [u32]>, TiledError> {
    if let Some(enc) = layer.encoding.as_deref()
        && enc != "csv"
    {
        return Err(TiledError::UnsupportedEncoding {
            layer: layer.name.clone(),
            detail: format!("encoding '{enc}' is not supported; use array or 'csv' data"),
        });
    }
    if let Some(comp) = layer.compression.as_deref()
        && !comp.is_empty()
    {
        return Err(TiledError::UnsupportedEncoding {
            layer: layer.name.clone(),
            detail: format!("compression '{comp}' is not supported; disable tile compression"),
        });
    }
    if let Some(w) = layer.width
        && w != map_w
    {
        return Err(TiledError::DimensionMismatch {
            layer: layer.name.clone(),
            expected: map_w as usize,
            actual: w as usize,
        });
    }
    if let Some(h) = layer.height
        && h != map_h
    {
        return Err(TiledError::DimensionMismatch {
            layer: layer.name.clone(),
            expected: map_h as usize,
            actual: h as usize,
        });
    }
    let w_usize = usize::try_from(map_w).map_err(|_| {
        TiledError::InvalidMapHeader("map width exceeds platform address space".to_string())
    })?;
    let h_usize = usize::try_from(map_h).map_err(|_| {
        TiledError::InvalidMapHeader("map height exceeds platform address space".to_string())
    })?;
    let expected = w_usize.checked_mul(h_usize).ok_or_else(|| {
        TiledError::InvalidMapHeader(format!("map dimensions {map_w}x{map_h} overflow usize"))
    })?;
    let payload = layer
        .data
        .as_ref()
        .ok_or_else(|| TiledError::DimensionMismatch {
            layer: layer.name.clone(),
            expected,
            actual: 0,
        })?;
    let gids = match payload {
        TiledLayerData::Array(arr) => Cow::Borrowed(arr.as_slice()),
        TiledLayerData::Encoded(raw) => {
            if layer.encoding.as_deref().is_some_and(|e| e != "csv") {
                return Err(TiledError::UnsupportedEncoding {
                    layer: layer.name.clone(),
                    detail: "encoded tile data must use 'csv' encoding".to_string(),
                });
            }
            let trimmed = raw.trim();
            let token_count = if trimmed.is_empty() {
                0
            } else {
                trimmed.bytes().filter(|&b| b == b',').count() + 1
            };
            if token_count != expected {
                return Err(TiledError::DimensionMismatch {
                    layer: layer.name.clone(),
                    expected,
                    actual: token_count,
                });
            }
            let mut parsed = Vec::with_capacity(token_count);
            if !trimmed.is_empty() {
                for token in trimmed.split(',') {
                    let g: u32 =
                        token
                            .trim()
                            .parse()
                            .map_err(|_| TiledError::UnsupportedEncoding {
                                layer: layer.name.clone(),
                                detail: format!("invalid CSV tile GID '{}'", token.trim()),
                            })?;
                    parsed.push(g);
                }
            }
            Cow::Owned(parsed)
        }
    };
    if gids.len() != expected {
        return Err(TiledError::DimensionMismatch {
            layer: layer.name.clone(),
            expected,
            actual: gids.len(),
        });
    }
    Ok(gids)
}

fn default_z_order(name: &str, visual_idx: usize) -> i16 {
    match name {
        "bg2" => 0,
        "bg1" => 10,
        "bg3" => 20,
        _ => (visual_idx as i16) * 10,
    }
}

fn parse_palette_overrides(
    raw: &str,
    tile_count: usize,
    layer: &str,
) -> Result<Vec<(usize, u8)>, TiledError> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let Some((idx_str, pal_str)) = entry.trim().split_once(':') else {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{layer}'"),
                property: "palettes".to_string(),
                reason: format!("expected 'index:palette', got '{entry}'"),
            });
        };
        let idx: usize = idx_str
            .trim()
            .parse()
            .map_err(|_| TiledError::InvalidProperty {
                context: format!("layer '{layer}'"),
                property: "palettes".to_string(),
                reason: format!("invalid cell index '{idx_str}'"),
            })?;
        let pal: u8 = pal_str
            .trim()
            .parse()
            .map_err(|_| TiledError::InvalidProperty {
                context: format!("layer '{layer}'"),
                property: "palettes".to_string(),
                reason: format!("invalid palette index '{pal_str}'"),
            })?;
        if idx >= tile_count {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{layer}'"),
                property: "palettes".to_string(),
                reason: format!("cell index {idx} exceeds map tile count {tile_count}"),
            });
        }
        if pal > 7 {
            return Err(TiledError::InvalidProperty {
                context: format!("layer '{layer}'"),
                property: "palettes".to_string(),
                reason: format!("SNES background palette {pal} exceeds max 7"),
            });
        }
        out.push((idx, pal));
    }
    Ok(out)
}

fn resolve_priority_target(
    indices: Option<&[usize]>,
    prio_layer_name: &str,
    target_label: impl FnOnce() -> String,
) -> Result<usize, TiledError> {
    match indices {
        Some([idx]) => Ok(*idx),
        Some([]) | None => Err(TiledError::MissingPriorityTargetLayer {
            layer: prio_layer_name.to_string(),
            target: target_label(),
        }),
        Some(_) => Err(TiledError::AmbiguousPriorityTargetLayer {
            layer: prio_layer_name.to_string(),
            target: target_label(),
        }),
    }
}

/// Converts a parsed [`TiledMap`] into a validated [`MapDef`], using optional fallback `id`/`name`.
pub fn tiled_to_map_def_with_defaults(
    tiled: &TiledMap,
    default_id: Option<&str>,
    default_name: Option<&str>,
) -> Result<MapDef, TiledError> {
    if tiled.infinite {
        return Err(TiledError::UnsupportedInfiniteMap);
    }
    if tiled.orientation != "orthogonal" {
        return Err(TiledError::UnsupportedOrientation(
            tiled.orientation.clone(),
        ));
    }
    if tiled.tilewidth == 0 || tiled.tileheight == 0 || tiled.tilewidth != tiled.tileheight {
        return Err(TiledError::NonSquareTiles {
            width: tiled.tilewidth,
            height: tiled.tileheight,
        });
    }
    if tiled.width == 0 || tiled.height == 0 {
        return Err(TiledError::InvalidMapHeader(
            "map width and height must be >= 1".to_string(),
        ));
    }
    let map_w = u16::try_from(tiled.width)
        .map_err(|_| TiledError::InvalidMapHeader("width exceeds u16::MAX".to_string()))?;
    let map_h = u16::try_from(tiled.height)
        .map_err(|_| TiledError::InvalidMapHeader("height exceeds u16::MAX".to_string()))?;
    let tile_size = u16::try_from(tiled.tilewidth)
        .map_err(|_| TiledError::InvalidMapHeader("tile_size exceeds u16::MAX".to_string()))?;

    if !tiled.parallaxoriginx.is_finite()
        || !tiled.parallaxoriginy.is_finite()
        || tiled.parallaxoriginx.abs() > 1e-6
        || tiled.parallaxoriginy.abs() > 1e-6
    {
        return Err(TiledError::InvalidMapHeader(format!(
            "unsupported non-zero map parallaxorigin ({}, {})",
            tiled.parallaxoriginx, tiled.parallaxoriginy
        )));
    }

    let tilesets = validate_tilesets(&tiled.tilesets, tiled.tilewidth)?;
    let map_id = get_non_empty_string_prop(&tiled.properties, "id")
        .or_else(|| default_id.map(str::to_string))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| TiledError::MissingProperty {
            context: "map".to_string(),
            property: "id".to_string(),
        })?;
    validate_map_id(&map_id)?;
    let map_name = get_non_empty_string_prop(&tiled.properties, "name")
        .or_else(|| default_name.map(str::to_string))
        .unwrap_or_else(|| map_id.clone());
    let kind = match get_non_empty_string_prop(&tiled.properties, "kind") {
        Some(raw) => parse_map_kind(&raw, "map")?,
        None => MapKind::Interior,
    };

    let expected_cells = usize::from(map_w)
        .checked_mul(usize::from(map_h))
        .filter(|&cells| cells <= MAX_MAP_CELLS)
        .ok_or_else(|| {
            TiledError::InvalidMapHeader(format!(
                "map dimensions {map_w}x{map_h} exceed maximum supported {MAX_MAP_CELLS} cells"
            ))
        })?;

    let mut flat_layers = Vec::new();
    flatten_layers(
        &tiled.layers,
        LayerContext {
            offset_x: 0.0,
            offset_y: 0.0,
            visible: true,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
        },
        &mut flat_layers,
    )?;

    struct ParsedVisualLayer {
        layer: MapLayer,
        palettes_raw: Option<String>,
        has_explicit_tileset: bool,
        tileset_idx: Option<usize>,
    }

    struct PendingPriority<'a> {
        layer: &'a TiledLayer,
        target_id: Option<u32>,
        target_name: Option<String>,
        data: Cow<'a, [u32]>,
    }

    let mut visual_layers: Vec<ParsedVisualLayer> = Vec::new();
    let mut visual_indices_by_id: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut visual_indices_by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut priority_layers: Vec<PendingPriority<'_>> = Vec::new();
    let mut collision: Option<Vec<bool>> = None;
    let mut parsed_objects = ParsedObjects::default();
    let tile_px = f64::from(tile_size);

    for flat in &flat_layers {
        let layer = flat.layer;
        let explicit_role = get_non_empty_string_prop(&layer.properties, "pendulum_role");
        let role = explicit_role.as_deref().unwrap_or(layer.name.as_str());

        if layer.layer_type == "tilelayer" {
            let (is_collision, is_priority) = match explicit_role.as_deref() {
                Some("visual") => (false, false),
                Some("collision") => (true, false),
                Some("priority") => (false, true),
                Some(other) => {
                    return Err(TiledError::InvalidProperty {
                        context: format!("tilelayer '{}'", layer.name),
                        property: "pendulum_role".to_string(),
                        reason: format!("unknown tilelayer role '{other}'"),
                    });
                }
                None => (
                    layer.name == "collision",
                    layer.name == "priority" || layer.name.ends_with(":priority"),
                ),
            };
            if !is_collision && !flat.visible {
                continue;
            }
            if flat.offset_x.abs() > 1e-6 || flat.offset_y.abs() > 1e-6 {
                return Err(TiledError::UnsupportedLayerOffset {
                    layer: layer.name.clone(),
                    offset_x: flat.offset_x,
                    offset_y: flat.offset_y,
                });
            }
            let data = check_tilelayer_data(layer, tiled.width, tiled.height)?;
            if is_collision {
                let grid = collision.get_or_insert_with(|| vec![false; expected_cells]);
                for (dst, &raw) in grid.iter_mut().zip(data.iter()) {
                    if (raw & !TILED_FLIP_ALL) != 0 {
                        *dst = true;
                    }
                }
                continue;
            }
            if is_priority {
                let target_id = get_u32_prop(
                    &layer.properties,
                    "target_layer_id",
                    &format!("tilelayer '{}'", layer.name),
                )?;
                let target_name = get_non_empty_string_prop(&layer.properties, "target_layer")
                    .or_else(|| layer.name.strip_suffix(":priority").map(str::to_string));
                if target_id.is_none() && target_name.is_none() {
                    return Err(TiledError::MissingPriorityTargetLayer {
                        layer: layer.name.clone(),
                        target: "<unspecified>".to_string(),
                    });
                }
                priority_layers.push(PendingPriority {
                    layer,
                    target_id,
                    target_name,
                    data,
                });
                continue;
            }

            let high_priority_all = get_bool_prop(
                &layer.properties,
                "high_priority",
                &format!("tilelayer '{}'", layer.name),
            )?
            .unwrap_or(false);
            let z_order = get_i16_prop(
                &layer.properties,
                "z_order",
                &format!("tilelayer '{}'", layer.name),
            )?
            .unwrap_or_else(|| default_z_order(&layer.name, visual_layers.len()));
            let blend = match get_non_empty_string_prop(&layer.properties, "blend") {
                Some(b) => parse_blend(&b, &format!("tilelayer '{}'", layer.name))?,
                None => BlendMode::Normal,
            };

            let mut cells = Vec::with_capacity(expected_cells);
            let mut layer_ts: Option<usize> = None;
            for &raw_gid in data.iter() {
                let (cell, ts_idx) =
                    decode_gid(raw_gid, &layer.name, &tilesets, high_priority_all)?;
                if let Some(idx) = ts_idx {
                    match layer_ts {
                        Some(prev) if prev != idx => {
                            return Err(TiledError::MixedTilesetsInLayer {
                                layer: layer.name.clone(),
                            });
                        }
                        None => layer_ts = Some(idx),
                        _ => {}
                    }
                }
                cells.push(cell);
            }

            let explicit_tileset = get_non_empty_string_prop(&layer.properties, "tileset");
            let has_explicit_tileset = explicit_tileset.is_some();
            let palettes_raw = get_string_prop(&layer.properties, "palettes");
            let visual_idx = visual_layers.len();
            if layer.id != 0 {
                visual_indices_by_id
                    .entry(layer.id)
                    .or_default()
                    .push(visual_idx);
            }
            visual_indices_by_name
                .entry(layer.name.clone())
                .or_default()
                .push(visual_idx);
            visual_layers.push(ParsedVisualLayer {
                layer: MapLayer {
                    name: layer.name.clone(),
                    z_order,
                    tileset: explicit_tileset,
                    blend,
                    opacity: flat.opacity,
                    parallax_x: flat.parallax_x,
                    parallax_y: flat.parallax_y,
                    tiles: cells,
                },
                palettes_raw,
                has_explicit_tileset,
                tileset_idx: layer_ts,
            });
        } else if layer.layer_type == "objectgroup" {
            if !flat.visible {
                continue;
            }
            import_objectgroup(
                layer,
                role,
                ObjectGrid {
                    offset_x: flat.offset_x,
                    offset_y: flat.offset_y,
                    tile_px,
                    map_w,
                    map_h,
                },
                &mut parsed_objects,
            )?;
        } else {
            return Err(TiledError::UnsupportedLayerType {
                layer: layer.name.clone(),
                layer_type: layer.layer_type.clone(),
            });
        }
    }

    for pending in priority_layers {
        let target_idx = if let Some(id) = pending.target_id {
            resolve_priority_target(
                visual_indices_by_id.get(&id).map(Vec::as_slice),
                &pending.layer.name,
                || pending.target_name.unwrap_or_else(|| format!("id={id}")),
            )?
        } else {
            let target_name = pending.target_name.unwrap_or_default();
            resolve_priority_target(
                visual_indices_by_name.get(&target_name).map(Vec::as_slice),
                &pending.layer.name,
                || target_name,
            )?
        };
        let target = &mut visual_layers[target_idx];
        for (i, &raw_gid) in pending.data.iter().enumerate() {
            let (cell, ts_idx) = decode_gid(raw_gid, &pending.layer.name, &tilesets, true)?;
            if cell.tile > 0 {
                if let Some(actual_ts) = ts_idx {
                    match target.tileset_idx {
                        Some(expected_ts) if expected_ts != actual_ts => {
                            return Err(TiledError::MixedTilesetsInLayer {
                                layer: pending.layer.name.clone(),
                            });
                        }
                        None => target.tileset_idx = Some(actual_ts),
                        _ => {}
                    }
                }
                target.layer.tiles[i] = cell;
            }
        }
    }

    let mut layers = Vec::with_capacity(visual_layers.len());
    for mut parsed in visual_layers {
        if !parsed.has_explicit_tileset
            && let Some(idx) = parsed.tileset_idx.filter(|&i| i > 0)
            && let Some(ts) = tilesets.get(idx)
            && !ts.name.is_empty()
        {
            parsed.layer.tileset = Some(ts.name.clone());
        }
        if let Some(raw_pal) = &parsed.palettes_raw {
            for (idx, pal) in parse_palette_overrides(raw_pal, expected_cells, &parsed.layer.name)?
            {
                parsed.layer.tiles[idx].palette = pal;
            }
        }
        layers.push(parsed.layer);
    }

    let mode7 = match (
        get_non_empty_string_prop(&tiled.properties, "mode7_json"),
        parsed_objects.landing_zones,
    ) {
        (Some(raw), zones) => {
            let mut cfg: Mode7Config =
                serde_json::from_str(&raw).map_err(|err| TiledError::InvalidProperty {
                    context: "map".to_string(),
                    property: "mode7_json".to_string(),
                    reason: err.to_string(),
                })?;
            if let Some(z) = zones {
                cfg.landing_zones = z;
            }
            Some(cfg)
        }
        (None, Some(zones)) => Some(Mode7Config {
            landing_zones: zones,
            ..Mode7Config::default()
        }),
        (None, None) => None,
    };

    let wind_hazard = match (
        get_non_empty_string_prop(&tiled.properties, "wind_hazard_json"),
        parsed_objects.wind_shelters,
        parsed_objects.wind_slips,
    ) {
        (Some(raw), shelters, slips) => {
            let mut cfg: WindHazardConfig =
                serde_json::from_str(&raw).map_err(|err| TiledError::InvalidProperty {
                    context: "map".to_string(),
                    property: "wind_hazard_json".to_string(),
                    reason: err.to_string(),
                })?;
            if let Some(s) = shelters {
                cfg.shelter_zones = s;
            }
            if let Some(s) = slips {
                cfg.slip_zones = s;
            }
            Some(cfg)
        }
        (None, None, None) => None,
        (None, shelters, slips) => Some(WindHazardConfig {
            shelter_zones: shelters.unwrap_or_default(),
            slip_zones: slips.unwrap_or_default(),
            ..WindHazardConfig::default()
        }),
    };

    let hdma = match get_non_empty_string_prop(&tiled.properties, "hdma_json") {
        Some(raw) => {
            let cfg: HdmaEffectConfig =
                serde_json::from_str(&raw).map_err(|err| TiledError::InvalidProperty {
                    context: "map".to_string(),
                    property: "hdma_json".to_string(),
                    reason: err.to_string(),
                })?;
            Some(cfg)
        }
        None => None,
    };

    let map_tileset = match get_non_empty_string_prop(&tiled.properties, "tileset") {
        Some(ts) => Some(ts),
        None => match tilesets.first() {
            Some(ts) => {
                let is_procedural = get_bool_prop(
                    &ts.properties,
                    "pendulum_procedural",
                    &format!("tileset '{}'", ts.name),
                )?
                .unwrap_or(false);
                (!is_procedural && !ts.name.trim().is_empty()).then(|| ts.name.clone())
            }
            None => None,
        },
    };

    let map = MapDef {
        id: map_id,
        name: map_name,
        width: map_w,
        height: map_h,
        tile_size,
        kind,
        era: get_non_empty_string_prop(&tiled.properties, "era"),
        mode7,
        wind_hazard,
        hdma,
        tileset: map_tileset,
        palette: get_non_empty_string_prop(&tiled.properties, "palette"),
        music: get_non_empty_string_prop(&tiled.properties, "music"),
        script: get_non_empty_string_prop(&tiled.properties, "script"),
        layers,
        collision: collision.unwrap_or_else(|| vec![false; expected_cells]),
        spawns: parsed_objects.spawns,
        exits: parsed_objects.exits,
        actors: parsed_objects.actors,
    };

    validate_map_mode7(&map)?;
    validate_map_wind_hazard(&map)?;
    validate_map_hdma(&map)?;
    Ok(map)
}

/// Converts a parsed [`TiledMap`] into a validated [`MapDef`] using properties inside the `.tmj`.
pub fn tiled_to_map_def(tiled: &TiledMap) -> Result<MapDef, TiledError> {
    tiled_to_map_def_with_defaults(tiled, None, None)
}
