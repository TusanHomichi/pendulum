//! Pad-driven retail US v1.0 mid-campaign playthrough chapters:
//! - Cathedral Yakra & Guardia Prison Bridge Dragon Tank
//! - 2300 A.D. Arris Dome Guardian & Factory R-Series / Robo
//! - End of Time Spekkio, Heckran Cave, and 600 A.D. Zenan Bridge Zombor

use pendulum_core::{EquipmentLoadout, InputFrame, PartyVitals};
use pendulum_schema::ItemKind;

use crate::campaign_runner::{ChapterMode, ChapterResult, PadDriver};
use crate::retail_chapters::{find_exit_center, walk_to_exit_fighting};

/// Builds a level-appropriate party state for a mid-campaign chapter slice via `SaveData`,
/// equipping each hero with the strongest valid weapon & armor up to `(max_w_pow, max_a_pow)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn configure_chapter_party(
    driver: &mut PadDriver,
    story: u16,
    party: &[&str],
    level: u8,
    hp: u32,
    mp: u16,
    tp: u16,
    flags: &[(&str, bool)],
    max_w_pow: u16,
    max_a_pow: u16,
) -> Result<(), String> {
    let mut save = driver.sim().to_save_data();
    let db = driver.sim().db();
    save.party = party.iter().map(|s| (*s).to_string()).collect();
    for id in party {
        if !save.roster.iter().any(|r| r == id) {
            save.roster.push((*id).to_string());
        }
    }
    save.vars.insert("rom_7f0000".to_string(), story);
    // Keep synchronized `rom_7f0000_b0..b7` flag bits aligned with `story` so `restore_save`
    // does not OR stale bits from earlier chapters into `rom_7f0000`.
    for bit in 0..8u8 {
        save.flags
            .insert(format!("rom_7f0000_b{bit}"), (story & (1 << bit)) != 0);
    }
    for &(flag, val) in flags {
        save.flags.insert(flag.to_string(), val);
        // Keep synced byte var `rom_7fXXXX` bit `N` aligned when clearing/setting `rom_7fXXXX_bN`
        // so `restore_save` never resurrects stale bits from earlier chapters.
        if let Some((var_name, bit_str)) = flag.rsplit_once("_b")
            && let Ok(bit) = bit_str.parse::<u8>()
            && bit < 8
            && let Some(v) = save.vars.get_mut(var_name)
        {
            if val {
                *v |= 1u16 << bit;
            } else {
                *v &= !(1u16 << bit);
            }
        }
    }
    // Stock standard era-appropriate shop consumables so pad-driven boss fights can heal/revive.
    let consumables: &[(&str, u16)] = if level >= 30 {
        &[
            ("item_191", 15u16), // Full Tonic
            ("item_194", 10u16), // Full Ether
            ("item_199", 10u16), // Revive
        ]
    } else {
        &[
            ("item_190", 12u16), // Mid Tonic
            ("item_193", 6u16),  // Mid Ether
            ("item_199", 5u16),  // Revive
        ]
    };
    for &(item_id, qty) in consumables {
        if db.items.contains_key(item_id) {
            let entry = save.inventory.entry(item_id.to_string()).or_insert(0);
            *entry = (*entry).max(qty);
        }
    }
    for &pc in party {
        let best_for = |kind: ItemKind, cap: u16| -> Option<String> {
            db.items
                .iter()
                .filter(|(_, d)| {
                    d.kind == kind
                        && d.power <= cap
                        && (d.equip_users.is_empty() || d.equip_users.iter().any(|u| u == pc))
                })
                .max_by_key(|(id, d)| (d.power, id.as_str()))
                .map(|(id, _)| id.clone())
        };
        save.party_vitals.insert(
            pc.to_string(),
            PartyVitals {
                level,
                hp,
                max_hp: hp,
                mp,
                max_mp: mp,
                exp: 0,
                tech_points: tp,
            },
        );
        save.equipment.insert(
            pc.to_string(),
            EquipmentLoadout {
                weapon: best_for(ItemKind::Weapon, max_w_pow),
                armor: best_for(ItemKind::Armor, max_a_pow),
                helm: best_for(ItemKind::Helm, max_a_pow / 2),
                accessory: None,
            },
        );
    }
    driver
        .sim_mut()
        .restore_save(&save)
        .map_err(|e| format!("restore mid chapter save (story={story}): {e}"))
}

/// Walks toward `(tx, ty)`, draining cutscenes and fighting any triggered battle until either
/// a battle containing `required_enemies` is won or `max_attempts` rounds elapse.
pub(crate) fn walk_and_win_boss_trigger(
    driver: &mut PadDriver,
    tx: u16,
    ty: u16,
    max_attempts: usize,
    required_enemies: &[&str],
) -> Result<bool, String> {
    let mut won = false;
    for _ in 0..max_attempts {
        let _ = driver.walk_to_tile(tx, ty, false, 1_800)?;
        driver.drain_cutscene_with_defaults(1_800)?;
        if driver.sim().active_battle().is_some() {
            if !driver.fight_expected_battle(24_000, required_enemies)? {
                return Ok(false);
            }
            won = true;
            driver.drain_cutscene_with_defaults(2_400)?;
            break;
        }
        let (px, py) = driver.sim().player_pos_px();
        let tile = f32::from(driver.sim().current_map().tile_size.max(1));
        let cur_x = (px / tile).floor() as u16;
        let cur_y = (py / tile).floor() as u16;
        if cur_x.abs_diff(tx) <= 1 && cur_y.abs_diff(ty) <= 1 {
            // Confirm once in case the trigger is an activate/confirm-gated boss tile.
            driver.step(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            })?;
            driver.drain_cutscene_with_defaults(1_800)?;
            if driver.sim().active_battle().is_some() {
                if !driver.fight_expected_battle(24_000, required_enemies)? {
                    return Ok(false);
                }
                won = true;
                driver.drain_cutscene_with_defaults(2_400)?;
                break;
            }
        }
    }
    Ok(won)
}

fn activate_actor_fighting(
    driver: &mut PadDriver,
    actor_id: &str,
    max_attempts: usize,
    battles_won: &mut usize,
) -> Result<bool, String> {
    for _ in 0..max_attempts {
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(4_800)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
            continue;
        }
        if driver.activate_actor(actor_id, 3_600)? {
            driver.drain_cutscene_with_defaults(480)?;
            if driver.sim().active_battle().is_some() {
                if !driver.fight_active_battle(4_800)? {
                    return Ok(false);
                }
                *battles_won += 1;
                driver.drain_cutscene_with_defaults(240)?;
                continue;
            }
            return Ok(true);
        }
        driver.drain_cutscene_with_defaults(240)?;
        if driver.sim().active_battle().is_some() {
            if !driver.fight_active_battle(4_800)? {
                return Ok(false);
            }
            *battles_won += 1;
            driver.drain_cutscene_with_defaults(240)?;
        }
    }
    Ok(false)
}

/// Chapter 5b: Continuous non-checkpoint-seeded Cathedral dungeon & Yakra rescue —
/// continues directly from live `ch5` state (`ow_01`, `pc_0`/`pc_2`/`pc_4`, `story=21`)
/// through `loc_129` organ (`copy_tiles`) -> `loc_130` skull switch (`copy_tiles`) ->
/// `loc_131` spike/organ switches (`copy_tiles`) -> `loc_132` -> `loc_198` Yakra boss
/// (`enemy_144`) -> Queen Leene rescue -> `loc_120` (`story=27`).
pub(crate) fn run_chapter5b_cathedral_dungeon_and_yakra_rescue(
    driver: &mut PadDriver,
    ch5_ok: bool,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();
    let mut battles_won = 0usize;

    // 1. Re-enter Cathedral (`loc_129`), activate the organ (`obj_13` -> live `copy_tiles`
    //    opening the secret stairs), and descend into `loc_130`.
    let cathedral_exit = find_exit_center(driver, "loc_129").unwrap_or((25, 36));
    let entered_cath = if ch5_ok {
        let _ = driver.walk_to_tile(cathedral_exit.0, cathedral_exit.1, true, 1_800)?;
        if driver.sim().current_map().id != "loc_129" {
            // Re-entering an overworld exit the player is already standing on needs a Confirm tap.
            driver.step(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            })?;
        }
        driver.drain_cutscene_with_defaults(240)?;
        driver.sim().current_map().id == "loc_129"
    } else {
        false
    };
    let opened_secret_stairs = entered_cath
        && activate_actor_fighting(driver, "obj_13", 4, &mut battles_won)?
        && driver.sim().flag("rom_7f00ff_b4");
    let entered_loc130 = opened_secret_stairs
        && walk_to_exit_fighting(driver, "loc_130", (24, 14), 4, &mut battles_won)?;

    // 2. Inside `loc_130`, clear the main hall patrols so the continuous party gains natural
    //    dungeon XP/TP (unlocking Frog's Slurp Cut / X-Strike), activate skull switch (`obj_35`
    //    -> `copy_tiles` door/stairs), then continue north into `loc_131`.
    if entered_loc130 {
        for &(tx, ty) in &[(54u16, 86u16), (30, 86), (64, 66)] {
            let _ = driver.walk_to_tile(tx, ty, false, 1_200)?;
            driver.drain_cutscene_with_defaults(240)?;
            if driver.sim().active_battle().is_some() {
                if !driver.fight_active_battle(4_800)? {
                    break;
                }
                battles_won += 1;
                driver.drain_cutscene_with_defaults(240)?;
            }
        }
    }
    let opened_loc130_switch = entered_loc130
        && activate_actor_fighting(driver, "obj_35", 8, &mut battles_won)?
        && driver.sim().flag("rom_7f00ff_b0");
    let entered_loc131 = opened_loc130_switch
        && walk_to_exit_fighting(driver, "loc_131", (46, 8), 8, &mut battles_won)?;

    // 3. Inside `loc_131`, disable spikes (`obj_24`), play the organ (`obj_36` -> `copy_tiles`
    //    boss door), and enter `loc_132`.
    let disabled_spikes = entered_loc131
        && activate_actor_fighting(driver, "obj_24", 8, &mut battles_won)?
        && driver.sim().flag("rom_7f00ff_b1");
    let opened_boss_door = disabled_spikes
        && activate_actor_fighting(driver, "obj_36", 8, &mut battles_won)?
        && driver.sim().flag("rom_7f00ff_b2");
    let entered_loc132 = opened_boss_door
        && walk_to_exit_fighting(driver, "loc_132", (42, 10), 8, &mut battles_won)?;

    // 4. Traverse `loc_132` north into Yakra's chamber (`loc_198`).
    let entered_yakra_room =
        entered_loc132 && walk_to_exit_fighting(driver, "loc_198", (14, 12), 8, &mut battles_won)?;

    // 5. Defeat Yakra (`enemy_144`) with the natural continuous party and rescue Queen Leene
    //    (`obj_12` -> warp to `loc_120`, `story=27`).
    let won_yakra =
        entered_yakra_room && walk_and_win_boss_trigger(driver, 14, 26, 6, &["enemy_144"])?;
    if won_yakra {
        battles_won += 1;
    }
    let rescued_queen = if won_yakra {
        let _ = driver.activate_actor("obj_12", 1_200)?;
        driver.drain_cutscene_with_defaults(2_400)?;
        driver.sim().current_map().id == "loc_120" && driver.sim().var("rom_7f0000") >= 27
    } else {
        false
    };
    // Step out of the post-rescue castle throne room to a clean save-safe overworld boundary
    // (mirroring `ch5`, so save round-trip compares steady-state map entry without mid-cutscene
    // actor displacements).
    if rescued_queen {
        let _ = driver.walk_to_tile(62, 74, false, 2_400)?;
        for _ in 0..16 {
            driver.step(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            })?;
        }
        driver.drain_cutscene_with_defaults(240)?;
        let _ = walk_to_exit_fighting(driver, "ow_01", (60, 106), 4, &mut battles_won)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let party_levels: Vec<(String, u8)> = driver
        .sim()
        .party()
        .iter()
        .map(|id| {
            (
                id.clone(),
                driver.sim().party_vitals(id).map_or(1, |v| v.level),
            )
        })
        .collect();
    let ok = entered_cath
        && opened_secret_stairs
        && entered_loc130
        && opened_loc130_switch
        && entered_loc131
        && disabled_spikes
        && opened_boss_door
        && entered_loc132
        && entered_yakra_room
        && won_yakra
        && rescued_queen;
    if !ok {
        let b_diag = driver
            .sim()
            .active_battle()
            .map(|b| {
                let p: Vec<String> = b
                    .party
                    .iter()
                    .map(|c| format!("{}:{}/{}hp/{}mp", c.def_id, c.hp, c.max_hp, c.mp))
                    .collect();
                let e: Vec<String> = b
                    .enemies
                    .iter()
                    .map(|c| format!("{}:{}/{}hp", c.def_id, c.hp, c.max_hp))
                    .collect();
                format!(
                    "phase={:?},p=[{}],e=[{}]",
                    b.phase,
                    p.join(","),
                    e.join(",")
                )
            })
            .unwrap_or_else(|| "none".to_string());
        issues.push(format!(
            "retail chapter 5b continuous Cathedral dungeon/Yakra failed (map={}, pos={:?}, story={}, levels={party_levels:?}, game_over={}, battle={b_diag}, cath={entered_cath}, stairs={opened_secret_stairs}, l130={entered_loc130}/{opened_loc130_switch}, l131={entered_loc131}/{disabled_spikes}/{opened_boss_door}, l132={entered_loc132}, yakra_room={entered_yakra_room}, yakra={won_yakra}, queen={rescued_queen}, battles={battles_won})",
            driver.sim().current_map().id,
            driver.player_tile(),
            driver.sim().var("rom_7f0000"),
            driver.sim().is_game_over(),
        ));
    }
    chapters.push(ChapterResult {
        name: "ch5b_600ad_cathedral_dungeon_and_yakra_rescue".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "map={}, story={}, levels={party_levels:?}, battles_won={battles_won}",
            driver.sim().current_map().id,
            driver.sim().var("rom_7f0000"),
        ),
    });
    Ok(())
}

pub(crate) fn run_mid_campaign_chapters(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    run_yakra_and_dragon_tank(driver, chapters, issues)?;
    run_2300ad_guardian_and_factory(driver, chapters, issues)?;
    run_spekkio_heckran_and_zenan_bridge(driver, chapters, issues)?;
    Ok(())
}

/// Cathedral Yakra (`loc_198` -> Queen rescue -> `loc_120`, `story=27`) and
/// Guardia Prison Bridge Dragon Tank (`loc_028` -> `rom_7f0199_b2=true`).
fn run_yakra_and_dragon_tank(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    configure_chapter_party(
        driver,
        24,
        &["pc_0", "pc_2", "pc_4"],
        12,
        260,
        32,
        120,
        &[],
        30,
        25,
    )?;

    // 1. Enter Cathedral boss room (`loc_198`), pad-walk north onto Yakra trigger `obj_08` (14, 26),
    //    defeat Yakra (`enemy_144`), then activate Queen Leene (`obj_12` at 12, 20) -> `loc_120`.
    driver
        .sim_mut()
        .enter_map("loc_198", Some("from_loc_132_01"))
        .map_err(|e| format!("enter loc_198: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_yakra = walk_and_win_boss_trigger(driver, 14, 26, 4, &["enemy_144"])?;
    // After Yakra falls, Queen Leene (`obj_12`) walks to `(14, 46)` and sets `rom_7f02_14 = 1`.
    // Use `activate_actor` to walk adjacent to `obj_12`'s live tile and confirm -> `loc_120`.
    let _ = driver.activate_actor("obj_12", 1_200)?;
    driver.drain_cutscene_with_defaults(1_800)?;
    let rescued_queen =
        driver.sim().current_map().id == "loc_120" && driver.sim().var("rom_7f0000") >= 27;
    let yakra_v14 = driver.sim().var("rom_7f02_14");
    let yakra_pos = driver.sim().player_pos_px();

    // 2. Enter Guardia Prison Bridge (`loc_028`) with escape flag `rom_7f0198_b2=true`, pad-walk
    //    west across the bridge to Dragon Tank trigger `obj_01` (18, 18), and defeat Dragon Tank.
    configure_chapter_party(
        driver,
        46,
        &["pc_0", "pc_2"],
        18,
        380,
        60,
        350,
        &[("rom_7f0198_b2", true), ("rom_7f0199_b2", false)],
        45,
        35,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_028", Some("from_loc_029_00"))
        .map_err(|e| format!("enter loc_028: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_dragon_tank = walk_and_win_boss_trigger(driver, 18, 18, 6, &["enemy_147"])?;
    let prison_cleared = won_dragon_tank && driver.sim().flag("rom_7f0199_b2");
    if prison_cleared {
        let _ = driver.walk_to_tile(5, 19, true, 1_800)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_yakra && rescued_queen && prison_cleared;
    if !ok {
        issues.push(format!(
            "mid chapter 1 failed Yakra/Dragon Tank (yakra={won_yakra}, queen={rescued_queen}[v14={yakra_v14},pos={yakra_pos:?}], tank={won_dragon_tank}, prison_flag={}, battle={}, map={})",
            driver.sim().flag("rom_7f0199_b2"),
            driver.sim().active_battle().is_some(),
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_mid1_cathedral_yakra_and_prison_dragon_tank".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "yakra={won_yakra}, queen_loc120={rescued_queen}, dragon_tank={prison_cleared}"
        ),
    });
    Ok(())
}

/// 2300 A.D. Arris Dome Guardian (`loc_219`) and Factory R-Series ambush (`loc_230`).
fn run_2300ad_guardian_and_factory(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    configure_chapter_party(
        driver,
        55,
        &["pc_0", "pc_1", "pc_2"],
        18,
        380,
        46,
        320,
        &[("rom_7f00ec_b0", false)],
        50,
        38,
    )?;

    // 1. Arris Dome (`loc_219`): pad-walk north to Guardian trigger `obj_08` (14, 6) and defeat Guardian.
    driver
        .sim_mut()
        .enter_map("loc_219", Some("from_loc_221_01"))
        .map_err(|e| format!("enter loc_219: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_guardian = walk_and_win_boss_trigger(driver, 14, 6, 4, &["enemy_212"])?;
    let guardian_flag = driver.sim().flag("rom_7f00ec_b0");

    // 2. Factory (`loc_230`): pad-walk to R-Series trigger `obj_01` (38, 20) and win the R-Series battle.
    configure_chapter_party(
        driver,
        63,
        &["pc_0", "pc_2", "pc_3"],
        20,
        420,
        52,
        400,
        &[("rom_7f0058_b0", false)],
        55,
        42,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_230", Some("from_loc_229_00"))
        .map_err(|e| format!("enter loc_230: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_r_series = walk_and_win_boss_trigger(driver, 38, 20, 6, &["enemy_248"])?;
    let factory_var_ok = driver.sim().var("rom_7f02_0a") >= 1;
    if won_r_series {
        let _ = driver.walk_to_tile(55, 15, true, 1_800)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = won_guardian && guardian_flag && won_r_series && factory_var_ok;
    if !ok {
        issues.push(format!(
            "mid chapter 2 failed 2300 AD Guardian/Factory (guardian={won_guardian}/{guardian_flag}, r_series={won_r_series}/{factory_var_ok}, map={})",
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_mid2_2300ad_guardian_and_factory_robo".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!(
            "guardian={won_guardian}, r_series={won_r_series}, party={:?}",
            driver.sim().party()
        ),
    });
    Ok(())
}

/// End of Time Spekkio (`loc_465`), Heckran Cave (`loc_047`), and Zenan Bridge Zombor (`loc_135`).
fn run_spekkio_heckran_and_zenan_bridge(
    driver: &mut PadDriver,
    chapters: &mut Vec<ChapterResult>,
    issues: &mut Vec<String>,
) -> Result<(), String> {
    let start_ticks = driver.recorded_inputs.len();
    let start_maps = driver.visited_maps.len();

    configure_chapter_party(
        driver,
        75,
        &["pc_0", "pc_1", "pc_2"],
        22,
        460,
        58,
        500,
        &[],
        60,
        48,
    )?;

    // 1. Spekkio's room (`loc_465`): walk up to Spekkio (`obj_10` at 14, 18) and activate -> `story=76`.
    driver
        .sim_mut()
        .enter_map("loc_465", Some("from_loc_464_00"))
        .map_err(|e| format!("enter loc_465: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(180)?;
    let _ = driver.walk_to_tile(14, 20, false, 900)?;
    driver.step(InputFrame {
        move_y: -1,
        ..InputFrame::default()
    })?;
    driver.step(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    })?;
    driver.drain_cutscene_with_defaults(480)?;
    let spekkio_met = driver.sim().var("rom_7f0000") >= 76 && driver.sim().flag("rom_7f01e0_b0");

    // 2. Heckran Cave (`loc_047`): pad-walk to Heckran trigger `obj_00` (102, 62) and defeat Heckran.
    configure_chapter_party(
        driver,
        80,
        &["pc_0", "pc_1", "pc_2"],
        26,
        560,
        99,
        800,
        &[],
        65,
        52,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_047", Some("from_loc_049_04"))
        .map_err(|e| format!("enter loc_047: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_heckran = walk_and_win_boss_trigger(driver, 102, 62, 6, &["enemy_069"])?;
    let heckran_dbg = (
        driver.sim().player_pos_px(),
        driver.sim().active_battle().is_some(),
        driver.sim().var("rom_7f0000"),
    );

    // 3. Zenan Bridge (`loc_135`): pad-walk west across the bridge to Zombor trigger `obj_01` (84, 16)
    //    and win the Zenan Bridge ambush/boss fight.
    configure_chapter_party(
        driver,
        87,
        &["pc_0", "pc_1", "pc_2"],
        25,
        520,
        66,
        650,
        &[("rom_7f019a_b1", false)],
        70,
        56,
    )?;
    driver
        .sim_mut()
        .enter_map("loc_135", Some("from_ow_01_01"))
        .map_err(|e| format!("enter loc_135: {e}"))?;
    driver.record_current_map();
    driver.drain_cutscene_with_defaults(240)?;
    let won_zenan = walk_and_win_boss_trigger(driver, 84, 16, 6, &["enemy_166"])?;
    let zenan_flag = driver.sim().flag("rom_7f019a_b1");
    if won_zenan {
        let _ = driver.walk_to_tile(127, 20, true, 2_400)?;
        driver.drain_cutscene_with_defaults(120)?;
    }

    let (save_rt, sha) = driver.verify_save_round_trip()?;
    let ok = spekkio_met && won_heckran && won_zenan && zenan_flag;
    if !ok {
        issues.push(format!(
            "mid chapter 3 failed Spekkio/Heckran/Zenan (spekkio={spekkio_met}, heckran={won_heckran}[{heckran_dbg:?}], zenan={won_zenan}/{zenan_flag}, map={})",
            driver.sim().current_map().id,
        ));
    }
    chapters.push(ChapterResult {
        name: "ch_mid3_spekkio_heckran_and_zenan_zombor".to_string(),
        mode: ChapterMode::CheckpointFixture,
        passed: ok,
        ticks: driver.recorded_inputs.len() - start_ticks,
        maps_visited: driver.visited_maps[start_maps.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: save_rt,
        frame_sha256: sha,
        details: format!("spekkio={spekkio_met}, heckran={won_heckran}, zenan={won_zenan}"),
    });
    Ok(())
}
