//! Pad-driven retail US v1.0 late-campaign playthrough chapters:
//! - Denadoro Mts. Masa & Mune / Masamune (`loc_151`) and 65M B.C. Ayla / Nizbel (`loc_275`, `loc_289`)
//! - Magus's Castle Slash (`loc_169`), Flea (`loc_173`), and Magus Barrier Change (`loc_172`)
//! - Tyrano Lair Nizbel II & Black Tyrano (`loc_304`, `loc_301`), Zeal Dalton Plus (`loc_377`),
//!   and North Cape Magus recruitment (`pc_6`) & duel (`enemy_250`) (`loc_428`)

use std::collections::BTreeSet;

use pendulum_core::InputFrame;

use crate::campaign_runner::{ChapterMode, ChapterResult, PadDriver};
use crate::retail_chapters_mid::{configure_chapter_party, walk_and_win_boss_trigger};

/// Observed battle outcomes from [`drive_event_with_choice_and_battles`].
#[derive(Debug, Default)]
pub(crate) struct EventBattleOutcome {
    pub(crate) battles_won: usize,
    pub(crate) enemies_defeated: BTreeSet<String>,
}

impl EventBattleOutcome {
    pub(crate) fn defeated_all(&self, required: &[&str]) -> bool {
        required
            .iter()
            .all(|id| self.enemies_defeated.contains(*id))
    }
}

/// Formats a compact diagnostic string for an active battle (if any) on failure.
fn active_battle_summary(driver: &PadDriver) -> String {
    let Some(b) = driver.sim().active_battle() else {
        return "none".to_string();
    };
    let party: Vec<String> = b
        .party
        .iter()
        .map(|c| format!("{}:{}/{}hp/{}mp", c.def_id, c.hp, c.max_hp, c.mp))
        .collect();
    let enemies: Vec<String> = b
        .enemies
        .iter()
        .map(|e| {
            format!(
                "{}:{}/{}hp/d{}/md{}",
                e.def_id, e.hp, e.max_hp, e.defense, e.magic_defense
            )
        })
        .collect();
    format!(
        "phase={:?},menu={:?},party=[{}],enemies=[{}]",
        b.phase,
        b.menu,
        party.join(","),
        enemies.join(",")
    )
}

/// Helper: advances dialogue/cutscene until either idle, an active battle, or an active choice,
/// picking `choice_idx` whenever a choice prompt opens and fighting any battle that starts while
/// recording the enemy IDs observed in every won encounter.
pub(crate) fn drive_event_with_choice_and_battles(
    driver: &mut PadDriver,
    choice_idx: usize,
    max_rounds: usize,
) -> Result<EventBattleOutcome, String> {
    let mut outcome = EventBattleOutcome::default();
    for _ in 0..max_rounds {
        for tick in 0..800 {
            if let Some(battle) = driver.sim().active_battle() {
                let enemy_ids: Vec<String> =
                    battle.enemies.iter().map(|e| e.def_id.clone()).collect();
                if !driver.fight_active_battle(24_000)? {
                    return Ok(outcome);
                }
                outcome.battles_won += 1;
                outcome.enemies_defeated.extend(enemy_ids);
                break;
            }
            if driver.sim().active_choice().is_some() {
                let _ = driver.pick_choice(choice_idx)?;
                break;
            }
            if !driver.sim().is_script_busy()
                && driver.sim().active_dialogue().is_none()
                && driver.sim().active_special_screen().is_none()
            {
                return Ok(outcome);
            }
            driver.step(InputFrame {
                confirm_pressed: tick % 2 == 0,
                ..InputFrame::default()
            })?;
        }
    }
    Ok(outcome)
}

pub(crate) fn run_late_campaign_chapters(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    run_denadoro_and_65mbc(driver, chapters, issues)?;
    run_magus_castle(driver, chapters, issues)?;
    run_tyrano_and_zeal(driver, chapters, issues)?;
    Ok(())
}

/// Denadoro Mts. Masa & Mune + Masamune (`loc_151` -> `item_080` & `story=96`),
/// 65M B.C. Ayla recruitment (`loc_275` -> `pc_5`), and Reptite Lair Azala & Nizbel (`loc_289`).
fn run_denadoro_and_65mbc(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    // 1. Denadoro Mts. (`loc_151`): walk north onto `obj_11` (16, 18), pick "Yes", defeat
    //    Masa & Mune + Masamune (`rom_7f00f3_b5`), then touch `obj_10` (16, 12) for Broken Blade.
    configure_chapter_party(
        driver,
        93,
        &["pc_0", "pc_1", "pc_2"],
        32,
        700,
        99,
        1_200,
        &[("rom_7f00f3_b5", false)],
        90,
        75,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_151", Some("from_loc_143_03"))
        .map_err(|e| format!("enter loc_151: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.walk_to_tile(16, 18, false, 1_800)?;
    let masa_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let masa_defeated = masa_res.battles_won >= 2
        && masa_res.defeated_all(&["enemy_151", "enemy_152", "enemy_153"])
        && driver.sim().flag("rom_7f00f3_b5");
    // Now walk up column x=17 (clear of `obj_11` at 16,18 and `obj_16` at 14,13) to bump `obj_10`.
    let _ = driver.walk_to_tile(17, 13, false, 1_800)?;
    let _ = driver.bump_actor("obj_10", 1_800)?;
    driver.drain_cutscene_with_defaults(2_400)?;
    let got_masamune_blade = driver.sim().item_count("item_080") >= 1
        && driver.sim().var("rom_7f0000") >= 96
        && driver.sim().current_map().id == "ow_01";

    // 2. 65M B.C. Dactyl Nest Summit (`loc_295`): story=142 triggers Ayla joining (`pc_5`, `story=144`).
    configure_chapter_party(
        driver,
        142,
        &["pc_0", "pc_1", "pc_2"],
        30,
        660,
        99,
        1_000,
        &[("rom_7f0160_b4", false)],
        85,
        70,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_295", None)
        .map_err(|e| format!("enter loc_295: {e}"))?;
    driver.record_current_map();
    let _ = drive_event_with_choice_and_battles(driver, 0, 10)?;
    let ayla_joined =
        driver.sim().party().iter().any(|p| p == "pc_5") && driver.sim().var("rom_7f0000") >= 144;

    // 3. Reptite Lair (`loc_289`): walk north to `obj_00` (14, 42) and defeat Azala & Nizbel
    //    (Crono zaps Nizbel with Lightning to drop Defense 252->127 while Marle heals).
    configure_chapter_party(
        driver,
        123,
        &["pc_0", "pc_1", "pc_5"],
        34,
        760,
        99,
        1_500,
        &[],
        105,
        85,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_289", Some("from_loc_288_01"))
        .map_err(|e| format!("enter loc_289: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.walk_to_tile(14, 42, false, 1_800)?;
    let nizbel_res = drive_event_with_choice_and_battles(driver, 0, 10)?;
    let nizbel_dbg = active_battle_summary(driver);
    let won_nizbel = nizbel_res.battles_won >= 1
        && nizbel_res.defeated_all(&["enemy_155"])
        && driver.sim().var("rom_7f0000") >= 124
        && driver.sim().current_map().id == "loc_275";

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = masa_defeated && got_masamune_blade && ayla_joined && won_nizbel;
    if !ok {
        issues.push(format!(
            "late chapter 1 failed Denadoro/65MBC (masa={masa_defeated}[battles={},flag={}], blade={got_masamune_blade}[item80={}], ayla={ayla_joined}, nizbel={won_nizbel}[battles={},story={},map={},b={nizbel_dbg}])",
            masa_res.battles_won,
            driver.sim().flag("rom_7f00f3_b5"),
            driver.sim().item_count("item_080"),
            nizbel_res.battles_won,
            driver.sim().var("rom_7f0000"),
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_late1_denadoro_masamune_and_65mbc_ayla_nizbel".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "masa_mune={masa_defeated}, blade={got_masamune_blade}, ayla={ayla_joined}, nizbel={won_nizbel}"
        ),
    });
    Ok(())
}

/// Magus's Castle: Slash (`loc_169`), Flea (`loc_173`), and Magus with Barrier Change (`loc_172`).
fn run_magus_castle(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    // 1. Slash (`loc_169`): walk north and activate solid `obj_09` (Phase 1 -> `rom_7f00a3_b6`),
    //    then activate `obj_11` (Phase 2 Armed Slash -> `rom_7f00a3_b2`).
    configure_chapter_party(
        driver,
        134,
        &["pc_0", "pc_2", "pc_4"],
        36,
        780,
        99,
        1_800,
        &[
            ("rom_7f00a3_b1", true),
            ("rom_7f00a3_b6", false),
            ("rom_7f00a3_b2", false),
        ],
        115,
        92,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_169", Some("from_loc_469_01"))
        .map_err(|e| format!("enter loc_169: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.activate_actor("obj_09", 1_800)?;
    let slash_p1 = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let _ = driver.activate_actor("obj_11", 1_800)?;
    let slash_p2 = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let slash_battles = slash_p1.battles_won + slash_p2.battles_won;
    let won_slash = slash_p1.battles_won >= 1
        && slash_p1.defeated_all(&["enemy_157"])
        && slash_p2.battles_won >= 1
        && slash_p2.defeated_all(&["enemy_158"])
        && driver.sim().flag("rom_7f00a3_b6")
        && driver.sim().flag("rom_7f00a3_b2");

    // 2. Flea (`loc_173`): enter with `rom_7f0057_b2=true`, defeat Flea? & Flea -> `loc_274`.
    configure_chapter_party(
        driver,
        135,
        &["pc_0", "pc_2", "pc_4"],
        36,
        780,
        99,
        1_800,
        &[("rom_7f0057_b2", true)],
        115,
        92,
    )?;
    let flea_maps_start = driver.visited_maps.len();
    driver
        .sim_mut()
        .enter_map("loc_173", Some("from_loc_125_00"))
        .map_err(|e| format!("enter loc_173: {e}"))?;
    driver.record_current_map();
    let flea_res = drive_event_with_choice_and_battles(driver, 0, 10)?;
    let won_flea = flea_res.battles_won >= 1
        && flea_res.defeated_all(&["enemy_159"])
        && driver.visited_maps[flea_maps_start..]
            .iter()
            .any(|m| m == "loc_274");

    // 3. Magus (`loc_172`): walk north and activate solid `obj_09` (14, 24), defeat Magus
    //    (`enemy_249` with live Barrier Change affinity shifts) -> `story=138` & warp `loc_271`.
    configure_chapter_party(
        driver,
        137,
        &["pc_0", "pc_2", "pc_4"],
        40,
        860,
        99,
        2_400,
        &[],
        130,
        100,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_172", Some("from_loc_447_00"))
        .map_err(|e| format!("enter loc_172: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.activate_actor("obj_09", 2_400)?;
    let magus_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let magus_dbg = active_battle_summary(driver);
    let won_magus = magus_res.battles_won >= 1
        && magus_res.defeated_all(&["enemy_249"])
        && driver.sim().var("rom_7f0000") >= 138
        && driver.sim().current_map().id == "loc_271";

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_slash && won_flea && won_magus;
    if !ok {
        issues.push(format!(
            "late chapter 2 failed Magus Castle (slash={won_slash}[b={slash_battles}], flea={won_flea}[battles={}], magus={won_magus}[b={},story={},map={},dbg={magus_dbg}])",
            flea_res.battles_won,
            magus_res.battles_won,
            driver.sim().var("rom_7f0000"),
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_late2_magus_castle_slash_flea_and_magus".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!("slash={won_slash}, flea={won_flea}, magus={won_magus}"),
    });
    Ok(())
}

/// Tyrano Lair Nizbel II (`loc_304`) & Black Tyrano (`loc_301`), Blackbird Dalton Plus (`loc_377`),
/// and North Cape Magus recruitment (`pc_6`) & optional duel (`enemy_250`) (`loc_428`).
fn run_tyrano_and_zeal(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    // 1. Nizbel II (`loc_304`): enter north approach `from_loc_302_06` (14, 10), walk onto
    //    `obj_09` (14, 12), and defeat Nizbel II (Crono Lightning drops Defense).
    configure_chapter_party(
        driver,
        150,
        &["pc_0", "pc_1", "pc_5"],
        40,
        860,
        99,
        2_400,
        &[("rom_7f00ee_b0", false)],
        135,
        100,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_304", Some("from_loc_302_06"))
        .map_err(|e| format!("enter loc_304: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let _ = driver.walk_to_tile(14, 12, false, 1_200)?;
    let nizbel2_res = drive_event_with_choice_and_battles(driver, 0, 10)?;
    let nizbel2_dbg = active_battle_summary(driver);
    let won_nizbel2 = nizbel2_res.battles_won >= 1
        && nizbel2_res.defeated_all(&["enemy_156"])
        && driver.sim().flag("rom_7f00ee_b0");

    // 2. Black Tyrano & Azala (`loc_301`): walk north to `obj_17` (14, 20) and defeat both.
    configure_chapter_party(
        driver,
        152,
        &["pc_0", "pc_2", "pc_5"],
        42,
        880,
        99,
        2_800,
        &[("rom_7f00ec_b7", false)],
        145,
        110,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_301", Some("from_loc_300_01"))
        .map_err(|e| format!("enter loc_301: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_black_tyrano = walk_and_win_boss_trigger(driver, 14, 20, 6, &["enemy_188"])?
        && driver.sim().flag("rom_7f00ec_b7");

    // 3. Zeal / Blackbird Wing Dalton Plus (`loc_377`): defeat Dalton Plus -> warp to `loc_363`.
    configure_chapter_party(
        driver,
        209,
        &["pc_1", "pc_2", "pc_5"],
        44,
        900,
        99,
        3_200,
        &[],
        155,
        115,
    )?;
    let dalton_maps_start = driver.visited_maps.len();
    driver
        .sim_mut()
        .enter_map("loc_377", Some("ev_14_50_up"))
        .map_err(|e| format!("enter loc_377: {e}"))?;
    driver.record_current_map();
    let dalton_res = drive_event_with_choice_and_battles(driver, 0, 10)?;
    let won_dalton = dalton_res.battles_won >= 1
        && dalton_res.defeated_all(&["enemy_162"])
        && driver.visited_maps[dalton_maps_start..]
            .iter()
            .any(|m| m == "loc_363");

    // 4. North Cape (`loc_428`): test both authentic branches of `choice("dlg.ff6b00.150")`:
    //    (a) Option 1 ("No.") -> spare & recruit Magus (`add_party("pc_6")`, `rom_7f0138_b0`).
    let reset_north_cape_state = |driver: &mut PadDriver| -> Result<(), String> {
        configure_chapter_party(
            driver,
            210,
            &["pc_1", "pc_2", "pc_4"],
            55,
            999,
            99,
            4_500,
            &[
                ("rom_7f0138_b7", true),
                ("rom_7f0138_b6", false),
                ("rom_7f0138_b5", false),
                ("rom_7f0138_b4", false),
                ("rom_7f0138_b3", false),
                ("rom_7f0138_b2", false),
                ("rom_7f0138_b1", false),
                ("rom_7f0138_b0", false),
            ],
            200,
            140,
        )?;
        let mut save = driver.sim().to_save_data();
        save.vars.insert("rom_7f0138".to_string(), 0x80);
        driver
            .sim_mut()
            .restore_save(&save)
            .map_err(|e| format!("restore loc_428 save: {e}"))
    };

    reset_north_cape_state(driver)?;
    driver
        .sim_mut()
        .enter_map("loc_428", Some("from_ow_06_00"))
        .map_err(|e| format!("enter loc_428 recruit: {e}"))?;
    driver.record_current_map();
    let _ = drive_event_with_choice_and_battles(driver, 1, 12)?;
    let recruited_magus = driver.sim().flag("rom_7f0138_b0")
        && driver.sim().flag("rom_7f01e0_b6")
        && driver
            .sim()
            .to_save_data()
            .roster
            .iter()
            .any(|r| r == "pc_6");

    //    (b) Option 0 ("Yes.") -> Frog's 1-on-1 duel vs Magus (`enemy_250`, sets `rom_7f0138_b1`).
    reset_north_cape_state(driver)?;
    driver
        .sim_mut()
        .enter_map("loc_428", Some("from_ow_06_00"))
        .map_err(|e| format!("enter loc_428 duel: {e}"))?;
    driver.record_current_map();
    let magus_duel_res = drive_event_with_choice_and_battles(driver, 0, 12)?;
    let magus_duel_dbg = active_battle_summary(driver);
    let won_magus_duel = magus_duel_res.battles_won >= 1
        && magus_duel_res.defeated_all(&["enemy_250"])
        && driver.sim().flag("rom_7f0138_b1");
    if won_magus_duel {
        let _ = driver.walk_to_tile(23, 63, true, 2_400)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_nizbel2 && won_black_tyrano && won_dalton && won_magus_duel && recruited_magus;
    if !ok {
        issues.push(format!(
            "late chapter 3 failed Tyrano/Zeal (nizbel2={won_nizbel2}[{nizbel2_dbg}], black_tyrano={won_black_tyrano}, dalton={won_dalton}[battles={}], magus_duel={won_magus_duel}[battles={},{magus_duel_dbg}], magus_join={recruited_magus}[b0={},e0b6={}])",
            dalton_res.battles_won,
            magus_duel_res.battles_won,
            driver.sim().flag("rom_7f0138_b0"),
            driver.sim().flag("rom_7f01e0_b6"),
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_late3_tyrano_lair_dalton_and_north_cape_magus".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "nizbel2={won_nizbel2}, black_tyrano={won_black_tyrano}, dalton={won_dalton}, magus_duel={won_magus_duel}, magus_join={recruited_magus}"
        ),
    });
    Ok(())
}
