//! Pad-driven retail US v1.0 chapter playthroughs (Opening -> Millennial Fair ->
//! Leene's Bell / Marle recruitment -> Telepod Exhibit -> Time Gate -> 600 A.D. Truce Canyon
//! & 600 A.D. Overworld).

use pendulum_core::InputFrame;
use pendulum_schema::MapKind;

use crate::campaign_runner::{ChapterResult, PadDriver};

fn find_exit_center(driver: &PadDriver, target_map: &str) -> Option<(u16, u16)> {
    driver
        .sim()
        .current_map()
        .exits
        .iter()
        .find(|e| e.target_map == target_map)
        .map(|e| (e.tile_x + e.width / 2, e.tile_y + e.height / 2))
}

fn walk_to_exit_fighting(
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

    Ok(("retail_base".to_string(), chapters, issues))
}
