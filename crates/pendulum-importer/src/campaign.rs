use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    BlendMode, EndingDef, EraDef, FlagDef, LandingZone, MapDef, MapExit, MapKind, MapLayer,
    MapSpawn, MinigameDef, MinigameKind, Mode7Config, Mode7RaceConfig, PaletteDef, SpawnAnchor,
    TimedReflexConfig,
};

use crate::audio::SONG_COUNT;
use crate::campaign_retail::{build_retail_endings, build_retail_minigames};
use crate::export::ImportError;
use crate::maps::{
    EXITS_TABLE_END_SENTINEL, INDOOR_LOCATION_COUNT, LOCATION_EXITS_OFFSET, LOCATION_STRIDE,
    LOCATION_TABLE_OFFSET, OVERWORLD_LOC_BASE, clamped_indoor_exit_rect, decode_exit_facing,
    indoor_metatile_bounds_for_map, location_metatile_origin, read_location_exit_records,
};
pub use crate::overworld_bank06::{
    OVERWORLD_BG3_MAPS_OFFSET, OVERWORLD_COLLISION_OFFSET, OVERWORLD_ERA_HDRS_OFFSET,
    OVERWORLD_EXITS_OFFSET, OVERWORLD_GFX_PTRS_OFFSET, OVERWORLD_LOCATION_NAMES_OFFSET,
    OVERWORLD_METATILES_OFFSET, OVERWORLD_PALETTES_OFFSET, OVERWORLD_PTRS_OFFSET,
    OVERWORLD_SCRIPTS_OFFSET, decode_snes_64x32_screenblocks,
};
use crate::overworld_bank06::{
    OVERWORLD_GRID_BYTES, OVERWORLD_LAYER_BYTES, OVERWORLD_TILE_H, OVERWORLD_TILE_W,
    expand_overworld_fallback_layer, expand_overworld_metatile_layer, extract_overworld_bg3,
    extract_overworld_collision, extract_overworld_location_names, extract_overworld_metatiles,
    extract_overworld_palette, extract_overworld_palette_keyframes_with_script,
    extract_overworld_tileset, load_overworld_script, read_overworld_era_header,
};
use crate::rom::RomImage;
use crate::text::SubstringDictionary;
use crate::tilesets::{IndexedImage, decompress_snes_ptr};

/// Number of retail playable time eras in Bank `$06` (`ow_00`..`ow_06`).
pub const OVERWORLD_MAP_COUNT: usize = 7;
/// Bank `$3F` minigame definition table (`b"PMNG"` + `count` + 16-byte records).
pub const MINIGAME_TABLE_OFFSET: usize = 0x3F_0800;
/// Bank `$3F` branching ending definition table (`b"PEND"` + `count` + 16-byte records).
pub const ENDINGS_TABLE_OFFSET: usize = 0x3F_0A00;

const MAX_CAMPAIGN_RECORDS: usize = 16;

/// Extracted Mode 7 overworld maps paired with `data/eras.json`, palettes, and 4bpp tilesets.
#[derive(Debug, Clone, Default)]
pub struct ExtractedOverworld {
    pub maps: Vec<MapDef>,
    pub eras: BTreeMap<String, EraDef>,
    pub palettes: Vec<PaletteDef>,
    pub tilesets: Vec<IndexedImage>,
}

/// Extracted `data/minigames.json`, `data/endings.json`, and `data/flags.json` tables.
#[derive(Debug, Clone, Default)]
pub struct ExtractedCampaignTables {
    pub minigames: BTreeMap<String, MinigameDef>,
    pub endings: BTreeMap<String, EndingDef>,
    pub flags: BTreeMap<String, FlagDef>,
}

/// Extracts retail Bank `$06` Mode 7 overworld maps (`ow_00`..`ow_06`), matching time-era
/// records (`era_00`..`era_06`), 256-color overworld palettes, and bidirectional overworld/indoor exits.
pub fn extract_overworld_and_eras(
    rom: &RomImage,
    indoor_maps: &mut [MapDef],
) -> Result<ExtractedOverworld, ImportError> {
    extract_overworld_and_eras_with_dict(rom, indoor_maps, &SubstringDictionary::default())
}

/// Extracts Bank `$06` Mode 7 overworld maps, music, full landing masks, and ROM-decoded
/// location labels using `dict`.
pub fn extract_overworld_and_eras_with_dict(
    rom: &RomImage,
    indoor_maps: &mut [MapDef],
    dict: &SubstringDictionary,
) -> Result<ExtractedOverworld, ImportError> {
    let ow_location_names = extract_overworld_location_names(rom, dict)?;
    let vehicle_name =
        crate::tables::extract_vehicle_name(rom).unwrap_or_else(|| "Skycraft".to_string());
    let loc_index: BTreeMap<usize, usize> = indoor_maps
        .iter()
        .enumerate()
        .filter_map(|(idx, map)| {
            let loc_id = map
                .id
                .strip_prefix("loc_")
                .and_then(|s| s.parse::<usize>().ok())?;
            (loc_id < INDOOR_LOCATION_COUNT).then_some((loc_id, idx))
        })
        .collect();

    let mut maps = Vec::new();
    let mut eras = BTreeMap::new();
    let mut palettes = Vec::new();
    let mut tilesets = Vec::new();
    let mut landable_masks: Vec<Vec<bool>> = Vec::new();
    let mut ow_index = BTreeMap::new();

    for idx in 0..OVERWORLD_MAP_COUNT {
        let hdr = read_overworld_era_header(rom, idx)?;
        let ptr = rom.read_u24(OVERWORLD_PTRS_OFFSET + hdr.map_idx * 3)?;
        let Some(raw) = decompress_snes_ptr(rom, ptr)? else {
            continue;
        };
        if raw.len() != OVERWORLD_GRID_BYTES {
            continue;
        }

        let map_id = format!("ow_{idx:02}");
        let era_id = format!("era_{idx:02}");
        let colors = extract_overworld_palette(rom, hdr.palette_idx)?;
        let tileset_img = extract_overworld_tileset(rom, idx, &hdr, &colors)?;
        let tileset_id = tileset_img.as_ref().map(|img| img.id.clone());
        if let Some(img) = tileset_img {
            tilesets.push(img);
        }
        let script = load_overworld_script(rom, &hdr)?;
        let bg3 = extract_overworld_bg3(rom, idx, &hdr, script.as_ref(), &colors)?;
        let keyframes =
            extract_overworld_palette_keyframes_with_script(rom, &hdr, script.as_ref())?;
        let reset_on_map_enter = !keyframes.is_empty();
        palettes.push(PaletteDef {
            id: map_id.clone(),
            colors,
            cycles: Vec::new(),
            keyframes,
            reset_on_map_enter,
        });

        let raw_l2 = &raw[..OVERWORLD_LAYER_BYTES];
        let raw_l1 = &raw[OVERWORLD_LAYER_BYTES..OVERWORLD_GRID_BYTES];
        let metatiles = extract_overworld_metatiles(rom, hdr.metatile_idx)?;
        let (bg1_tiles, bg2_tiles) = if let Some(asm) = &metatiles {
            (
                expand_overworld_metatile_layer(raw_l1, &asm.l1),
                expand_overworld_metatile_layer(raw_l2, &asm.l2),
            )
        } else {
            (
                expand_overworld_fallback_layer(raw_l1, true),
                expand_overworld_fallback_layer(raw_l2, false),
            )
        };
        let ow_col = extract_overworld_collision(rom, hdr.collision_idx, raw_l1)?;

        let exits = extract_overworld_exits_for_era(
            rom,
            idx,
            hdr.exit_idx,
            indoor_maps,
            &loc_index,
            &ow_location_names,
        )?;
        let ow_loc_off = LOCATION_TABLE_OFFSET + (OVERWORLD_LOC_BASE + idx) * LOCATION_STRIDE;
        let ow_music = if ow_loc_off < rom.bytes().len() {
            let track = rom.read_u8(ow_loc_off)?;
            (track != 0x00 && track != 0xFF && usize::from(track) < SONG_COUNT)
                .then(|| format!("track_{track:02x}"))
        } else {
            None
        };
        let mut layers = vec![
            MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg1_tiles,
            },
            MapLayer {
                name: "bg2".to_string(),
                z_order: 5,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg2_tiles,
            },
        ];
        if let Some(bg3) = bg3 {
            tilesets.push(bg3.tileset);
            layers.push(bg3.layer);
        }

        let era_year_label = ow_location_names
            .get(106 + idx.min(4))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let ow_name = era_year_label.as_deref().map_or_else(
            || format!("Overworld {idx:02}"),
            |y| format!("Overworld ({y})"),
        );
        let year_label = era_year_label.unwrap_or_else(|| format!("Epoch {idx:02}"));

        ow_index.insert(idx, maps.len());
        landable_masks.push(ow_col.landable);
        maps.push(MapDef {
            id: map_id.clone(),
            name: ow_name,
            width: OVERWORLD_TILE_W,
            height: OVERWORLD_TILE_H,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: Some(era_id.clone()),
            mode7: Some(Mode7Config {
                wrap_edges: true,
                vehicle_spawn: Some([OVERWORLD_TILE_W / 2, OVERWORLD_TILE_H / 2]),
                vehicle_name: Some(vehicle_name.clone()),
                landing_zones: Vec::new(),
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: tileset_id,
            palette: Some(map_id.clone()),
            music: ow_music,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers,
            collision: ow_col.solid,
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: OVERWORLD_TILE_W / 2,
                tile_y: OVERWORLD_TILE_H / 2,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits,
            actors: Vec::new(),
        });

        eras.insert(
            era_id,
            EraDef {
                name: format!("Era {idx:02}"),
                year_label,
                overworld_map: map_id,
                default_spawn: Some("default".to_string()),
                unlock_flag: None,
                sort_order: idx as i32,
            },
        );
    }

    attach_indoor_to_overworld_exits(rom, indoor_maps, &loc_index, &mut maps, &ow_index)?;
    for (map_pos, map) in maps.iter_mut().enumerate() {
        let landable = landable_masks
            .get_mut(map_pos)
            .map(Vec::as_mut_slice)
            .unwrap_or(&mut []);
        finalize_overworld_spawns_and_zones(map_pos, map, landable);
    }

    Ok(ExtractedOverworld {
        maps,
        eras,
        palettes,
        tilesets,
    })
}

fn extract_overworld_exits_for_era(
    rom: &RomImage,
    idx: usize,
    exit_idx: usize,
    indoor_maps: &mut [MapDef],
    loc_index: &BTreeMap<usize, usize>,
    ow_location_names: &[String],
) -> Result<Vec<MapExit>, ImportError> {
    let ptr = rom.read_u24(OVERWORLD_EXITS_OFFSET + exit_idx * 3)?;
    let Some(raw_exits) = decompress_snes_ptr(rom, ptr)? else {
        return Ok(Vec::new());
    };
    let Some(&cnt_byte) = raw_exits.first() else {
        return Ok(Vec::new());
    };

    let cnt = usize::from(cnt_byte);
    let mut exits = Vec::new();
    for r in 0..cnt {
        let start = 1 + r * 7;
        let Some(rec) = raw_exits.get(start..start + 7) else {
            break;
        };
        let coord_word = u16::from_le_bytes([rec[0], rec[1]]);
        let tile_x = ((coord_word & 0x007F) * 2).min(OVERWORLD_TILE_W - 1);
        let tile_y = ((coord_word >> 7) & 0x007F).min(OVERWORLD_TILE_H - 1);
        let width = 2u16.min(OVERWORLD_TILE_W - tile_x);
        let height = 2u16.min(OVERWORLD_TILE_H - tile_y);

        let dst_word = u16::from_le_bytes([rec[3], rec[4]]);
        let target_loc = usize::from(dst_word & 0x01FF);
        let Some(&target_idx) = loc_index.get(&target_loc) else {
            continue;
        };
        let target_w = indoor_maps[target_idx].width;
        let target_h = indoor_maps[target_idx].height;
        if target_w == 0 || target_h == 0 {
            continue;
        }

        let lrec = rom.slice(
            LOCATION_TABLE_OFFSET + target_loc * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let (tx0, ty0) = location_metatile_origin(lrec);
        let spawn_x =
            (usize::from(rec[5]).saturating_sub(tx0) * 2).min(usize::from(target_w - 1)) as u16;
        let spawn_y =
            (usize::from(rec[6]).saturating_sub(ty0) * 2).min(usize::from(target_h - 1)) as u16;
        let facing = decode_exit_facing(dst_word);
        let spawn_id = format!("from_ow_{idx:02}_{r:02}");

        let name_idx = usize::from(rec[2]);
        if let Some(label) = ow_location_names.get(name_idx).filter(|s| !s.is_empty())
            && indoor_maps[target_idx].name.starts_with("Location ")
        {
            indoor_maps[target_idx].name = label.clone();
        }

        indoor_maps[target_idx].spawns.push(MapSpawn {
            id: spawn_id.clone(),
            tile_x: spawn_x,
            tile_y: spawn_y,
            facing: facing.to_string(),
            anchor: SpawnAnchor::Center,
        });
        exits.push(MapExit {
            id: format!("ow_{idx:02}_exit_{r:02}"),
            tile_x,
            tile_y,
            width,
            height,
            target_map: format!("loc_{target_loc:03}"),
            target_spawn: spawn_id,
        });
    }
    Ok(exits)
}

fn attach_indoor_to_overworld_exits(
    rom: &RomImage,
    indoor_maps: &mut [MapDef],
    loc_index: &BTreeMap<usize, usize>,
    overworld_maps: &mut [MapDef],
    ow_index: &BTreeMap<usize, usize>,
) -> Result<(), ImportError> {
    if rom.read_u16(LOCATION_EXITS_OFFSET)? != EXITS_TABLE_END_SENTINEL {
        return Ok(());
    }

    for (&loc_id, &src_idx) in loc_index {
        let src_rec = rom.slice(
            LOCATION_TABLE_OFFSET + loc_id * LOCATION_STRIDE,
            LOCATION_STRIDE,
        )?;
        let Some((x0, y0, x1, y1)) = indoor_metatile_bounds_for_map(src_rec, &indoor_maps[src_idx])
        else {
            continue;
        };
        let Some(records) = read_location_exit_records(rom, loc_id)? else {
            continue;
        };

        for (e_idx, rec) in records.iter().enumerate() {
            let dst_word = u16::from_le_bytes([rec[3], rec[4]]);
            let target_loc = usize::from(dst_word & 0x01FF);
            if !(OVERWORLD_LOC_BASE..OVERWORLD_LOC_BASE + OVERWORLD_MAP_COUNT).contains(&target_loc)
            {
                continue;
            }
            let ow_idx = target_loc - OVERWORLD_LOC_BASE;
            let Some(&ow_map_pos) = ow_index.get(&ow_idx) else {
                continue;
            };
            let Some((tx, ty, width, height)) = clamped_indoor_exit_rect(
                usize::from(rec[0]),
                usize::from(rec[1]),
                rec[2],
                x0,
                y0,
                x1,
                y1,
                indoor_maps[src_idx].width,
                indoor_maps[src_idx].height,
            ) else {
                continue;
            };

            let ow_map = &mut overworld_maps[ow_map_pos];
            if ow_map.width == 0 || ow_map.height == 0 {
                continue;
            }
            let spawn_x = u16::from(rec[5]).min(ow_map.width - 1);
            let spawn_y = u16::from(rec[6]).min(ow_map.height - 1);
            let facing = decode_exit_facing(dst_word);
            let spawn_id = format!("from_loc_{loc_id:03}_{e_idx:02}");

            ow_map.spawns.push(MapSpawn {
                id: spawn_id.clone(),
                tile_x: spawn_x,
                tile_y: spawn_y,
                facing: facing.to_string(),
                anchor: SpawnAnchor::Origin,
            });
            indoor_maps[src_idx].exits.push(MapExit {
                id: format!("exit_{e_idx:02}"),
                tile_x: tx,
                tile_y: ty,
                width,
                height,
                target_map: ow_map.id.clone(),
                target_spawn: spawn_id,
            });
        }
    }

    Ok(())
}

fn finalize_overworld_spawns_and_zones(idx: usize, map: &mut MapDef, landable: &mut [bool]) {
    let w = usize::from(map.width);
    let h = usize::from(map.height);

    // Ensure every exit trigger rectangle stays enterable on foot.
    for exit in &map.exits {
        for dy in 0..usize::from(exit.height) {
            for dx in 0..usize::from(exit.width) {
                let x = usize::from(exit.tile_x) + dx;
                let y = usize::from(exit.tile_y) + dy;
                if x < w && y < h {
                    map.collision[y * w + x] = false;
                }
            }
        }
    }
    let (def_x, def_y, def_anchor) = map
        .spawns
        .get(1)
        .map(|s| (s.tile_x, s.tile_y, s.anchor))
        .or_else(|| {
            map.exits
                .first()
                .map(|e| (e.tile_x, e.tile_y, SpawnAnchor::Center))
        })
        .unwrap_or((
            OVERWORLD_TILE_W / 2,
            OVERWORLD_TILE_H / 2,
            SpawnAnchor::Center,
        ));

    if let Some(default_spawn) = map.spawns.first_mut() {
        default_spawn.tile_x = def_x;
        default_spawn.tile_y = def_y;
        default_spawn.anchor = def_anchor;
    }
    // A vertex spawn overlaps the four cells touching its upper-left corner.
    for spawn in &map.spawns {
        if !spawn.fits(map.width, map.height) {
            continue;
        }
        let x = usize::from(spawn.tile_x);
        let y = usize::from(spawn.tile_y);
        let inset = usize::from(spawn.anchor == SpawnAnchor::Origin);
        for cy in y - inset..=y {
            for cx in x - inset..=x {
                let cell = cy * w + cx;
                map.collision[cell] = false;
                if let Some(slot) = landable.get_mut(cell) {
                    *slot = true;
                }
            }
        }
    }

    let is_landable = |x: u16, y: u16| -> bool {
        let xi = usize::from(x);
        let yi = usize::from(y);
        xi < w
            && yi < h
            && !map.collision[yi * w + xi]
            && landable.get(yi * w + xi).copied().unwrap_or(true)
    };

    let mut zone_coords = BTreeSet::new();
    let mut zones = Vec::new();
    for (zx, zy) in
        std::iter::once((def_x, def_y)).chain(map.exits.iter().map(|e| (e.tile_x, e.tile_y)))
    {
        let target =
            find_nearby_landable(zx, zy, map.width, map.height, is_landable).unwrap_or((zx, zy));
        if !zone_coords.insert(target) {
            continue;
        }
        let width = 2u16.min(map.width.saturating_sub(target.0));
        let height = 2u16.min(map.height.saturating_sub(target.1));
        if width > 0 && height > 0 {
            zones.push(LandingZone {
                id: format!("lz_{idx:02}_{}", zones.len()),
                tile_x: target.0,
                tile_y: target.1,
                width,
                height,
            });
        }
    }

    if let Some(m7) = map.mode7.as_mut() {
        m7.vehicle_spawn = Some([def_x, def_y]);
        m7.landing_zones = zones;
        if landable.len() == map.collision.len() {
            m7.landable = landable.to_vec();
        }
    }
}

fn find_nearby_landable(
    x: u16,
    y: u16,
    map_w: u16,
    map_h: u16,
    is_landable: impl Fn(u16, u16) -> bool,
) -> Option<(u16, u16)> {
    if is_landable(x, y) {
        return Some((x, y));
    }
    for radius in 1..=3i32 {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx.abs().max(dy.abs()) != radius {
                    continue;
                }
                let nx = i32::from(x) + dx;
                let ny = i32::from(y) + dy;
                if nx >= 0
                    && ny >= 0
                    && nx < i32::from(map_w)
                    && ny < i32::from(map_h)
                    && is_landable(nx as u16, ny as u16)
                {
                    return Some((nx as u16, ny as u16));
                }
            }
        }
    }
    None
}

/// Extracts minigames, branching campaign endings, and declared story flags from Bank `$3F`
/// plus referenced script/campaign flags.
pub fn extract_campaign_tables(
    rom: &RomImage,
    maps: &[MapDef],
    valid_items: &BTreeSet<String>,
    valid_characters: &BTreeSet<String>,
    eras: &BTreeMap<String, EraDef>,
    event_flags: &BTreeSet<String>,
) -> Result<ExtractedCampaignTables, ImportError> {
    let mut all_flags: BTreeSet<String> = event_flags.iter().cloned().collect();
    for era in eras.values() {
        if let Some(flag) = &era.unlock_flag {
            all_flags.insert(flag.clone());
        }
    }

    let map_by_id: BTreeMap<&str, &MapDef> = maps.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut minigames = BTreeMap::new();
    let mng_hdr = rom.slice(MINIGAME_TABLE_OFFSET, 5)?;
    if &mng_hdr[..4] == b"PMNG" {
        let count = usize::from(mng_hdr[4]).min(MAX_CAMPAIGN_RECORDS);
        for idx in 0..count {
            let rec = rom.slice(MINIGAME_TABLE_OFFSET + 5 + idx * 16, 16)?;
            let kind_byte = rec[0];
            let reward_item = (rec[4] != 0)
                .then(|| format!("item_{:03}", rec[4]))
                .filter(|id| valid_items.contains(id));
            let reward_gold = u32::from(u16::from_le_bytes([rec[5], rec[6]]));
            let win_flag_off = u16::from_le_bytes([rec[11], rec[12]]);
            let win_flag = (win_flag_off != 0).then(|| format!("rom_7f{win_flag_off:04x}_b0"));
            let result_flag = Some(format!("minigame_{idx:02}_result"));
            let first_win_only_item = (rec[13] & 1) != 0 && win_flag.is_some();

            let kind = match kind_byte {
                0 => {
                    let track_id = format!("ow_{:02}", rec[1]);
                    let Some(track) = map_by_id.get(track_id.as_str()).copied() else {
                        continue;
                    };
                    if track.mode7.is_none() || track.width == 0 || track.height == 0 {
                        continue;
                    }
                    let base_speed_subpx = u16::from(rec[9]).max(16);
                    let boost_speed_subpx = u16::from(rec[10]).max(base_speed_subpx);
                    let boost_charges = rec[15].clamp(1, 5);
                    MinigameKind::Mode7Race(Mode7RaceConfig {
                        track_map: track_id,
                        racer_name: "Brass Skimmer".to_string(),
                        rival_name: "Rival".to_string(),
                        start_tile_x: u16::from(rec[2]).min(track.width - 1),
                        start_tile_y: u16::from(rec[3]).min(track.height - 1),
                        road_half_width_px: u16::from(rec[7]).max(16),
                        course_length_px: (u32::from(rec[8].max(1)) * 64).max(64),
                        base_speed_subpx,
                        boost_speed_subpx,
                        steer_speed_subpx: 32,
                        boost_charges,
                        boost_duration_ticks: 45,
                        rival_speed_subpx: base_speed_subpx.max(16),
                        rival_surge_subpx: 4,
                        countdown_ticks: 60,
                        time_limit_ticks: (u16::from(rec[14].max(4)) * 120).max(60),
                    })
                }
                1 => {
                    let rounds = rec[7].clamp(1, 8);
                    let cursor_speed = u16::from(rec[8]).clamp(10, 500);
                    let good_half_width = u16::from(rec[9]).clamp(20, 500);
                    let perfect_half_width = u16::from(rec[10]).clamp(8, good_half_width);
                    let good_points = 60u32;
                    let perfect_points = 100u32;
                    let max_score = u32::from(rounds) * perfect_points;
                    MinigameKind::TimedReflex(TimedReflexConfig {
                        rounds,
                        target_score: (max_score / 2).clamp(1, max_score),
                        cursor_speed,
                        good_half_width,
                        perfect_half_width,
                        good_points,
                        perfect_points,
                        round_time_ticks: 240,
                    })
                }
                _ => continue,
            };

            if let Some(flag) = &win_flag {
                all_flags.insert(flag.clone());
            }
            if let Some(flag) = &result_flag {
                all_flags.insert(flag.clone());
            }

            minigames.insert(
                format!("minigame_{idx:02}"),
                MinigameDef {
                    name: format!("Challenge {idx:02}"),
                    description: format!("Campaign minigame challenge {idx:02}."),
                    music: None,
                    win_flag,
                    result_flag,
                    reward_gold,
                    reward_item,
                    reward_item_count: 1,
                    first_win_only_item,
                    kind,
                },
            );
        }
    } else if rom.info().is_known_us_v1 {
        minigames = build_retail_minigames(&map_by_id, valid_items, &mut all_flags);
    }

    let mut endings = BTreeMap::new();
    let end_hdr = rom.slice(ENDINGS_TABLE_OFFSET, 5)?;
    if &end_hdr[..4] == b"PEND" {
        let count = usize::from(end_hdr[4]).min(MAX_CAMPAIGN_RECORDS);
        for idx in 0..count {
            let rec = rom.slice(ENDINGS_TABLE_OFFSET + 5 + idx * 16, 16)?;
            let code = rec[0];
            let priority = i32::from(rec[1] as i8);
            let min_clear_count = rec[2];
            let party_mask = rec[3];
            let required_party: Vec<String> = (0..7u8)
                .filter(|bit| (party_mask & (1 << bit)) != 0)
                .map(|bit| format!("pc_{bit}"))
                .filter(|id| valid_characters.contains(id))
                .collect();

            let mut required_flags = Vec::new();
            for off in [
                u16::from_le_bytes([rec[4], rec[5]]),
                u16::from_le_bytes([rec[6], rec[7]]),
            ] {
                if off != 0 {
                    let flag = format!("rom_7f{off:04x}_b0");
                    if !required_flags.contains(&flag) {
                        required_flags.push(flag);
                    }
                }
            }

            let mut forbidden_flags = Vec::new();
            let forbid_off = u16::from_le_bytes([rec[8], rec[9]]);
            if forbid_off != 0 {
                let flag = format!("rom_7f{forbid_off:04x}_b0");
                if required_flags.contains(&flag) {
                    continue;
                }
                forbidden_flags.push(flag);
            }

            for flag in required_flags.iter().chain(forbidden_flags.iter()) {
                all_flags.insert(flag.clone());
            }

            endings.insert(
                format!("ending_{idx:02}"),
                EndingDef {
                    title: format!("Ending {code:02}"),
                    subtitle: format!("Timeline Branch {idx:02}"),
                    priority,
                    required_flags,
                    forbidden_flags,
                    required_party,
                    min_clear_count,
                    epilogue_lines: vec![format!("Campaign conclusion branch {code:02}.")],
                    credits: vec!["Pendulum Clean-Room Engine".to_string()],
                    music: None,
                    unlocks_new_game_plus: rec[10] != 0,
                },
            );
        }
    } else if rom.info().is_known_us_v1 {
        endings = build_retail_endings(valid_characters, &mut all_flags);
    }

    let mut flags = BTreeMap::new();
    for flag_id in all_flags {
        let legacy_address = parse_rom_flag_legacy_address(&flag_id);
        let description = if legacy_address.is_some() {
            "Imported ROM story flag".to_string()
        } else {
            "Imported campaign flag".to_string()
        };
        flags.insert(
            flag_id,
            FlagDef {
                description,
                default_value: false,
                legacy_address,
            },
        );
    }

    Ok(ExtractedCampaignTables {
        minigames,
        endings,
        flags,
    })
}

fn parse_rom_flag_legacy_address(flag_id: &str) -> Option<String> {
    let rest = flag_id.strip_prefix("rom_7f")?;
    let (hex, bit) = rest.split_once("_b")?;
    if hex.len() == 4
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && bit.len() == 1
        && (b'0'..=b'7').contains(&bit.as_bytes()[0])
    {
        Some(format!("0x7F{}:{}", hex.to_ascii_uppercase(), bit))
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::overworld_bank06::{
        OVERWORLD_COLLISION_BYTES, OVERWORLD_META_W, OVERWORLD_METATILES_BYTES,
        OVERWORLD_PALETTE_BYTES,
    };
    use crate::rom::HIROM_4MB_SIZE;
    use crate::test_lzss::wrap_lzss_literals;

    pub(crate) fn write_synthetic_bank06_overworld(bytes: &mut [u8]) {
        // Era 0 descriptor at 0x06_FD10 (pointer 0xFD10 stored at 0x06_FD00).
        bytes[OVERWORLD_ERA_HDRS_OFFSET..OVERWORLD_ERA_HDRS_OFFSET + 2]
            .copy_from_slice(&0xFD10u16.to_le_bytes());
        let mut hdr = [0x80u8; 23];
        hdr[0] = 0; // 4bpp terrain chunk 0
        hdr[10] = 4; // 256-color palette slot 4 in 0x06_FEA0
        hdr[16] = 0; // L2+L1 metatile assembly 0 in 0x06_FF00
        hdr[17] = 0; // 96x64 map grid 0 in 0x06_FF20
        hdr[18] = 0; // 8x8 collision table 0 in 0x06_FF80
        hdr[21] = 0; // exits table 0 in 0x06_FFC0
        bytes[0x06_FD10..0x06_FD10 + 23].copy_from_slice(&hdr);

        // 4bpp graphics chunk 0 (4 tiles = 128 bytes) -> 0x3E_7000 (SNES 0xFE_7000).
        // Tile 1 = color 1 solid, Tile 2 = color 2 solid, Tile 3 = color 3 solid.
        let mut ow_gfx = vec![0u8; 4 * 32];
        for row in 0..8 {
            ow_gfx[32 + row * 2] = 0xFF; // tile 1 -> index 1
            ow_gfx[64 + row * 2 + 1] = 0xFF; // tile 2 -> index 2
            ow_gfx[96 + row * 2] = 0xFF;
            ow_gfx[96 + row * 2 + 1] = 0xFF; // tile 3 -> index 3
        }
        let gfx_lz = wrap_lzss_literals(&ow_gfx);
        bytes[0x3E_7000..0x3E_7000 + gfx_lz.len()].copy_from_slice(&gfx_lz);
        bytes[OVERWORLD_GFX_PTRS_OFFSET..OVERWORLD_GFX_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x70, 0xFE]);

        // 4096-byte L2+L1 metatile assembly 0 -> 0x3E_8000 (SNES 0xFE_8000).
        // L2[2] = tile 2 (pal 2, flip_x), L1[0] = tile 1 (pal 2), L1[3] = tile 3 (pal 2).
        let mut ow_meta = vec![0u8; OVERWORLD_METATILES_BYTES];
        for q in 0..4 {
            let l2_word = 0x4802u16; // tile 2, subpal 2, flip_x
            ow_meta[2 * 8 + q * 2..2 * 8 + q * 2 + 2].copy_from_slice(&l2_word.to_le_bytes());
            let grass_word = 0x0801u16; // tile 1, subpal 2
            ow_meta[2048 + q * 2..2048 + q * 2 + 2].copy_from_slice(&grass_word.to_le_bytes());
            let ocean_word = 0x0803u16; // tile 3, subpal 2
            ow_meta[2048 + 3 * 8 + q * 2..2048 + 3 * 8 + q * 2 + 2]
                .copy_from_slice(&ocean_word.to_le_bytes());
        }
        let meta_lz = wrap_lzss_literals(&ow_meta);
        bytes[0x3E_8000..0x3E_8000 + meta_lz.len()].copy_from_slice(&meta_lz);
        bytes[OVERWORLD_METATILES_OFFSET..OVERWORLD_METATILES_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x80, 0xFE]);

        // 12288-byte grid (bg2 foreground 0..6144 + bg1 terrain 6144..12288) -> 0x3E_0000 (SNES 0xFE_0000).
        let mut ow_grid = vec![0u8; OVERWORLD_GRID_BYTES];
        ow_grid[OVERWORLD_LAYER_BYTES..].fill(3); // ocean everywhere
        ow_grid[OVERWORLD_LAYER_BYTES] = 0; // grass at (0,0)
        ow_grid[OVERWORLD_LAYER_BYTES + 4 * OVERWORLD_META_W + 7] = 0; // grass at spawn (14,8)
        ow_grid[6 * OVERWORLD_META_W + 5] = 2; // L2 town landmark at (5,6)
        let grid_lz = wrap_lzss_literals(&ow_grid);
        bytes[0x3E_0000..0x3E_0000 + grid_lz.len()].copy_from_slice(&grid_lz);
        bytes[OVERWORLD_PTRS_OFFSET..OVERWORLD_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xFE]);

        // 512-byte 256-color BGR555 palette at 0x06_FEA0[4] -> 0x3E_5000 (SNES 0xFE_5000).
        let mut ow_pal = vec![0u8; OVERWORLD_PALETTE_BYTES];
        // Sub-palette 2 (colors 32..48): index 1=green, 2=red, 3=blue, 4=amber.
        ow_pal[66..68].copy_from_slice(&0x03E0u16.to_le_bytes());
        ow_pal[68..70].copy_from_slice(&0x001Fu16.to_le_bytes());
        ow_pal[70..72].copy_from_slice(&0x7C00u16.to_le_bytes());
        ow_pal[72..74].copy_from_slice(&0x02FFu16.to_le_bytes());
        let pal_lz = wrap_lzss_literals(&ow_pal);
        bytes[0x3E_5000..0x3E_5000 + pal_lz.len()].copy_from_slice(&pal_lz);
        bytes[OVERWORLD_PALETTES_OFFSET + 4 * 3..OVERWORLD_PALETTES_OFFSET + 4 * 3 + 3]
            .copy_from_slice(&[0x00, 0x50, 0xFE]);

        // 512-byte 8x8-tile collision table at 0x06_FF80[0] -> 0x3E_9800 (SNES 0xFE_9800).
        // L1 metatile 0 = walkable & landable (0x00); L1 metatile 3 = impassable ocean (0x22).
        let mut ow_col = vec![0u8; OVERWORLD_COLLISION_BYTES];
        ow_col[3 * 2] = 0x22;
        ow_col[3 * 2 + 1] = 0x22;
        let col_lz = wrap_lzss_literals(&ow_col);
        bytes[0x3E_9800..0x3E_9800 + col_lz.len()].copy_from_slice(&col_lz);
        bytes[OVERWORLD_COLLISION_OFFSET..OVERWORLD_COLLISION_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x98, 0xFE]);

        // Overworld exit record -> (ox=5, oy=6) => tile (10, 6), targets loc_000 facing down at (1, 1).
        let coord_word: u16 = (6 << 7) | 5;
        let dst_word: u16 = 1u16 << 9;
        let mut ow_exits = Vec::with_capacity(8);
        ow_exits.push(1);
        ow_exits.extend_from_slice(&coord_word.to_le_bytes());
        ow_exits.push(0);
        ow_exits.extend_from_slice(&dst_word.to_le_bytes());
        ow_exits.extend_from_slice(&[1, 1]);
        let exits_lz = wrap_lzss_literals(&ow_exits);
        bytes[0x3E_6000..0x3E_6000 + exits_lz.len()].copy_from_slice(&exits_lz);
        bytes[OVERWORLD_EXITS_OFFSET..OVERWORLD_EXITS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x60, 0xFE]);
    }

    #[test]
    fn extracts_overworld_eras_minigames_endings_and_flags() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        write_synthetic_bank06_overworld(&mut bytes);

        // loc_000 location metadata (bounds 0..3 x 0..3) and indoor -> ow_00 exit.
        bytes[LOCATION_TABLE_OFFSET + 10..LOCATION_TABLE_OFFSET + 14]
            .copy_from_slice(&[0, 0, 3, 3]);
        bytes[LOCATION_EXITS_OFFSET..LOCATION_EXITS_OFFSET + 2]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        for loc in 1..=crate::maps::LOCATION_COUNT {
            bytes[LOCATION_EXITS_OFFSET + loc * 2..LOCATION_EXITS_OFFSET + loc * 2 + 2]
                .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        }
        let rec_off = LOCATION_EXITS_OFFSET + usize::from(EXITS_TABLE_END_SENTINEL);
        bytes[rec_off] = 2;
        bytes[rec_off + 1] = 1;
        bytes[rec_off + 2] = 0x00;
        bytes[rec_off + 3..rec_off + 5].copy_from_slice(&(OVERWORLD_LOC_BASE as u16).to_le_bytes());
        bytes[rec_off + 5] = 14;
        bytes[rec_off + 6] = 8;

        // Two minigames: Mode 7 race on ow_00 + timed reflex.
        bytes[MINIGAME_TABLE_OFFSET..MINIGAME_TABLE_OFFSET + 5].copy_from_slice(b"PMNG\x02");
        let rec0 = [0, 0, 2, 2, 1, 100, 0, 40, 10, 48, 84, 0x20, 0x01, 1, 8, 3];
        let rec1 = [1, 0, 0, 0, 0, 50, 0, 3, 24, 140, 50, 0x22, 0x01, 0, 0, 0];
        bytes[MINIGAME_TABLE_OFFSET + 5..MINIGAME_TABLE_OFFSET + 21].copy_from_slice(&rec0);
        bytes[MINIGAME_TABLE_OFFSET + 21..MINIGAME_TABLE_OFFSET + 37].copy_from_slice(&rec1);

        // Three endings: fallback (priority 0), gated ending (req 0x0130, forbid 0x0132), and contradictory record (rejected).
        bytes[ENDINGS_TABLE_OFFSET..ENDINGS_TABLE_OFFSET + 5].copy_from_slice(b"PEND\x03");
        let end0 = [1, 0, 0, 0b0000_0001, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0];
        let end1 = [
            2,
            20,
            1,
            0b0000_0011,
            0x30,
            0x01,
            0,
            0,
            0x32,
            0x01,
            1,
            0,
            0,
            0,
            0,
            0,
        ];
        let end2 = [
            3,
            30,
            0,
            0b0000_0001,
            0x34,
            0x01,
            0,
            0,
            0x34,
            0x01, // contradictory: required and forbidden on the same flag
            1,
            0,
            0,
            0,
            0,
            0,
        ];
        bytes[ENDINGS_TABLE_OFFSET + 5..ENDINGS_TABLE_OFFSET + 21].copy_from_slice(&end0);
        bytes[ENDINGS_TABLE_OFFSET + 21..ENDINGS_TABLE_OFFSET + 37].copy_from_slice(&end1);
        bytes[ENDINGS_TABLE_OFFSET + 37..ENDINGS_TABLE_OFFSET + 53].copy_from_slice(&end2);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut indoor_maps = vec![MapDef {
            id: "loc_000".to_string(),
            name: "loc_000".to_string(),
            width: 8,
            height: 8,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 64],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        }];
        let valid_items = BTreeSet::from(["item_001".to_string()]);
        let valid_chars = BTreeSet::from(["pc_0".to_string(), "pc_1".to_string()]);
        let event_flags = BTreeSet::from(["rom_7f0140_b2".to_string()]);

        let ow = extract_overworld_and_eras(&rom, &mut indoor_maps).expect("extract overworld");
        assert_eq!(ow.maps.len(), 1);
        assert_eq!(ow.maps[0].id, "ow_00");
        assert_eq!(
            (ow.maps[0].width, ow.maps[0].height, ow.maps[0].tile_size),
            (192, 128, 8)
        );
        assert_eq!(ow.maps[0].kind, MapKind::Overworld);
        assert_eq!(ow.maps[0].bottom_blank_rows, 0);
        assert_eq!(ow.maps[0].era.as_deref(), Some("era_00"));
        assert_eq!(ow.maps[0].exits.len(), 1);
        assert_eq!(
            (ow.maps[0].exits[0].tile_x, ow.maps[0].exits[0].tile_y),
            (10, 6)
        );
        assert_eq!(ow.maps[0].exits[0].target_map, "loc_000");
        assert!(indoor_maps[0].spawns.iter().any(|s| s.id == "from_ow_00_00"
            && s.tile_x == 2
            && s.tile_y == 2
            && s.facing == "down"
            && s.anchor == SpawnAnchor::Center));
        assert_eq!(indoor_maps[0].exits.len(), 1);
        assert_eq!(indoor_maps[0].exits[0].target_map, "ow_00");
        assert!(ow.maps[0].spawns.iter().any(|s| s.id == "from_loc_000_00"
            && s.tile_x == 14
            && s.tile_y == 8
            && s.facing == "up"
            && s.anchor == SpawnAnchor::Origin));
        assert_eq!(ow.maps[0].spawns[0].id, "default");
        assert_eq!(ow.maps[0].spawns[0].anchor, SpawnAnchor::Origin);
        let m7 = ow.maps[0].mode7.as_ref().expect("mode7");
        assert!(m7.wrap_edges);
        assert_eq!(m7.vehicle_spawn, Some([14, 8]));
        assert!(!m7.landing_zones.is_empty());
        assert_eq!(ow.maps[0].palette.as_deref(), Some("ow_00"));
        assert_eq!(ow.maps[0].tileset.as_deref(), Some("ts_ow_00"));
        assert_eq!(ow.palettes.len(), 1);
        assert_eq!(ow.palettes[0].colors.len(), 256);
        assert_eq!(ow.tilesets.len(), 1);
        assert_eq!(ow.tilesets[0].id, "ts_ow_00");
        assert_eq!((ow.tilesets[0].width, ow.tilesets[0].height), (128, 512));
        assert_eq!(ow.eras.len(), 1);

        // Verify metatile expansion on bg1 (grass at 0,0 -> tile 2, pal 2; ocean at 2,0 -> tile 4, pal 2)
        // and bg2 (landmark at 10,12 -> tile 3, pal 2, flip_x).
        let bg1 = &ow.maps[0].layers[0];
        let bg2 = &ow.maps[0].layers[1];
        assert_eq!((bg1.tiles[0].tile, bg1.tiles[0].palette), (2, 2));
        assert_eq!((bg1.tiles[2].tile, bg1.tiles[2].palette), (4, 2));
        let landmark = bg2.tiles[12 * usize::from(OVERWORLD_TILE_W) + 10];
        assert_eq!(
            (landmark.tile, landmark.palette, landmark.flip_x),
            (3, 2, true)
        );

        // Verify 8x8 terrain collision: grass (0,0) walkable, ocean (2,0) solid,
        // and Origin spawn (14,8) unblocks its 2x2 corner cells [13..=14] x [7..=8].
        let ow_w = usize::from(OVERWORLD_TILE_W);
        assert!(!ow.maps[0].collision[0]);
        assert!(ow.maps[0].collision[2]);
        for cy in 7..=8 {
            for cx in 13..=14 {
                assert!(
                    !ow.maps[0].collision[cy * ow_w + cx],
                    "Origin spawn corner cell ({cx}, {cy}) must be unblocked"
                );
            }
        }
        assert!(!ow.maps[0].collision[6 * ow_w + 10]);

        let ow_pal = ow.maps[0]
            .palette
            .as_deref()
            .and_then(|pid| ow.palettes.iter().find(|p| p.id == pid));
        let mut ow_sheets = BTreeMap::new();
        ow_sheets.insert(
            ow.tilesets[0].id.clone(),
            pendulum_core::TileSheet {
                width: ow.tilesets[0].width,
                height: ow.tilesets[0].height,
                data: pendulum_core::TileSheetData::Indexed {
                    indices: ow.tilesets[0].pixels.clone(),
                    bpp: 4,
                    fallback_palette: ow.tilesets[0].palette.clone(),
                },
            },
        );
        let (_, _, ground_rgba) =
            pendulum_core::composite_mode7_ground_rgba(&ow.maps[0], ow_pal, 0, &ow_sheets);
        let (chunks, _) = ground_rgba.as_chunks::<4>();
        let distinct_colors: BTreeSet<[u8; 4]> = chunks.iter().copied().collect();
        assert!(
            distinct_colors.len() >= 3,
            "expected distinct rendered terrain colors (grass/ocean/landmark), got {}",
            distinct_colors.len()
        );

        let campaign = extract_campaign_tables(
            &rom,
            &ow.maps,
            &valid_items,
            &valid_chars,
            &ow.eras,
            &event_flags,
        )
        .expect("extract campaign tables");

        assert_eq!(campaign.minigames.len(), 2);
        let m0 = &campaign.minigames["minigame_00"];
        assert_eq!(m0.reward_item.as_deref(), Some("item_001"));
        assert!(matches!(m0.kind, MinigameKind::Mode7Race(_)));
        let m1 = &campaign.minigames["minigame_01"];
        assert!(matches!(m1.kind, MinigameKind::TimedReflex(_)));

        assert_eq!(campaign.endings.len(), 2);
        assert!(!campaign.endings.contains_key("ending_02"));
        let e1 = &campaign.endings["ending_01"];
        assert_eq!(e1.priority, 20);
        assert_eq!(e1.required_flags, vec!["rom_7f0130_b0"]);
        assert_eq!(e1.forbidden_flags, vec!["rom_7f0132_b0"]);
        assert_eq!(e1.required_party, vec!["pc_0", "pc_1"]);

        let flag_entry = &campaign.flags["rom_7f0140_b2"];
        assert_eq!(flag_entry.legacy_address.as_deref(), Some("0x7F0140:2"));
        assert!(campaign.flags.contains_key("minigame_00_result"));
        assert!(campaign.flags.contains_key("rom_7f0130_b0"));
        assert!(campaign.flags.contains_key("rom_7f0132_b0"));
        assert!(!campaign.flags.contains_key("rom_7f0134_b0"));
    }

    #[test]
    fn extracts_shared_bank06_metatiles_and_non_identity_header_indices() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];
        write_synthetic_bank06_overworld(&mut bytes);

        // Era 6-style descriptor at 0x06_FD30: reuses metatile_idx=0 and palette_idx=4,
        // while pointing map_idx=3 and collision_idx=5 (non-identity slots!).
        bytes[OVERWORLD_ERA_HDRS_OFFSET + 6 * 2..OVERWORLD_ERA_HDRS_OFFSET + 6 * 2 + 2]
            .copy_from_slice(&0xFD30u16.to_le_bytes());
        let mut hdr6 = [0x80u8; 23];
        hdr6[0] = 0; // reuse chunk 0
        hdr6[10] = 4; // reuse palette slot 4
        hdr6[16] = 0; // reuse metatile assembly 0
        hdr6[17] = 3; // map grid in slot 3 (NOT slot 6!)
        hdr6[18] = 5; // collision table in slot 5 (NOT slot 6!)
        hdr6[21] = 6;
        bytes[0x06_FD30..0x06_FD30 + 23].copy_from_slice(&hdr6);

        // Map grid at slot 3 -> 0x3E_A000 (SNES 0xFE_A000): all metatile 0 except (1,0)=metatile 3.
        let mut grid3 = vec![0u8; OVERWORLD_GRID_BYTES];
        grid3[OVERWORLD_LAYER_BYTES + 1] = 3;
        let lz_grid3 = wrap_lzss_literals(&grid3);
        bytes[0x3E_A000..0x3E_A000 + lz_grid3.len()].copy_from_slice(&lz_grid3);
        bytes[OVERWORLD_PTRS_OFFSET + 3 * 3..OVERWORLD_PTRS_OFFSET + 3 * 3 + 3]
            .copy_from_slice(&[0x00, 0xA0, 0xFE]);

        // Collision table at slot 5 -> 0x3E_E000 (SNES 0xFE_E000): metatile 3 has TL=2 (solid), TR=0 (walkable).
        let mut col5 = vec![0u8; OVERWORLD_COLLISION_BYTES];
        col5[3 * 2] = 0x20;
        col5[3 * 2 + 1] = 0x02;
        let lz_col5 = wrap_lzss_literals(&col5);
        bytes[0x3E_E000..0x3E_E000 + lz_col5.len()].copy_from_slice(&lz_col5);
        bytes[OVERWORLD_COLLISION_OFFSET + 5 * 3..OVERWORLD_COLLISION_OFFSET + 5 * 3 + 3]
            .copy_from_slice(&[0x00, 0xE0, 0xFE]);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let ow = extract_overworld_and_eras(&rom, &mut []).expect("extract overworld");
        let ow6 = ow.maps.iter().find(|m| m.id == "ow_06").expect("ow_06");
        assert_eq!(ow6.tileset.as_deref(), Some("ts_ow_06"));
        // Verify quadrant-level 8x8 collision from col5: metatile (1,0) covers tiles (2..4, 0..2).
        let w = usize::from(OVERWORLD_TILE_W);
        assert!(ow6.collision[2]); // TL nibble = 2 (solid)
        assert!(!ow6.collision[3]); // TR nibble = 0 (walkable)
        assert!(!ow6.collision[w + 2]); // BL nibble = 0 (walkable)
        assert!(ow6.collision[w + 3]); // BR nibble = 2 (solid)
    }

    #[test]
    fn exported_overworld_origin_spawn_transitions_cleanly_in_world_sim() {
        use pendulum_core::{GameDatabase, InputFrame, WorldSim};
        use pendulum_schema::{CharacterDef, CharacterStats};

        let mut bytes = vec![0u8; HIROM_4MB_SIZE];
        write_synthetic_bank06_overworld(&mut bytes);

        // Overwrite ow_00 exit record to place entrance [54..56, 35..37] -> loc_000 at (2, 2).
        // coord_word: ox = 27 -> tile_x = 54, oy = 35 -> tile_y = 35.
        let coord_word: u16 = (35 << 7) | 27;
        let dst_word: u16 = 1u16 << 9; // loc_000, facing down
        let mut ow_exits = Vec::with_capacity(8);
        ow_exits.push(1);
        ow_exits.extend_from_slice(&coord_word.to_le_bytes());
        ow_exits.push(0);
        ow_exits.extend_from_slice(&dst_word.to_le_bytes());
        ow_exits.extend_from_slice(&[1, 1]);
        let exits_lz = wrap_lzss_literals(&ow_exits);
        bytes[0x3E_6000..0x3E_6000 + exits_lz.len()].copy_from_slice(&exits_lz);

        // loc_000 bounds (0..3 x 0..3) and indoor -> ow_00 exit at metatile (2, 1) -> tile (4, 2)
        // targeting ow_00 grid vertex (55, 35) where surrounding ocean cell (54, 34) starts solid!
        bytes[LOCATION_TABLE_OFFSET + 10..LOCATION_TABLE_OFFSET + 14]
            .copy_from_slice(&[0, 0, 3, 3]);
        bytes[LOCATION_EXITS_OFFSET..LOCATION_EXITS_OFFSET + 2]
            .copy_from_slice(&EXITS_TABLE_END_SENTINEL.to_le_bytes());
        for loc in 1..=crate::maps::LOCATION_COUNT {
            bytes[LOCATION_EXITS_OFFSET + loc * 2..LOCATION_EXITS_OFFSET + loc * 2 + 2]
                .copy_from_slice(&(EXITS_TABLE_END_SENTINEL + 7).to_le_bytes());
        }
        let rec_off = LOCATION_EXITS_OFFSET + usize::from(EXITS_TABLE_END_SENTINEL);
        bytes[rec_off] = 2;
        bytes[rec_off + 1] = 1;
        bytes[rec_off + 2] = 0x00;
        bytes[rec_off + 3..rec_off + 5].copy_from_slice(&(OVERWORLD_LOC_BASE as u16).to_le_bytes());
        bytes[rec_off + 5] = 55;
        bytes[rec_off + 6] = 35;

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut indoor_maps = vec![MapDef {
            id: "loc_000".to_string(),
            name: "loc_000".to_string(),
            width: 8,
            height: 8,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 64],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "right".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        }];

        let mut ow = extract_overworld_and_eras(&rom, &mut indoor_maps).expect("extract overworld");
        let ow_map = ow.maps.remove(0);
        // Disable mode7 vehicle so confirm_pressed exercises explicit suppressed-exit re-entry.
        let mut ow_map_walk = ow_map.clone();
        ow_map_walk.mode7 = None;

        let exported_spawn = ow_map
            .spawns
            .iter()
            .find(|s| s.id == "from_loc_000_00")
            .expect("exported overworld spawn");
        assert_eq!(
            (
                exported_spawn.tile_x,
                exported_spawn.tile_y,
                exported_spawn.anchor
            ),
            (55, 35, SpawnAnchor::Origin)
        );
        let ow_w = usize::from(ow_map.width);
        assert!(
            !ow_map.collision[34 * ow_w + 54],
            "solid corner cell (54, 34) must be unblocked for Origin spawn (55, 35)"
        );

        // Verify JSON serialization emits explicit "anchor": "origin" on ow_00 and omits it on loc_000.
        let ow_json = serde_json::to_value(exported_spawn).unwrap();
        assert_eq!(ow_json["anchor"], "origin");
        let indoor_json = serde_json::to_value(&indoor_maps[0].spawns).unwrap();
        assert!(
            indoor_json
                .as_array()
                .unwrap()
                .iter()
                .all(|spawn| spawn.get("anchor").is_none())
        );

        let mut maps = BTreeMap::new();
        maps.insert("loc_000".to_string(), indoor_maps.remove(0));
        maps.insert("ow_00".to_string(), ow_map_walk);
        let mut characters = BTreeMap::new();
        characters.insert(
            "pc_0".to_string(),
            CharacterDef {
                name: "Hero".to_string(),
                sprite: "sprites/pc_0".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 80,
                    mp: 10,
                    power: 10,
                    speed: 10,
                    magic: 8,
                    defense: 8,
                    magic_defense: 8,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );
        let db = GameDatabase {
            pack_ids: vec!["synthetic_ow_transition".to_string()],
            entry_map: "loc_000".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: ow.eras,
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            palettes: BTreeMap::new(),
            scripts: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot synthetic transition sim");
        assert_eq!(sim.current_map().id, "loc_000");
        assert_eq!(sim.player_pos_px(), (20.0, 20.0)); // Center of (2, 2) at 8px

        // Walk right from (2, 2) onto exit_00 at (4, 2) -> transitions to ow_00 at (55, 35, Origin).
        for _ in 0..16 {
            if sim.current_map().id == "ow_00" {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        assert_eq!(sim.current_map().id, "ow_00");
        assert_eq!(sim.player_pos_px(), (440.0, 280.0));

        // Idle ticks stay on ow_00 (overlapping exit [54..56, 35..37] is suppressed).
        for _ in 0..4 {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.current_map().id, "ow_00");

        // Stepping left into (54, 35) succeeds (corner (54, 34) was unblocked) without bouncing back.
        let before_x = sim.player_pos_px().0;
        sim.tick(InputFrame {
            move_x: -1,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "ow_00");
        assert!(sim.player_pos_px().0 < before_x);

        // Explicit confirm re-enters loc_000 at its Center-anchored from_ow_00_00 spawn (2, 2).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "loc_000");
        assert_eq!(sim.player_pos_px(), (20.0, 20.0));
    }

    #[test]
    fn extracts_overworld_music_full_landable_mask_and_bank06_location_labels() {
        let mut rom_bytes = vec![0u8; HIROM_4MB_SIZE];
        write_synthetic_bank06_overworld(&mut rom_bytes);
        // Overworld location record 0x1F0 -> music track 0x01.
        rom_bytes[LOCATION_TABLE_OFFSET + OVERWORLD_LOC_BASE * LOCATION_STRIDE] = 0x01;
        // Bank $06 overworld location name index 5 at 0x06_F020: "Town" (0xB3, 0xC8, 0xD0, 0xC7, 0x00).
        rom_bytes[OVERWORLD_LOCATION_NAMES_OFFSET + 5 * 2..OVERWORLD_LOCATION_NAMES_OFFSET + 6 * 2]
            .copy_from_slice(&0xF020u16.to_le_bytes());
        rom_bytes[0x06_F020..0x06_F025].copy_from_slice(&[0xB3, 0xC8, 0xD0, 0xC7, 0x00]);
        // Overwrite exit 0 in the synthetic overworld exits table so rec[2] = 5 -> loc_000.
        let mut raw_exits = vec![1u8];
        let coord: u16 = (20 << 7) | 10;
        raw_exits.extend_from_slice(&coord.to_le_bytes());
        raw_exits.push(5); // label index 5
        raw_exits.extend_from_slice(&0u16.to_le_bytes()); // target loc_000
        raw_exits.extend_from_slice(&[1, 1]);
        let lz_exits = wrap_lzss_literals(&raw_exits);
        rom_bytes[0x23_0000..0x23_0000 + lz_exits.len()].copy_from_slice(&lz_exits);
        rom_bytes[OVERWORLD_EXITS_OFFSET..OVERWORLD_EXITS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xE3]);

        let rom = RomImage::from_bytes(rom_bytes).expect("synthetic rom");
        let mut indoor_maps = vec![MapDef {
            id: "loc_000".to_string(),
            name: "Location 000".to_string(),
            width: 16,
            height: 16,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 16],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        }];

        let ow = extract_overworld_and_eras_with_dict(
            &rom,
            &mut indoor_maps,
            &SubstringDictionary::default(),
        )
        .expect("extract overworld");
        let ow0 = ow
            .maps
            .iter()
            .find(|m| m.id == "ow_00")
            .expect("ow_00 extracted");
        assert_eq!(ow0.music.as_deref(), Some("track_01"));
        let m7 = ow0.mode7.as_ref().expect("mode7");
        assert_eq!(m7.landable.len(), ow0.collision.len());
        assert_eq!(indoor_maps[0].name, "Town");
    }
}
