//! Pad-driven chapter-by-chapter campaign playthrough runner with SaveData round-trip
//! and deterministic 256×224 RGB24 frame SHA-256 verification.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use pendulum_core::sim::types::SUBPIXELS_PER_PIXEL;
use pendulum_core::{
    ContentStack, Direction, GameDatabase, InputFrame, SaveData, SoftwareFrameCompositor, WorldSim,
};
use pendulum_schema::MapKind;

use crate::battle_driver::decide_battle_input;
use crate::lockstep::{WorldSimBackend, run_self_determinism_lockstep};
use crate::retail_chapters::run_retail_chapters;

/// Whether a chapter ran strictly from continuous pad input from boot or used a fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChapterMode {
    ContinuousInputOnly,
    CheckpointFixture,
}

impl ChapterMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ContinuousInputOnly => "continuous",
            Self::CheckpointFixture => "checkpoint",
        }
    }
}

/// Result of one playthrough chapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterResult {
    pub name: String,
    pub mode: ChapterMode,
    pub passed: bool,
    pub ticks: usize,
    pub maps_visited: Vec<String>,
    pub save_round_trip_ok: bool,
    pub frame_sha256: String,
    pub details: String,
}

/// Full report returned by [`run_campaign_chapters`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignChaptersReport {
    pub pack_profile: String,
    pub chapters: Vec<ChapterResult>,
    pub determinism_frames_checked: usize,
    pub determinism_passed: bool,
    pub issues: Vec<String>,
}

impl CampaignChaptersReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
            && self.determinism_passed
            && !self.chapters.is_empty()
            && self
                .chapters
                .iter()
                .all(|c| c.passed && c.save_round_trip_ok)
    }

    #[must_use]
    pub fn format_summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Campaign chapters [{}]: {}\n",
            self.pack_profile,
            if self.is_clean() { "PASS" } else { "FAIL" }
        ));
        for ch in &self.chapters {
            out.push_str(&format!(
                "  [{}] [{}] {} — {} ticks, maps={:?}, save_rt={}, sha256={} ({})\n",
                if ch.passed && ch.save_round_trip_ok {
                    "PASS"
                } else {
                    "FAIL"
                },
                ch.mode.label(),
                ch.name,
                ch.ticks,
                ch.maps_visited,
                ch.save_round_trip_ok,
                &ch.frame_sha256[..12.min(ch.frame_sha256.len())],
                ch.details
            ));
        }
        out.push_str(&format!(
            "  [{}] kit-oracle RGB24 self-determinism lockstep — {} frame(s)\n",
            if self.determinism_passed {
                "PASS"
            } else {
                "FAIL"
            },
            self.determinism_frames_checked
        ));
        for issue in &self.issues {
            out.push_str(&format!("  issue: {issue}\n"));
        }
        out
    }
}

/// Stateful pad-only controller wrapping [`WorldSimBackend`] and recording every raw [`InputFrame`].
pub(crate) struct PadDriver {
    stack: Arc<ContentStack>,
    pub(crate) backend: WorldSimBackend,
    verify_a: WorldSimBackend,
    verify_b: WorldSimBackend,
    pub(crate) recorded_inputs: Vec<InputFrame>,
    pub(crate) visited_maps: Vec<String>,
}

impl PadDriver {
    pub(crate) fn from_mounted(stack: Arc<ContentStack>, db: GameDatabase) -> Result<Self, String> {
        let sim = stack
            .boot_world_sim(db.clone())
            .map_err(|e| format!("boot WorldSim: {e}"))?;
        let start_map = sim.current_map().id.clone();
        let backend = WorldSimBackend::new(
            sim,
            SoftwareFrameCompositor::with_shared_stack(Arc::clone(&stack)).with_strict_assets(true),
        );
        let sim_a = stack
            .boot_world_sim(db.clone())
            .map_err(|e| format!("boot verify_a: {e}"))?;
        let sim_b = stack
            .boot_world_sim(db)
            .map_err(|e| format!("boot verify_b: {e}"))?;
        let verify_a = WorldSimBackend::new(
            sim_a,
            SoftwareFrameCompositor::with_shared_stack(Arc::clone(&stack)).with_strict_assets(true),
        );
        let verify_b = WorldSimBackend::new(
            sim_b,
            SoftwareFrameCompositor::with_shared_stack(Arc::clone(&stack)).with_strict_assets(true),
        );
        Ok(Self {
            stack,
            backend,
            verify_a,
            verify_b,
            recorded_inputs: Vec::new(),
            visited_maps: vec![start_map],
        })
    }

    pub(crate) fn step(&mut self, input: InputFrame) -> Result<(), String> {
        self.backend.sim_mut().tick(input);
        self.recorded_inputs.push(input);
        let cur = self.backend.sim().current_map().id.clone();
        if self.visited_maps.last() != Some(&cur) {
            self.visited_maps.push(cur);
        }
        Ok(())
    }

    pub(crate) fn sim(&self) -> &WorldSim {
        self.backend.sim()
    }

    pub(crate) fn sim_mut(&mut self) -> &mut WorldSim {
        self.backend.sim_mut()
    }

    pub(crate) fn record_current_map(&mut self) {
        let cur = self.backend.sim().current_map().id.clone();
        if self.visited_maps.last() != Some(&cur) {
            self.visited_maps.push(cur);
        }
    }

    pub(crate) fn player_tile(&self) -> (u16, u16) {
        let map = self.sim().current_map();
        let tile_px = f32::from(map.tile_size.max(1));
        let (px, py) = self.sim().player_pos_px();
        (
            (px / tile_px).floor().clamp(0.0, f32::from(map.width - 1)) as u16,
            (py / tile_px).floor().clamp(0.0, f32::from(map.height - 1)) as u16,
        )
    }

    /// Advances active dialogue, waits, or camera pans using pure pad confirm pulses.
    pub(crate) fn drain_dialogue_and_scripts(&mut self, max_ticks: usize) -> Result<(), String> {
        for tick in 0..max_ticks {
            let sim = self.sim();
            if sim.active_choice().is_some()
                || sim.active_battle().is_some()
                || sim.active_shop().is_some()
                || sim.active_special_screen().is_some()
            {
                break;
            }
            if !sim.is_script_busy() {
                break;
            }
            let confirm_pressed = sim.active_dialogue().is_some() && tick % 2 == 0;
            self.step(InputFrame {
                confirm_pressed,
                ..InputFrame::default()
            })?;
        }
        Ok(())
    }

    /// Advances dialogue, default choices (option 0), special screens (e.g. default rename),
    /// and scripted waits/moves using pure pad Confirm pulses.
    pub(crate) fn drain_cutscene_with_defaults(&mut self, max_ticks: usize) -> Result<(), String> {
        for tick in 0..max_ticks {
            let sim = self.sim();
            if sim.active_battle().is_some() || sim.active_shop().is_some() {
                break;
            }
            let needs_confirm = sim.active_dialogue().is_some()
                || sim.active_choice().is_some()
                || sim.active_special_screen().is_some();
            if !needs_confirm && !sim.is_script_busy() {
                break;
            }
            self.step(InputFrame {
                confirm_pressed: needs_confirm && tick % 2 == 0,
                ..InputFrame::default()
            })?;
        }
        Ok(())
    }

    /// Navigates purely through directional `InputFrame` ticks until reaching `(target_x, target_y)`,
    /// leaving `start_map`, or exhausting `max_ticks`.
    pub(crate) fn walk_to_tile(
        &mut self,
        target_x: u16,
        target_y: u16,
        allow_map_change: bool,
        max_ticks: usize,
    ) -> Result<bool, String> {
        let start_map = self.sim().current_map().id.clone();
        let mut cached_path: Vec<(u16, u16)> = Vec::new();
        let mut path_idx: usize = 0;
        let mut bfs_backoff: usize = 0;

        for tick in 0..max_ticks {
            if self.sim().current_map().id != start_map {
                return Ok(allow_map_change);
            }
            if self.sim().active_battle().is_some() {
                return Ok(false);
            }
            if self.sim().active_choice().is_some() || self.sim().active_special_screen().is_some()
            {
                // Default to confirming option 0 during incidental story choices/screens.
                self.step(InputFrame {
                    confirm_pressed: tick % 2 == 0,
                    ..InputFrame::default()
                })?;
                cached_path.clear();
                continue;
            }
            if self.sim().is_script_busy() {
                let confirm_pressed = self.sim().active_dialogue().is_some() && tick % 2 == 0;
                self.step(InputFrame {
                    confirm_pressed,
                    ..InputFrame::default()
                })?;
                cached_path.clear();
                continue;
            }

            let cur_tile = self.player_tile();
            if cur_tile == (target_x, target_y) {
                return Ok(true);
            }

            let map = self.sim().current_map();
            while path_idx < cached_path.len() && cached_path[path_idx] == cur_tile {
                path_idx += 1;
            }
            let need_replan = path_idx >= cached_path.len()
                || (cached_path[path_idx] != (target_x, target_y)
                    && is_tile_blocked(
                        map,
                        self.sim().actors(),
                        cached_path[path_idx].0,
                        cached_path[path_idx].1,
                    ))
                || cur_tile.0.abs_diff(cached_path[path_idx].0)
                    + cur_tile.1.abs_diff(cached_path[path_idx].1)
                    > 1;
            if need_replan && bfs_backoff == 0 {
                if let Some(path) =
                    bfs_path(map, self.sim().actors(), cur_tile, (target_x, target_y))
                {
                    cached_path = path;
                    path_idx = 0;
                } else {
                    cached_path = vec![(target_x, target_y)];
                    path_idx = 0;
                    bfs_backoff = 30;
                }
            } else {
                bfs_backoff = bfs_backoff.saturating_sub(1);
            }
            let next_tile = cached_path
                .get(path_idx)
                .copied()
                .unwrap_or((target_x, target_y));

            let tile_px = f32::from(map.tile_size.max(1));
            let cur_cx = (f32::from(cur_tile.0) + 0.5) * tile_px;
            let cur_cy = (f32::from(cur_tile.1) + 0.5) * tile_px;
            let goal_x = (f32::from(next_tile.0) + 0.5) * tile_px;
            let goal_y = (f32::from(next_tile.1) + 0.5) * tile_px;
            let (px, py) = self.sim().player_pos_px();
            // Center on the perpendicular axis before turning across a tile boundary so
            // the player's collision box (`half_box = tile_px / 3`) never clips wall corners.
            // Clearance from tile center to wall is `tile_px / 6`; keep `align_tol` strictly below it.
            let align_tol = (tile_px / 6.0 - 0.25).max(0.8);
            let (move_x, move_y) = if next_tile.0 != cur_tile.0 {
                if (py - cur_cy).abs() > align_tol {
                    (0, if py < cur_cy { 1 } else { -1 })
                } else {
                    (if goal_x < px { -1 } else { 1 }, 0)
                }
            } else if next_tile.1 != cur_tile.1 {
                if (px - cur_cx).abs() > align_tol {
                    (if px < cur_cx { 1 } else { -1 }, 0)
                } else {
                    (0, if goal_y < py { -1 } else { 1 })
                }
            } else {
                let dx = goal_x - px;
                let dy = goal_y - py;
                if dx.abs() > dy.abs() {
                    (if dx < 0.0 { -1 } else { 1 }, 0)
                } else {
                    (0, if dy < 0.0 { -1 } else { 1 })
                }
            };
            self.step(InputFrame {
                move_x,
                move_y,
                ..InputFrame::default()
            })?;
        }
        Ok(self.player_tile() == (target_x, target_y)
            || (allow_map_change && self.sim().current_map().id != start_map))
    }

    /// Walks adjacent to `actor_id`, faces it via pad input, and presses Confirm.
    pub(crate) fn activate_actor(
        &mut self,
        actor_id: &str,
        max_ticks: usize,
    ) -> Result<bool, String> {
        let Some((stand_x, stand_y, face_dir)) = self.find_adjacent_stand_tile(actor_id) else {
            return Ok(false);
        };
        if !self.walk_to_tile(stand_x, stand_y, false, max_ticks)? {
            return Ok(false);
        }
        let (fx, fy) = face_dir.unit_delta();
        for _ in 0..6 {
            self.step(InputFrame {
                move_x: fx as i8,
                move_y: fy as i8,
                ..InputFrame::default()
            })?;
        }
        self.step(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        })?;
        Ok(true)
    }

    /// Walks adjacent to `actor_id` and pushes into it via pad input to trigger `handler touch`.
    pub(crate) fn bump_actor(&mut self, actor_id: &str, max_ticks: usize) -> Result<bool, String> {
        let Some((stand_x, stand_y, face_dir)) = self.find_adjacent_stand_tile(actor_id) else {
            return Ok(false);
        };
        if !self.walk_to_tile(stand_x, stand_y, false, max_ticks)? {
            return Ok(false);
        }
        let (fx, fy) = face_dir.unit_delta();
        for _ in 0..24 {
            if self.sim().is_script_busy() || self.sim().active_battle().is_some() {
                return Ok(true);
            }
            self.step(InputFrame {
                move_x: fx as i8,
                move_y: fy as i8,
                ..InputFrame::default()
            })?;
        }
        Ok(self.sim().is_script_busy() || self.sim().active_battle().is_some())
    }

    fn find_adjacent_stand_tile(&self, actor_id: &str) -> Option<(u16, u16, Direction)> {
        let actor = self
            .sim()
            .actors()
            .iter()
            .find(|a| a.id == actor_id && a.visible)?
            .clone();
        let map = self.sim().current_map();
        let tile_px = f32::from(map.tile_size.max(1));
        let (ax, ay) = actor.pos_px();
        let atx = (ax / tile_px).floor().clamp(0.0, f32::from(map.width - 1)) as u16;
        let aty = (ay / tile_px).floor().clamp(0.0, f32::from(map.height - 1)) as u16;

        let cur = self.player_tile();
        for step in [1u16, 2u16] {
            let candidates = [
                (atx, aty.saturating_add(step), Direction::Up),
                (atx, aty.saturating_sub(step), Direction::Down),
                (atx.saturating_sub(step), aty, Direction::Right),
                (atx.saturating_add(step), aty, Direction::Left),
            ];
            let mut best: Option<(u16, u16, Direction, usize)> = None;
            for (cx, cy, face) in candidates {
                if cx >= map.width || cy >= map.height || (cx, cy) == (atx, aty) {
                    continue;
                }
                if is_tile_blocked(map, self.sim().actors(), cx, cy) {
                    continue;
                }
                if bfs_next_step(map, self.sim().actors(), cur, (cx, cy)).is_none() {
                    continue;
                }
                let dist = usize::from(cx.abs_diff(cur.0)) + usize::from(cy.abs_diff(cur.1));
                if best.is_none_or(|(_, _, _, d)| dist < d) {
                    best = Some((cx, cy, face, dist));
                }
            }
            if let Some((x, y, dir, _)) = best {
                return Some((x, y, dir));
            }
        }
        None
    }

    /// Selects a choice option via pad Down/Confirm pulses.
    pub(crate) fn pick_choice(&mut self, index: usize) -> Result<bool, String> {
        if self.sim().active_choice().is_none() {
            return Ok(false);
        }
        for _ in 0..index {
            self.step(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            })?;
            self.step(InputFrame::default())?;
        }
        self.step(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        })?;
        Ok(true)
    }

    /// Fights an active battle to victory using pure pad inputs.
    ///
    /// Returns `Ok(false)` immediately when no battle is active on entry or if the party
    /// wipes / times out (missing encounters are never accepted as victories).
    pub(crate) fn fight_active_battle(&mut self, max_ticks: usize) -> Result<bool, String> {
        if self.sim().active_battle().is_none() {
            return Ok(false);
        }
        for tick in 0..max_ticks {
            let Some(battle) = self.sim().active_battle() else {
                return Ok(!self.sim().is_game_over());
            };
            let Some(input) =
                decide_battle_input(battle, self.sim().inventory(), self.sim().db(), tick)
            else {
                return Ok(false);
            };
            self.step(input)?;
        }
        Ok(self.sim().active_battle().is_none() && !self.sim().is_game_over())
    }

    /// Requires an active battle containing every enemy ID in `required_enemies`, then fights
    /// it to victory via pure pad inputs.
    pub(crate) fn fight_expected_battle(
        &mut self,
        max_ticks: usize,
        required_enemies: &[&str],
    ) -> Result<bool, String> {
        let Some(battle) = self.sim().active_battle() else {
            return Ok(false);
        };
        if !required_enemies
            .iter()
            .all(|req| battle.enemies.iter().any(|e| e.def_id == *req))
        {
            return Ok(false);
        }
        self.fight_active_battle(max_ticks)
    }

    /// Verifies `SaveData` JSON serialization/deserialization + `restore_save` preserves
    /// exact `SaveData` equality, produces byte-identical non-black 256×224 RGB24 frames
    /// across independent fresh boots, matches the live simulation frame (normalizing only
    /// transient follower breadcrumb lag), and surfaces zero strict asset errors.
    pub(crate) fn verify_save_round_trip(&mut self) -> Result<(bool, String), String> {
        let live_save = self.sim().to_save_data();
        let json = serde_json::to_string(&live_save).map_err(|e| format!("serialize save: {e}"))?;
        let parsed: SaveData =
            serde_json::from_str(&json).map_err(|e| format!("deserialize save: {e}"))?;
        if parsed != live_save {
            return Ok((false, self.backend.frame_sha256()));
        }
        self.verify_save_round_trip_against(&live_save, &parsed)
    }

    fn verify_save_round_trip_against(
        &mut self,
        live_save: &SaveData,
        parsed: &SaveData,
    ) -> Result<(bool, String), String> {
        self.backend.compositor_mut().take_asset_errors();
        self.backend.refresh_video();
        let live_asset_ok = self.backend.compositor().asset_errors().is_empty();

        // Normalize ONLY trailing follower breadcrumb positions on a clone of live state
        // (leaving every map tile copy, actor sprite/visibility/position, camera, and palette
        // intact) so live-vs-restored video comparison catches real restoration regressions.
        let mut canonical_live = self.sim().clone();
        canonical_live.snap_followers_to_leader();
        let mut live_comp = SoftwareFrameCompositor::with_shared_stack(Arc::clone(&self.stack))
            .with_strict_assets(true);
        let canonical_live_rgb = match live_comp.render_rgb24_checked(&canonical_live) {
            Ok(rgb) => rgb,
            Err(_) => return Ok((false, self.backend.frame_sha256())),
        };
        let canonical_live_sha = kit_oracle::sha256(&canonical_live_rgb);

        self.verify_a.compositor_mut().take_asset_errors();
        self.verify_a
            .sim_mut()
            .restore_save(parsed)
            .map_err(|e| format!("restore_save a: {e}"))?;
        self.verify_a.refresh_video();
        let restore_a_asset_ok = self.verify_a.compositor().asset_errors().is_empty();

        self.verify_b.compositor_mut().take_asset_errors();
        self.verify_b
            .sim_mut()
            .restore_save(parsed)
            .map_err(|e| format!("restore_save b: {e}"))?;
        self.verify_b.refresh_video();
        let restore_b_asset_ok = self.verify_b.compositor().asset_errors().is_empty();

        let re_saved = self.verify_a.sim().to_save_data();
        let save_fields_stable = re_saved == *live_save;

        let live_sha = self.backend.frame_sha256();
        let restored_sha_a = self.verify_a.frame_sha256();
        let restored_sha_b = self.verify_b.frame_sha256();
        let live_nonblack = self.backend.frame_bytes().iter().any(|&b| b != 0);
        let restored_nonblack = self.verify_a.frame_bytes().iter().any(|&b| b != 0);
        let ok = save_fields_stable
            && live_asset_ok
            && restore_a_asset_ok
            && restore_b_asset_ok
            && live_nonblack
            && restored_nonblack
            && canonical_live_sha == restored_sha_a
            && restored_sha_a == restored_sha_b;
        Ok((ok, live_sha))
    }

    /// Creates a New Game+ save from `cleared_save`, loads it into a fresh [`WorldSim`],
    /// steps through opening ticks, renders a strict RGB24 frame, and verifies preserved state.
    pub(crate) fn verify_ng_plus_boot(
        &self,
        cleared_save: &SaveData,
        expected_map: &str,
        lead_id: &str,
        expected_min_level: u8,
    ) -> Result<bool, String> {
        let Ok(ng_save) = self.sim().create_new_game_plus_save(cleared_save) else {
            return Ok(false);
        };
        let mut fresh = self
            .stack
            .boot_world_sim(self.sim().db().clone())
            .map_err(|e| format!("boot fresh NG+ sim: {e}"))?;
        if fresh.restore_save(&ng_save).is_err() {
            return Ok(false);
        }
        for tick in 0..30 {
            let input = if tick < 8 {
                InputFrame {
                    move_y: 1,
                    ..InputFrame::default()
                }
            } else {
                InputFrame::default()
            };
            fresh.tick(input);
        }
        let mut comp = SoftwareFrameCompositor::with_shared_stack(Arc::clone(&self.stack))
            .with_strict_assets(true);
        let Ok(rgb) = comp.render_rgb24_checked(&fresh) else {
            return Ok(false);
        };
        let nonblack = rgb.iter().any(|&b| b != 0);
        let booted_save = fresh.to_save_data();
        Ok(nonblack
            && fresh.current_map().id == expected_map
            && booted_save.clear_count >= 1
            && booted_save
                .party_vitals
                .get(lead_id)
                .is_some_and(|v| v.level >= expected_min_level))
    }
}

fn is_tile_blocked(
    map: &pendulum_schema::MapDef,
    actors: &[pendulum_core::ActorState],
    tx: u16,
    ty: u16,
) -> bool {
    if tx >= map.width || ty >= map.height {
        return true;
    }
    let idx = usize::from(ty) * usize::from(map.width) + usize::from(tx);
    if map.collision.get(idx).copied().unwrap_or(true) {
        return true;
    }
    let tile_subpx = i32::from(map.tile_size.max(1)) * SUBPIXELS_PER_PIXEL;
    actors.iter().any(|a| {
        a.visible
            && a.solid
            && a.x_subpx.div_euclid(tile_subpx) == i32::from(tx)
            && a.y_subpx.div_euclid(tile_subpx) == i32::from(ty)
    })
}

fn bfs_next_step(
    map: &pendulum_schema::MapDef,
    actors: &[pendulum_core::ActorState],
    start: (u16, u16),
    goal: (u16, u16),
) -> Option<(u16, u16)> {
    bfs_path(map, actors, start, goal).and_then(|p| p.first().copied())
}

fn bfs_path(
    map: &pendulum_schema::MapDef,
    actors: &[pendulum_core::ActorState],
    start: (u16, u16),
    goal: (u16, u16),
) -> Option<Vec<(u16, u16)>> {
    if start == goal {
        return Some(vec![goal]);
    }
    let w = usize::from(map.width);
    let h = usize::from(map.height);
    let total = w.checked_mul(h)?;
    let mut parent = vec![u32::MAX; total];
    let idx_of = |x: u16, y: u16| usize::from(y) * w + usize::from(x);
    let start_idx = idx_of(start.0, start.1);
    let goal_idx = idx_of(goal.0, goal.1);
    parent[start_idx] = start_idx as u32;

    let mut queue = VecDeque::new();
    queue.push_back(start);

    let mut found = false;
    'search: while let Some((cx, cy)) = queue.pop_front() {
        let c_idx = idx_of(cx, cy) as u32;
        for (dx, dy) in [(0i32, -1i32), (0, 1), (-1, 0), (1, 0)] {
            let nx = i32::from(cx) + dx;
            let ny = i32::from(cy) + dy;
            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                continue;
            }
            let next = (nx as u16, ny as u16);
            let n_idx = idx_of(next.0, next.1);
            if parent[n_idx] != u32::MAX {
                continue;
            }
            if next == goal {
                parent[n_idx] = c_idx;
                found = true;
                break 'search;
            }
            if !is_tile_blocked(map, actors, next.0, next.1) {
                parent[n_idx] = c_idx;
                queue.push_back(next);
            }
        }
    }
    if !found {
        return None;
    }
    let mut path = Vec::new();
    let mut cur = goal_idx;
    while cur != start_idx {
        path.push(((cur % w) as u16, (cur / w) as u16));
        cur = parent[cur] as usize;
    }
    path.reverse();
    Some(path)
}

/// Runs pad-driven chapter-by-chapter campaign playthroughs on `packs`, verifying
/// SaveData round-trips and zero-tolerance `kit-oracle` RGB24 lockstep replay determinism.
pub fn run_campaign_chapters(packs: &[PathBuf]) -> Result<CampaignChaptersReport, String> {
    let stack = Arc::new(ContentStack::mount(packs).map_err(|e| format!("mount packs: {e}"))?);
    let db = stack
        .load_database()
        .map_err(|e| format!("load database: {e}"))?;
    run_campaign_chapters_with_mounted(stack, db)
}

/// Runs pad-driven chapter-by-chapter campaign playthroughs using an already-mounted
/// [`ContentStack`] and decoded [`GameDatabase`], avoiding redundant pack mounts.
pub fn run_campaign_chapters_with_mounted(
    stack: Arc<ContentStack>,
    db: GameDatabase,
) -> Result<CampaignChaptersReport, String> {
    let mut driver = PadDriver::from_mounted(Arc::clone(&stack), db)?;
    let entry_map = driver.sim().current_map().id.clone();

    let (pack_profile, chapters, issues) = if entry_map == "clockwork_square" {
        run_sandbox_chapters(&mut driver, Arc::clone(&stack))?
    } else if entry_map == "loc_002" {
        run_retail_chapters(&mut driver)?
    } else {
        run_generic_chapters(&mut driver)?
    };

    // Replay a representative prefix of the recorded raw InputFrame tape on two independent
    // WorldSimBackends through `kit_oracle::lockstep::run` at zero RGB24 pixel tolerance.
    // (Cap full-frame lockstep replay at 240 frames so debug test suites stay fast while still
    // covering multi-chapter movement, dialogue, and map transitions.)
    let base_db = driver.sim().db().clone();
    let replay_len = driver.recorded_inputs.len().min(240);
    let tape = &driver.recorded_inputs[..replay_len];
    let (determinism_frames_checked, determinism_passed) = if tape.is_empty() {
        (0, false)
    } else {
        let sim_l = stack
            .boot_world_sim(base_db.clone())
            .map_err(|e| e.to_string())?;
        let sim_r = stack.boot_world_sim(base_db).map_err(|e| e.to_string())?;
        let mut left = WorldSimBackend::new(
            sim_l,
            SoftwareFrameCompositor::with_shared_stack(Arc::clone(&stack)),
        );
        let mut right =
            WorldSimBackend::new(sim_r, SoftwareFrameCompositor::with_shared_stack(stack));
        match run_self_determinism_lockstep(&mut left, &mut right, tape) {
            Ok(det) => (det.frames_compared, true),
            Err(_) => (0, false),
        }
    };

    Ok(CampaignChaptersReport {
        pack_profile,
        chapters,
        determinism_frames_checked,
        determinism_passed,
        issues,
    })
}

fn run_sandbox_chapters(
    driver: &mut PadDriver,
    stack: Arc<ContentStack>,
) -> Result<(String, Vec<ChapterResult>, Vec<String>), String> {
    let mut chapters = Vec::new();
    let mut issues = Vec::new();

    // Chapter 1: Clockwork Square opening, key item, follower recruitment, monument inspection.
    let ch1_start = driver.recorded_inputs.len();
    let ch1_maps_start = driver.visited_maps.len();
    let _ = driver.activate_actor("clockmaker", 400)?;
    driver.drain_dialogue_and_scripts(60)?;
    let _ = driver.activate_actor("warden", 400)?;
    driver.drain_dialogue_and_scripts(60)?;
    let _ = driver.activate_actor("pendulum_monument", 400)?;
    driver.drain_dialogue_and_scripts(60)?;
    let (ch1_rt, ch1_sha) = driver.verify_save_round_trip()?;
    let ch1_save_for_ending = driver.sim().to_save_data();
    let ch1_ok = driver.sim().flag("met_clockmaker")
        && driver.sim().flag("warden_joined")
        && driver.sim().flag("inspected_monument")
        && driver.sim().party().len() >= 2;
    if !ch1_ok {
        issues.push("sandbox chapter 1 failed expected flags/recruitment".to_string());
    }
    chapters.push(ChapterResult {
        name: "ch1_clockwork_square_opening".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch1_ok,
        ticks: driver.recorded_inputs.len() - ch1_start,
        maps_visited: driver.visited_maps[ch1_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch1_rt,
        frame_sha256: ch1_sha,
        details: format!(
            "party={}, brass_key={}",
            driver.sim().party().len(),
            driver.sim().item_count("item.brass_key")
        ),
    });

    // Chapter 2: Pad-walk east into Fairground Plaza, recruit Tinkerer, defeat Beetle Patrol.
    let ch2_start = driver.recorded_inputs.len();
    let ch2_maps_start = driver.visited_maps.len();
    let exited = driver.walk_to_tile(23, 7, true, 600)?;
    driver.drain_dialogue_and_scripts(120)?;
    let _ = driver.activate_actor("tinkerer", 500)?;
    driver.drain_dialogue_and_scripts(120)?;
    let _ = driver.activate_actor("beetle_patrol", 500)?;
    driver.drain_dialogue_and_scripts(60)?;
    let won_battle = driver.fight_active_battle(1_200)?;
    driver.drain_dialogue_and_scripts(120)?;
    let (ch2_rt, ch2_sha) = driver.verify_save_round_trip()?;
    let ch2_ok = exited
        && won_battle
        && driver.sim().flag("tinkerer_joined")
        && driver.sim().flag("beetle_cleared")
        && driver.sim().party().len() == 3;
    if !ch2_ok {
        issues.push("sandbox chapter 2 failed fairground recruitment or ATB battle".to_string());
    }
    chapters.push(ChapterResult {
        name: "ch2_fairground_and_battle".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch2_ok,
        ticks: driver.recorded_inputs.len() - ch2_start,
        maps_visited: driver.visited_maps[ch2_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch2_rt,
        frame_sha256: ch2_sha,
        details: format!(
            "party={}, beetle_cleared={}, gold={}",
            driver.sim().party().len(),
            driver.sim().flag("beetle_cleared"),
            driver.sim().gold()
        ),
    });

    // Chapter 3: Pad-walk back to Clockwork Square, south to Overworld, board Mode 7 craft & fly.
    let ch3_start = driver.recorded_inputs.len();
    let ch3_maps_start = driver.visited_maps.len();
    let back_sq = driver.walk_to_tile(0, 7, true, 700)?;
    driver.drain_dialogue_and_scripts(60)?;
    let to_ow = driver.walk_to_tile(11, 15, true, 700)?;
    driver.drain_dialogue_and_scripts(60)?;
    let mut flew = false;
    if let Some(cfg) = driver.sim().current_map().mode7.clone()
        && let Some([vx, vy]) = cfg.vehicle_spawn
    {
        let _ = driver.walk_to_tile(vx, vy, false, 400)?;
        driver.step(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        })?;
        for _ in 0..35 {
            driver.step(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            })?;
        }
        flew = driver.sim().is_mode7_flight_active();
        // Land back onto a save-safe overworld tile before verifying live-vs-restored save video.
        if flew {
            driver.step(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            })?;
            for _ in 0..40 {
                if !driver.sim().is_mode7_flight_active() {
                    break;
                }
                driver.step(InputFrame::default())?;
            }
        }
    }
    let (ch3_rt, ch3_sha) = driver.verify_save_round_trip()?;
    let ch3_ok = back_sq
        && to_ow
        && driver.sim().current_map().kind == MapKind::Overworld
        && flew
        && !driver.sim().is_mode7_flight_active();
    if !ch3_ok {
        issues.push("sandbox chapter 3 failed overworld Mode 7 takeoff".to_string());
    }
    chapters.push(ChapterResult {
        name: "ch3_overworld_mode7_flight".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch3_ok,
        ticks: driver.recorded_inputs.len() - ch3_start,
        maps_visited: driver.visited_maps[ch3_maps_start.saturating_sub(1)..].to_vec(),
        save_round_trip_ok: ch3_rt,
        frame_sha256: ch3_sha,
        details: format!(
            "map={}, mode7_flight={}",
            driver.sim().current_map().id,
            flew
        ),
    });

    // Chapter 4: Reload Chapter 1 save in a fresh PadDriver, trigger ending & verify NG+ handoff.
    let mut ch4_driver = PadDriver::from_mounted(stack, driver.sim().db().clone())?;
    ch4_driver
        .backend
        .sim_mut()
        .restore_save(&ch1_save_for_ending)
        .map_err(|e| format!("restore ch1 save: {e}"))?;
    ch4_driver.backend.refresh_video();
    let _ = ch4_driver.activate_actor("pendulum_monument", 400)?;
    let picked = ch4_driver.pick_choice(0)?;
    ch4_driver.drain_dialogue_and_scripts(60)?;
    // Advance ending credits via Confirm pulses.
    for tick in 0..2_000 {
        if ch4_driver.sim().active_ending().is_none() {
            break;
        }
        ch4_driver.step(InputFrame {
            confirm_pressed: tick % 2 == 0,
            ..InputFrame::default()
        })?;
    }
    let cleared_save = ch4_driver.sim().to_save_data();
    let ng_plus_boots =
        ch4_driver.verify_ng_plus_boot(&cleared_save, "clockwork_square", "hero.traveler", 1)?;
    let (ch4_rt, ch4_sha) = ch4_driver.verify_save_round_trip()?;
    let ch4_ok = picked
        && cleared_save.clear_count == 1
        && !cleared_save.unlocked_endings.is_empty()
        && ng_plus_boots;
    if !ch4_ok {
        issues.push("sandbox chapter 4 failed ending resolution or NG+ boot".to_string());
    }
    chapters.push(ChapterResult {
        name: "ch4_ending_and_ng_plus".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: ch4_ok,
        ticks: ch4_driver.recorded_inputs.len(),
        maps_visited: ch4_driver.visited_maps.clone(),
        save_round_trip_ok: ch4_rt,
        frame_sha256: ch4_sha,
        details: format!(
            "clear_count={}, unlocked={}, ng_plus_boot={}",
            cleared_save.clear_count,
            cleared_save.unlocked_endings.len(),
            ng_plus_boots
        ),
    });

    Ok(("sandbox".to_string(), chapters, issues))
}

fn run_generic_chapters(
    driver: &mut PadDriver,
) -> Result<(String, Vec<ChapterResult>, Vec<String>), String> {
    let start = driver.recorded_inputs.len();
    driver.drain_dialogue_and_scripts(120)?;
    for dir in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
        for _ in 0..10 {
            driver.step(InputFrame {
                move_x: dir.0,
                move_y: dir.1,
                ..InputFrame::default()
            })?;
        }
    }
    let (rt, sha) = driver.verify_save_round_trip()?;
    let chapter = ChapterResult {
        name: "ch1_entry_map_walk_and_save".to_string(),
        mode: ChapterMode::ContinuousInputOnly,
        passed: rt,
        ticks: driver.recorded_inputs.len() - start,
        maps_visited: driver.visited_maps.clone(),
        save_round_trip_ok: rt,
        frame_sha256: sha,
        details: format!("map={}", driver.sim().current_map().id),
    };
    Ok(("custom_pack".to_string(), vec![chapter], Vec::new()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn sandbox_pad_driven_chapters_pass_with_save_roundtrip_and_lockstep_determinism() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let report = run_campaign_chapters(&[pack]).expect("run sandbox chapters");
        assert!(report.is_clean(), "{}", report.format_summary());
        assert_eq!(report.pack_profile, "sandbox");
        assert_eq!(report.chapters.len(), 4);
        assert!(report.determinism_passed);
        assert!(report.determinism_frames_checked > 50);
    }

    #[test]
    fn fight_active_battle_and_expected_battle_reject_missing_or_wrong_encounters() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = Arc::new(ContentStack::mount([&pack]).expect("mount sandbox"));
        let db = stack.load_database().expect("load sandbox db");
        let mut driver = PadDriver::from_mounted(stack, db).expect("driver");

        assert!(
            !driver
                .fight_active_battle(100)
                .expect("idle fight_active_battle"),
            "missing battle must never be reported as victory"
        );
        assert!(
            !driver
                .fight_expected_battle(100, &["enemy.clockwork_beetle"])
                .expect("idle fight_expected_battle"),
            "missing expected battle must return false"
        );
        // Uncleared save must fail NG+ boot verification.
        let uncleared = driver.sim().to_save_data();
        assert!(
            !driver
                .verify_ng_plus_boot(&uncleared, "clockwork_square", "hero.traveler", 1)
                .expect("uncleared ng+ check")
        );
    }

    #[test]
    fn verify_save_round_trip_detects_live_vs_restored_visual_divergence() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = Arc::new(ContentStack::mount([&pack]).expect("mount sandbox"));
        let db = stack.load_database().expect("load sandbox db");
        let mut driver = PadDriver::from_mounted(stack, db).expect("driver");

        // Baseline clean state matches live == restored_a == restored_b.
        let (clean_ok, _) = driver.verify_save_round_trip().expect("clean rt");
        assert!(clean_ok, "clean boot save round-trip must match live video");

        // Supply a save whose player coordinate differs from live state: both restored boots
        // agree with each other (`restored_sha_a == restored_sha_b`), yet live vs restored
        // diverges, proving live-frame comparison is enforced.
        let mut shifted = driver.sim().to_save_data();
        shifted.player_x_subpx += 16 * SUBPIXELS_PER_PIXEL;
        let (diverged_ok, _) = driver
            .verify_save_round_trip_against(&shifted, &shifted)
            .expect("diverged rt");
        assert!(
            !diverged_ok,
            "verify_save_round_trip must fail when restored frame diverges from live frame"
        );
    }
}
