use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::PathBuf;

use pendulum_audio::{
    AudioRouter, ResolvedSfx, ResolvedTrack, SpcApu, SpcSynthesizer, render_spc_sfx_bank_pcm,
};
use pendulum_core::script::{ScriptCondition, ScriptOp};
use pendulum_core::{
    BattleMenuFocus, BattleMode, BattlePhase, BattleState, BattleTickOutcome, ContentStack,
    Direction, EquipmentLoadout, GameDatabase, InputFrame, Mode7Camera, PartyVitals,
    PendingPartyAction, WorldSim, composite_mode7_ground_rgba_with_clocks,
    effective_character_stats, learned_single_techs, rasterize_map_planes_with_clocks,
    rasterize_mode7_frame, unlocked_combo_techs, validate_and_mount,
};
use pendulum_schema::AudioSettings;

use crate::playthrough_tiles::preload_all_tilesets_parallel;

const VERIFY_MODE7_WIDTH: u32 = 128;
const VERIFY_MODE7_HEIGHT: u32 = 112;
const VERIFY_SPC_FRAMES: usize = 16_000;
const VERIFY_SFX_FRAMES: usize = 24_000;
const VERIFY_BATTLE_MAX_TICKS: u32 = 1_800;

/// Storyline milestone bytes (`$7F:0000`) spanning opening, mid-game, and endgame campaign arcs.
const STORYLINE_MILESTONES: [u16; 12] = [
    0x00, 0x0C, 0x1E, 0x30, 0x48, 0x60, 0x78, 0x90, 0xA8, 0xC0, 0xD8, 0xEC,
];

/// Per-era headless verification metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EraVerificationSummary {
    pub era_id: String,
    pub overworld_map: String,
    pub mode7_non_blank_pixels: usize,
    pub overworld_exits: usize,
    pub reachable_locations: usize,
}

/// Strictly numeric, clean-room summary produced by [`verify_campaign_playthrough`].
#[derive(Debug, Clone, PartialEq)]
pub struct CampaignPlaythroughReport {
    pub pack_count: usize,
    pub validation_errors: usize,
    pub validation_warnings: usize,
    pub eras: Vec<EraVerificationSummary>,
    pub total_maps: usize,
    pub maps_entered_ok: usize,
    pub maps_ppu_rendered: usize,
    pub maps_reachable_from_entry: usize,
    pub maps_reachable_from_any_era: usize,
    pub storyline_maps_swept: usize,
    pub storyline_transitions_ok: usize,
    pub characters_verified: usize,
    pub total_single_techs_reachable: usize,
    pub total_combo_techs_unlocked: usize,
    pub starting_equip_mismatches: usize,
    pub battles_simulated: usize,
    pub battles_won: usize,
    pub enemy_ai_turns_observed: usize,
    pub music_tracks_verified: usize,
    pub music_peak_abs: f32,
    pub sfx_banks_verified: usize,
    pub sfx_entries_verified: usize,
    pub sfx_peak_abs: f32,
    pub save_roundtrip_ok: bool,
    pub issues: Vec<String>,
}

impl CampaignPlaythroughReport {
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }

    pub fn format_summary(&self) -> String {
        let status = if self.is_clean() { "PASS" } else { "FAIL" };
        let mut out = format!(
            "campaign playthrough verification: {status} ({} pack(s), {} issue(s))\n\
             \x20 validation: errors={}, warnings={}\n\
             \x20 eras:       {} verified\n\
             \x20 maps:       entered={}/{}, ppu_rendered={}, reachable_entry={}, reachable_any_era={}\n\
             \x20 storyline:  {} milestone-gated maps swept ({} transitions ok)\n\
             \x20 rpg:        characters={}, single_techs={}, combo_techs={}, equip_mismatches={}\n\
             \x20 battles:    simulated={}, won={}, enemy_ai_turns={}\n\
             \x20 audio:      music_tracks={} (peak={:.4}), sfx_banks={}, sfx_entries={} (peak={:.4})\n\
             \x20 save/load:  {}",
            self.pack_count,
            self.issues.len(),
            self.validation_errors,
            self.validation_warnings,
            self.eras.len(),
            self.maps_entered_ok,
            self.total_maps,
            self.maps_ppu_rendered,
            self.maps_reachable_from_entry,
            self.maps_reachable_from_any_era,
            self.storyline_maps_swept,
            self.storyline_transitions_ok,
            self.characters_verified,
            self.total_single_techs_reachable,
            self.total_combo_techs_unlocked,
            self.starting_equip_mismatches,
            self.battles_simulated,
            self.battles_won,
            self.enemy_ai_turns_observed,
            self.music_tracks_verified,
            self.music_peak_abs,
            self.sfx_banks_verified,
            self.sfx_entries_verified,
            self.sfx_peak_abs,
            if self.save_roundtrip_ok {
                "ok"
            } else {
                "FAILED"
            },
        );
        for era in &self.eras {
            out.push_str(&format!(
                "\n  era {:<20} map={:<18} mode7_px={:<5} exits={:<3} reachable={}",
                era.era_id,
                era.overworld_map,
                era.mode7_non_blank_pixels,
                era.overworld_exits,
                era.reachable_locations,
            ));
        }
        for issue in &self.issues {
            out.push_str(&format!("\n  ! {issue}"));
        }
        out
    }
}

/// Runs an automated era-by-era headless self-check of the mounted pack and `pendulum-core`
/// simulation across maps, overworlds, story milestones, character growth/tech trees, live
/// battles, SPC700 music/SFX banks, and save roundtrips.
///
/// This checks the pack and engine against themselves; use `checkpoint` and `capture` to compare
/// against recorded real-cartridge emulator dumps.
pub fn verify_campaign_playthrough(
    packs: &[PathBuf],
    strict: bool,
) -> Result<CampaignPlaythroughReport, String> {
    let (validation, mounted) = validate_and_mount(packs);
    let validation_errors = validation.error_count();
    let validation_warnings = validation.warning_count();
    let (stack, db) = mounted
        .ok_or_else(|| validation.format_human())?
        .into_parts()
        .map_err(|err| err.to_string())?;
    verify_campaign_playthrough_with_mounted(
        &stack,
        db,
        validation_errors,
        validation_warnings,
        strict,
    )
}

/// Runs the automated era-by-era headless pack/simulation self-check using an already-mounted
/// [`ContentStack`] and decoded [`GameDatabase`], avoiding redundant pack mounts.
pub fn verify_campaign_playthrough_with_mounted(
    stack: &ContentStack,
    db: GameDatabase,
    validation_errors: usize,
    validation_warnings: usize,
    strict: bool,
) -> Result<CampaignPlaythroughReport, String> {
    let mut issues = Vec::new();
    if validation_errors > 0 || (strict && validation_warnings > 0) {
        issues.push(format!(
            "pack validation failed: {validation_errors} error(s), {validation_warnings} warning(s)"
        ));
    }

    let pack_count = stack.packs().len();
    let total_maps = db.maps.len();

    let mut sim = stack.boot_world_sim(db).map_err(|err| err.to_string())?;
    for _ in 0..60 {
        sim.tick(InputFrame::default());
    }

    let graph = build_map_graph(sim.db());
    let entry_reachable = bfs_reachable(&graph, &sim.db().entry_map);
    let mut any_era_reachable = entry_reachable.clone();

    let tilesets = preload_all_tilesets_parallel(stack, &sim.db().maps, &mut issues);
    let mut eras_out = Vec::new();

    let era_entries: Vec<(String, String)> = {
        let mut sorted: Vec<_> = sim.db().eras.iter().collect();
        sorted.sort_by_key(|(id, era)| (era.sort_order, (*id).clone()));
        sorted
            .into_iter()
            .map(|(id, era)| (id.clone(), era.overworld_map.clone()))
            .collect()
    };

    let mut era_mode7_jobs = Vec::new();
    for (era_id, ow_map_id) in era_entries {
        if let Err(err) = sim.enter_map(&ow_map_id, None) {
            issues.push(format!(
                "era '{era_id}' failed to enter '{ow_map_id}': {err}"
            ));
            continue;
        }
        for _ in 0..15 {
            sim.tick(InputFrame::default());
        }
        let ow_map = sim.current_map().clone();
        let palette = ow_map
            .palette
            .as_deref()
            .and_then(|id| sim.db().palettes.get(id));
        let pal_tick = sim.palette_tick_for(palette);
        let anim_tick = sim.tick_count();
        for exit in &ow_map.exits {
            if !sim.db().maps.contains_key(&exit.target_map) {
                issues.push(format!(
                    "era '{era_id}' exit targets missing map '{}'",
                    exit.target_map
                ));
            }
        }
        let reach = bfs_reachable(&graph, &ow_map_id);
        for map_id in &reach {
            any_era_reachable.insert(map_id.clone());
        }
        era_mode7_jobs.push((era_id, ow_map_id, ow_map, pal_tick, anim_tick, reach.len()));
    }

    let era_mode7_pixels: Vec<(usize, Option<String>)> = std::thread::scope(|scope| {
        let db_ref = sim.db();
        let tilesets_ref = &tilesets;
        let handles: Vec<_> = era_mode7_jobs
            .iter()
            .map(|(era_id, ow_map_id, ow_map, pal_tick, anim_tick, _)| {
                scope.spawn(move || {
                    let Some(cfg) = &ow_map.mode7 else {
                        return (0, None);
                    };
                    let palette = ow_map
                        .palette
                        .as_deref()
                        .and_then(|id| db_ref.palettes.get(id));
                    let (gw, gh, ground_rgba) = composite_mode7_ground_rgba_with_clocks(
                        ow_map,
                        palette,
                        *pal_tick,
                        *anim_tick,
                        tilesets_ref,
                    );
                    let cam =
                        Mode7Camera::from_craft(gw as f32 * 0.5, gh as f32 * 0.5, 0.0, 44.0, cfg);
                    let frame = rasterize_mode7_frame(
                        &ground_rgba,
                        gw,
                        gh,
                        VERIFY_MODE7_WIDTH,
                        VERIFY_MODE7_HEIGHT,
                        &cam,
                        cfg,
                    );
                    let lit = frame
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
                        .count();
                    let issue = (lit == 0)
                        .then(|| format!("era '{era_id}' overworld '{ow_map_id}' Mode 7 blank"));
                    (lit, issue)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("era mode7 worker panicked"))
            .collect()
    });

    for ((era_id, ow_map_id, ow_map, _, _, reachable_locations), (lit, issue)) in
        era_mode7_jobs.into_iter().zip(era_mode7_pixels)
    {
        if let Some(err) = issue {
            issues.push(err);
        }
        eras_out.push(EraVerificationSummary {
            era_id,
            overworld_map: ow_map_id,
            mode7_non_blank_pixels: lit,
            overworld_exits: ow_map.exits.len(),
            reachable_locations,
        });
    }

    // Enter every map in the database, step ticks, and verify PPU rasterization on tiled maps.
    let all_map_ids: Vec<String> = sim.db().maps.keys().cloned().collect();
    let mut maps_entered_ok = 0usize;
    let mut ppu_jobs = Vec::with_capacity(all_map_ids.len());
    for map_id in &all_map_ids {
        if let Err(err) = sim.enter_map(map_id, None) {
            issues.push(format!("enter_map('{map_id}') failed: {err}"));
            continue;
        }
        for _ in 0..5 {
            sim.tick(InputFrame::default());
        }
        maps_entered_ok += 1;

        let map = sim.current_map().clone();
        let palette = map
            .palette
            .as_deref()
            .and_then(|id| sim.db().palettes.get(id));
        let pal_tick = sim.palette_tick_for(palette);
        let anim_tick = sim.tick_count();
        ppu_jobs.push((map, pal_tick, anim_tick));
    }

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(ppu_jobs.len().max(1));
    let chunk_size = ppu_jobs.len().div_ceil(workers).max(1);
    let maps_ppu_rendered: usize = std::thread::scope(|scope| {
        let db_ref = sim.db();
        let tilesets_ref = &tilesets;
        let handles: Vec<_> = ppu_jobs
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut rendered = 0usize;
                    for (map, pal_tick, anim_tick) in chunk {
                        let palette = map
                            .palette
                            .as_deref()
                            .and_then(|id| db_ref.palettes.get(id));
                        let planes = rasterize_map_planes_with_clocks(
                            map,
                            palette,
                            *pal_tick,
                            *anim_tick,
                            tilesets_ref,
                        );
                        let opaque = planes
                            .iter()
                            .any(|p| p.pixels.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
                        if opaque {
                            rendered += 1;
                        }
                    }
                    rendered
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("map ppu worker panicked"))
            .sum()
    });

    // Sweep storyline milestones ($7F:0000) across story-gated maps to exercise conditional init & cutscenes.
    let story_maps: Vec<String> = sim
        .db()
        .scripts
        .iter()
        .filter(|(map_id, prog)| {
            sim.db().maps.contains_key(*map_id) && script_references_var(prog, "rom_7f0000")
        })
        .map(|(map_id, _)| map_id.clone())
        .collect();
    let sample_story_maps: Vec<String> = story_maps.iter().take(24).cloned().collect();
    let mut storyline_transitions_ok = 0usize;
    for &milestone in &STORYLINE_MILESTONES {
        for map_id in &sample_story_maps {
            let mut save = sim.to_save_data();
            save.map_id = map_id.clone();
            save.map_tile_copies.clear();
            save.vars.insert("rom_7f0000".to_string(), milestone);
            if let Err(err) = sim.restore_save(&save) {
                issues.push(format!(
                    "storyline milestone 0x{milestone:02X} on '{map_id}' failed: {err}"
                ));
                continue;
            }
            for _ in 0..4 {
                sim.tick(InputFrame::default());
            }
            storyline_transitions_ok += 1;
        }
    }

    // Verify character growth monotonicity, equipment legality, and full tech + combo unlocks.
    let (
        characters_verified,
        total_single_techs_reachable,
        total_combo_techs_unlocked,
        starting_equip_mismatches,
    ) = verify_rpg_progression(sim.db(), &mut issues);

    // Run tiered live headless battles + enemy AI turns + victory EXP/TP application.
    let (battles_simulated, battles_won, enemy_ai_turns_observed) =
        verify_tiered_battles(&mut sim, &mut issues);

    // Verify SPC700 music and both SPC700 SFX banks.
    let (
        music_tracks_verified,
        music_peak_abs,
        sfx_banks_verified,
        sfx_entries_verified,
        sfx_peak_abs,
    ) = verify_audio_assets(stack, sim.db(), &mut issues);

    // Verify full SaveData JSON roundtrip determinism.
    let save_roundtrip_ok = verify_save_roundtrip(&mut sim, &mut issues);

    Ok(CampaignPlaythroughReport {
        pack_count,
        validation_errors,
        validation_warnings,
        eras: eras_out,
        total_maps,
        maps_entered_ok,
        maps_ppu_rendered,
        maps_reachable_from_entry: entry_reachable.len(),
        maps_reachable_from_any_era: any_era_reachable.len(),
        storyline_maps_swept: sample_story_maps.len(),
        storyline_transitions_ok,
        characters_verified,
        total_single_techs_reachable,
        total_combo_techs_unlocked,
        starting_equip_mismatches,
        battles_simulated,
        battles_won,
        enemy_ai_turns_observed,
        music_tracks_verified,
        music_peak_abs,
        sfx_banks_verified,
        sfx_entries_verified,
        sfx_peak_abs,
        save_roundtrip_ok,
        issues,
    })
}

fn build_map_graph(db: &GameDatabase) -> BTreeMap<String, BTreeSet<String>> {
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (map_id, map) in &db.maps {
        let entry = adj.entry(map_id.clone()).or_default();
        for exit in &map.exits {
            if db.maps.contains_key(&exit.target_map) {
                entry.insert(exit.target_map.clone());
            }
        }
        if let Some(script_id) = map.script.as_deref()
            && let Some(prog) = db.scripts.get(script_id)
        {
            for ops in prog.handlers().values() {
                collect_warp_targets(ops, db, entry);
            }
        }
    }
    adj
}

fn collect_warp_targets(ops: &[ScriptOp], db: &GameDatabase, out: &mut BTreeSet<String>) {
    for op in ops {
        match op {
            ScriptOp::Warp { map_id, .. } if db.maps.contains_key(map_id) => {
                out.insert(map_id.clone());
            }
            ScriptOp::TravelEra { era_id, .. } => {
                if let Some(era) = db.eras.get(era_id)
                    && db.maps.contains_key(&era.overworld_map)
                {
                    out.insert(era.overworld_map.clone());
                }
            }
            ScriptOp::If {
                then_ops, else_ops, ..
            } => {
                collect_warp_targets(then_ops, db, out);
                collect_warp_targets(else_ops, db, out);
            }
            ScriptOp::Choice { options, .. } => {
                for opt in options {
                    collect_warp_targets(&opt.ops, db, out);
                }
            }
            _ => {}
        }
    }
}

fn bfs_reachable(graph: &BTreeMap<String, BTreeSet<String>>, start: &str) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start.to_string());
    queue.push_back(start.to_string());
    while let Some(curr) = queue.pop_front() {
        if let Some(neighbors) = graph.get(&curr) {
            for next in neighbors {
                if visited.insert(next.clone()) {
                    queue.push_back(next.clone());
                }
            }
        }
    }
    visited
}

fn script_references_var(prog: &pendulum_core::ScriptProgram, var_name: &str) -> bool {
    prog.handlers()
        .values()
        .any(|ops| ops_reference_var(ops, var_name))
}

fn ops_reference_var(ops: &[ScriptOp], var_name: &str) -> bool {
    ops.iter().any(|op| match op {
        ScriptOp::SetVar { name, .. }
        | ScriptOp::AddVar { name, .. }
        | ScriptOp::SubVar { name, .. }
        | ScriptOp::SetBits { name, .. }
        | ScriptOp::ClearBits { name, .. }
        | ScriptOp::AndVar { name, .. }
        | ScriptOp::XorVar { name, .. }
        | ScriptOp::ShrVar { name, .. }
        | ScriptOp::RandomVar { name }
        | ScriptOp::GetActorFacing { dst: name, .. }
        | ScriptOp::GetPlayerFacing { dst: name } => name == var_name,
        ScriptOp::GetActorPos { dst_x, dst_y, .. } | ScriptOp::GetPlayerPos { dst_x, dst_y } => {
            dst_x == var_name || dst_y == var_name
        }
        ScriptOp::CopyVar { dst, src }
        | ScriptOp::AddVarVar { dst, src }
        | ScriptOp::SubVarVar { dst, src } => dst == var_name || src == var_name,
        ScriptOp::If {
            condition,
            then_ops,
            else_ops,
            ..
        } => {
            let cond_hit = match condition {
                ScriptCondition::Var { name, .. } => name == var_name,
                ScriptCondition::VarCmp { lhs, rhs, .. } => lhs == var_name || rhs == var_name,
                _ => false,
            };
            cond_hit
                || ops_reference_var(then_ops, var_name)
                || ops_reference_var(else_ops, var_name)
        }
        ScriptOp::Choice { options, .. } => options
            .iter()
            .any(|opt| ops_reference_var(&opt.ops, var_name)),
        _ => false,
    })
}

fn verify_rpg_progression(
    db: &GameDatabase,
    issues: &mut Vec<String>,
) -> (usize, usize, usize, usize) {
    let mut characters_verified = 0usize;
    let mut total_single_techs_reachable = 0usize;
    let mut starting_equip_mismatches = 0usize;
    let mut known_singles: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let all_char_ids: Vec<String> = db.characters.keys().cloned().collect();

    for (char_id, def) in &db.characters {
        characters_verified += 1;
        let base_level = def.level.max(1);
        let mut prev = effective_character_stats(def, base_level, None, &db.items);
        for lvl in [base_level.max(20), base_level.max(50), 99] {
            let cur = effective_character_stats(def, lvl, None, &db.items);
            if cur.hp < prev.hp
                || cur.mp < prev.mp
                || cur.power < prev.power
                || cur.defense < prev.defense
                || cur.magic < prev.magic
                || cur.magic_defense < prev.magic_defense
            {
                issues.push(format!(
                    "character '{char_id}' stats regressed at level {lvl}"
                ));
            }
            prev = cur;
        }
        for item_id in &def.starting_equipment {
            if let Some(item) = db.items.get(item_id)
                && !item.equip_users.is_empty()
                && !item.equip_users.iter().any(|id| id == char_id)
            {
                starting_equip_mismatches += 1;
                issues.push(format!(
                    "character '{char_id}' starting equipment '{item_id}' violates equip_users"
                ));
            }
        }
        let known = learned_single_techs(def, u16::MAX, &db.techs);
        total_single_techs_reachable += known.len();
        known_singles.insert(char_id.clone(), known);
    }

    let combos = unlocked_combo_techs(&all_char_ids, &known_singles, &db.techs);
    (
        characters_verified,
        total_single_techs_reachable,
        combos.len(),
        starting_equip_mismatches,
    )
}

fn verify_tiered_battles(sim: &mut WorldSim, issues: &mut Vec<String>) -> (usize, usize, usize) {
    let db = sim.db().clone();
    if sim.party().is_empty() || db.enemies.is_empty() {
        return (0, 0, 0);
    }

    let mut ranked: Vec<(u8, u32, String)> = db
        .enemies
        .iter()
        .filter(|(_, e)| e.stats.hp > 0 && e.stats.speed > 0)
        .map(|(id, e)| (e.level, e.stats.hp, id.clone()))
        .collect();
    ranked.sort_by_key(|(lvl, hp, id)| (*lvl, *hp, id.clone()));
    if ranked.is_empty() {
        return (0, 0, 0);
    }

    // Pick up to 4 representative enemy tiers: weakest (for full win), 33%, 66%, and strongest boss.
    let mut selected = Vec::new();
    for idx in [
        0,
        ranked.len() / 3,
        (ranked.len() * 2) / 3,
        ranked.len() - 1,
    ] {
        let id = ranked[idx].2.clone();
        if !selected.contains(&id) {
            selected.push(id);
        }
    }

    let mut battles_simulated = 0usize;
    let mut battles_won = 0usize;
    let mut enemy_ai_turns_observed = 0usize;
    let party_ids: Vec<String> = db.characters.keys().take(3).cloned().collect();
    let map = db
        .maps
        .get(&db.entry_map)
        .or_else(|| db.maps.values().next())
        .expect("at least one map");

    for (tier_idx, enemy_id) in selected.iter().enumerate() {
        let mut vitals = BTreeMap::new();
        let mut equip = BTreeMap::new();
        let level = match tier_idx {
            0 => 15,
            1 => 30,
            2 => 55,
            _ => 80,
        };
        for cid in &party_ids {
            let def = &db.characters[cid];
            let eff = effective_character_stats(def, level.max(def.level.max(1)), None, &db.items);
            vitals.insert(
                cid.clone(),
                PartyVitals {
                    level: level.max(def.level.max(1)),
                    hp: eff.hp,
                    max_hp: eff.hp,
                    mp: eff.mp,
                    max_mp: eff.mp,
                    exp: 0,
                    tech_points: 1000,
                },
            );
            equip.insert(cid.clone(), EquipmentLoadout::default());
        }

        let Ok(mut battle) = BattleState::start(
            format!("verify_tier_{tier_idx}"),
            std::slice::from_ref(enemy_id),
            BattleMode::Active,
            &party_ids,
            &vitals,
            &equip,
            &[(96, 96), (96, 128), (96, 160)],
            Direction::Right,
            map,
            &db,
        ) else {
            issues.push(format!(
                "failed to start verification battle vs '{enemy_id}'"
            ));
            continue;
        };
        battles_simulated += 1;

        let mut inv = BTreeMap::new();
        let mut sfx = Vec::new();
        let mut won = false;
        let mut turns_cast = 0usize;
        for _ in 0..VERIFY_BATTLE_MAX_TICKS {
            let mut input = InputFrame::default();
            if matches!(battle.phase, BattlePhase::Active) && battle.menu.is_some() {
                if turns_cast == 0
                    && matches!(battle.menu, Some(BattleMenuFocus::Command { selected: 0 }))
                    && let Some(actor_idx) = battle.active_turn_party_idx
                    && let Some(tech_id) =
                        battle
                            .selectable_techs(actor_idx, &db)
                            .into_iter()
                            .find(|tid| {
                                db.techs.get(tid).is_some_and(|t| !t.is_ally_targeted())
                                    && battle.can_cast_tech(actor_idx, tid, &db)
                            })
                {
                    battle.menu = Some(BattleMenuFocus::TargetEnemy {
                        action: PendingPartyAction::Tech(tech_id),
                        selected_enemy: 0,
                    });
                    turns_cast += 1;
                }
                input.confirm_pressed = true;
            } else if matches!(battle.phase, BattlePhase::Victory { .. }) {
                input.confirm_pressed = true;
            }
            let outcome = battle.tick_battle(input, 0, 0, &db, &mut inv, &mut sfx);
            match outcome {
                BattleTickOutcome::FinishedVictory(_) => {
                    won = true;
                    break;
                }
                BattleTickOutcome::FinishedDefeat | BattleTickOutcome::FinishedFled => break,
                BattleTickOutcome::Ongoing => {}
            }
        }
        enemy_ai_turns_observed += battle
            .enemies
            .iter()
            .map(|e| usize::from(e.ai_turns_taken))
            .sum::<usize>();
        if won {
            battles_won += 1;
        }
    }

    if battles_simulated > 0 && battles_won == 0 {
        issues.push("tiered battle verification failed to win any encounter".to_string());
    }
    (battles_simulated, battles_won, enemy_ai_turns_observed)
}

fn verify_audio_assets(
    stack: &ContentStack,
    db: &GameDatabase,
    issues: &mut Vec<String>,
) -> (usize, f32, usize, usize, f32) {
    let settings = AudioSettings::default();
    let mut music_tracks_verified = 0usize;
    let mut music_peak_abs = 0.0f32;

    // Sample up to 6 music tracks spanning early, middle, and late track IDs, rendered in parallel.
    let paths: Vec<PathBuf> = stack
        .asset_files("audio/music", "spc")
        .into_values()
        .collect();
    let step = (paths.len() / 6).max(1);
    let sampled_tracks: Vec<PathBuf> = paths.into_iter().step_by(step).take(6).collect();
    let music_results: Vec<Result<f32, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = sampled_tracks
            .iter()
            .map(|path| {
                scope.spawn(move || {
                    let bytes = fs::read(path)
                        .map_err(|err| format!("failed to load SPC {}: {err}", path.display()))?;
                    let mut apu = SpcApu::from_spc_bytes(&bytes)
                        .map_err(|err| format!("failed to load SPC {}: {err}", path.display()))?;
                    let mut pcm = vec![0.0f32; VERIFY_SPC_FRAMES * 2];
                    apu.render_stereo(&mut pcm);
                    if pcm.iter().any(|s| !s.is_finite()) {
                        return Err(format!("non-finite SPC sample in {}", path.display()));
                    }
                    Ok(pcm.iter().fold(0.0f32, |m, &s| m.max(s.abs())))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("spc music worker panicked"))
            .collect()
    });
    for res in music_results {
        match res {
            Ok(peak) if peak > 0.0 => {
                music_tracks_verified += 1;
                music_peak_abs = music_peak_abs.max(peak);
            }
            Ok(_) => {}
            Err(err) => issues.push(err),
        }
    }

    let mut sfx_banks_seen = BTreeSet::new();
    let mut sfx_entries_verified = 0usize;
    let mut sfx_peak_abs = 0.0f32;
    let mut sfx_probes: Vec<String> = vec![
        "sfx.cursor".to_string(),
        "sfx.buzzer".to_string(),
        "sfx.attack".to_string(),
        "sfx.tech".to_string(),
        "sfx.heal".to_string(),
    ];
    // Include one real script-emitted hex SFX ID when present.
    if let Some(script_sfx) = db
        .scripts
        .values()
        .flat_map(|p| p.handlers().values())
        .find_map(|ops| first_script_sfx(ops))
    {
        sfx_probes.push(script_sfx);
    }

    let resolved_sfx: Vec<(String, PathBuf, PathBuf, u16, u8)> = sfx_probes
        .into_iter()
        .filter_map(|sfx_id| {
            let ResolvedSfx::SpcBank {
                driver_path,
                bank_path,
                bank_aram_addr,
                sfx_id: id,
            } = AudioRouter::resolve_sfx(stack, &sfx_id, &settings)?
            else {
                return None;
            };
            Some((sfx_id, driver_path, bank_path, bank_aram_addr, id))
        })
        .collect();
    let sfx_results: Vec<Option<Result<(PathBuf, f32), String>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = resolved_sfx
            .iter()
            .map(|(sfx_id, driver_path, bank_path, bank_aram_addr, id)| {
                scope.spawn(move || {
                    let Ok(driver) = fs::read(driver_path) else {
                        return None;
                    };
                    let Ok(bank) = fs::read(bank_path) else {
                        return None;
                    };
                    let res = render_spc_sfx_bank_pcm(
                        &driver,
                        &bank,
                        *bank_aram_addr,
                        *id,
                        VERIFY_SFX_FRAMES,
                    )
                    .map_err(|err| format!("failed to render SFX '{sfx_id}': {err}"))
                    .and_then(|pcm| {
                        if pcm.samples().iter().any(|s| !s.is_finite()) {
                            return Err(format!("non-finite SFX sample for '{sfx_id}'"));
                        }
                        let peak = pcm.samples().iter().fold(0.0f32, |m, &s| m.max(s.abs()));
                        Ok((bank_path.clone(), peak))
                    });
                    Some(res)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("spc sfx worker panicked"))
            .collect()
    });
    for res in sfx_results.into_iter().flatten() {
        match res {
            Ok((bank_path, peak)) if peak > 0.0 => {
                sfx_banks_seen.insert(bank_path);
                sfx_entries_verified += 1;
                sfx_peak_abs = sfx_peak_abs.max(peak);
            }
            Ok(_) => {}
            Err(err) => issues.push(err),
        }
    }

    // Ensure entry map music resolves cleanly if configured.
    if let Some(entry_music) = db.maps.get(&db.entry_map).and_then(|m| m.music.as_deref())
        && !matches!(
            AudioRouter::resolve_music(stack, entry_music, &settings),
            Some(ResolvedTrack::Spc(_) | ResolvedTrack::External(_))
        )
    {
        issues.push(format!("entry map music '{entry_music}' failed to resolve"));
    }

    (
        music_tracks_verified,
        music_peak_abs,
        sfx_banks_seen.len(),
        sfx_entries_verified,
        sfx_peak_abs,
    )
}

fn first_script_sfx(ops: &[ScriptOp]) -> Option<String> {
    for op in ops {
        match op {
            ScriptOp::PlaySfx { sfx_id } => return Some(sfx_id.clone()),
            ScriptOp::If {
                then_ops, else_ops, ..
            } => {
                if let Some(found) =
                    first_script_sfx(then_ops).or_else(|| first_script_sfx(else_ops))
                {
                    return Some(found);
                }
            }
            ScriptOp::Choice { options, .. } => {
                for opt in options {
                    if let Some(found) = first_script_sfx(&opt.ops) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn verify_save_roundtrip(sim: &mut WorldSim, issues: &mut Vec<String>) -> bool {
    let entry_map = sim.db().entry_map.clone();
    if let Err(err) = sim.enter_map(&entry_map, None) {
        issues.push(format!("save roundtrip enter entry map failed: {err}"));
        return false;
    }
    let before = sim.to_save_data();
    let json = match serde_json::to_string(&before) {
        Ok(s) => s,
        Err(err) => {
            issues.push(format!("save serialize failed: {err}"));
            return false;
        }
    };
    let parsed: pendulum_core::SaveData = match serde_json::from_str(&json) {
        Ok(s) => s,
        Err(err) => {
            issues.push(format!("save deserialize failed: {err}"));
            return false;
        }
    };
    if let Err(err) = sim.restore_save(&parsed) {
        issues.push(format!("save restore failed: {err}"));
        return false;
    }
    let after = sim.to_save_data();
    if before.map_id != after.map_id
        || before.party != after.party
        || before.gold != after.gold
        || before.vars != after.vars
        || before.flags != after.flags
    {
        issues.push("save roundtrip state mismatch".to_string());
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn storyline_sweep_does_not_carry_tile_copies_across_maps() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let pack_dir = std::env::temp_dir().join(format!(
            "pendulum-oracle-tilecopy-sweep-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(pack_dir.join("maps")).unwrap();
        fs::create_dir_all(pack_dir.join("scripts")).unwrap();
        fs::create_dir_all(pack_dir.join("data")).unwrap();
        fs::write(
            pack_dir.join("mod.json"),
            r#"{"schema_version":1,"id":"tilecopy_sweep","name":"TileCopy Sweep","version":"0.1.0","kind":"base","game":{"pendulum":{"entry_map":"large_map"}}}"#,
        )
        .unwrap();
        // Large map (6x6) whose init runs a copy_tiles outside small_map's 2x2 bounds.
        fs::write(
            pack_dir.join("maps/large_map.json"),
            r#"{"id":"large_map","name":"Large","width":6,"height":6,"tile_size":8,"layers":[{"name":"bg1","z_order":0,"tiles":[{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1},{"tile":1}]}],"collision":[false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false],"spawns":[{"id":"default","tile_x":1,"tile_y":1}],"script":"large_map"}"#,
        )
        .unwrap();
        fs::write(
            pack_dir.join("maps/small_map.json"),
            r#"{"id":"small_map","name":"Small","width":2,"height":2,"tile_size":8,"layers":[{"name":"bg1","z_order":0,"tiles":[{"tile":1},{"tile":1},{"tile":1},{"tile":1}]}],"collision":[false,false,false,false],"spawns":[{"id":"default","tile_x":0,"tile_y":0}],"script":"small_map"}"#,
        )
        .unwrap();
        fs::write(
            pack_dir.join("scripts/large_map.script"),
            "handler init(\"large_map\") {\n  if var(\"rom_7f0000\", \">=\", 0) {\n    copy_tiles(0, 0, 2, 2, 4, 4, 1)\n  }\n}\n",
        )
        .unwrap();
        fs::write(
            pack_dir.join("scripts/small_map.script"),
            "handler init(\"small_map\") {\n  if var(\"rom_7f0000\", \">=\", 0) {\n    set_flag(\"visited_small\", true)\n  }\n}\n",
        )
        .unwrap();

        let report = verify_campaign_playthrough(std::slice::from_ref(&pack_dir), true)
            .expect("verify tilecopy sweep");
        let _ = fs::remove_dir_all(&pack_dir);

        let tile_copy_issues: Vec<&String> = report
            .issues
            .iter()
            .filter(|issue| issue.contains("map_tile_copies"))
            .collect();
        assert!(
            tile_copy_issues.is_empty(),
            "stale tile copies leaked across maps during storyline sweep: {tile_copy_issues:?}"
        );
        assert_eq!(report.storyline_maps_swept, 2);
        assert_eq!(
            report.storyline_transitions_ok,
            2 * STORYLINE_MILESTONES.len()
        );
    }

    #[test]
    fn campaign_playthrough_verifier_passes_on_in_repo_sandbox_pack() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let report =
            verify_campaign_playthrough(&[sandbox], true).expect("verify sandbox playthrough");
        assert!(report.is_clean(), "{}", report.format_summary());
        assert_eq!(report.pack_count, 1);
        assert_eq!(report.validation_errors, 0);
        assert_eq!(report.validation_warnings, 0);
        assert_eq!(report.eras.len(), 2);
        assert_eq!(report.maps_entered_ok, report.total_maps);
        assert!(report.maps_ppu_rendered > 0);
        assert!(report.characters_verified > 0);
        assert!(report.battles_simulated >= 1);
        assert!(report.battles_won >= 1);
        assert!(report.music_tracks_verified >= 1);
        assert!(report.save_roundtrip_ok);
    }
}
