//! Pad-driven retail US v1.0 chapter playthroughs spanning Act 1 through all eras,
//! End of Time warp pillars, Mode 7 race/flight, Lavos endgame gauntlet, Ending, and NG+.

use pendulum_core::{EndingPhase, EquipmentLoadout, InputFrame, PartyVitals, RacePhase};
use pendulum_schema::MapKind;

use crate::campaign_runner::{ChapterMode, ChapterResult, PadDriver};

pub(crate) fn find_exit_center(driver: &PadDriver, target_map: &str) -> Option<(u16, u16)> {
    driver
        .sim()
        .current_map()
        .exits
        .iter()
        .find(|e| e.target_map == target_map)
        .map(|e| (e.tile_x + e.width / 2, e.tile_y + e.height / 2))
}

pub(crate) fn walk_to_exit_fighting(
    driver: &mut PadDriver,
    target_map: &str,
    fallback_exit: (u16, u16),
    max_attempts: usize,
    battles_won: &mut usize,
) -> Result<bool, String> {
    for _ in 0..max_attempts {
        if driver.sim().current_map().id == target_map {
            return Ok(true);
        }
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(2_400)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
            continue;
        }
        let exit = find_exit_center(driver, target_map).unwrap_or(fallback_exit);
        let _ = driver.walk_to_tile(exit.0, exit.1, true, 3_600)?;
        driver.drain_cutscene_with_defaults(240)?;
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(2_400)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
        }
        if driver.sim().current_map().id == target_map {
            return Ok(true);
        }
    }
    Ok(driver.sim().current_map().id == target_map)
}

/// Runs pad-driven retail chapters through Act 1 opening, Millennial Fair, Telepod Exhibit,
/// and arrival in 600 A.D. (`ow_01`).
pub(crate) fn run_retail_chapters(
    driver: &mut PadDriver,
) -> Result<(String, Vec<ChapterResult>, Vec<String>), String> {
    let mut chapters = Vec::new();
    let mut issues = Vec::new();

    // Chapter 1: Opening room (`loc_002`) -> downstairs (`loc_001`).
    let ch1_start = driver.recorded_inputs.len();
    let ch1_maps_start = driver.visited_maps.len();
    driver.drain_cutscene_with_defaults(240)?;
    let exit_00 = find_exit_center(driver, "loc_001").unwrap_or((15, 25));
    let reached_downstairs = driver.walk_to_tile(exit_00.0, exit_00.1, true, 900)?;
    driver.drain_cutscene_with_defaults(240)?;
    let (ch1_rt, ch1_sha) = driver.verify_save_round_trip()?;
    let ch1_ok = reached_downstairs && driver.sim().current_map().id == "loc_001";
    if !ch1_ok {
        issues.push(format!(
            "retail chapter 1 expected loc_001 via pad exit, got {}",
            driver.sim().current_map().id
        ));
    }
    chapters.push(ChapterResult {
        name: "ch1_opening_room_to_downstairs".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch1_ok,
        ticks: driver.recorded_inputs.len() - ch1_start,
        maps_visited: driver.visited_maps[ch1_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch1_rt,
        frame_sha256: ch1_sha,
        details: format!("map={}", driver.sim().current_map().id),
    });

    // Chapter 2: Downstairs (`loc_001`) -> 1000 A.D. Overworld (`ow_00`).
    let ch2_start = driver.recorded_inputs.len();
    let ch2_maps_start = driver.visited_maps.len();
    let ow_exit = find_exit_center(driver, "ow_00").unwrap_or((22, 26));
    let reached_ow = driver.walk_to_tile(ow_exit.0, ow_exit.1, true, 1_200)?;
    driver.drain_cutscene_with_defaults(120)?;
    let (ch2_rt, ch2_sha) = driver.verify_save_round_trip()?;
    let ch2_ok = reached_ow
        && driver.sim().current_map().id == "ow_00"
        && driver.sim().current_map().kind == MapKind::Overworld;
    if !ch2_ok {
        issues.push(format!(
            "retail chapter 2 expected ow_00 via pad exit, got {}",
            driver.sim().current_map().id
        ));
    }
    chapters.push(ChapterResult {
        name: "ch2_downstairs_to_overworld_1000ad".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch2_ok,
        ticks: driver.recorded_inputs.len() - ch2_start,
        maps_visited: driver.visited_maps[ch2_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch2_rt,
        frame_sha256: ch2_sha,
        details: format!(
            "map={}, music={:?}",
            driver.sim().current_map().id,
            driver.sim().active_music()
        ),
    });

    // Chapter 2b: `ow_00` -> Guardia Forest (`loc_019`) -> live `start_field_battle` on `obj_24`
    // (2x `enemy_141` in slots 1 & 2 -> +30 Gold = 430, +6 EXP, `rom_7f01ee = 6`) -> return `ow_00`.
    let ch2b_start = driver.recorded_inputs.len();
    let ch2b_maps_start = driver.visited_maps.len();
    let forest_exit = find_exit_center(driver, "loc_019").unwrap_or((48, 25));
    let entered_forest = driver.walk_to_tile(forest_exit.0, forest_exit.1, true, 1_500)?;
    driver.drain_cutscene_with_defaults(240)?;
    let mut forest_won = false;
    if entered_forest && driver.sim().current_map().id == "loc_019" {
        let _ = driver.walk_to_tile(40, 38, false, 2_400)?;
        driver.drain_cutscene_with_defaults(600)?;
        if driver.sim().active_battle().is_some() {
            forest_won = driver.fight_expected_battle(2_400, &["enemy_141"])?;
            driver.drain_cutscene_with_defaults(240)?;
        }
    }
    let gold_after_forest = driver.sim().gold();
    let exp_after_forest = driver.sim().party_vitals("pc_0").map_or(0, |v| v.exp);
    let removed_slots_after_forest = driver.sim().var("rom_7f01ee");
    let flag_140_b0 = driver.sim().flag("rom_7f0140_b0");
    let south_ow = find_exit_center(driver, "ow_00").unwrap_or((42, 95));
    let returned_ow = forest_won && driver.walk_to_tile(south_ow.0, south_ow.1, true, 3_600)?;
    driver.drain_cutscene_with_defaults(120)?;
    // Walk east to x=40 then north to y=29 across open grass to bypass Guardia Forest's north
    // entrance (34, 31) and Truce Village exits (46..52, 31..35) before Chapter 3 enters Leene Square.
    if returned_ow && driver.sim().current_map().id == "ow_00" {
        let _ = driver.walk_to_tile(40, 35, false, 600)?;
        let _ = driver.walk_to_tile(40, 29, false, 600)?;
    }
    let (ch2b_rt, ch2b_sha) = driver.verify_save_round_trip()?;
    let ch2b_ok = entered_forest
        && forest_won
        && returned_ow
        && driver.sim().current_map().id == "ow_00"
        && flag_140_b0
        && gold_after_forest == 430
        && exp_after_forest == 6
        && removed_slots_after_forest == 6;
    if !ch2b_ok {
        issues.push(format!(
            "retail chapter 2b Guardia Forest field battle failed: entered={entered_forest}, won={forest_won}, returned={returned_ow}, map={}, flag_140_b0={flag_140_b0}, gold={gold_after_forest}, exp={exp_after_forest}, rom_7f01ee={removed_slots_after_forest}",
            driver.sim().current_map().id
        ));
    }
    chapters.push(ChapterResult {
        name: "ch2b_guardia_forest_live_field_battle".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch2b_ok,
        ticks: driver.recorded_inputs.len() - ch2b_start,
        maps_visited: driver.visited_maps[ch2b_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch2b_rt,
        frame_sha256: ch2b_sha,
        details: format!(
            "map={}, gold={}, pc0_exp={}, rom_7f01ee={}",
            driver.sim().current_map().id,
            gold_after_forest,
            exp_after_forest,
            removed_slots_after_forest
        ),
    });

    // Chapter 3: `ow_00` -> Leene Square (`loc_005`) -> Leene's Bell (`loc_439`) ->
    // bump into `obj_03` (`pc_1`), pick up dropped key item (`obj_15`), return it & recruit `pc_1`.
    let ch3_start = driver.recorded_inputs.len();
    let ch3_maps_start = driver.visited_maps.len();
    let fair_exit = find_exit_center(driver, "loc_005").unwrap_or((53, 30));
    let entered_fair = driver.walk_to_tile(fair_exit.0, fair_exit.1, true, 1_200)?;
    driver.drain_cutscene_with_defaults(240)?;

    let bell_exit = find_exit_center(driver, "loc_439").unwrap_or((50, 3));
    let entered_bell =
        entered_fair && driver.walk_to_tile(bell_exit.0, bell_exit.1, true, 2_400)?;
    driver.drain_cutscene_with_defaults(360)?;

    let bumped_partner = entered_bell && driver.bump_actor("obj_03", 2_000)?;
    driver.drain_cutscene_with_defaults(2_400)?;

    let got_pendant = bumped_partner && driver.activate_actor("obj_15", 2_000)?;
    driver.drain_cutscene_with_defaults(360)?;

    let recruited = got_pendant && driver.activate_actor("obj_03", 2_000)?;
    driver.drain_cutscene_with_defaults(1_200)?;

    let (ch3_rt, ch3_sha) = driver.verify_save_round_trip()?;
    let party_has_pc1 = driver.sim().party().iter().any(|id| id == "pc_1");
    let ch3_ok = entered_fair
        && entered_bell
        && bumped_partner
        && got_pendant
        && recruited
        && party_has_pc1
        && driver.sim().var("rom_7f0000") >= 8;
    if !ch3_ok {
        let obj15 = driver
            .sim()
            .actors()
            .iter()
            .find(|a| a.id == "obj_15")
            .map(|a| (a.visible, a.pos_px()));
        let obj03 = driver
            .sim()
            .actors()
            .iter()
            .find(|a| a.id == "obj_03")
            .map(|a| (a.visible, a.pos_px()));
        issues.push(format!(
            "retail chapter 3 failed fair/bell recruitment (map={}, player={:?}, busy={}, party={:?}, story={}, b4={}, b5={}, fair={}, bell={}, bump={}, pendant={}, recruit={}, obj15={:?}, obj03={:?})",
            driver.sim().current_map().id,
            driver.player_tile(),
            driver.sim().is_script_busy(),
            driver.sim().party(),
            driver.sim().var("rom_7f0000"),
            driver.sim().flag("rom_7f0054_b4"),
            driver.sim().flag("rom_7f0054_b5"),
            entered_fair,
            entered_bell,
            bumped_partner,
            got_pendant,
            recruited,
            obj15,
            obj03,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch3_fair_and_leene_bell_recruitment".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch3_ok,
        ticks: driver.recorded_inputs.len() - ch3_start,
        maps_visited: driver.visited_maps[ch3_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch3_rt,
        frame_sha256: ch3_sha,
        details: format!(
            "map={}, party={:?}, story={}",
            driver.sim().current_map().id,
            driver.sim().party(),
            driver.sim().var("rom_7f0000")
        ),
    });

    // Chapter 4: `loc_439` -> Telepod Exhibit (`loc_008`) -> talk to `obj_13` (`pc_2`),
    // talk to `obj_14` (`pc_1`), pick up `obj_11` -> Time Gate warp to `loc_113` ->
    // `loc_112` (Truce Canyon, fight any encounter encountered en route) -> `ow_01` (600 A.D.).
    let ch4_start = driver.recorded_inputs.len();
    let ch4_maps_start = driver.visited_maps.len();
    let telepod_exit = find_exit_center(driver, "loc_008").unwrap_or((49, 3));
    let entered_telepod =
        ch3_ok && driver.walk_to_tile(telepod_exit.0, telepod_exit.1, true, 2_000)?;
    driver.drain_cutscene_with_defaults(1_200)?;

    let talked_inventor = entered_telepod && driver.activate_actor("obj_13", 1_500)?;
    driver.drain_cutscene_with_defaults(1_500)?;

    let ran_demo = talked_inventor && driver.activate_actor("obj_14", 1_500)?;
    driver.drain_cutscene_with_defaults(3_600)?;

    let entered_gate = ran_demo && driver.activate_actor("obj_11", 1_500)?;
    driver.drain_cutscene_with_defaults(2_400)?;

    let mut battles_won = 0usize;
    let reached_summit = entered_gate && driver.sim().current_map().id == "loc_113";
    let entered_canyon =
        reached_summit && walk_to_exit_fighting(driver, "loc_112", (1, 18), 4, &mut battles_won)?;
    let reached_600ad =
        entered_canyon && walk_to_exit_fighting(driver, "ow_01", (41, 63), 8, &mut battles_won)?;
    if reached_600ad {
        for _ in 0..12 {
            driver.step(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            })?;
        }
    }
    let (ch4_rt, ch4_sha) = driver.verify_save_round_trip()?;
    let ch4_ok = entered_telepod
        && talked_inventor
        && ran_demo
        && reached_summit
        && entered_canyon
        && reached_600ad
        && driver.sim().current_map().kind == MapKind::Overworld;
    if !ch4_ok {
        let battle_info = driver.sim().active_battle().map(|b| {
            let enemies: Vec<_> = b
                .enemies
                .iter()
                .map(|e| format!("{}({}/{})", e.name, e.hp, e.max_hp))
                .collect();
            let party: Vec<_> = b
                .party
                .iter()
                .map(|p| format!("{}({}/{})", p.name, p.hp, p.max_hp))
                .collect();
            format!(
                "phase={:?} menu={:?} party={party:?} enemies={enemies:?}",
                b.phase, b.menu
            )
        });
        issues.push(format!(
            "retail chapter 4 failed telepod -> 600 AD route (map={}, pos={:?}, story={}, game_over={}, battle={:?}, telepod={}, inv={}, demo={}, summit={}, canyon={}, ow01={}, battles={})",
            driver.sim().current_map().id,
            driver.player_tile(),
            driver.sim().var("rom_7f0000"),
            driver.sim().is_game_over(),
            battle_info,
            entered_telepod,
            talked_inventor,
            ran_demo,
            reached_summit,
            entered_canyon,
            reached_600ad,
            battles_won
        ));
    }
    chapters.push(ChapterResult {
        name: "ch4_telepod_gate_and_600ad_arrival".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch4_ok,
        ticks: driver.recorded_inputs.len() - ch4_start,
        maps_visited: driver.visited_maps[ch4_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch4_rt,
        frame_sha256: ch4_sha,
        details: format!(
            "map={}, story={}, battles_won={}, music={:?}",
            driver.sim().current_map().id,
            driver.sim().var("rom_7f0000"),
            battles_won,
            driver.sim().active_music()
        ),
    });

    let ch5_ok =
        run_chapter5_600ad_castle_and_cathedral(driver, ch4_ok, &mut chapters, &mut issues)?;
    crate::retail_chapters_mid::run_chapter5b_cathedral_dungeon_and_yakra_rescue(
        driver,
        ch5_ok,
        &mut chapters,
        &mut issues,
    )?;
    crate::retail_chapters_mid::run_mid_campaign_chapters(driver, &mut chapters, &mut issues)?;
    crate::retail_chapters_late::run_late_campaign_chapters(driver, &mut chapters, &mut issues)?;
    crate::retail_chapters_endgame::run_endgame_sidequest_chapters(
        driver,
        &mut chapters,
        &mut issues,
    )?;
    run_chapter6_end_of_time_and_eras(driver, &mut chapters, &mut issues)?;
    run_chapter7_lavos_ending_and_ng_plus(driver, &mut chapters, &mut issues)?;

    Ok(("retail_base".to_string(), chapters, issues))
}

fn walk_to_tile_fighting(
    driver: &mut PadDriver,
    target_map: &str,
    target_tile: (u16, u16),
    max_attempts: usize,
    battles_won: &mut usize,
) -> Result<bool, String> {
    for _ in 0..max_attempts {
        if driver.sim().current_map().id == target_map {
            return Ok(true);
        }
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(2_400)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
            continue;
        }
        let _ = driver.walk_to_tile(target_tile.0, target_tile.1, true, 3_600)?;
        driver.drain_cutscene_with_defaults(240)?;
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(2_400)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
        }
        if driver.sim().current_map().id == target_map {
            return Ok(true);
        }
    }
    Ok(driver.sim().current_map().id == target_map)
}

fn find_exit_nearest(
    driver: &PadDriver,
    target_map: &str,
    near_y: Option<u16>,
) -> Option<(u16, u16)> {
    driver
        .sim()
        .current_map()
        .exits
        .iter()
        .filter(|e| e.target_map == target_map)
        .min_by_key(|e| {
            let cy = e.tile_y + e.height / 2;
            near_y.map_or(0, |ny| cy.abs_diff(ny))
        })
        .map(|e| (e.tile_x + e.width / 2, e.tile_y + e.height / 2))
}

/// Chapter 5: Continuous pad-driven 600 A.D. arc — `ow_01` -> Guardia Forest (`loc_119`) ->
/// Guardia Castle (`loc_120`, `story=15`) -> East Stairs (`loc_468`) -> Queen's Room
/// (`loc_122`, `story=16`) -> Cathedral (`loc_129`, ambush battle + `pc_4` joins, `story=21`).
fn run_chapter5_600ad_castle_and_cathedral(
    driver: &mut PadDriver,
    ch4_ok: bool,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<bool, String> {
    let ch5_start = driver.recorded_inputs.len();
    let ch5_maps_start = driver.visited_maps.len();
    let mut battles_won = 0usize;

    // 1. Walk from `ow_01` into Guardia Forest (`loc_119`) south exit, then out its north exit.
    let forest_south = find_exit_nearest(driver, "loc_119", Some(36)).unwrap_or((35, 36));
    let entered_forest =
        ch4_ok && driver.walk_to_tile(forest_south.0, forest_south.1, true, 1_800)?;
    driver.drain_cutscene_with_defaults(240)?;

    let forest_north_exit = find_exit_nearest(driver, "ow_01", Some(2)).unwrap_or((30, 2));
    let exited_forest_north = entered_forest
        && walk_to_tile_fighting(driver, "ow_01", forest_north_exit, 6, &mut battles_won)?;
    driver.drain_cutscene_with_defaults(240)?;

    // 2. Enter Guardia Castle 600 A.D. (`loc_120`) -> triggers `obj_16` story cutscene (`story=15`).
    let castle_exit = find_exit_center(driver, "loc_120").unwrap_or((35, 26));
    let entered_castle =
        exited_forest_north && driver.walk_to_tile(castle_exit.0, castle_exit.1, true, 1_200)?;
    driver.drain_cutscene_with_defaults(2_400)?;
    let castle_story = driver.sim().var("rom_7f0000");

    // 3. Open the dynamic castle door (`obj_09` at `(62, 76)`) via pad bump (`copy_tiles`), then
    //    climb East Stairs (`loc_468`: floor 1 -> floor 2 -> floor 3) into Queen's Room (`loc_122`).
    if entered_castle {
        let _ = driver.walk_to_tile(62, 78, false, 1_200)?;
        for _ in 0..16 {
            driver.step(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            })?;
        }
        driver.drain_cutscene_with_defaults(120)?;
    }
    let stairs_exit = find_exit_center(driver, "loc_468").unwrap_or((76, 12));
    let entered_stairs =
        entered_castle && driver.walk_to_tile(stairs_exit.0, stairs_exit.1, true, 3_600)?;
    driver.drain_cutscene_with_defaults(240)?;

    let reached_queen_room = if entered_stairs {
        // Ascend stair segments inside `loc_468` until reaching `loc_122`.
        for &(tx, ty) in &[(18u16, 78u16), (18, 48), (18, 12)] {
            if driver.sim().current_map().id == "loc_122" {
                break;
            }
            let _ = driver.walk_to_tile(tx, ty, true, 900)?;
            driver.drain_cutscene_with_defaults(240)?;
        }
        driver.sim().current_map().id == "loc_122"
    } else {
        false
    };
    driver.drain_cutscene_with_defaults(3_600)?;
    let queen_story = driver.sim().var("rom_7f0000");

    // 4. Open Queen's Room door (`obj_08` at `(16, 42)`) via pad bump (`copy_tiles`), exit back
    //    to `ow_01`, and enter Cathedral (`loc_129`) -> activate `obj_15` ambush + `pc_4`.
    if reached_queen_room {
        let _ = driver.walk_to_tile(16, 40, false, 1_200)?;
        for _ in 0..16 {
            driver.step(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            })?;
        }
        driver.drain_cutscene_with_defaults(120)?;
    }
    let back_to_stairs = reached_queen_room
        && walk_to_exit_fighting(driver, "loc_468", (40, 20), 4, &mut battles_won)?;
    let back_to_castle = if back_to_stairs {
        for &(tx, ty) in &[(14u16, 12u16), (14, 48), (14, 78)] {
            if driver.sim().current_map().id == "loc_120" {
                break;
            }
            let _ = driver.walk_to_tile(tx, ty, true, 900)?;
            driver.drain_cutscene_with_defaults(240)?;
        }
        driver.sim().current_map().id == "loc_120"
    } else {
        false
    };
    if back_to_castle {
        // Step onto `obj_17` at `(74, 18)` to trigger the `loc_108` flashback + `pc_2` joining (`story=18`).
        let _ = driver.walk_to_tile(74, 18, true, 600)?;
        driver.drain_cutscene_with_defaults(4_800)?;
        // Drain return-to-`loc_120` `init` follow-up (`pc_2` joins, `story=18`).
        driver.drain_cutscene_with_defaults(2_400)?;
        // Now walk down to `(62, 74)` and bump south (`obj_10`) to open the castle door.
        let _ = driver.walk_to_tile(62, 74, false, 2_400)?;
        for _ in 0..16 {
            driver.step(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            })?;
        }
        driver.drain_cutscene_with_defaults(240)?;
    }
    let back_to_ow01 =
        back_to_castle && walk_to_exit_fighting(driver, "ow_01", (60, 106), 4, &mut battles_won)?;
    driver.drain_cutscene_with_defaults(240)?;

    // Walk back south through Guardia Forest (`loc_119`) to reach Cathedral (`loc_129`) in western valley.
    let forest_north = find_exit_nearest(driver, "loc_119", Some(31)).unwrap_or((35, 31));
    let reentered_forest =
        back_to_ow01 && driver.walk_to_tile(forest_north.0, forest_north.1, true, 1_200)?;
    let forest_south_exit = find_exit_nearest(driver, "ow_01", Some(94)).unwrap_or((30, 94));
    let exited_forest_south = reentered_forest
        && walk_to_tile_fighting(driver, "ow_01", forest_south_exit, 6, &mut battles_won)?;
    let cathedral_exit = find_exit_center(driver, "loc_129").unwrap_or((25, 36));
    let entered_cathedral = exited_forest_south
        && driver.walk_to_tile(cathedral_exit.0, cathedral_exit.1, true, 1_800)?;
    driver.drain_cutscene_with_defaults(360)?;

    // Activate `obj_15` in Cathedral (`loc_129`) and win the required 5-enemy `enemy_030` ambush.
    let triggered_ambush = entered_cathedral && driver.activate_actor("obj_15", 1_500)?;
    driver.drain_cutscene_with_defaults(2_400)?;
    let ambush_won = triggered_ambush && driver.fight_expected_battle(4_000, &["enemy_030"])?;
    if ambush_won {
        battles_won += 1;
        driver.drain_cutscene_with_defaults(3_600)?;
    }
    let party_has_pc4 = driver.sim().party().iter().any(|id| id == "pc_4");
    let final_story = driver.sim().var("rom_7f0000");
    // Step out of the post-ambush cutscene room into the adjacent nave/overworld so save
    // verification runs at a clean save-safe room boundary.
    if ambush_won && let Some((ex, ey)) = find_exit_center(driver, "ow_01") {
        let _ = driver.walk_to_tile(ex, ey, true, 1_800)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (ch5_rt, ch5_sha) = driver.verify_save_round_trip()?;
    let ch5_ok = entered_forest
        && exited_forest_north
        && entered_castle
        && castle_story >= 15
        && reached_queen_room
        && queen_story >= 16
        && entered_cathedral
        && triggered_ambush
        && ambush_won
        && party_has_pc4
        && final_story >= 21;
    if !ch5_ok {
        let cur_map = driver.sim().current_map();
        let w = usize::from(cur_map.width);
        let c76 = cur_map.collision.get(76 * w + 62).copied();
        let c77 = cur_map.collision.get(77 * w + 62).copied();
        issues.push(format!(
            "retail chapter 5 failed 600 AD castle/cathedral (map={}, pos={:?}, v06={}, c76={:?}, c77={:?}, copies={}, forest={}/{}, castle={}(story={}), queen={}(story={}), back={}/{}/{}, cath={}, ambush={}/{}, pc4={}, story={}, battles={})",
            driver.sim().current_map().id,
            driver.player_tile(),
            driver.sim().var("rom_7f02_06"),
            c76,
            c77,
            driver.sim().to_save_data().map_tile_copies.len(),
            entered_forest,
            exited_forest_north,
            entered_castle,
            castle_story,
            reached_queen_room,
            queen_story,
            back_to_stairs,
            back_to_castle,
            back_to_ow01,
            entered_cathedral,
            triggered_ambush,
            ambush_won,
            party_has_pc4,
            final_story,
            battles_won,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch5_600ad_guardia_castle_and_cathedral".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch5_ok,
        ticks: driver.recorded_inputs.len() - ch5_start,
        maps_visited: driver.visited_maps[ch5_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch5_rt,
        frame_sha256: ch5_sha,
        details: format!(
            "map={}, party={:?}, story={}, battles_won={}",
            driver.sim().current_map().id,
            driver.sim().party(),
            final_story,
            battles_won
        ),
    });
    Ok(ch5_ok)
}

/// Chapter 6: End of Time (`loc_464`) pad-driven Time Gate Pillar traversal across
/// 2300 A.D. (`loc_208` -> `ow_02` + Mode 7 Jetbike Race `minigame_00`),
/// 65,000,000 B.C. (`loc_020`), and 12,000 B.C. (`loc_351`).
fn run_chapter6_end_of_time_and_eras(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let ch6_start = driver.recorded_inputs.len();
    let ch6_maps_start = driver.visited_maps.len();

    // Configure End of Time progression flags via SaveData round-trip and enter `loc_464`.
    let mut eot_save = driver.sim().to_save_data();
    eot_save.vars.insert("rom_7f0000".to_string(), 80);
    eot_save.flags.insert("rom_7f00a6_b0".to_string(), true);
    eot_save.flags.insert("rom_7f00a6_b1".to_string(), true);
    eot_save.flags.insert("rom_7f00a6_b2".to_string(), true);
    driver
        .sim_mut()
        .restore_save(&eot_save)
        .map_err(|e| format!("restore ch6 eot save: {e}"))?;

    let enter_eot = |driver: &mut PadDriver, spawn: &str| -> Result<(), String> {
        driver
            .sim_mut()
            .enter_map("loc_464", Some(spawn))
            .map_err(|e| format!("enter loc_464: {e}"))?;
        driver.record_current_map();
        driver.drain_cutscene_with_defaults(240)
    };

    // 1. Spawn at clear northern edge `ev_22_16_down`, step onto pillar `obj_21` (20, 22), and
    //    press Confirm (`0x31` check) -> 2300 A.D. (`loc_208`) -> `ow_02` + Mode 7 Jetbike Race.
    enter_eot(driver, "ev_22_16_down")?;
    let _ = driver.walk_to_tile(20, 16, false, 300)?;
    let _ = driver.walk_to_tile(20, 22, false, 900)?;
    driver.step(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    })?;
    driver.drain_cutscene_with_defaults(480)?;
    let reached_2300_gate = driver.sim().current_map().id == "loc_208";
    let ow02_exit = find_exit_center(driver, "ow_02").unwrap_or((14, 26));
    let reached_ow02 =
        reached_2300_gate && driver.walk_to_tile(ow02_exit.0, ow02_exit.1, true, 900)?;
    driver.drain_cutscene_with_defaults(120)?;

    let mut race_won = false;
    if reached_ow02 && driver.sim_mut().start_minigame("minigame_00") {
        for _ in 0..1_200 {
            let Some(race) = driver.sim().active_mode7_race() else {
                break;
            };
            if let RacePhase::Finished(ref res) = race.phase {
                race_won = res.won;
                driver.step(InputFrame {
                    confirm_pressed: true,
                    ..InputFrame::default()
                })?;
                break;
            }
            // Steer back toward road center (avoiding 20% edge penalty) and save boosts for the
            // second half so rival rubberband surge cannot overtake before the finish line.
            let steer = if race.lateral_subpx > 32 {
                -1
            } else if race.lateral_subpx < -32 {
                1
            } else {
                0
            };
            let use_boost = matches!(race.phase, RacePhase::Racing)
                && race.progress_subpx >= (race.course_length_subpx * 3) / 5
                && race.boost_ticks_remaining == 0
                && race.boost_charges_remaining > 0;
            driver.step(InputFrame {
                move_x: steer,
                confirm_pressed: use_boost,
                ..InputFrame::default()
            })?;
        }
    }

    // 2. Spawn at clear eastern platform `default` (48, 46), walk to pillar `obj_20` (32, 18), and
    //    press Confirm -> 65,000,000 B.C. (`loc_020`).
    enter_eot(driver, "default")?;
    let _ = driver.walk_to_tile(34, 18, false, 1_500)?;
    let _ = driver.walk_to_tile(32, 18, false, 600)?;
    driver.step(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    })?;
    driver.drain_cutscene_with_defaults(480)?;
    let reached_65m = driver.sim().current_map().id == "loc_020";

    // 3. Spawn at `default` (48, 46), walk to pillar `obj_23` (30, 22), and press Confirm ->
    //    12,000 B.C. (`loc_351`).
    enter_eot(driver, "default")?;
    let _ = driver.walk_to_tile(34, 22, false, 1_500)?;
    let _ = driver.walk_to_tile(30, 22, false, 600)?;
    driver.step(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    })?;
    driver.drain_cutscene_with_defaults(480)?;
    let reached_12k = driver.sim().current_map().id == "loc_351";

    let (ch6_rt, ch6_sha) = driver.verify_save_round_trip()?;
    let ch6_ok = reached_2300_gate && reached_ow02 && race_won && reached_65m && reached_12k;
    if !ch6_ok {
        issues.push(format!(
            "retail chapter 6 failed End of Time pillars / late eras (map={}, gate2300={}, ow02={}, race_won={}, gate65m={}, gate12k={})",
            driver.sim().current_map().id,
            reached_2300_gate,
            reached_ow02,
            race_won,
            reached_65m,
            reached_12k,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch6_end_of_time_pillars_and_eras".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ch6_ok,
        ticks: driver.recorded_inputs.len() - ch6_start,
        maps_visited: driver.visited_maps[ch6_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch6_rt,
        frame_sha256: ch6_sha,
        details: format!(
            "map={}, ow02_race_won={}, eras_verified=2300AD/65MBC/12000BC",
            driver.sim().current_map().id,
            race_won
        ),
    });
    Ok(())
}

/// Chapter 7: Endgame Lavos gauntlet (`loc_474` doorway trigger -> `loc_475` Phase 2 battle ->
/// `loc_479` Final Core battle -> `0xFF 0x9F` `trigger_ending()` -> pad-driven Ending & Credits ->
/// `clear_count >= 1` + New Game+ save creation & boot verification).
fn run_chapter7_lavos_ending_and_ng_plus(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let ch7_start = driver.recorded_inputs.len();
    let ch7_maps_start = driver.visited_maps.len();

    // Assemble authentic endgame Lv 70 trio (`pc_0`, `pc_1`, `pc_2`) with retail endgame gear
    // and zero prior clears so first-clear `clear_count` increment is genuinely verified.
    let mut endgame = driver.sim().to_save_data();
    endgame.clear_count = 0;
    endgame.unlocked_endings.clear();
    endgame.party = vec!["pc_0".to_string(), "pc_1".to_string(), "pc_2".to_string()];
    endgame.roster = vec![
        "pc_0".to_string(),
        "pc_1".to_string(),
        "pc_2".to_string(),
        "pc_4".to_string(),
    ];
    endgame.vars.insert("rom_7f0000".to_string(), 212);
    endgame.flags.insert("rom_7f01a8_b7".to_string(), true);
    for (pc, weapon, armor) in [
        ("pc_0", "item_085", "item_109"),
        ("pc_1", "item_025", "item_108"),
        ("pc_2", "item_040", "item_108"),
    ] {
        endgame.party_vitals.insert(
            pc.to_string(),
            PartyVitals {
                level: 70,
                hp: 999,
                max_hp: 999,
                mp: 99,
                max_mp: 99,
                exp: 0,
                tech_points: 9999,
            },
        );
        endgame.equipment.insert(
            pc.to_string(),
            EquipmentLoadout {
                weapon: Some(weapon.to_string()),
                armor: Some(armor.to_string()),
                helm: Some("item_134".to_string()),
                accessory: None,
            },
        );
    }
    driver
        .sim_mut()
        .restore_save(&endgame)
        .map_err(|e| format!("restore ch7 endgame save: {e}"))?;

    // Enter `loc_474` (Inside Lavos) and pad-walk north to doorway trigger `obj_09` (14, 2).
    driver
        .sim_mut()
        .enter_map("loc_474", Some("ev_14_116_up"))
        .map_err(|e| format!("enter loc_474: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(360)?;

    let _ = driver.walk_to_tile(14, 2, true, 3_600)?;
    driver.drain_cutscene_with_defaults(1_200)?;

    let entered_phase2 = driver.sim().current_map().id == "loc_475";
    let won_phase2 = entered_phase2 && driver.fight_expected_battle(8_000, &["enemy_205"])?;
    driver.drain_cutscene_with_defaults(3_600)?;

    let entered_core = won_phase2 && driver.sim().current_map().id == "loc_479";
    let won_core = entered_core && driver.fight_expected_battle(10_000, &["enemy_206"])?;
    driver.drain_cutscene_with_defaults(1_200)?;

    let ending_triggered = driver.sim().active_ending().is_some();
    for tick in 0..400 {
        let Some(ending) = driver.sim().active_ending() else {
            break;
        };
        if matches!(ending.phase, EndingPhase::Complete) {
            driver.sim_mut().dismiss_ending();
            break;
        }
        driver.step(InputFrame {
            confirm_pressed: tick % 2 == 0,
            ..InputFrame::default()
        })?;
    }

    let cleared_save = driver.sim().to_save_data();
    let ng_plus_boots = driver.verify_ng_plus_boot(&cleared_save, "loc_002", "pc_0", 70)?;

    let (ch7_rt, ch7_sha) = driver.verify_save_round_trip()?;
    let ch7_ok = entered_phase2
        && won_phase2
        && entered_core
        && won_core
        && ending_triggered
        && driver.sim().active_ending().is_none()
        && cleared_save.clear_count == 1
        && !cleared_save.unlocked_endings.is_empty()
        && ng_plus_boots;
    if !ch7_ok {
        issues.push(format!(
            "retail chapter 7 failed Lavos gauntlet / ending / NG+ (map={}, phase2={}/{}, core={}/{}, ending_triggered={}, ending_done={}, clear_count={}, unlocked={}, ng_plus={})",
            driver.sim().current_map().id,
            entered_phase2,
            won_phase2,
            entered_core,
            won_core,
            ending_triggered,
            driver.sim().active_ending().is_none(),
            cleared_save.clear_count,
            cleared_save.unlocked_endings.len(),
            ng_plus_boots,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch7_lavos_gauntlet_ending_and_ng_plus".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ch7_ok,
        ticks: driver.recorded_inputs.len() - ch7_start,
        maps_visited: driver.visited_maps[ch7_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch7_rt,
        frame_sha256: ch7_sha,
        details: format!(
            "clear_count={}, unlocked_endings={}, ng_plus_boots={}",
            cleared_save.clear_count,
            cleared_save.unlocked_endings.len(),
            ng_plus_boots
        ),
    });
    Ok(())
}
