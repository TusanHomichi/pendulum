use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use pendulum_audio::{
    AudioRouter, LiveNspcSession, ResolvedSfx, ResolvedTrack, SpcApu, SpcSynthesizer,
    render_spc_sfx_bank_pcm, supports_shared_nspc_sfx,
};
use pendulum_core::{
    BattleMode, BattleState, BattleTickOutcome, ContentStack, EquipmentLoadout, InputFrame,
    Mode7Camera, PartyVitals, TileSheet, WorldSim, composite_mode7_ground_rgba_with_clocks,
    decode_tile_sheet_png, map_tileset_bpps, rasterize_map_planes_with_clocks,
    rasterize_mode7_frame, validate_and_mount,
};
use pendulum_schema::{AudioSettings, MapDef, MapKind};

const SMOKE_SPC_FRAMES: usize = 32_000;
const SMOKE_SPC_CANDIDATES: usize = 5;
const SMOKE_BATTLE_MAX_TICKS: u32 = 1_200;
const SMOKE_MODE7_WIDTH: u32 = 128;
const SMOKE_MODE7_HEIGHT: u32 = 112;

/// Aggregate, clean-room pass/fail metrics emitted by [`run_pack_smoke`].
#[derive(Debug, Clone, PartialEq)]
pub struct SmokeSummary {
    pub pack_count: usize,
    pub maps: usize,
    pub scripts: usize,
    pub enemies: usize,
    pub enemy_ai: usize,
    pub eras: usize,
    pub entry_map_ticks: u64,
    pub ppu_planes: usize,
    pub ppu_opaque_pixels: usize,
    pub overworld_checked: bool,
    pub overworld_mode7_bytes: usize,
    pub battle_checked: bool,
    pub battle_ticks: u32,
    pub battle_enemy_turns: usize,
    pub audio_checked: bool,
    pub audio_frames: usize,
    pub audio_peak_abs: f32,
    pub sfx_bank_checked: bool,
    pub sfx_bank_peak_abs: f32,
}

impl SmokeSummary {
    /// Formats strictly numeric and pass/fail smoke verification results.
    pub fn format_report(&self) -> String {
        let overworld_status = if self.overworld_checked {
            format!("ok ({} bytes)", self.overworld_mode7_bytes)
        } else {
            "skipped (no Mode 7 overworld map)".to_string()
        };
        let battle_status = if self.battle_checked {
            format!(
                "ok ({} tick(s), {} enemy turn(s))",
                self.battle_ticks, self.battle_enemy_turns
            )
        } else {
            "skipped (no active enemy/party)".to_string()
        };
        let audio_status = if self.audio_checked {
            format!(
                "ok ({} frames, peak={:.4})",
                self.audio_frames, self.audio_peak_abs
            )
        } else {
            "skipped (no SPC music tracks)".to_string()
        };
        let sfx_status = if self.sfx_bank_checked {
            format!("ok (peak={:.4})", self.sfx_bank_peak_abs)
        } else {
            "skipped (no SPC SFX banks)".to_string()
        };

        format!(
            "smoke passed: {} pack(s)\n  content:   maps={}, scripts={}, enemies={}, enemy_ai={}, eras={}\n  world_sim: ticks={}\n  ppu:       planes={}, opaque_pixels={}\n  overworld: {}\n  battle_ai: {}\n  audio_spc: {}\n  audio_sfx: {}",
            self.pack_count,
            self.maps,
            self.scripts,
            self.enemies,
            self.enemy_ai,
            self.eras,
            self.entry_map_ticks,
            self.ppu_planes,
            self.ppu_opaque_pixels,
            overworld_status,
            battle_status,
            audio_status,
            sfx_status,
        )
    }
}

/// Validates and headlessly exercises core simulation, PPU, Mode 7, battle AI, and SPC700 audio.
pub fn run_pack_smoke(packs: &[PathBuf], strict: bool) -> Result<SmokeSummary, String> {
    let (report, mounted) = validate_and_mount(packs);
    if report.error_count() > 0 || (strict && report.warning_count() > 0) {
        return Err(report.format_human_strict(strict));
    }

    let (stack, db) = mounted
        .ok_or_else(|| report.format_human_strict(strict))?
        .into_parts()
        .map_err(|err| err.to_string())?;

    let pack_count = stack.packs().len();
    let maps = db.maps.len();
    let scripts = db.scripts.len();
    let enemies = db.enemies.len();
    let enemy_ai = db.enemy_ai.len();
    let eras = db.eras.len();

    let mut sim = stack.boot_world_sim(db).map_err(|err| err.to_string())?;
    for _ in 0..60 {
        sim.tick(InputFrame::default());
    }
    let entry_map_ticks = sim.tick_count();

    let entry_map = sim.current_map().clone();
    let entry_music = sim
        .active_music()
        .map(str::to_string)
        .or_else(|| entry_map.music.clone());
    let entry_tilesets = load_map_tilesets(&stack, &entry_map)?;
    let entry_palette = entry_map
        .palette
        .as_deref()
        .and_then(|id| sim.db().palettes.get(id));
    let planes = rasterize_map_planes_with_clocks(
        &entry_map,
        entry_palette,
        sim.palette_tick_for(entry_palette),
        entry_map_ticks,
        &entry_tilesets,
    );
    let ppu_planes = planes.len();
    let ppu_opaque_pixels: usize = planes
        .iter()
        .map(|plane| {
            plane
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count()
        })
        .sum();
    if !entry_tilesets.is_empty() && ppu_opaque_pixels == 0 {
        return Err("entry map PPU rasterization produced 0 opaque pixels".to_string());
    }

    let (overworld_checked, overworld_mode7_bytes) = check_overworld_mode7(&stack, &mut sim)?;
    let (battle_checked, battle_ticks, battle_enemy_turns) = check_battle_ai(&sim)?;
    let (audio_checked, audio_frames, audio_peak_abs) =
        check_spc_audio(&stack, entry_music.as_deref())?;
    let (sfx_bank_checked, sfx_bank_peak_abs) = check_spc_sfx_banks(&stack)?;

    Ok(SmokeSummary {
        pack_count,
        maps,
        scripts,
        enemies,
        enemy_ai,
        eras,
        entry_map_ticks,
        ppu_planes,
        ppu_opaque_pixels,
        overworld_checked,
        overworld_mode7_bytes,
        battle_checked,
        battle_ticks,
        battle_enemy_turns,
        audio_checked,
        audio_frames,
        audio_peak_abs,
        sfx_bank_checked,
        sfx_bank_peak_abs,
    })
}

fn load_map_tilesets(
    stack: &ContentStack,
    map: &MapDef,
) -> Result<BTreeMap<String, TileSheet>, String> {
    let mut tilesets = BTreeMap::new();
    for (ts_id, bpp) in map_tileset_bpps(map) {
        let Some(path) = stack
            .resolve_file(format!("tilesets/{ts_id}.png"))
            .or_else(|| stack.resolve_file(&ts_id))
        else {
            continue;
        };
        let sheet = decode_tile_sheet_png(&path, bpp)?;
        tilesets.insert(ts_id, sheet);
    }
    Ok(tilesets)
}

fn check_overworld_mode7(
    stack: &ContentStack,
    sim: &mut WorldSim,
) -> Result<(bool, usize), String> {
    let ow_id = sim
        .db()
        .eras
        .values()
        .find_map(|era| {
            sim.db()
                .maps
                .get(&era.overworld_map)
                .filter(|map| map.mode7.is_some())
                .map(|map| map.id.clone())
        })
        .or_else(|| {
            sim.db()
                .maps
                .values()
                .find(|map| map.kind == MapKind::Overworld && map.mode7.is_some())
                .map(|map| map.id.clone())
        });
    let Some(ow_map_id) = ow_id else {
        return Ok((false, 0));
    };

    sim.enter_map(&ow_map_id, None)
        .map_err(|err| err.to_string())?;
    for _ in 0..30 {
        sim.tick(InputFrame::default());
    }
    let ow_map = sim.current_map().clone();
    let mode7_cfg = ow_map
        .mode7
        .clone()
        .ok_or_else(|| "overworld map is missing Mode 7 configuration".to_string())?;
    let tilesets = load_map_tilesets(stack, &ow_map)?;
    let palette = ow_map
        .palette
        .as_deref()
        .and_then(|id| sim.db().palettes.get(id));
    let (gw, gh, ground_rgba) = composite_mode7_ground_rgba_with_clocks(
        &ow_map,
        palette,
        sim.palette_tick_for(palette),
        sim.tick_count(),
        &tilesets,
    );
    let cam = Mode7Camera::from_craft(gw as f32 * 0.5, gh as f32 * 0.5, 0.0, 44.0, &mode7_cfg);
    let frame = rasterize_mode7_frame(
        &ground_rgba,
        gw,
        gh,
        SMOKE_MODE7_WIDTH,
        SMOKE_MODE7_HEIGHT,
        &cam,
        &mode7_cfg,
    );
    let expected_bytes = (SMOKE_MODE7_WIDTH * SMOKE_MODE7_HEIGHT * 4) as usize;
    if frame.len() != expected_bytes
        || !frame
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
    {
        return Err("Mode 7 software rasterization produced an invalid or blank frame".to_string());
    }
    Ok((true, frame.len()))
}

fn check_battle_ai(sim: &WorldSim) -> Result<(bool, u32, usize), String> {
    if sim.party().is_empty() {
        return Ok((false, 0, 0));
    }

    let db = sim.db();
    let enemy_id = db
        .enemies
        .iter()
        .find(|(_, def)| {
            def.stats.hp > 0
                && def.stats.speed > 0
                && def
                    .ai_script
                    .as_deref()
                    .and_then(|ai_id| db.enemy_ai.get(ai_id))
                    .is_some_and(|ai| !ai.turn_rules.is_empty() || !ai.counter_rules.is_empty())
        })
        .or_else(|| {
            db.enemies
                .iter()
                .find(|(_, def)| def.stats.hp > 0 && def.stats.speed > 0)
        })
        .map(|(id, _)| id.clone());
    let Some(enemy_id) = enemy_id else {
        return Ok((false, 0, 0));
    };

    let mut vitals: BTreeMap<String, PartyVitals> = BTreeMap::new();
    let mut equipment: BTreeMap<String, EquipmentLoadout> = BTreeMap::new();
    for id in sim.party() {
        if let Some(v) = sim.party_vitals(id) {
            vitals.insert(id.clone(), v.clone());
        }
        equipment.insert(id.clone(), sim.equipment(id));
    }

    let mut battle = BattleState::start(
        "smoke_enc",
        &[enemy_id],
        BattleMode::Active,
        sim.party(),
        &vitals,
        &equipment,
        &[(64, 64)],
        sim.facing(),
        sim.current_map(),
        db,
    )
    .map_err(|err| err.to_string())?;

    let mut inventory = BTreeMap::new();
    let mut sfx = Vec::new();
    let mut ticks = 0u32;
    let mut enemy_turns = 0usize;
    for _ in 0..SMOKE_BATTLE_MAX_TICKS {
        ticks += 1;
        let outcome = battle.tick_battle(InputFrame::default(), 0, 0, db, &mut inventory, &mut sfx);
        enemy_turns = battle
            .enemies
            .iter()
            .map(|enemy| usize::from(enemy.ai_turns_taken))
            .sum();
        if enemy_turns > 0 || outcome != BattleTickOutcome::Ongoing {
            break;
        }
    }

    if enemy_turns == 0 {
        return Err(format!(
            "battle smoke check failed: 0 enemy turns executed within {SMOKE_BATTLE_MAX_TICKS} ticks"
        ));
    }
    Ok((true, ticks, enemy_turns))
}

fn check_spc_audio(
    stack: &ContentStack,
    entry_music: Option<&str>,
) -> Result<(bool, usize, f32), String> {
    let settings = AudioSettings::default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    if let Some(track_id) = entry_music
        && let Some(ResolvedTrack::Spc(path)) =
            AudioRouter::resolve_music(stack, track_id, &settings)
        && seen.insert(path.clone())
    {
        candidates.push(path);
    }

    for path in stack.asset_files("audio/music", "spc").into_values() {
        if candidates.len() >= SMOKE_SPC_CANDIDATES + usize::from(entry_music.is_some()) {
            break;
        }
        if seen.insert(path.clone()) {
            candidates.push(path);
        }
    }

    if candidates.is_empty() {
        return Ok((false, 0, 0.0));
    }

    for path in candidates {
        let peak = render_spc_peak(&path)?;
        if peak > 0.0 {
            return Ok((true, SMOKE_SPC_FRAMES, peak));
        }
    }

    Err("SPC700 audio synthesis produced only silence".to_string())
}

fn render_spc_peak(path: &Path) -> Result<f32, String> {
    let bytes = fs::read(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let mut apu = SpcApu::from_spc_bytes(&bytes).map_err(|err| err.to_string())?;
    let mut pcm = vec![0.0f32; SMOKE_SPC_FRAMES * 2];
    apu.render_stereo(&mut pcm);
    if pcm.iter().any(|sample| !sample.is_finite()) {
        return Err("SPC700 audio synthesis produced non-finite PCM sample".to_string());
    }
    Ok(pcm
        .iter()
        .fold(0.0f32, |max_abs, &sample| max_abs.max(sample.abs())))
}

fn check_spc_sfx_banks(stack: &ContentStack) -> Result<(bool, f32), String> {
    let settings = AudioSettings::default();
    let mut checked = false;
    let mut peak = 0.0f32;
    let mut shared_checked = false;
    let first_music_spc = find_first_music_spc(stack);
    for sfx_id in ["sfx.cursor", "sfx.attack"] {
        let Some(ResolvedSfx::SpcBank {
            driver_path,
            bank_path,
            bank_aram_addr,
            sfx_id: resolved_id,
        }) = AudioRouter::resolve_sfx(stack, sfx_id, &settings)
        else {
            continue;
        };
        checked = true;
        let driver = fs::read(&driver_path)
            .map_err(|err| format!("read {}: {err}", driver_path.display()))?;
        let bank =
            fs::read(&bank_path).map_err(|err| format!("read {}: {err}", bank_path.display()))?;
        let pcm = render_spc_sfx_bank_pcm(&driver, &bank, bank_aram_addr, resolved_id, 32_000)
            .map_err(|err| err.to_string())?;
        if pcm.samples().iter().any(|s| !s.is_finite()) {
            return Err("SPC700 SFX bank synthesis produced non-finite PCM sample".to_string());
        }
        let sfx_peak = pcm.samples().iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        peak = peak.max(sfx_peak);

        if !shared_checked
            && let Some(song_bytes) = first_music_spc.as_ref()
            && supports_shared_nspc_sfx(song_bytes, &driver, bank_aram_addr, bank.len())
        {
            let mut session = LiveNspcSession::new();
            session
                .load_music(song_bytes, Some(&driver))
                .map_err(|err| err.to_string())?;
            let mut warm = vec![0.0f32; 2_048 * 2];
            session.render_stereo(&mut warm);
            session
                .play_bank_sfx(
                    driver.into(),
                    bank.into(),
                    bank_aram_addr,
                    resolved_id,
                    0x80,
                    0x7F,
                )
                .map_err(|err| err.to_string())?;
            let mut mixed = vec![0.0f32; 8_192 * 2];
            session.render_stereo(&mut mixed);
            if mixed.iter().any(|s| !s.is_finite()) {
                return Err("Live N-SPC shared session produced non-finite PCM sample".to_string());
            }
            let stats = session.stats();
            if stats.shared_voice_sfx < 1 || stats.sfx_acked < 1 {
                return Err(format!(
                    "Live N-SPC shared session failed to acknowledge SFX (sent={}, acked={}, timed_out={})",
                    stats.sfx_sent, stats.sfx_acked, stats.sfx_timed_out
                ));
            }
            shared_checked = true;
        }
    }
    if checked && peak <= 0.0 {
        return Err("SPC700 SFX bank synthesis produced only silence".to_string());
    }
    Ok((checked, peak))
}

fn find_first_music_spc(stack: &ContentStack) -> Option<Vec<u8>> {
    let settings = AudioSettings::default();
    for track_id in ["track_01", "track_02", "track_03", "square_theme"] {
        if let Some(ResolvedTrack::Spc(path)) =
            AudioRouter::resolve_music(stack, track_id, &settings)
            && let Ok(bytes) = fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_passes_on_in_repo_sandbox_pack() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let summary = run_pack_smoke(&[sandbox], true).expect("sandbox passes strict smoke check");
        assert_eq!(summary.pack_count, 1);
        assert_eq!(summary.entry_map_ticks, 60);
        assert!(summary.ppu_planes > 0);
        assert!(summary.ppu_opaque_pixels > 0);
        assert!(summary.overworld_checked);
        assert_eq!(
            summary.overworld_mode7_bytes,
            (SMOKE_MODE7_WIDTH * SMOKE_MODE7_HEIGHT * 4) as usize
        );
        assert!(summary.battle_checked);
        assert!(summary.battle_enemy_turns >= 1);
        assert!(summary.audio_checked);
        assert_eq!(summary.audio_frames, SMOKE_SPC_FRAMES);
        assert!(summary.audio_peak_abs > 0.0);
        let report = summary.format_report();
        assert!(report.contains("smoke passed: 1 pack(s)"), "{report}");
    }
}
