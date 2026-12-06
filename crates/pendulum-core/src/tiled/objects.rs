use pendulum_schema::{ActorSpawn, LandingZone, MapExit, MapSpawn, TileZone};

use super::import::{get_bool_prop, get_non_empty_string_prop};
use super::{TiledError, TiledLayer, TiledObject};

#[derive(Default)]
pub(super) struct ParsedObjects {
    pub(super) spawns: Vec<MapSpawn>,
    pub(super) exits: Vec<MapExit>,
    pub(super) actors: Vec<ActorSpawn>,
    pub(super) landing_zones: Option<Vec<LandingZone>>,
    pub(super) wind_shelters: Option<Vec<TileZone>>,
    pub(super) wind_slips: Option<Vec<TileZone>>,
}

#[derive(Clone, Copy)]
pub(super) struct ObjectGrid {
    pub(super) offset_x: f64,
    pub(super) offset_y: f64,
    pub(super) tile_px: f64,
    pub(super) map_w: u16,
    pub(super) map_h: u16,
}

fn parse_tiled_color(raw: &str, context: &str) -> Result<[u8; 4], TiledError> {
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    if !hex.is_ascii() {
        return Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: "tint".to_string(),
            reason: format!("invalid hex color '{raw}'"),
        });
    }
    let byte = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&hex[range], 16).map_err(|_| TiledError::InvalidProperty {
            context: context.to_string(),
            property: "tint".to_string(),
            reason: format!("invalid hex color '{raw}'"),
        })
    };
    match hex.len() {
        6 => Ok([byte(0..2)?, byte(2..4)?, byte(4..6)?, 255]),
        8 => Ok([byte(2..4)?, byte(4..6)?, byte(6..8)?, byte(0..2)?]),
        _ => Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: "tint".to_string(),
            reason: format!("expected #RRGGBB or #AARRGGBB color, got '{raw}'"),
        }),
    }
}

fn object_tile_rect(
    obj: &TiledObject,
    layer_name: &str,
    grid: ObjectGrid,
    sized: bool,
) -> Result<(u16, u16, u16, u16), TiledError> {
    let label = if obj.name.is_empty() {
        format!("#{}", obj.id)
    } else {
        obj.name.clone()
    };
    let oob = || TiledError::ObjectOutOfBounds {
        layer: layer_name.to_string(),
        object: label.clone(),
        width: grid.map_w,
        height: grid.map_h,
    };

    if !obj.x.is_finite() || !obj.y.is_finite() || !obj.width.is_finite() || !obj.height.is_finite()
    {
        return Err(oob());
    }
    if obj.width < 0.0 || obj.height < 0.0 {
        return Err(oob());
    }

    let eff_w = if obj.point || obj.width == 0.0 {
        grid.tile_px
    } else {
        obj.width
    };
    let eff_h = if obj.point || obj.height == 0.0 {
        grid.tile_px
    } else {
        obj.height
    };
    let abs_x = obj.x + grid.offset_x;
    // Tiled tile objects (`gid.is_some()`) anchor `(x, y)` at bottom-left instead of top-left.
    let top_y = if obj.gid.is_some() {
        obj.y - eff_h + grid.offset_y
    } else {
        obj.y + grid.offset_y
    };

    if abs_x < -1e-6 || top_y < -1e-6 {
        return Err(oob());
    }
    let tx = (abs_x / grid.tile_px).round() as i64;
    let ty = (top_y / grid.tile_px).round() as i64;
    let tw = if sized {
        (eff_w / grid.tile_px).round().max(1.0) as i64
    } else {
        1
    };
    let th = if sized {
        (eff_h / grid.tile_px).round().max(1.0) as i64
    } else {
        1
    };

    if tx < 0 || ty < 0 || tx + tw > i64::from(grid.map_w) || ty + th > i64::from(grid.map_h) {
        return Err(oob());
    }
    Ok((tx as u16, ty as u16, tw as u16, th as u16))
}

fn object_id(obj: &TiledObject, context: &str) -> Result<String, TiledError> {
    if let Some(id) = get_non_empty_string_prop(&obj.properties, "id") {
        return Ok(id);
    }
    if !obj.name.trim().is_empty() {
        return Ok(obj.name.clone());
    }
    Err(TiledError::MissingProperty {
        context: context.to_string(),
        property: "name/id".to_string(),
    })
}

pub(super) fn import_objectgroup(
    layer: &TiledLayer,
    role: &str,
    grid: ObjectGrid,
    out: &mut ParsedObjects,
) -> Result<(), TiledError> {
    match role {
        "spawns" => {
            for obj in &layer.objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                let (tx, ty, _, _) = object_tile_rect(obj, &layer.name, grid, false)?;
                let facing = get_non_empty_string_prop(&obj.properties, "facing")
                    .unwrap_or_else(|| "down".to_string());
                out.spawns.push(MapSpawn {
                    id,
                    tile_x: tx,
                    tile_y: ty,
                    facing,
                });
            }
        }
        "exits" => {
            for obj in &layer.objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                let (tx, ty, tw, th) = object_tile_rect(obj, &layer.name, grid, true)?;
                let ctx = format!("exit '{id}'");
                let target_map = get_non_empty_string_prop(&obj.properties, "target_map")
                    .ok_or_else(|| TiledError::MissingProperty {
                        context: ctx.clone(),
                        property: "target_map".to_string(),
                    })?;
                let target_spawn = get_non_empty_string_prop(&obj.properties, "target_spawn")
                    .ok_or_else(|| TiledError::MissingProperty {
                        context: ctx,
                        property: "target_spawn".to_string(),
                    })?;
                out.exits.push(MapExit {
                    id,
                    tile_x: tx,
                    tile_y: ty,
                    width: tw,
                    height: th,
                    target_map,
                    target_spawn,
                });
            }
        }
        "actors" => {
            for obj in &layer.objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                let (tx, ty, _, _) = object_tile_rect(obj, &layer.name, grid, false)?;
                let ctx = format!("actor '{id}'");
                let name = get_non_empty_string_prop(&obj.properties, "display_name")
                    .or_else(|| (!obj.name.trim().is_empty()).then(|| obj.name.clone()))
                    .unwrap_or_else(|| id.clone());
                let sprite =
                    get_non_empty_string_prop(&obj.properties, "sprite").ok_or_else(|| {
                        TiledError::MissingProperty {
                            context: ctx.clone(),
                            property: "sprite".to_string(),
                        }
                    })?;
                let solid = get_bool_prop(&obj.properties, "solid", &ctx)?.unwrap_or(true);
                let tint = match get_non_empty_string_prop(&obj.properties, "tint") {
                    Some(raw) => parse_tiled_color(&raw, &ctx)?,
                    None => [235, 195, 95, 255],
                };
                out.actors.push(ActorSpawn {
                    id,
                    name,
                    sprite,
                    tile_x: tx,
                    tile_y: ty,
                    solid,
                    tint,
                });
            }
        }
        "landing_zones" => {
            let list = out.landing_zones.get_or_insert_with(Vec::new);
            for obj in &layer.objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                let (tx, ty, tw, th) = object_tile_rect(obj, &layer.name, grid, true)?;
                list.push(LandingZone {
                    id,
                    tile_x: tx,
                    tile_y: ty,
                    width: tw,
                    height: th,
                });
            }
        }
        "wind_shelters" | "wind_slips" => {
            let target = if role == "wind_shelters" {
                out.wind_shelters.get_or_insert_with(Vec::new)
            } else {
                out.wind_slips.get_or_insert_with(Vec::new)
            };
            for obj in &layer.objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                let (tx, ty, tw, th) = object_tile_rect(obj, &layer.name, grid, true)?;
                target.push(TileZone {
                    id,
                    tile_x: tx,
                    tile_y: ty,
                    width: tw,
                    height: th,
                });
            }
        }
        _ => {}
    }
    Ok(())
}
