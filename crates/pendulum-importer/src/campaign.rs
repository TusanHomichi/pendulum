use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    BlendMode, EndingDef, EraDef, FlagDef, LandingZone, MapDef, MapExit, MapKind, MapLayer,
    MapSpawn, MinigameDef, MinigameKind, Mode7Config, Mode7RaceConfig, PaletteDef, RecordEntry,
    RecordTable, Rgba8, TileCell, TimedReflexConfig,
};

use crate::export::ImportError;
use crate::graphics::decode_palette_bgr555;
use crate::maps::{
    EXITS_TABLE_END_SENTINEL, INDOOR_LOCATION_COUNT, LOCATION_EXITS_OFFSET, LOCATION_STRIDE,
    LOCATION_TABLE_OFFSET, OVERWORLD_LOC_BASE, clamped_indoor_exit_rect, decode_exit_facing,
    indoor_metatile_bounds_for_map, location_metatile_origin, read_location_exit_records,
};
use crate::rom::RomImage;
use crate::tilesets::decompress_snes_ptr;

/// Number of retail playable time eras in Bank `$06` (`ow_00`..`ow_06`).
pub const OVERWORLD_MAP_COUNT: usize = 7;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed Bank `$06` overworld grids (`12288` bytes = two `96x64` layers).
pub const OVERWORLD_PTRS_OFFSET: usize = 0x06_FF20;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed 256-color overworld BGR555 palettes (`512` bytes each).
pub const OVERWORLD_PALETTES_OFFSET: usize = 0x06_FF80;
/// Verified US v1.0 file offset of 3-byte HiROM pointers to LZSS-compressed overworld exit tables.
pub const OVERWORLD_EXITS_OFFSET: usize = 0x06_FFC0;
/// Bank `$3F` minigame definition table (`b"PMNG"` + `count` + 16-byte records).
pub const MINIGAME_TABLE_OFFSET: usize = 0x3F_0800;
/// Bank `$3F` branching ending definition table (`b"PEND"` + `count` + 16-byte records).
pub const ENDINGS_TABLE_OFFSET: usize = 0x3F_0A00;

const OVERWORLD_META_W: usize = 96;
const OVERWORLD_META_H: usize = 64;
const OVERWORLD_LAYER_BYTES: usize = OVERWORLD_META_W * OVERWORLD_META_H;
const OVERWORLD_GRID_BYTES: usize = OVERWORLD_LAYER_BYTES * 2;
const OVERWORLD_TILE_W: u16 = (OVERWORLD_META_W * 2) as u16;
const OVERWORLD_TILE_H: u16 = (OVERWORLD_META_H * 2) as u16;
const OVERWORLD_PALETTE_BYTES: usize = 512;
const MAX_OVERWORLD_LANDING_ZONES: usize = 16;
const MAX_CAMPAIGN_RECORDS: usize = 16;

const DEFAULT_OVERWORLD_PALETTE: [Rgba8; 16] = [
    Rgba8 {
        r: 22,
        g: 54,
        b: 122,
        a: 255,
    },
    Rgba8 {
        r: 62,
        g: 134,
        b: 68,
        a: 255,
    },
    Rgba8 {
        r: 112,
        g: 98,
        b: 92,
        a: 255,
    },
    Rgba8 {
        r: 38,
        g: 96,
        b: 52,
        a: 255,
    },
    Rgba8 {
        r: 196,
        g: 172,
        b: 116,
        a: 255,
    },
    Rgba8 {
        r: 44,
        g: 108,
        b: 178,
        a: 255,
    },
    Rgba8 {
        r: 164,
        g: 148,
        b: 118,
        a: 255,
    },
    Rgba8 {
        r: 218,
        g: 172,
        b: 76,
        a: 255,
    },
    Rgba8 {
        r: 216,
        g: 224,
        b: 234,
        a: 255,
    },
    Rgba8 {
        r: 74,
        g: 148,
        b: 212,
        a: 255,
    },
    Rgba8 {
        r: 152,
        g: 112,
        b: 74,
        a: 255,
    },
    Rgba8 {
        r: 92,
        g: 78,
        b: 110,
        a: 255,
    },
    Rgba8 {
        r: 78,
        g: 114,
        b: 86,
        a: 255,
    },
    Rgba8 {
        r: 192,
        g: 76,
        b: 52,
        a: 255,
    },
    Rgba8 {
        r: 136,
        g: 156,
        b: 92,
        a: 255,
    },
    Rgba8 {
        r: 184,
        g: 150,
        b: 102,
        a: 255,
    },
];

/// Extracted Mode 7 overworld maps paired with `data/eras.json` definitions and terrain palettes.
#[derive(Debug, Clone, Default)]
pub struct ExtractedOverworld {
    pub maps: Vec<MapDef>,
    pub eras: RecordTable<EraDef>,
    pub palettes: Vec<PaletteDef>,
}

/// Extracted `data/minigames.json`, `data/endings.json`, and `data/flags.json` tables.
#[derive(Debug, Clone, Default)]
pub struct ExtractedCampaignTables {
    pub minigames: RecordTable<MinigameDef>,
    pub endings: RecordTable<EndingDef>,
    pub flags: RecordTable<FlagDef>,
}

/// Extracts retail Bank `$06` Mode 7 overworld maps (`ow_00`..`ow_06`), matching time-era
/// records (`era_00`..`era_06`), 256-color overworld palettes, and bidirectional overworld/indoor exits.
pub fn extract_overworld_and_eras(
    rom: &RomImage,
    indoor_maps: &mut [MapDef],
) -> Result<ExtractedOverworld, ImportError> {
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
    let mut ow_index = BTreeMap::new();

    for idx in 0..OVERWORLD_MAP_COUNT {
        let ptr = rom.read_u24(OVERWORLD_PTRS_OFFSET + idx * 3)?;
        let Some(raw) = decompress_snes_ptr(rom, ptr)? else {
            continue;
        };
        if raw.len() != OVERWORLD_GRID_BYTES {
            continue;
        }

        let map_id = format!("ow_{idx:02}");
        let era_id = format!("era_{idx:02}");
        let colors = extract_overworld_palette(rom, idx)?;
        palettes.push(PaletteDef {
            id: map_id.clone(),
            colors,
            cycles: Vec::new(),
        });

        let exits = extract_overworld_exits_for_era(rom, idx, indoor_maps, &loc_index)?;
        let layers = vec![
            MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles: expand_overworld_layer(
                    &raw[OVERWORLD_LAYER_BYTES..OVERWORLD_GRID_BYTES],
                    true,
                ),
            },
            MapLayer {
                name: "bg2".to_string(),
                z_order: 5,
                tileset: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles: expand_overworld_layer(&raw[..OVERWORLD_LAYER_BYTES], false),
            },
        ];

        ow_index.insert(idx, maps.len());
        maps.push(MapDef {
            id: map_id.clone(),
            name: format!("Overworld {idx:02}"),
            width: OVERWORLD_TILE_W,
            height: OVERWORLD_TILE_H,
            tile_size: 8,
            kind: MapKind::Overworld,
            era: Some(era_id.clone()),
            mode7: Some(Mode7Config {
                wrap_edges: true,
                vehicle_spawn: Some([OVERWORLD_TILE_W / 2, OVERWORLD_TILE_H / 2]),
                vehicle_name: Some("Skycraft".to_string()),
                landing_zones: Vec::new(),
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some(map_id.clone()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            layers,
            collision: vec![false; usize::from(OVERWORLD_TILE_W) * usize::from(OVERWORLD_TILE_H)],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: OVERWORLD_TILE_W / 2,
                tile_y: OVERWORLD_TILE_H / 2,
                facing: "down".to_string(),
            }],
            exits,
            actors: Vec::new(),
        });

        eras.insert(
            era_id,
            RecordEntry::Value(EraDef {
                name: format!("Era {idx:02}"),
                year_label: format!("Epoch {idx:02}"),
                overworld_map: map_id,
                default_spawn: Some("default".to_string()),
                unlock_flag: None,
                sort_order: idx as i32,
            }),
        );
    }

    attach_indoor_to_overworld_exits(rom, indoor_maps, &loc_index, &mut maps, &ow_index)?;
    for (map_pos, map) in maps.iter_mut().enumerate() {
        finalize_overworld_spawns_and_zones(map_pos, map);
    }

    Ok(ExtractedOverworld {
        maps,
        eras: RecordTable(eras),
        palettes,
    })
}

fn expand_overworld_layer(raw: &[u8], fallback_zero_to_one: bool) -> Vec<TileCell> {
    let w = usize::from(OVERWORLD_TILE_W);
    let h = usize::from(OVERWORLD_TILE_H);
    let mut out = vec![
        TileCell {
            tile: 0,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority: false,
        };
        w * h
    ];
    for my in 0..OVERWORLD_META_H {
        for mx in 0..OVERWORLD_META_W {
            let raw_tile = u16::from(raw[my * OVERWORLD_META_W + mx]);
            let tile = if fallback_zero_to_one && raw_tile == 0 {
                1
            } else {
                raw_tile
            };
            let cell = TileCell {
                tile,
                palette: 0,
                flip_x: false,
                flip_y: false,
                high_priority: false,
            };
            let tx = mx * 2;
            let ty = my * 2;
            out[ty * w + tx] = cell;
            out[ty * w + tx + 1] = cell;
            out[(ty + 1) * w + tx] = cell;
            out[(ty + 1) * w + tx + 1] = cell;
        }
    }
    out
}

fn extract_overworld_palette(rom: &RomImage, idx: usize) -> Result<Vec<Rgba8>, ImportError> {
    let ptr = rom.read_u24(OVERWORLD_PALETTES_OFFSET + idx * 3)?;
    if let Some(raw_pal) = decompress_snes_ptr(rom, ptr)?
        && raw_pal.len() == OVERWORLD_PALETTE_BYTES
        && raw_pal.iter().any(|&b| b != 0)
    {
        return Ok(decode_palette_bgr555(&raw_pal, false));
    }

    let mut colors = Vec::with_capacity(256);
    for _ in 0..16 {
        colors.extend_from_slice(&DEFAULT_OVERWORLD_PALETTE);
    }
    Ok(colors)
}

fn extract_overworld_exits_for_era(
    rom: &RomImage,
    idx: usize,
    indoor_maps: &mut [MapDef],
    loc_index: &BTreeMap<usize, usize>,
) -> Result<Vec<MapExit>, ImportError> {
    let ptr = rom.read_u24(OVERWORLD_EXITS_OFFSET + idx * 3)?;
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

        indoor_maps[target_idx].spawns.push(MapSpawn {
            id: spawn_id.clone(),
            tile_x: spawn_x,
            tile_y: spawn_y,
            facing: facing.to_string(),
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

fn finalize_overworld_spawns_and_zones(idx: usize, map: &mut MapDef) {
    let (def_x, def_y) = map
        .spawns
        .get(1)
        .map(|s| (s.tile_x, s.tile_y))
        .or_else(|| map.exits.first().map(|e| (e.tile_x, e.tile_y)))
        .unwrap_or((OVERWORLD_TILE_W / 2, OVERWORLD_TILE_H / 2));

    if let Some(default_spawn) = map.spawns.first_mut() {
        default_spawn.tile_x = def_x;
        default_spawn.tile_y = def_y;
    }

    let mut zone_coords = BTreeSet::new();
    let mut zones = Vec::new();
    for (zx, zy) in
        std::iter::once((def_x, def_y)).chain(map.exits.iter().map(|e| (e.tile_x, e.tile_y)))
    {
        if zones.len() > MAX_OVERWORLD_LANDING_ZONES {
            break;
        }
        if !zone_coords.insert((zx, zy)) {
            continue;
        }
        let width = 2u16.min(map.width.saturating_sub(zx));
        let height = 2u16.min(map.height.saturating_sub(zy));
        if width > 0 && height > 0 {
            zones.push(LandingZone {
                id: format!("lz_{idx:02}_{}", zones.len()),
                tile_x: zx,
                tile_y: zy,
                width,
                height,
            });
        }
    }

    if let Some(m7) = map.mode7.as_mut() {
        m7.vehicle_spawn = Some([def_x, def_y]);
        m7.landing_zones = zones;
    }
}

/// Extracts minigames, branching campaign endings, and declared story flags from Bank `$3F`
/// plus referenced script/campaign flags.
pub fn extract_campaign_tables(
    rom: &RomImage,
    maps: &[MapDef],
    valid_items: &BTreeSet<String>,
    valid_characters: &BTreeSet<String>,
    eras: &RecordTable<EraDef>,
    event_flags: &BTreeSet<String>,
) -> Result<ExtractedCampaignTables, ImportError> {
    let mut all_flags: BTreeSet<String> = event_flags.iter().cloned().collect();
    for entry in eras.0.values() {
        if let RecordEntry::Value(era) = entry
            && let Some(flag) = &era.unlock_flag
        {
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
                RecordEntry::Value(MinigameDef {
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
                }),
            );
        }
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
                RecordEntry::Value(EndingDef {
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
                }),
            );
        }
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
            RecordEntry::Value(FlagDef {
                description,
                default_value: false,
                legacy_address,
            }),
        );
    }

    Ok(ExtractedCampaignTables {
        minigames: RecordTable(minigames),
        endings: RecordTable(endings),
        flags: RecordTable(flags),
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
    use crate::rom::HIROM_4MB_SIZE;
    use crate::tilesets::tests::wrap_lzss_literals;

    pub(crate) fn write_synthetic_bank06_overworld(bytes: &mut [u8]) {
        // 12288-byte grid (bg2 foreground 0..6144 + bg1 terrain 6144..12288) -> 0x3E_0000 (SNES 0xFE_0000).
        let mut ow_grid = vec![0u8; OVERWORLD_GRID_BYTES];
        ow_grid[OVERWORLD_LAYER_BYTES..].fill(3);
        ow_grid[OVERWORLD_LAYER_BYTES] = 0; // exercises tile 0 -> 1 base fallback
        ow_grid[6 * OVERWORLD_META_W + 5] = 2;
        let grid_lz = wrap_lzss_literals(&ow_grid);
        bytes[0x3E_0000..0x3E_0000 + grid_lz.len()].copy_from_slice(&grid_lz);
        bytes[OVERWORLD_PTRS_OFFSET..OVERWORLD_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x00, 0xFE]);

        // 512-byte 256-color BGR555 palette -> 0x3E_5000 (SNES 0xFE_5000).
        let mut ow_pal = vec![0u8; OVERWORLD_PALETTE_BYTES];
        ow_pal[2..4].copy_from_slice(&0x03E0u16.to_le_bytes()); // color 1: green
        ow_pal[4..6].copy_from_slice(&0x001Fu16.to_le_bytes()); // color 2: red
        ow_pal[6..8].copy_from_slice(&0x7C00u16.to_le_bytes()); // color 3: blue
        let pal_lz = wrap_lzss_literals(&ow_pal);
        bytes[0x3E_5000..0x3E_5000 + pal_lz.len()].copy_from_slice(&pal_lz);
        bytes[OVERWORLD_PALETTES_OFFSET..OVERWORLD_PALETTES_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x50, 0xFE]);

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
            layers: Vec::new(),
            collision: vec![false; 64],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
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
            && s.facing == "down"));
        assert_eq!(indoor_maps[0].exits.len(), 1);
        assert_eq!(indoor_maps[0].exits[0].target_map, "ow_00");
        assert!(ow.maps[0].spawns.iter().any(|s| s.id == "from_loc_000_00"
            && s.tile_x == 14
            && s.tile_y == 8
            && s.facing == "up"));
        let m7 = ow.maps[0].mode7.as_ref().expect("mode7");
        assert!(m7.wrap_edges);
        assert_eq!(m7.vehicle_spawn, Some([14, 8]));
        assert!(!m7.landing_zones.is_empty());
        assert_eq!(ow.maps[0].palette.as_deref(), Some("ow_00"));
        assert_eq!(ow.palettes.len(), 1);
        assert_eq!(ow.palettes[0].colors.len(), 256);
        assert_eq!(ow.eras.0.len(), 1);
        let ow_pal = ow.maps[0]
            .palette
            .as_deref()
            .and_then(|pid| ow.palettes.iter().find(|p| p.id == pid));
        let (_, _, ground_rgba) =
            pendulum_core::composite_mode7_ground_rgba(&ow.maps[0], ow_pal, 0, &BTreeMap::new());
        let (chunks, _) = ground_rgba.as_chunks::<4>();
        let distinct_colors: BTreeSet<[u8; 4]> = chunks.iter().copied().collect();
        assert!(
            distinct_colors.len() >= 2,
            "expected distinct rendered terrain colors, got {}",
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

        assert_eq!(campaign.minigames.0.len(), 2);
        let RecordEntry::Value(m0) = &campaign.minigames.0["minigame_00"] else {
            panic!("minigame_00");
        };
        assert_eq!(m0.reward_item.as_deref(), Some("item_001"));
        assert!(matches!(m0.kind, MinigameKind::Mode7Race(_)));
        let RecordEntry::Value(m1) = &campaign.minigames.0["minigame_01"] else {
            panic!("minigame_01");
        };
        assert!(matches!(m1.kind, MinigameKind::TimedReflex(_)));

        assert_eq!(campaign.endings.0.len(), 2);
        assert!(!campaign.endings.0.contains_key("ending_02"));
        let RecordEntry::Value(e1) = &campaign.endings.0["ending_01"] else {
            panic!("ending_01");
        };
        assert_eq!(e1.priority, 20);
        assert_eq!(e1.required_flags, vec!["rom_7f0130_b0"]);
        assert_eq!(e1.forbidden_flags, vec!["rom_7f0132_b0"]);
        assert_eq!(e1.required_party, vec!["pc_0", "pc_1"]);

        let RecordEntry::Value(flag_entry) = &campaign.flags.0["rom_7f0140_b2"] else {
            panic!("rom_7f0140_b2");
        };
        assert_eq!(flag_entry.legacy_address.as_deref(), Some("0x7F0140:2"));
        assert!(campaign.flags.0.contains_key("minigame_00_result"));
        assert!(campaign.flags.0.contains_key("rom_7f0130_b0"));
        assert!(campaign.flags.0.contains_key("rom_7f0132_b0"));
        assert!(!campaign.flags.0.contains_key("rom_7f0134_b0"));
    }
}
