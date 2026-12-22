//! Clean-room retail US v1.0 minigame and branching ending tables for extracted base packs.
//!
//! Synthetic/custom ROMs can override these via Bank `$3F` `PMNG`/`PEND` headers in `campaign.rs`.
//! When importing a verified retail US v1.0 ROM (which has no synthetic Bank `$3F` tables),
//! these definitions populate `data/minigames.json` and `data/endings.json` using strictly
//! clean-room descriptors bound to valid extracted maps, items, characters, music, and `$7F` flags.

use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    EndingDef, MapDef, MinigameDef, MinigameKind, Mode7RaceConfig, TimedReflexConfig,
};

use crate::audio::SONG_COUNT;

fn valid_track(track_idx: usize) -> Option<String> {
    (track_idx < SONG_COUNT).then(|| format!("track_{track_idx:02x}"))
}

fn first_valid_item(candidates: &[&str], valid_items: &BTreeSet<String>) -> Option<String> {
    candidates
        .iter()
        .copied()
        .find(|id| valid_items.contains(*id))
        .map(str::to_string)
}

/// Builds clean-room retail campaign minigames when Bank `$3F` `PMNG` is absent on a retail ROM.
pub(crate) fn build_retail_minigames(
    map_by_id: &BTreeMap<&str, &MapDef>,
    valid_items: &BTreeSet<String>,
    all_flags: &mut BTreeSet<String>,
) -> BTreeMap<String, MinigameDef> {
    let mut minigames = BTreeMap::new();

    // 1. Ruined-future highway Mode 7 speed race on overworld `ow_02` (or first Mode 7 overworld).
    let race_track = map_by_id
        .get("ow_02")
        .copied()
        .filter(|m| m.mode7.is_some() && m.width > 0 && m.height > 0)
        .or_else(|| {
            map_by_id
                .values()
                .copied()
                .find(|m| m.mode7.is_some() && m.width > 0 && m.height > 0)
        });
    if let Some(track) = race_track {
        let win_flag = "rom_7f0144_b0".to_string();
        let result_flag = "minigame_00_result".to_string();
        all_flags.insert(win_flag.clone());
        all_flags.insert(result_flag.clone());

        let start_x = track
            .spawns
            .first()
            .map(|s| s.tile_x)
            .unwrap_or(track.width / 2)
            .min(track.width - 1);
        let start_y = track
            .spawns
            .first()
            .map(|s| s.tile_y)
            .unwrap_or(track.height / 2)
            .min(track.height - 1);

        minigames.insert(
            "minigame_00".to_string(),
            MinigameDef {
                name: "Highway Turbo Sprint".to_string(),
                description: "Outrun the rival racer across the Mode 7 highway course.".to_string(),
                music: valid_track(0x14),
                win_flag: Some(win_flag),
                result_flag: Some(result_flag),
                reward_gold: 1_500,
                reward_item: first_valid_item(&["item_190", "item_189", "item_001"], valid_items),
                reward_item_count: 1,
                first_win_only_item: true,
                kind: MinigameKind::Mode7Race(Mode7RaceConfig {
                    track_map: track.id.clone(),
                    racer_name: "Turbo Cycle".to_string(),
                    rival_name: "Highway Rival".to_string(),
                    start_tile_x: start_x,
                    start_tile_y: start_y,
                    road_half_width_px: 36,
                    course_length_px: 2_048,
                    base_speed_subpx: 44,
                    boost_speed_subpx: 72,
                    steer_speed_subpx: 34,
                    boost_charges: 3,
                    boost_duration_ticks: 50,
                    rival_speed_subpx: 46,
                    rival_surge_subpx: 5,
                    countdown_ticks: 60,
                    time_limit_ticks: 1_800,
                }),
            },
        );
    }

    // 2. Fairground reflex strength-bell challenge.
    {
        let win_flag = "rom_7f0144_b1".to_string();
        let result_flag = "minigame_01_result".to_string();
        all_flags.insert(win_flag.clone());
        all_flags.insert(result_flag.clone());

        minigames.insert(
            "minigame_01".to_string(),
            MinigameDef {
                name: "Festival Bell Trial".to_string(),
                description: "Strike the timing gauge near center across three rounds.".to_string(),
                music: valid_track(0x07),
                win_flag: Some(win_flag),
                result_flag: Some(result_flag),
                reward_gold: 250,
                reward_item: first_valid_item(&["item_189", "item_188", "item_001"], valid_items),
                reward_item_count: 1,
                first_win_only_item: false,
                kind: MinigameKind::TimedReflex(TimedReflexConfig {
                    rounds: 3,
                    target_score: 180,
                    cursor_speed: 36,
                    good_half_width: 150,
                    perfect_half_width: 55,
                    good_points: 60,
                    perfect_points: 100,
                    round_time_ticks: 240,
                }),
            },
        );
    }

    // 3. Prehistoric / fairground endurance reflex contest.
    {
        let win_flag = "rom_7f0144_b2".to_string();
        let result_flag = "minigame_02_result".to_string();
        all_flags.insert(win_flag.clone());
        all_flags.insert(result_flag.clone());

        minigames.insert(
            "minigame_02".to_string(),
            MinigameDef {
                name: "Endurance Reflex Contest".to_string(),
                description: "Keep pace through five rapid timing rounds to win the prize."
                    .to_string(),
                music: valid_track(0x11),
                win_flag: Some(win_flag),
                result_flag: Some(result_flag),
                reward_gold: 500,
                reward_item: first_valid_item(&["item_191", "item_190", "item_001"], valid_items),
                reward_item_count: 1,
                first_win_only_item: true,
                kind: MinigameKind::TimedReflex(TimedReflexConfig {
                    rounds: 5,
                    target_score: 320,
                    cursor_speed: 52,
                    good_half_width: 130,
                    perfect_half_width: 45,
                    good_points: 60,
                    perfect_points: 100,
                    round_time_ticks: 210,
                }),
            },
        );
    }

    minigames
}

/// Builds clean-room retail branching endings when Bank `$3F` `PEND` is absent on a retail ROM.
pub(crate) fn build_retail_endings(
    valid_characters: &BTreeSet<String>,
    all_flags: &mut BTreeSet<String>,
) -> BTreeMap<String, EndingDef> {
    let filter_party = |ids: &[&str]| -> Vec<String> {
        ids.iter()
            .copied()
            .filter(|id| valid_characters.contains(*id))
            .map(str::to_string)
            .collect()
    };

    let mid_story_flag = "rom_7f0142_b0".to_string();
    let late_story_flag = "rom_7f01a0_b0".to_string();
    let ally_sidequest_flag = "rom_7f005d_b7".to_string();
    for flag in [&mid_story_flag, &late_story_flag, &ally_sidequest_flag] {
        all_flags.insert(flag.clone());
    }

    let credits = vec![
        "Pendulum Clean-Room Engine".to_string(),
        "100% Rust + Bevy Runtime".to_string(),
        "User-Supplied Campaign Data".to_string(),
        "Thank You For Playing".to_string(),
    ];

    let mut endings = BTreeMap::new();

    // Priority 0: Guaranteed fallback conclusion reachable from any clear state.
    endings.insert(
        "ending_00".to_string(),
        EndingDef {
            title: "Timeline Restored".to_string(),
            subtitle: "Standard Campaign Conclusion".to_string(),
            priority: 0,
            required_flags: Vec::new(),
            forbidden_flags: Vec::new(),
            required_party: Vec::new(),
            min_clear_count: 0,
            epilogue_lines: vec![
                "With the final threat defeated, the fractured eras settle back into harmony."
                    .to_string(),
                "The party returns to the present day as the festival bells ring across the square."
                    .to_string(),
            ],
            credits: credits.clone(),
            music: valid_track(0x41),
            unlocks_new_game_plus: true,
        },
    );

    // Priority 20: Core six-member party reunion conclusion.
    let core_six = filter_party(&["pc_0", "pc_1", "pc_2", "pc_3", "pc_4", "pc_5"]);
    if core_six.len() >= 2 {
        endings.insert(
            "ending_01".to_string(),
            EndingDef {
                title: "Echoes Across Time".to_string(),
                subtitle: "Full Core Party Reunion".to_string(),
                priority: 20,
                required_flags: Vec::new(),
                forbidden_flags: Vec::new(),
                required_party: core_six,
                min_clear_count: 0,
                epilogue_lines: vec![
                    "Companions from every era bid farewell beneath the starlit gates.".to_string(),
                    "Each hero carries the memory of the journey back to their own century."
                        .to_string(),
                ],
                credits: credits.clone(),
                music: valid_track(0x41),
                unlocks_new_game_plus: true,
            },
        );
    }

    // Priority 35: Mid-campaign divergence branch (cleared with mid-story flag active).
    endings.insert(
        "ending_02".to_string(),
        EndingDef {
            title: "Alternate Horizon".to_string(),
            subtitle: "Mid-Campaign Timeline Branch".to_string(),
            priority: 35,
            required_flags: vec![mid_story_flag.clone()],
            forbidden_flags: vec![late_story_flag.clone()],
            required_party: filter_party(&["pc_0", "pc_1", "pc_2"]),
            min_clear_count: 0,
            epilogue_lines: vec![
                "Ending the crisis before the late-era upheaval reshapes history along an unexpected path."
                    .to_string(),
                "Familiar towns endure with new legends whispered across generations.".to_string(),
            ],
            credits: credits.clone(),
            music: valid_track(0x42),
            unlocks_new_game_plus: true,
        },
    );

    // Priority 45: Full seven-hero alliance conclusion.
    let all_seven = filter_party(&["pc_0", "pc_1", "pc_2", "pc_3", "pc_4", "pc_5", "pc_6"]);
    if all_seven.len() >= 3 {
        endings.insert(
            "ending_03".to_string(),
            EndingDef {
                title: "United Across Centuries".to_string(),
                subtitle: "Seven-Hero Alliance Branch".to_string(),
                priority: 45,
                required_flags: vec![late_story_flag.clone()],
                forbidden_flags: Vec::new(),
                required_party: all_seven.clone(),
                min_clear_count: 0,
                epilogue_lines: vec![
                    "All seven travelers stand together as the epoch sails into a bright dawn."
                        .to_string(),
                    "Their alliance seals the rifts and leaves every era free to write its own future."
                        .to_string(),
                ],
                credits: credits.clone(),
                music: valid_track(0x41),
                unlocks_new_game_plus: true,
            },
        );
    }

    // Priority 60: New Game+ early-rift swift victory branch.
    endings.insert(
        "ending_04".to_string(),
        EndingDef {
            title: "Beyond the Rift Gate".to_string(),
            subtitle: "New Game+ Early Victory Branch".to_string(),
            priority: 60,
            required_flags: Vec::new(),
            forbidden_flags: vec![mid_story_flag],
            required_party: filter_party(&["pc_0"]),
            min_clear_count: 1,
            epilogue_lines: vec![
                "Challenging destiny at the dawn of the journey opens a hidden chamber beyond time."
                    .to_string(),
                "Echoes of the engine's architects greet the returning time traveler.".to_string(),
            ],
            credits: credits.clone(),
            music: valid_track(0x43),
            unlocks_new_game_plus: true,
        },
    );

    // Priority 80: New Game+ complete mastery branch.
    endings.insert(
        "ending_05".to_string(),
        EndingDef {
            title: "Master of the Pendulum".to_string(),
            subtitle: "New Game+ Complete Alliance Branch".to_string(),
            priority: 80,
            required_flags: vec![late_story_flag, ally_sidequest_flag],
            forbidden_flags: Vec::new(),
            required_party: all_seven,
            min_clear_count: 1,
            epilogue_lines: vec![
                "Having walked every era and united every companion, the timeline shines unbroken."
                    .to_string(),
                "The pendulum swings onward into uncharted futures.".to_string(),
            ],
            credits,
            music: valid_track(0x41),
            unlocks_new_game_plus: true,
        },
    );

    endings
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{MapKind, Mode7Config};

    use super::*;

    fn sample_overworld(id: &str) -> MapDef {
        MapDef {
            id: id.to_string(),
            name: id.to_string(),
            width: 64,
            height: 64,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: Some("era_02".to_string()),
            mode7: Some(Mode7Config::default()),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 64 * 64],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        }
    }

    #[test]
    fn retail_minigames_and_endings_populate_valid_clean_room_records() {
        let ow = sample_overworld("ow_02");
        let mut map_by_id = BTreeMap::new();
        map_by_id.insert(ow.id.as_str(), &ow);

        let valid_items: BTreeSet<String> = ["item_001", "item_189", "item_190"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let valid_chars: BTreeSet<String> = (0..7).map(|i| format!("pc_{i}")).collect();
        let mut flags = BTreeSet::new();

        let minigames = build_retail_minigames(&map_by_id, &valid_items, &mut flags);
        assert_eq!(minigames.len(), 3);
        assert!(matches!(
            minigames["minigame_00"].kind,
            MinigameKind::Mode7Race(ref cfg) if cfg.track_map == "ow_02"
        ));
        assert!(matches!(
            minigames["minigame_01"].kind,
            MinigameKind::TimedReflex(_)
        ));
        assert!(matches!(
            minigames["minigame_02"].kind,
            MinigameKind::TimedReflex(_)
        ));

        let endings = build_retail_endings(&valid_chars, &mut flags);
        assert_eq!(endings.len(), 6);
        assert!(endings["ending_00"].required_flags.is_empty());
        assert_eq!(endings["ending_04"].min_clear_count, 1);
        assert_eq!(endings["ending_05"].min_clear_count, 1);
        assert!(endings.values().all(|e| e.unlocks_new_game_plus));

        // Every referenced flag must be registered in `flags`.
        for m in minigames.values() {
            if let Some(f) = &m.win_flag {
                assert!(flags.contains(f), "missing minigame win flag {f}");
            }
            if let Some(f) = &m.result_flag {
                assert!(flags.contains(f), "missing minigame result flag {f}");
            }
        }
        for e in endings.values() {
            for f in e.required_flags.iter().chain(e.forbidden_flags.iter()) {
                assert!(flags.contains(f), "missing ending flag {f}");
            }
        }
    }
}
