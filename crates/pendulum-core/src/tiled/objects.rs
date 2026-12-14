use std::collections::BTreeSet;

use pendulum_schema::{ActorSpawn, LandingZone, MapExit, MapSpawn, SpawnAnchor, TileZone};

use super::props::{get_bool_prop, get_non_empty_string_prop};
use super::{TiledError, TiledLayer, TiledObject, parse_spawn_anchor, parse_tiled_color};

#[derive(Default)]
pub(super) struct ParsedObjects {
    pub(super) spawns: Vec<MapSpawn>,
    pub(super) exits: Vec<MapExit>,
    pub(super) actors: Vec<ActorSpawn>,
    pub(super) landing_zones: Option<Vec<LandingZone>>,
    pub(super) wind_shelters: Option<Vec<TileZone>>,
    pub(super) wind_slips: Option<Vec<TileZone>>,
    seen_spawn_ids: BTreeSet<String>,
    seen_exit_ids: BTreeSet<String>,
    seen_actor_ids: BTreeSet<String>,
    seen_landing_zone_ids: BTreeSet<String>,
    seen_wind_shelter_ids: BTreeSet<String>,
    seen_wind_slip_ids: BTreeSet<String>,
}

fn register_unique_id(
    seen: &mut BTreeSet<String>,
    id: &str,
    role: &str,
    layer: &str,
) -> Result<(), TiledError> {
    if !seen.insert(id.to_string()) {
        return Err(TiledError::DuplicateObjectId {
            layer: layer.to_string(),
            role: role.to_string(),
            id: id.to_string(),
        });
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct ObjectGrid {
    pub(super) offset_x: f64,
    pub(super) offset_y: f64,
    pub(super) tile_px: f64,
    pub(super) map_w: u16,
    pub(super) map_h: u16,
}

fn grid_aligned_tiles(
    grid: ObjectGrid,
    layer_name: &str,
    object_label: &str,
    axis: &str,
    px: f64,
    min_tiles: u16,
    max_tiles: u16,
) -> Result<u16, TiledError> {
    let oob = || TiledError::ObjectOutOfBounds {
        layer: layer_name.to_string(),
        object: object_label.to_string(),
        width: grid.map_w,
        height: grid.map_h,
    };
    if !px.is_finite() {
        return Err(oob());
    }
    let units = px / grid.tile_px;
    if !units.is_finite() || units < -1e-6 || units > f64::from(max_tiles) + 1e-6 {
        return Err(oob());
    }
    let rounded = units.round();
    if (px - rounded * grid.tile_px).abs() > 1e-4 {
        return Err(TiledError::OffGridObject {
            layer: layer_name.to_string(),
            object: object_label.to_string(),
            axis: axis.to_string(),
            value: px,
            tile_size: grid.tile_px as u16,
        });
    }
    if rounded < f64::from(min_tiles) || rounded > f64::from(max_tiles) {
        return Err(oob());
    }
    Ok(rounded as u16)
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
    let unsupported = |detail: String| TiledError::UnsupportedObjectGeometry {
        layer: layer_name.to_string(),
        object: label.clone(),
        detail,
    };
    if let Some(template) = &obj.template {
        return Err(unsupported(format!(
            "external object template '{template}' is not supported"
        )));
    }
    if obj.ellipse {
        return Err(unsupported(
            "ellipse objects are not supported; use axis-aligned rectangles or points".to_string(),
        ));
    }
    if obj.polygon.is_some() {
        return Err(unsupported(
            "polygon objects are not supported; use axis-aligned rectangles".to_string(),
        ));
    }
    if obj.polyline.is_some() {
        return Err(unsupported(
            "polyline objects are not supported; use axis-aligned rectangles".to_string(),
        ));
    }
    if obj.text.is_some() {
        return Err(unsupported("text objects are not supported".to_string()));
    }
    if !obj.rotation.is_finite() || obj.rotation.abs() > 1e-6 {
        return Err(unsupported(format!(
            "rotated objects (rotation={}) are not supported",
            obj.rotation
        )));
    }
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
    let grid_w = grid_aligned_tiles(grid, layer_name, &label, "width", eff_w, 1, grid.map_w)?;
    let grid_h = grid_aligned_tiles(grid, layer_name, &label, "height", eff_h, 1, grid.map_h)?;

    let abs_x = obj.x + grid.offset_x;
    // Tiled tile objects (`gid.is_some()`) anchor `(x, y)` at bottom-left instead of top-left.
    let top_y = if obj.gid.is_some() {
        obj.y - eff_h + grid.offset_y
    } else {
        obj.y + grid.offset_y
    };

    let tx = grid_aligned_tiles(grid, layer_name, &label, "x", abs_x, 0, grid.map_w)?;
    let ty = grid_aligned_tiles(grid, layer_name, &label, "y", top_y, 0, grid.map_h)?;
    let tw = if sized { grid_w } else { 1 };
    let th = if sized { grid_h } else { 1 };

    if u32::from(tx) + u32::from(tw) > u32::from(grid.map_w)
        || u32::from(ty) + u32::from(th) > u32::from(grid.map_h)
    {
        return Err(oob());
    }
    Ok((tx, ty, tw, th))
}

fn object_id(obj: &TiledObject, context: &str) -> Result<String, TiledError> {
    if let Some(id) = get_non_empty_string_prop(&obj.properties, "id", context)? {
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
    let mut visible_objects = layer.objects.iter().filter(|obj| obj.visible);
    match role {
        "spawns" => {
            for obj in &mut visible_objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                register_unique_id(&mut out.seen_spawn_ids, &id, role, &layer.name)?;
                let (tx, ty, _, _) = object_tile_rect(obj, &layer.name, grid, false)?;
                let ctx = format!("spawn '{id}'");
                let facing = get_non_empty_string_prop(&obj.properties, "facing", &ctx)?
                    .unwrap_or_else(|| "down".to_string());
                let anchor = match get_non_empty_string_prop(&obj.properties, "anchor", &ctx)? {
                    Some(raw) => parse_spawn_anchor(&raw, &ctx)?,
                    None => SpawnAnchor::Center,
                };
                let spawn = MapSpawn {
                    id,
                    tile_x: tx,
                    tile_y: ty,
                    facing,
                    anchor,
                };
                if !spawn.fits(grid.map_w, grid.map_h) {
                    return Err(TiledError::InvalidProperty {
                        context: ctx,
                        property: "anchor".to_owned(),
                        reason: "spawn extends outside map bounds".to_owned(),
                    });
                }
                out.spawns.push(spawn);
            }
        }
        "exits" => {
            for obj in &mut visible_objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                register_unique_id(&mut out.seen_exit_ids, &id, role, &layer.name)?;
                let (tx, ty, tw, th) = object_tile_rect(obj, &layer.name, grid, true)?;
                let ctx = format!("exit '{id}'");
                let target_map = get_non_empty_string_prop(&obj.properties, "target_map", &ctx)?
                    .ok_or_else(|| TiledError::MissingProperty {
                        context: ctx.clone(),
                        property: "target_map".to_string(),
                    })?;
                let target_spawn =
                    get_non_empty_string_prop(&obj.properties, "target_spawn", &ctx)?.ok_or_else(
                        || TiledError::MissingProperty {
                            context: ctx,
                            property: "target_spawn".to_string(),
                        },
                    )?;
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
            for obj in &mut visible_objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                register_unique_id(&mut out.seen_actor_ids, &id, role, &layer.name)?;
                let (tx, ty, _, _) = object_tile_rect(obj, &layer.name, grid, false)?;
                let ctx = format!("actor '{id}'");
                let name = get_non_empty_string_prop(&obj.properties, "display_name", &ctx)?
                    .or_else(|| (!obj.name.trim().is_empty()).then(|| obj.name.clone()))
                    .unwrap_or_else(|| id.clone());
                let sprite = get_non_empty_string_prop(&obj.properties, "sprite", &ctx)?
                    .ok_or_else(|| TiledError::MissingProperty {
                        context: ctx.clone(),
                        property: "sprite".to_string(),
                    })?;
                let solid = get_bool_prop(&obj.properties, "solid", &ctx)?.unwrap_or(true);
                let tint = match get_non_empty_string_prop(&obj.properties, "tint", &ctx)? {
                    Some(raw) => parse_tiled_color(&raw, &ctx, "tint")?,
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
            for obj in &mut visible_objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                register_unique_id(&mut out.seen_landing_zone_ids, &id, role, &layer.name)?;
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
            let (target, seen) = if role == "wind_shelters" {
                (
                    out.wind_shelters.get_or_insert_with(Vec::new),
                    &mut out.seen_wind_shelter_ids,
                )
            } else {
                (
                    out.wind_slips.get_or_insert_with(Vec::new),
                    &mut out.seen_wind_slip_ids,
                )
            };
            for obj in &mut visible_objects {
                let id = object_id(obj, &format!("objectgroup '{}'", layer.name))?;
                register_unique_id(seen, &id, role, &layer.name)?;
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
        _ => {
            return Err(TiledError::UnsupportedObjectGroupRole {
                layer: layer.name.clone(),
                role: role.to_string(),
            });
        }
    }
    Ok(())
}
