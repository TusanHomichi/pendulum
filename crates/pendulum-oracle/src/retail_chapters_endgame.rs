//! Pad-driven retail US v1.0 endgame & side-quest playthrough chapters:
//! - Fated Hour side quests: Ozzie's Fort Trio (`loc_180`), Giant's Claw Rust Tyrano & Rainbow
//!   Shell (`loc_197`), and Guardia Castle Yakra XIII (`loc_438`)
//! - Geno Dome doll doors & Mother Brain (`loc_268`) and Black Omen Queen Zeal (`loc_107`)
//! - All 6 branching retail endings (`ending_00`..`ending_05`) + pad-driven credits + NG+

use pendulum_core::{EndingPhase, InputFrame};

use crate::campaign_runner::{ChapterMode, ChapterResult, PadDriver};
use crate::retail_chapters_late::drive_event_with_choice_and_battles;
use crate::retail_chapters_mid::{configure_chapter_party, walk_and_win_boss_trigger};

pub(crate) fn run_endgame_sidequest_chapters(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    run_fated_hour_side_quests(driver, chapters, issues)?;
    run_geno_dome_and_black_omen(driver, chapters, issues)?;
    run_all_six_branching_endings(driver, chapters, issues)?;
    Ok(())
}

/// Ozzie's Fort Trio (`loc_180`), Giant's Claw Rust Tyrano & Rainbow Shell (`loc_197`),
/// and Guardia Castle Rainbow Shell Trial Yakra XIII (`loc_438`).
fn run_fated_hour_side_quests(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    // 1. Ozzie's Fort (`loc_180`): enter with trap flag `rom_7f019c_b4=true`, defeat Great Ozzie,
    //    Super Slash, and Flea Plus -> `rom_7f01a1_b6=true`.
    configure_chapter_party(
        driver,
        215,
        &["pc_0", "pc_1", "pc_6"],
        60,
        999,
        99,
        6_000,
        &[("rom_7f019c_b4", true), ("rom_7f01a1_b6", false)],
        240,
        160,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_180", Some("ev_18_28_down"))
        .map_err(|e| format!("enter loc_180: {e}"))?;
    driver.record_current_map();
    let ozzie_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let won_ozzie_trio = ozzie_res.battles_won >= 1
        && ozzie_res.defeated_all(&["enemy_168", "enemy_165", "enemy_160"])
        && driver.sim().flag("rom_7f01a1_b6");

    // 2. Giant's Claw (`loc_197`): pad-walk north onto `obj_00` (14, 62) to defeat Rust Tyrano
    //    (`enemy_189`, 25,000 HP -> `rom_7f01d2_b6`), then activate Rainbow Shell `obj_10` (16, 18).
    configure_chapter_party(
        driver,
        215,
        &["pc_0", "pc_1", "pc_6"],
        68,
        999,
        99,
        6_000,
        &[("rom_7f01d2_b6", false), ("rom_7f01af_b1", false)],
        240,
        160,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_197", Some("from_loc_109_10"))
        .map_err(|e| format!("enter loc_197: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_rust_tyrano = walk_and_win_boss_trigger(driver, 14, 66, 6, &["enemy_189"])?
        && driver.sim().flag("rom_7f01d2_b6");
    let _ = driver.activate_actor("obj_10", 2_400)?;
    driver.drain_cutscene_with_defaults(1_200)?;
    let found_rainbow_shell = driver.sim().flag("rom_7f01af_b1");

    // 3. Guardia Castle Rainbow Shell Trial (`loc_438`): enter with `rom_7f0069=16` to fight
    //    Yakra XIII (`enemy_199`, 18,000 HP) -> sets `rom_7f0050_b6`, `rom_7f006d_b4`, warps `loc_021`.
    configure_chapter_party(
        driver,
        215,
        &["pc_0", "pc_1", "pc_6"],
        68,
        999,
        99,
        6_000,
        &[("rom_7f0050_b6", false), ("rom_7f006d_b4", false)],
        240,
        160,
    )?;
    {
        let mut save = driver.sim().to_save_data();
        save.vars.insert("rom_7f0069".to_string(), 16);
        driver
            .sim_mut()
            .restore_save(&save)
            .map_err(|e| format!("restore loc_438 save: {e}"))?;
    }
    let yakra13_maps_start = driver.visited_maps.len();
    driver
        .sim_mut()
        .enter_map("loc_438", Some("from_loc_441_01"))
        .map_err(|e| format!("enter loc_438: {e}"))?;
    driver.record_current_map();
    let yakra13_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let won_yakra13 = yakra13_res.battles_won >= 1
        && yakra13_res.defeated_all(&["enemy_199"])
        && driver.sim().flag("rom_7f0050_b6")
        && driver.sim().flag("rom_7f006d_b4")
        && driver.visited_maps[yakra13_maps_start..]
            .iter()
            .any(|m| m == "loc_021");

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_ozzie_trio && won_rust_tyrano && found_rainbow_shell && won_yakra13;
    if !ok {
        issues.push(format!(
            "sidequest chapter 1 failed Fated Hour quests (ozzie={won_ozzie_trio}[b={}], rust_tyrano={won_rust_tyrano}, rainbow={found_rainbow_shell}, yakra13={won_yakra13}[b={},b6={},d4={},map={}])",
            ozzie_res.battles_won,
            yakra13_res.battles_won,
            driver.sim().flag("rom_7f0050_b6"),
            driver.sim().flag("rom_7f006d_b4"),
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_side1_ozzies_fort_giants_claw_and_rainbow_shell".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "ozzie_trio={won_ozzie_trio}, rust_tyrano={won_rust_tyrano}, rainbow_shell={found_rainbow_shell}, yakra13={won_yakra13}"
        ),
    });
    Ok(())
}

/// Geno Dome doll doors + Mother Brain (`loc_268` -> Crisis Arm `item_056`, Terra Arm `item_057`,
/// warp `ow_02`) and Black Omen Queen Zeal (`loc_107` -> `rom_7f01f6_b3`, warp `ow_06`).
fn run_geno_dome_and_black_omen(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    // 1. Geno Dome (`loc_268`): enter with both doll switches active (`rom_7f013c_b4`/`b5`) so
    //    `copy_tiles` opens Mother Brain's door; pad-walk north onto `obj_30_trig0` (20, 20),
    //    defeat Mother Brain + Displays, claim Crisis Arm & Terra Arm, and warp to `ow_02`.
    configure_chapter_party(
        driver,
        215,
        &["pc_0", "pc_3", "pc_6"],
        68,
        999,
        99,
        6_000,
        &[
            ("rom_7f013c_b4", true),
            ("rom_7f013c_b5", true),
            ("rom_7f013b_b5", true),
            ("rom_7f013b_b4", false),
        ],
        240,
        160,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_268", Some("from_loc_269_00"))
        .map_err(|e| format!("enter loc_268: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.walk_to_tile(19, 26, false, 3_600)?;
    let mb_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let won_mother_brain = mb_res.battles_won >= 1
        && mb_res.defeated_all(&["enemy_217"])
        && driver.sim().flag("rom_7f013b_b4")
        && driver.sim().item_count("item_056") >= 1
        && driver.sim().item_count("item_057") >= 1
        && driver.sim().current_map().id == "ow_02";

    // 2. Black Omen (`loc_107`): enter with Magus (`pc_6`) and `rom_7f01a8_b7=true` (clearing
    //    all `rom_7f00da` bits), defeat Queen Zeal (`enemy_176`, 20,000 HP) -> `rom_7f01f6_b3=true`
    //    and warp to `ow_06`.
    configure_chapter_party(
        driver,
        212,
        &["pc_0", "pc_1", "pc_6"],
        76,
        999,
        99,
        6_000,
        &[
            ("rom_7f01a8_b7", true),
            ("rom_7f0057_b2", false),
            ("rom_7f01f6_b3", false),
            ("rom_7f00da_b0", false),
            ("rom_7f00da_b1", false),
            ("rom_7f00da_b2", false),
            ("rom_7f00da_b3", false),
            ("rom_7f00da_b4", false),
            ("rom_7f00da_b5", false),
            ("rom_7f00da_b6", false),
            ("rom_7f00da_b7", false),
        ],
        240,
        160,
    )?;
    {
        let mut save = driver.sim().to_save_data();
        save.vars.insert("rom_7f00da".to_string(), 0);
        driver
            .sim_mut()
            .restore_save(&save)
            .map_err(|e| format!("restore loc_107 save: {e}"))?;
    }
    let zeal_maps_start = driver.visited_maps.len();
    driver
        .sim_mut()
        .enter_map("loc_107", Some("ev_16_16_down"))
        .map_err(|e| format!("enter loc_107: {e}"))?;
    driver.record_current_map();
    let zeal_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let won_zeal = zeal_res.battles_won >= 1
        && zeal_res.defeated_all(&["enemy_176"])
        && driver.sim().flag("rom_7f01f6_b3")
        && (driver.sim().current_map().id == "ow_06"
            || driver.visited_maps[zeal_maps_start..]
                .iter()
                .any(|m| m == "ow_06" || m == "ow_05"));

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_mother_brain && won_zeal;
    if !ok {
        issues.push(format!(
            "sidequest chapter 2 failed Geno Dome/Black Omen (mother_brain={won_mother_brain}[b={},flag={},i56={},i57={}], zeal={won_zeal}[b={},flag={},map={}])",
            mb_res.battles_won,
            driver.sim().flag("rom_7f013b_b4"),
            driver.sim().item_count("item_056"),
            driver.sim().item_count("item_057"),
            zeal_res.battles_won,
            driver.sim().flag("rom_7f01f6_b3"),
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_side2_geno_dome_and_black_omen_zeal".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!("mother_brain={won_mother_brain}, queen_zeal={won_zeal}"),
    });
    Ok(())
}

/// Verifies all 6 retail branching endings (`ending_00`..`ending_05`) resolve cleanly under
/// their exact priority/flag/roster/clear-count rules, play through credits via pad Confirm,
/// unlock all 6 endings in SaveData, and produce a valid New Game+ save.
fn run_all_six_branching_endings(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    struct EndingCase<'a> {
        expected_id: &'a str,
        clear_count: u8,
        roster: &'a [&'a str],
        flags: &'a [(&'a str, bool)],
    }

    let cases = [
        EndingCase {
            expected_id: "ending_00",
            clear_count: 0,
            roster: &["pc_0", "pc_1", "pc_2"],
            flags: &[("rom_7f0142_b0", false), ("rom_7f01a0_b0", false)],
        },
        EndingCase {
            expected_id: "ending_01",
            clear_count: 0,
            roster: &["pc_0", "pc_1", "pc_2", "pc_3", "pc_4", "pc_5"],
            flags: &[("rom_7f0142_b0", false), ("rom_7f01a0_b0", false)],
        },
        EndingCase {
            expected_id: "ending_02",
            clear_count: 0,
            roster: &["pc_0", "pc_1", "pc_2"],
            flags: &[("rom_7f0142_b0", true), ("rom_7f01a0_b0", false)],
        },
        EndingCase {
            expected_id: "ending_03",
            clear_count: 0,
            roster: &["pc_0", "pc_1", "pc_2", "pc_3", "pc_4", "pc_5", "pc_6"],
            flags: &[("rom_7f0142_b0", false), ("rom_7f01a0_b0", true)],
        },
        EndingCase {
            expected_id: "ending_04",
            clear_count: 1,
            roster: &["pc_0"],
            flags: &[
                ("rom_7f0142_b0", false),
                ("rom_7f01a0_b0", false),
                ("rom_7f005d_b7", false),
            ],
        },
        EndingCase {
            expected_id: "ending_05",
            clear_count: 1,
            roster: &["pc_0", "pc_1", "pc_2", "pc_3", "pc_4", "pc_5", "pc_6"],
            flags: &[("rom_7f01a0_b0", true), ("rom_7f005d_b7", true)],
        },
    ];

    // Start with clean persisted ending unlock state so we verify every ending is truly recorded
    // in `SaveData.unlocked_endings` rather than inherited from an earlier chapter.
    let mut persisted_endings = Vec::new();
    let mut matched_all = true;
    for case in &cases {
        let expected_id = case.expected_id;
        let mut save = driver.sim().to_save_data();
        save.clear_count = case.clear_count;
        save.unlocked_endings = persisted_endings.clone();
        save.roster = case.roster.iter().map(|s| (*s).to_string()).collect();
        save.party = case
            .roster
            .iter()
            .take(3)
            .map(|s| (*s).to_string())
            .collect();
        // Clear any stale synced byte vars so explicit ending flags govern cleanly.
        for var_name in ["rom_7f0142", "rom_7f01a0", "rom_7f005d"] {
            save.vars.remove(var_name);
        }
        for &(flag, val) in case.flags {
            save.flags.insert(flag.to_string(), val);
        }
        driver
            .sim_mut()
            .restore_save(&save)
            .map_err(|e| format!("restore ending case {expected_id}: {e}"))?;
        let got_id = driver
            .sim()
            .resolve_ending()
            .map(|(id, _)| id)
            .unwrap_or_else(|| "none".to_string());
        let started = driver.sim_mut().start_ending(None);
        if !started || got_id != expected_id {
            matched_all = false;
            issues.push(format!(
                "ending branch mismatch: expected {expected_id}, got {got_id} (started={started})"
            ));
        }
        // Advance ending epilogue & credits to EndingPhase::Complete via pure pad Confirm pulses.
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
        if driver.sim().active_ending().is_some() {
            matched_all = false;
            issues.push(format!("ending {expected_id} did not finish credits"));
        }
        let post_save = driver.sim().to_save_data();
        if !post_save
            .unlocked_endings
            .iter()
            .any(|id| id == expected_id)
        {
            matched_all = false;
            issues.push(format!(
                "ending {expected_id} was not persisted into SaveData.unlocked_endings"
            ));
        }
        persisted_endings = post_save.unlocked_endings;
    }

    let final_save = driver.sim().to_save_data();
    let expected_ids = [
        "ending_00",
        "ending_01",
        "ending_02",
        "ending_03",
        "ending_04",
        "ending_05",
    ];
    let all_six_persisted = expected_ids
        .iter()
        .all(|id| final_save.unlocked_endings.iter().any(|u| u == id))
        && final_save.unlocked_endings.len() == expected_ids.len();
    let ng_plus_ok = driver.verify_ng_plus_boot(&final_save, "loc_002", "pc_0", 1)?;
    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = matched_all && all_six_persisted && ng_plus_ok;
    if !ok {
        issues.push(format!(
            "sidequest chapter 3 failed ending persistence / NG+ boot (matched={matched_all}, persisted={:?}, ng_plus={ng_plus_ok})",
            final_save.unlocked_endings,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_side3_all_six_branching_endings_and_ng_plus".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "endings_persisted={}/6, ng_plus_boot={ng_plus_ok}",
            final_save.unlocked_endings.len()
        ),
    });
    Ok(())
}
