use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    BlendMode, EndingDef, EraDef, FlagDef, LandingZone, MapDef, MapExit, MapKind, MapLayer,
    MapSpawn, MinigameDef, MinigameKind, Mode7Config, Mode7RaceConfig, PaletteDef, RecordEntry,
    RecordTable, Rgba8, TileCell, TimedReflexConfig,
};

use crate::export::ImportError;
use crate::graphics::decode_palette_bgr555;
use crate::rom::RomImage;
use crate::tilesets::decompress_snes_ptr;

/// Maximum overworld maps in the clean-room Bank `$3F` overworld table.
pub const OVERWORLD_MAP_COUNT: usize = 8;
/// Bank `$3F` table of 3-byte HiROM pointers to LZSS-compressed overworld tile grids.
pub const OVERWORLD_PTRS_OFFSET: usize = 0x3F_0000;
/// Bank `$3F` table of overworld exits (`8` maps × `8` exits × `8` bytes).
pub const OVERWORLD_EXITS_OFFSET: usize = 0x3F_0100;
/// Bank `$3F` table of 16-color BGR555 overworld palettes (`8` maps × `32` bytes).
pub const OVERWORLD_PALETTES_OFFSET: usize = 0x3F_0300;
/// Bank `$3F` minigame definition table (`b"PMNG"` + `count` + 16-byte records).
pub const MINIGAME_TABLE_OFFSET: usize = 0x3F_0800;
/// Bank `$3F` branching ending definition table (`b"PEND"` + `count` + 16-byte records).
pub const ENDINGS_TABLE_OFFSET: usize = 0x3F_0A00;

const MIN_OVERWORLD_DIM: usize = 8;
const MAX_OVERWORLD_DIM: usize = 128;
const OVERWORLD_EXITS_PER_MAP: usize = 8;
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

/// Extracts Mode 7 overworld maps (`ow_00`..`ow_07`) and matching time-era records
/// (`era_00`..`era_07`) from clean-room Bank `$3F` tables.
pub fn extract_overworld_and_eras(
    rom: &RomImage,
    valid_location_maps: &BTreeSet<String>,
) -> Result<ExtractedOverworld, ImportError> {
    let mut maps = Vec::new();
    let mut eras = BTreeMap::new();
    let mut palettes = Vec::new();

    for idx in 0..OVERWORLD_MAP_COUNT {
        let ptr = rom.read_u24(OVERWORLD_PTRS_OFFSET + idx * 3)?;
        let Some(raw) = decompress_snes_ptr(rom, ptr)? else {
            continue;
        };
        if raw.len() < 4 {
            continue;
        }
        let width_us = usize::from(raw[0]);
        let height_us = usize::from(raw[1]);
        let needed = 4 + width_us * height_us;
        if !(MIN_OVERWORLD_DIM..=MAX_OVERWORLD_DIM).contains(&width_us)
            || !(MIN_OVERWORLD_DIM..=MAX_OVERWORLD_DIM).contains(&height_us)
            || raw.len() < needed
            || raw.len() > needed + 7
        {
            continue;
        }

        let width = width_us as u16;
        let height = height_us as u16;
        let spawn_x = u16::from(raw[2]).min(width - 1);
        let spawn_y = u16::from(raw[3]).min(height - 1);

        let grid = &raw[4..needed];
        let mut tiles = Vec::with_capacity(grid.len());
        let mut collision = Vec::with_capacity(grid.len());
        for &cell in grid {
            let tile_idx = u16::from(cell & 0x7F);
            tiles.push(TileCell {
                tile: if tile_idx == 0 { 1 } else { tile_idx },
                palette: 0,
                flip_x: false,
                flip_y: false,
                high_priority: false,
            });
            collision.push((cell & 0x80) != 0);
        }

        let mut exits = Vec::new();
        for exit_idx in 0..OVERWORLD_EXITS_PER_MAP {
            let off = OVERWORLD_EXITS_OFFSET + (idx * OVERWORLD_EXITS_PER_MAP + exit_idx) * 8;
            let rec = rom.slice(off, 8)?;
            if rec[6] == 0 {
                break;
            }
            let tile_x = u16::from_le_bytes([rec[0], rec[1]]);
            let tile_y = u16::from_le_bytes([rec[2], rec[3]]);
            let loc_id = u16::from_le_bytes([rec[4], rec[5]]);
            let target_map = format!("loc_{loc_id:03}");
            if tile_x < width && tile_y < height && valid_location_maps.contains(&target_map) {
                exits.push(MapExit {
                    id: format!("ow_{idx:02}_exit_{exit_idx}"),
                    tile_x,
                    tile_y,
                    width: 1,
                    height: 1,
                    target_map,
                    target_spawn: "default".to_string(),
                });
            }
        }

        let map_id = format!("ow_{idx:02}");
        let era_id = format!("era_{idx:02}");
        let lz_w = (width - spawn_x).clamp(1, 2);
        let lz_h = (height - spawn_y).clamp(1, 2);
        let raw_pal = rom.slice(OVERWORLD_PALETTES_OFFSET + idx * 32, 32)?;
        let base_colors = if raw_pal.iter().any(|&b| b != 0) {
            decode_palette_bgr555(raw_pal, false)
        } else {
            DEFAULT_OVERWORLD_PALETTE.to_vec()
        };
        let mut colors = Vec::with_capacity(128);
        for _ in 0..8 {
            colors.extend_from_slice(&base_colors);
        }
        palettes.push(PaletteDef {
            id: map_id.clone(),
            colors,
            cycles: Vec::new(),
        });

        maps.push(MapDef {
            id: map_id.clone(),
            name: format!("Overworld {idx:02}"),
            width,
            height,
            tile_size: 16,
            kind: MapKind::Overworld,
            era: Some(era_id.clone()),
            mode7: Some(Mode7Config {
                wrap_edges: true,
                vehicle_spawn: Some([spawn_x, spawn_y]),
                vehicle_name: Some("Skycraft".to_string()),
                landing_zones: vec![LandingZone {
                    id: format!("lz_{idx:02}_0"),
                    tile_x: spawn_x,
                    tile_y: spawn_y,
                    width: lz_w,
                    height: lz_h,
                }],
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some(map_id.clone()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles,
            }],
            collision,
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: spawn_x,
                tile_y: spawn_y,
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

    Ok(ExtractedOverworld {
        maps,
        eras: RecordTable(eras),
        palettes,
    })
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
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use crate::tilesets::tests::wrap_lzss_literals;

    #[test]
    fn extracts_overworld_eras_minigames_endings_and_flags() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Overworld ow_00: 12x10, spawn (3, 4), mixed solid edges + open interior.
        let mut ow_payload = vec![12u8, 10u8, 3u8, 4u8];
        for y in 0..10u8 {
            for x in 0..12u8 {
                let solid = x == 0 || y == 0;
                ow_payload.push(if solid { 0x82 } else { 0x01 });
            }
        }
        let ow_lz = wrap_lzss_literals(&ow_payload);
        bytes[0x3F_1000..0x3F_1000 + ow_lz.len()].copy_from_slice(&ow_lz);
        bytes[OVERWORLD_PTRS_OFFSET..OVERWORLD_PTRS_OFFSET + 3]
            .copy_from_slice(&[0x00, 0x10, 0xFF]);

        // Custom BGR555 overworld palette colors for indices 1 (green) and 2 (red).
        bytes[OVERWORLD_PALETTES_OFFSET + 2..OVERWORLD_PALETTES_OFFSET + 4]
            .copy_from_slice(&0x03E0u16.to_le_bytes());
        bytes[OVERWORLD_PALETTES_OFFSET + 4..OVERWORLD_PALETTES_OFFSET + 6]
            .copy_from_slice(&0x001Fu16.to_le_bytes());

        // Overworld exit 0 -> (5, 5) -> loc_000.
        bytes[OVERWORLD_EXITS_OFFSET..OVERWORLD_EXITS_OFFSET + 8]
            .copy_from_slice(&[5, 0, 5, 0, 0, 0, 1, 0]);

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
        let valid_locs = BTreeSet::from(["loc_000".to_string()]);
        let valid_items = BTreeSet::from(["item_001".to_string()]);
        let valid_chars = BTreeSet::from(["pc_0".to_string(), "pc_1".to_string()]);
        let event_flags = BTreeSet::from(["rom_7f0140_b2".to_string()]);

        let ow = extract_overworld_and_eras(&rom, &valid_locs).expect("extract overworld");
        assert_eq!(ow.maps.len(), 1);
        assert_eq!(ow.maps[0].id, "ow_00");
        assert_eq!(ow.maps[0].kind, MapKind::Overworld);
        assert_eq!(ow.maps[0].era.as_deref(), Some("era_00"));
        assert_eq!(ow.maps[0].exits.len(), 1);
        assert_eq!(ow.maps[0].exits[0].target_map, "loc_000");
        assert!(ow.maps[0].mode7.as_ref().expect("mode7").wrap_edges);
        assert_eq!(ow.maps[0].palette.as_deref(), Some("ow_00"));
        assert_eq!(ow.palettes.len(), 1);
        assert_eq!(ow.palettes[0].id, "ow_00");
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
