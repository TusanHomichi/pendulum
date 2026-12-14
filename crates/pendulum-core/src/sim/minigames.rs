use pendulum_schema::{MapDef, MinigameKind, Mode7Config, Mode7RaceConfig, TimedReflexConfig};

use crate::mode7::Mode7Camera;

use super::WorldSim;
use super::rpg::add_inventory;
use super::types::{InputFrame, SUBPIXELS_PER_PIXEL};

/// Outcome recorded when a minigame finishes or is forfeited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinigameResult {
    pub won: bool,
    pub summary: String,
    pub gold_awarded: u32,
    pub item_awarded: Option<(String, u16)>,
}

/// Lifecycle phase for an active Mode 7 race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RacePhase {
    Countdown { ticks_remaining: u16 },
    Racing,
    Finished(MinigameResult),
}

/// Deterministic 60Hz state for a projected Mode 7 racing sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveMode7Race {
    pub minigame_id: String,
    pub name: String,
    pub track_map: String,
    pub racer_name: String,
    pub rival_name: String,
    pub phase: RacePhase,
    pub elapsed_ticks: u16,
    pub time_limit_ticks: u16,
    pub start_x_px: f32,
    pub start_y_px: f32,
    pub road_half_width_subpx: i32,
    pub course_length_subpx: i64,
    pub progress_subpx: i64,
    pub prev_progress_subpx: i64,
    pub lateral_subpx: i32,
    pub prev_lateral_subpx: i32,
    pub speed_subpx: i32,
    pub steer_input: i8,
    pub boost_charges_remaining: u8,
    pub boost_charges_max: u8,
    pub boost_ticks_remaining: u16,
    pub rival_progress_subpx: i64,
    pub prev_rival_progress_subpx: i64,
    pub rival_lateral_subpx: i32,
    pub prev_rival_lateral_subpx: i32,
    pub collision_count: u16,
    base_speed_subpx: i32,
    boost_speed_subpx: i32,
    steer_speed_subpx: i32,
    boost_duration_ticks: u16,
    rival_speed_subpx: i32,
    rival_surge_subpx: i32,
}

impl ActiveMode7Race {
    pub fn player_world_pos_px(&self, alpha: f32, map_h_px: f32, wrap_edges: bool) -> (f32, f32) {
        let a = f64::from(alpha.clamp(0.0, 1.0));
        let lat_subpx = self.prev_lateral_subpx as f64
            + (self.lateral_subpx - self.prev_lateral_subpx) as f64 * a;
        let prog_subpx = self.prev_progress_subpx as f64
            + (self.progress_subpx - self.prev_progress_subpx) as f64 * a;
        let world_x = self.start_x_px + (lat_subpx as f32) / SUBPIXELS_PER_PIXEL as f32;
        let raw_y = self.start_y_px - (prog_subpx as f32) / SUBPIXELS_PER_PIXEL as f32;
        let world_y = if wrap_edges && map_h_px > 0.0 {
            raw_y.rem_euclid(map_h_px)
        } else {
            raw_y
        };
        (world_x, world_y)
    }

    pub fn rival_world_pos_px(&self, alpha: f32, map_h_px: f32, wrap_edges: bool) -> (f32, f32) {
        let a = f64::from(alpha.clamp(0.0, 1.0));
        let lat_subpx = self.prev_rival_lateral_subpx as f64
            + (self.rival_lateral_subpx - self.prev_rival_lateral_subpx) as f64 * a;
        let prog_subpx = self.prev_rival_progress_subpx as f64
            + (self.rival_progress_subpx - self.prev_rival_progress_subpx) as f64 * a;
        let world_x = self.start_x_px + (lat_subpx as f32) / SUBPIXELS_PER_PIXEL as f32;
        let raw_y = self.start_y_px - (prog_subpx as f32) / SUBPIXELS_PER_PIXEL as f32;
        let world_y = if wrap_edges && map_h_px > 0.0 {
            raw_y.rem_euclid(map_h_px)
        } else {
            raw_y
        };
        (world_x, world_y)
    }

    pub fn progress_pct(&self) -> u8 {
        if self.course_length_subpx <= 0 {
            return 100;
        }
        let pct = (self.progress_subpx.clamp(0, self.course_length_subpx) * 100)
            / self.course_length_subpx;
        pct.min(100) as u8
    }

    pub const fn is_leading(&self) -> bool {
        self.progress_subpx >= self.rival_progress_subpx
    }

    pub const fn gap_px(&self) -> i32 {
        ((self.progress_subpx - self.rival_progress_subpx) / SUBPIXELS_PER_PIXEL as i64) as i32
    }
}

/// Judgment classification for one pendulum strike in a timed reflex minigame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflexJudgment {
    Perfect,
    Good,
    Miss,
}

/// Lifecycle phase for an active timed reflex minigame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflexPhase {
    Active,
    Finished(MinigameResult),
}

/// Deterministic 60Hz state for a fairground/era timed pendulum strike minigame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTimedReflex {
    pub minigame_id: String,
    pub name: String,
    pub phase: ReflexPhase,
    pub round: u8,
    pub total_rounds: u8,
    pub score: u32,
    pub target_score: u32,
    pub streak: u8,
    pub cursor_pos: u16,
    pub cursor_dir: i8,
    pub good_half_width: u16,
    pub perfect_half_width: u16,
    pub round_ticks_remaining: u16,
    pub round_time_ticks: u16,
    pub last_judgment: Option<(ReflexJudgment, u32)>,
    base_cursor_speed: u16,
    good_points: u32,
    perfect_points: u32,
}

/// Active interactive minigame temporarily taking focus over field exploration.
#[derive(Debug, Clone, PartialEq)]
pub enum ActiveMinigame {
    Mode7Race(ActiveMode7Race),
    TimedReflex(ActiveTimedReflex),
}

impl WorldSim {
    pub fn active_minigame(&self) -> Option<&ActiveMinigame> {
        self.active_minigame.as_ref()
    }

    pub fn is_minigame_active(&self) -> bool {
        self.active_minigame.is_some()
    }

    pub fn active_mode7_race(&self) -> Option<&ActiveMode7Race> {
        match self.active_minigame.as_ref() {
            Some(ActiveMinigame::Mode7Race(race)) => Some(race),
            _ => None,
        }
    }

    pub fn active_timed_reflex(&self) -> Option<&ActiveTimedReflex> {
        match self.active_minigame.as_ref() {
            Some(ActiveMinigame::TimedReflex(reflex)) => Some(reflex),
            _ => None,
        }
    }

    pub fn is_mode7_active(&self) -> bool {
        self.is_mode7_flight_active() || self.active_mode7_race().is_some()
    }

    pub fn active_mode7_map(&self) -> Option<&MapDef> {
        if let Some(race) = self.active_mode7_race() {
            return self
                .db
                .maps
                .get(&race.track_map)
                .filter(|m| m.mode7.is_some());
        }
        let map = self.current_map();
        map.mode7.is_some().then_some(map)
    }

    /// Returns the active Mode 7 map, camera, and config (racing takes priority over flight).
    pub fn active_mode7_view(&self, alpha: f32) -> Option<(&MapDef, Mode7Camera, &Mode7Config)> {
        if let Some(race) = self.active_mode7_race() {
            let track = self.db.maps.get(&race.track_map)?;
            let cfg = track.mode7.as_ref()?;
            let map_h_px = f32::from(track.height) * f32::from(track.tile_size);
            let (px, py) = race.player_world_pos_px(alpha, map_h_px, cfg.wrap_edges);
            let cam = Mode7Camera::from_craft(px, py, 0.0, cfg.cruise_altitude_px, cfg);
            return Some((track, cam, cfg));
        }
        let map = self.current_map();
        let cfg = map.mode7.as_ref()?;
        let flight = self.overworld_flight.as_ref().filter(|f| f.is_airborne())?;
        let tile_px = f32::from(map.tile_size);
        let map_w_px = f32::from(map.width) * tile_px;
        let map_h_px = f32::from(map.height) * tile_px;
        let (cx, cy) = flight.craft_pos_interpolated_px(alpha, map_w_px, map_h_px, cfg.wrap_edges);
        let yaw_rad = flight.yaw_interpolated_rad(alpha);
        let alt_px = flight.altitude_interpolated_px(alpha);
        Some((
            map,
            Mode7Camera::from_craft(cx, cy, yaw_rad, alt_px, cfg),
            cfg,
        ))
    }

    pub fn start_minigame(&mut self, minigame_id: &str) -> bool {
        if self.active_battle.is_some() || self.active_minigame.is_some() {
            return false;
        }
        let Some(def) = self.db.minigames.get(minigame_id).cloned() else {
            return false;
        };

        let active = match &def.kind {
            MinigameKind::Mode7Race(cfg) => {
                let Some(track) = self
                    .db
                    .maps
                    .get(&cfg.track_map)
                    .filter(|m| m.mode7.is_some())
                else {
                    return false;
                };
                ActiveMinigame::Mode7Race(init_mode7_race(minigame_id, &def.name, cfg, track))
            }
            MinigameKind::TimedReflex(cfg) => {
                ActiveMinigame::TimedReflex(init_timed_reflex(minigame_id, &def.name, cfg))
            }
        };

        self.pre_minigame_music = self.active_music.clone();
        if let Some(track) = def.music {
            self.active_music = Some(track);
        }
        self.active_minigame = Some(active);
        true
    }

    pub(super) fn snapshot_prev_minigame(&mut self) {
        if let Some(ActiveMinigame::Mode7Race(race)) = &mut self.active_minigame {
            race.prev_progress_subpx = race.progress_subpx;
            race.prev_lateral_subpx = race.lateral_subpx;
            race.prev_rival_progress_subpx = race.rival_progress_subpx;
            race.prev_rival_lateral_subpx = race.rival_lateral_subpx;
        }
    }

    pub(super) fn tick_active_minigame(&mut self, input: InputFrame) -> bool {
        let Some(active) = self.active_minigame.take() else {
            return false;
        };

        match active {
            ActiveMinigame::Mode7Race(mut race) => {
                let finished_now = self.step_mode7_race(&mut race, input);
                if finished_now {
                    self.active_music = self.pre_minigame_music.take();
                    self.queued_sfx.push("sfx.confirm".to_string());
                    self.drain_script_queue();
                } else {
                    self.active_minigame = Some(ActiveMinigame::Mode7Race(race));
                }
            }
            ActiveMinigame::TimedReflex(mut reflex) => {
                let finished_now = self.step_timed_reflex(&mut reflex, input);
                if finished_now {
                    self.active_music = self.pre_minigame_music.take();
                    self.queued_sfx.push("sfx.confirm".to_string());
                    self.drain_script_queue();
                } else {
                    self.active_minigame = Some(ActiveMinigame::TimedReflex(reflex));
                }
            }
        }
        true
    }

    fn step_mode7_race(&mut self, race: &mut ActiveMode7Race, input: InputFrame) -> bool {
        match &race.phase {
            RacePhase::Countdown { ticks_remaining } => {
                if input.cancel_pressed {
                    let result = self.apply_minigame_outcome(&race.minigame_id, false, "Forfeit!");
                    race.phase = RacePhase::Finished(result);
                    return false;
                }
                if *ticks_remaining > 1 {
                    race.phase = RacePhase::Countdown {
                        ticks_remaining: ticks_remaining - 1,
                    };
                } else {
                    race.phase = RacePhase::Racing;
                    self.queued_sfx.push("sfx.atb_ready".to_string());
                }
                false
            }
            RacePhase::Racing => {
                if input.cancel_pressed {
                    let result = self.apply_minigame_outcome(&race.minigame_id, false, "Forfeit!");
                    race.phase = RacePhase::Finished(result);
                    return false;
                }

                race.elapsed_ticks = race.elapsed_ticks.saturating_add(1);
                race.steer_input = input.move_x.clamp(-1, 1);
                race.lateral_subpx = (race.lateral_subpx
                    + i32::from(race.steer_input) * race.steer_speed_subpx)
                    .clamp(-race.road_half_width_subpx, race.road_half_width_subpx);

                if input.confirm_pressed
                    && race.boost_ticks_remaining == 0
                    && race.boost_charges_remaining > 0
                {
                    race.boost_charges_remaining -= 1;
                    race.boost_ticks_remaining = race.boost_duration_ticks;
                    self.queued_sfx.push("sfx.tech".to_string());
                    self.trigger_screen_shake(2, 12);
                }

                let is_boosting = race.boost_ticks_remaining > 0;
                let mut speed = if is_boosting {
                    race.boost_ticks_remaining -= 1;
                    race.boost_speed_subpx
                } else if input.move_y > 0 {
                    (race.base_speed_subpx * 3) / 4
                } else {
                    race.base_speed_subpx
                };
                if race.lateral_subpx.abs() > (race.road_half_width_subpx * 85) / 100 {
                    speed = (speed * 4) / 5;
                }
                race.speed_subpx = speed;
                race.progress_subpx += i64::from(speed);

                // Deterministic triangle-wave weaving lane target for rival.
                let half_sweep = (race.road_half_width_subpx / 2).max(16 * SUBPIXELS_PER_PIXEL);
                let cycle = i32::from(race.elapsed_ticks % 160);
                let tri = if cycle < 80 { cycle } else { 160 - cycle };
                let target_lat = -half_sweep + (tri * half_sweep * 2) / 80;
                let lat_delta = target_lat - race.rival_lateral_subpx;
                let rival_steer = (race.steer_speed_subpx / 2).max(8);
                race.rival_lateral_subpx += lat_delta.signum() * lat_delta.abs().min(rival_steer);

                let rival_speed = race.rival_speed_subpx
                    + if race.rival_progress_subpx < race.progress_subpx {
                        race.rival_surge_subpx
                    } else {
                        0
                    };
                race.rival_progress_subpx += i64::from(rival_speed);

                // Side-by-side bumper collision when racers overlap longitudinally and laterally.
                if (race.progress_subpx - race.rival_progress_subpx).abs()
                    < i64::from(18 * SUBPIXELS_PER_PIXEL)
                    && (race.lateral_subpx - race.rival_lateral_subpx).abs()
                        < 16 * SUBPIXELS_PER_PIXEL
                {
                    race.collision_count = race.collision_count.saturating_add(1);
                    let sep = 12 * SUBPIXELS_PER_PIXEL;
                    let sign = if race.lateral_subpx <= race.rival_lateral_subpx {
                        -1
                    } else {
                        1
                    };
                    race.lateral_subpx = (race.lateral_subpx + sign * sep)
                        .clamp(-race.road_half_width_subpx, race.road_half_width_subpx);
                    race.rival_lateral_subpx = (race.rival_lateral_subpx - sign * sep)
                        .clamp(-race.road_half_width_subpx, race.road_half_width_subpx);
                    if is_boosting {
                        race.rival_progress_subpx =
                            (race.rival_progress_subpx - i64::from(SUBPIXELS_PER_PIXEL)).max(0);
                    } else {
                        race.progress_subpx =
                            (race.progress_subpx - i64::from(SUBPIXELS_PER_PIXEL / 2)).max(0);
                    }
                    self.queued_sfx.push("sfx.attack".to_string());
                }

                let player_done = race.progress_subpx >= race.course_length_subpx;
                let rival_done = race.rival_progress_subpx >= race.course_length_subpx;
                if player_done || rival_done {
                    let won = race.progress_subpx >= race.rival_progress_subpx;
                    let summary = if won {
                        format!(
                            "Victory! Crossed finish +{} px ahead of {}.",
                            race.gap_px().max(0),
                            race.rival_name
                        )
                    } else {
                        format!(
                            "Defeat! {} finished {} px ahead.",
                            race.rival_name,
                            (-race.gap_px()).max(1)
                        )
                    };
                    let result = self.apply_minigame_outcome(&race.minigame_id, won, &summary);
                    race.phase = RacePhase::Finished(result);
                } else if race.elapsed_ticks >= race.time_limit_ticks {
                    let result = self.apply_minigame_outcome(
                        &race.minigame_id,
                        false,
                        "Time expired before finishing the course.",
                    );
                    race.phase = RacePhase::Finished(result);
                }
                false
            }
            RacePhase::Finished(_) => input.confirm_pressed || input.cancel_pressed,
        }
    }

    fn step_timed_reflex(&mut self, reflex: &mut ActiveTimedReflex, input: InputFrame) -> bool {
        match &reflex.phase {
            ReflexPhase::Active => {
                if input.cancel_pressed {
                    let result =
                        self.apply_minigame_outcome(&reflex.minigame_id, false, "Challenge ended.");
                    reflex.phase = ReflexPhase::Finished(result);
                    return false;
                }

                let step = i32::from(
                    reflex
                        .base_cursor_speed
                        .saturating_add(u16::from(reflex.round).saturating_mul(4))
                        .min(500),
                );
                let next = i32::from(reflex.cursor_pos) + i32::from(reflex.cursor_dir) * step;
                if next >= 1000 {
                    reflex.cursor_pos = (2000 - next).clamp(0, 1000) as u16;
                    reflex.cursor_dir = -1;
                } else if next <= 0 {
                    reflex.cursor_pos = (-next).clamp(0, 1000) as u16;
                    reflex.cursor_dir = 1;
                } else {
                    reflex.cursor_pos = next as u16;
                }

                if reflex.round_ticks_remaining > 0 {
                    reflex.round_ticks_remaining -= 1;
                }

                if input.confirm_pressed || reflex.round_ticks_remaining == 0 {
                    let (judgment, points) = if input.confirm_pressed {
                        let dist = reflex.cursor_pos.abs_diff(500);
                        if dist <= reflex.perfect_half_width {
                            reflex.streak = reflex.streak.saturating_add(1);
                            self.queued_sfx.push("sfx.join_chime".to_string());
                            (ReflexJudgment::Perfect, reflex.perfect_points)
                        } else if dist <= reflex.good_half_width {
                            reflex.streak = reflex.streak.saturating_add(1);
                            self.queued_sfx.push("sfx.confirm".to_string());
                            (ReflexJudgment::Good, reflex.good_points)
                        } else {
                            reflex.streak = 0;
                            self.queued_sfx.push("sfx.buzzer".to_string());
                            (ReflexJudgment::Miss, 0)
                        }
                    } else {
                        reflex.streak = 0;
                        self.queued_sfx.push("sfx.buzzer".to_string());
                        (ReflexJudgment::Miss, 0)
                    };
                    reflex.score = reflex.score.saturating_add(points);
                    reflex.last_judgment = Some((judgment, points));
                    reflex.round = reflex.round.saturating_add(1);

                    if reflex.round >= reflex.total_rounds {
                        let won = reflex.score >= reflex.target_score;
                        let summary = if won {
                            format!(
                                "Bell resonated! Final score {} / {}.",
                                reflex.score, reflex.target_score
                            )
                        } else {
                            format!(
                                "Fell short: score {} / {}.",
                                reflex.score, reflex.target_score
                            )
                        };
                        let result =
                            self.apply_minigame_outcome(&reflex.minigame_id, won, &summary);
                        reflex.phase = ReflexPhase::Finished(result);
                    } else {
                        reflex.round_ticks_remaining = reflex.round_time_ticks;
                    }
                }
                false
            }
            ReflexPhase::Finished(_) => input.confirm_pressed || input.cancel_pressed,
        }
    }

    fn apply_minigame_outcome(
        &mut self,
        minigame_id: &str,
        won: bool,
        summary: &str,
    ) -> MinigameResult {
        let Some(def) = self.db.minigames.get(minigame_id).cloned() else {
            return MinigameResult {
                won,
                summary: summary.to_string(),
                gold_awarded: 0,
                item_awarded: None,
            };
        };

        if let Some(result_flag) = &def.result_flag {
            self.set_flag_value(result_flag, won);
        }

        if !won {
            self.queued_sfx.push("sfx.buzzer".to_string());
            return MinigameResult {
                won: false,
                summary: summary.to_string(),
                gold_awarded: 0,
                item_awarded: None,
            };
        }

        let already_won = def.win_flag.as_deref().is_some_and(|flag| self.flag(flag));
        if let Some(win_flag) = &def.win_flag {
            self.set_flag_value(win_flag, true);
        }

        let before_gold = self.gold;
        self.gold = self.gold.saturating_add(def.reward_gold);
        let gold_awarded = self.gold.saturating_sub(before_gold);

        let item_awarded = if let Some(item_id) = &def.reward_item
            && (!def.first_win_only_item || !already_won)
        {
            let added = add_inventory(&mut self.inventory, item_id, def.reward_item_count);
            (added > 0).then(|| (item_id.clone(), added))
        } else {
            None
        };
        self.queued_sfx.push("sfx.victory".to_string());

        MinigameResult {
            won: true,
            summary: summary.to_string(),
            gold_awarded,
            item_awarded,
        }
    }
}

fn init_mode7_race(
    minigame_id: &str,
    name: &str,
    cfg: &Mode7RaceConfig,
    track: &MapDef,
) -> ActiveMode7Race {
    let tile_px = f32::from(track.tile_size.max(1));
    let start_x_px = (f32::from(cfg.start_tile_x) + 0.5) * tile_px;
    let start_y_px = (f32::from(cfg.start_tile_y) + 0.5) * tile_px;
    let road_half_width_subpx = i32::from(cfg.road_half_width_px) * SUBPIXELS_PER_PIXEL;
    let lane_offset = road_half_width_subpx / 3;
    let phase = if cfg.countdown_ticks > 0 {
        RacePhase::Countdown {
            ticks_remaining: cfg.countdown_ticks,
        }
    } else {
        RacePhase::Racing
    };

    ActiveMode7Race {
        minigame_id: minigame_id.to_string(),
        name: name.to_string(),
        track_map: cfg.track_map.clone(),
        racer_name: cfg.racer_name.clone(),
        rival_name: cfg.rival_name.clone(),
        phase,
        elapsed_ticks: 0,
        time_limit_ticks: cfg.time_limit_ticks,
        start_x_px,
        start_y_px,
        road_half_width_subpx,
        course_length_subpx: i64::from(cfg.course_length_px) * i64::from(SUBPIXELS_PER_PIXEL),
        progress_subpx: 0,
        prev_progress_subpx: 0,
        lateral_subpx: -lane_offset,
        prev_lateral_subpx: -lane_offset,
        speed_subpx: 0,
        steer_input: 0,
        boost_charges_remaining: cfg.boost_charges,
        boost_charges_max: cfg.boost_charges,
        boost_ticks_remaining: 0,
        rival_progress_subpx: 0,
        prev_rival_progress_subpx: 0,
        rival_lateral_subpx: lane_offset,
        prev_rival_lateral_subpx: lane_offset,
        collision_count: 0,
        base_speed_subpx: i32::from(cfg.base_speed_subpx),
        boost_speed_subpx: i32::from(cfg.boost_speed_subpx),
        steer_speed_subpx: i32::from(cfg.steer_speed_subpx),
        boost_duration_ticks: cfg.boost_duration_ticks,
        rival_speed_subpx: i32::from(cfg.rival_speed_subpx),
        rival_surge_subpx: i32::from(cfg.rival_surge_subpx),
    }
}

fn init_timed_reflex(minigame_id: &str, name: &str, cfg: &TimedReflexConfig) -> ActiveTimedReflex {
    ActiveTimedReflex {
        minigame_id: minigame_id.to_string(),
        name: name.to_string(),
        phase: ReflexPhase::Active,
        round: 0,
        total_rounds: cfg.rounds,
        score: 0,
        target_score: cfg.target_score,
        streak: 0,
        cursor_pos: 0,
        cursor_dir: 1,
        good_half_width: cfg.good_half_width,
        perfect_half_width: cfg.perfect_half_width,
        round_ticks_remaining: cfg.round_time_ticks,
        round_time_ticks: cfg.round_time_ticks,
        last_judgment: None,
        base_cursor_speed: cfg.cursor_speed,
        good_points: cfg.good_points,
        perfect_points: cfg.perfect_points,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pendulum_schema::{MapDef, MapKind, MapSpawn, MinigameDef, Mode7Config, SpawnAnchor};

    use crate::script::ScriptProgram;
    use crate::vfs::{ContentStack, GameDatabase};

    use super::*;

    fn sandbox_db() -> GameDatabase {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db")
    }

    fn custom_minigame_sim() -> WorldSim {
        let mut db = sandbox_db();
        let track = MapDef {
            id: "speedway".to_string(),
            name: "Speedway".to_string(),
            width: 16,
            height: 32,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: Some(Mode7Config {
                cruise_altitude_px: 26.0,
                wrap_edges: true,
                ..Mode7Config::default()
            }),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("sandbox_overworld".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 32],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 8,
                tile_y: 28,
                facing: "up".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let mut maps = BTreeMap::new();
        maps.insert("speedway".to_string(), track);

        let mut minigames = BTreeMap::new();
        minigames.insert(
            "mg.race".to_string(),
            MinigameDef {
                name: "Brass Sprint".to_string(),
                description: "Mode 7 drag race.".to_string(),
                music: Some("battle_theme".to_string()),
                win_flag: Some("won_race".to_string()),
                result_flag: Some("last_won".to_string()),
                reward_gold: 100,
                reward_item: Some("item.chrono_charm".to_string()),
                reward_item_count: 1,
                first_win_only_item: true,
                kind: MinigameKind::Mode7Race(Mode7RaceConfig {
                    track_map: "speedway".to_string(),
                    racer_name: "Brass Skimmer".to_string(),
                    rival_name: "Iron Comet".to_string(),
                    start_tile_x: 8,
                    start_tile_y: 28,
                    road_half_width_px: 48,
                    course_length_px: 960,
                    base_speed_subpx: 48,
                    boost_speed_subpx: 80,
                    steer_speed_subpx: 32,
                    boost_charges: 3,
                    boost_duration_ticks: 45,
                    rival_speed_subpx: 50,
                    rival_surge_subpx: 4,
                    countdown_ticks: 10,
                    time_limit_ticks: 900,
                }),
            },
        );
        minigames.insert(
            "mg.bell".to_string(),
            MinigameDef {
                name: "Pendulum Bell".to_string(),
                description: "Strike on center!".to_string(),
                music: None,
                win_flag: Some("won_bell".to_string()),
                result_flag: Some("last_won".to_string()),
                reward_gold: 50,
                reward_item: Some("item.ether".to_string()),
                reward_item_count: 1,
                first_win_only_item: false,
                kind: MinigameKind::TimedReflex(TimedReflexConfig {
                    rounds: 3,
                    target_score: 200,
                    cursor_speed: 20,
                    good_half_width: 140,
                    perfect_half_width: 55,
                    good_points: 60,
                    perfect_points: 100,
                    round_time_ticks: 120,
                }),
            },
        );

        let script = ScriptProgram::parse(
            r#"
            handler init("speedway") {
                start_minigame("mg.bell")
                if flag("last_won") {
                    set_flag("bell_branch_won", true)
                } else {
                    set_flag("bell_branch_lost", true)
                }
            }
            "#,
        )
        .expect("parse script");
        maps.get_mut("speedway").unwrap().script = Some("speedway".to_string());
        let mut scripts = BTreeMap::new();
        scripts.insert("speedway".to_string(), script);

        db.entry_map = "speedway".to_string();
        db.entry_spawn = Some("default".to_string());
        db.maps = maps;
        db.minigames = minigames;
        db.scripts = scripts;
        WorldSim::new(db).expect("boot minigame sim")
    }

    #[test]
    fn timed_reflex_scores_perfect_grants_rewards_and_resumes_script_branches() {
        let mut sim = custom_minigame_sim();
        assert!(sim.is_minigame_active());
        assert!(sim.active_timed_reflex().is_some());

        // Aim at cursor_pos within [445, 555] on each of 3 rounds to hit 3x Perfect = 300 >= 200.
        for _round in 0..3 {
            loop {
                let reflex = sim.active_timed_reflex().expect("reflex active");
                let step = i32::from(reflex.base_cursor_speed + u16::from(reflex.round) * 4);
                let next = (i32::from(reflex.cursor_pos) + i32::from(reflex.cursor_dir) * step)
                    .clamp(0, 1000) as u16;
                let press = next.abs_diff(500) <= reflex.perfect_half_width;
                sim.tick(InputFrame {
                    confirm_pressed: press,
                    ..InputFrame::default()
                });
                if press {
                    break;
                }
            }
        }

        let finished = sim.active_timed_reflex().expect("summary screen active");
        let ReflexPhase::Finished(ref res) = finished.phase else {
            panic!("expected Finished phase, got {:?}", finished.phase);
        };
        assert!(res.won);
        assert_eq!(finished.score, 300);
        assert!(sim.flag("won_bell"));
        assert!(sim.flag("last_won"));
        assert_eq!(sim.gold(), 50);
        assert_eq!(sim.item_count("item.ether"), 1);

        // Dismiss result overlay -> script resumes and hits if flag("last_won")!
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(!sim.is_minigame_active());
        assert!(sim.flag("bell_branch_won"));
        assert!(!sim.flag("bell_branch_lost"));

        // Re-run and forfeit via Cancel -> result_flag updates to false without erasing win_flag!
        assert!(sim.start_minigame("mg.bell"));
        sim.tick(InputFrame {
            cancel_pressed: true,
            ..InputFrame::default()
        });
        assert!(matches!(
            sim.active_timed_reflex().map(|r| &r.phase),
            Some(ReflexPhase::Finished(res)) if !res.won
        ));
        assert!(!sim.flag("last_won"));
        assert!(sim.flag("won_bell"));
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(!sim.is_minigame_active());
    }

    #[test]
    fn mode7_race_supports_turbo_win_no_boost_loss_and_first_win_only_item_guard() {
        let mut sim = custom_minigame_sim();
        // Clear initial init reflex minigame via quick forfeit.
        sim.tick(InputFrame {
            cancel_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        assert!(sim.start_minigame("mg.race"));
        assert!(sim.is_mode7_active());
        assert_eq!(sim.active_music(), Some("battle_theme"));
        assert!(sim.active_mode7_view(1.0).is_some());

        // Countdown ignores confirm so turbo charge isn't wasted before green light.
        for _ in 0..10 {
            sim.tick(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            });
        }
        let race = sim.active_mode7_race().expect("race active");
        assert_eq!(race.phase, RacePhase::Racing);
        assert_eq!(race.boost_charges_remaining, 3);

        // Drive using all 3 boosts as soon as cooldown allows.
        for _ in 0..400 {
            let Some(r) = sim.active_mode7_race() else {
                break;
            };
            if matches!(r.phase, RacePhase::Finished(_)) {
                break;
            }
            let use_boost = r.boost_ticks_remaining == 0 && r.boost_charges_remaining > 0;
            sim.tick(InputFrame {
                confirm_pressed: use_boost,
                ..InputFrame::default()
            });
        }

        let won_race = sim.active_mode7_race().expect("race finished state");
        assert!(matches!(
            won_race.phase,
            RacePhase::Finished(ref res) if res.won && res.item_awarded.is_some()
        ));
        assert!(sim.flag("won_race"));
        assert!(sim.flag("last_won"));
        assert_eq!(sim.gold(), 100);
        assert_eq!(sim.item_count("item.chrono_charm"), 1);

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(!sim.is_minigame_active());

        // Replay and win again: gold increases by 100, but first_win_only_item does NOT duplicate!
        assert!(sim.start_minigame("mg.race"));
        for _ in 0..420 {
            let Some(r) = sim.active_mode7_race() else {
                break;
            };
            if matches!(r.phase, RacePhase::Finished(_)) {
                break;
            }
            let use_boost = matches!(r.phase, RacePhase::Racing)
                && r.boost_ticks_remaining == 0
                && r.boost_charges_remaining > 0;
            sim.tick(InputFrame {
                confirm_pressed: use_boost,
                ..InputFrame::default()
            });
        }
        assert!(matches!(
            sim.active_mode7_race().map(|r| &r.phase),
            Some(RacePhase::Finished(res)) if res.won && res.item_awarded.is_none()
        ));
        assert_eq!(sim.gold(), 200);
        assert_eq!(sim.item_count("item.chrono_charm"), 1);
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        // Replay without using any boosts -> rival wins cleanly without erasing won_race.
        assert!(sim.start_minigame("mg.race"));
        for _ in 0..420 {
            let Some(r) = sim.active_mode7_race() else {
                break;
            };
            if matches!(r.phase, RacePhase::Finished(_)) {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert!(matches!(
            sim.active_mode7_race().map(|r| &r.phase),
            Some(RacePhase::Finished(res)) if !res.won
        ));
        assert!(!sim.flag("last_won"));
        assert!(sim.flag("won_race"));
    }

    #[test]
    fn sandbox_fairground_bell_and_mode7_race_end_to_end() {
        use crate::sim::Direction;
        use crate::sim::types::tile_center_subpx;

        let mut sim = WorldSim::new(sandbox_db()).expect("boot sandbox");
        sim.enter_map("fairground_plaza", Some("default"))
            .expect("enter fairground");
        assert_eq!(sim.active_music(), Some("fairground_theme"));

        // Activate Bellmaster at (7, 3) from (7, 4) facing Up -> accept choice -> play Pendulum Bell.
        let mut save = sim.to_save_data();
        save.player_x_subpx = tile_center_subpx(7, 16);
        save.player_y_subpx = tile_center_subpx(4, 16);
        save.facing = Direction::Up;
        sim.restore_save(&save).unwrap();

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_choice().is_some());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_timed_reflex().is_some());

        for _round in 0..3 {
            loop {
                let reflex = sim.active_timed_reflex().expect("reflex ongoing");
                let step = i32::from(
                    reflex
                        .base_cursor_speed
                        .saturating_add(u16::from(reflex.round).saturating_mul(4))
                        .min(500),
                );
                let next = (i32::from(reflex.cursor_pos) + i32::from(reflex.cursor_dir) * step)
                    .clamp(0, 1000) as u16;
                let press = next.abs_diff(500) <= reflex.perfect_half_width;
                sim.tick(InputFrame {
                    confirm_pressed: press,
                    ..InputFrame::default()
                });
                if press {
                    break;
                }
            }
        }
        assert!(matches!(
            sim.active_timed_reflex().map(|r| &r.phase),
            Some(ReflexPhase::Finished(res)) if res.won
        ));
        assert!(sim.flag("won_pendulum_bell"));
        assert!(sim.flag("last_minigame_won"));
        assert_eq!(sim.gold(), 50);
        assert_eq!(sim.item_count("item.ether"), 1);

        // Dismiss reflex summary -> resumes script and displays bell_host.won dialogue.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let bell_dlg = sim.active_dialogue().expect("bell_host.won dialogue");
        assert_eq!(bell_dlg.dialogue_id, "bell_host.won");
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_none());

        // Activate Track Marshal at (14, 3) from (14, 4) facing Up -> start Mode 7 Brass Sprint!
        let mut marshal_save = sim.to_save_data();
        marshal_save.player_x_subpx = tile_center_subpx(14, 16);
        marshal_save.player_y_subpx = tile_center_subpx(4, 16);
        marshal_save.facing = Direction::Up;
        sim.restore_save(&marshal_save).unwrap();

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_choice().is_some());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_mode7_race().is_some());
        assert!(sim.is_mode7_active());
        assert_eq!(
            sim.active_mode7_map().map(|m| m.id.as_str()),
            Some("aether_speedway")
        );

        for _ in 0..500 {
            let Some(race) = sim.active_mode7_race() else {
                break;
            };
            if matches!(race.phase, RacePhase::Finished(_)) {
                break;
            }
            let use_boost = matches!(race.phase, RacePhase::Racing)
                && race.boost_ticks_remaining == 0
                && race.boost_charges_remaining > 0;
            sim.tick(InputFrame {
                confirm_pressed: use_boost,
                ..InputFrame::default()
            });
        }
        assert!(matches!(
            sim.active_mode7_race().map(|r| &r.phase),
            Some(RacePhase::Finished(res)) if res.won
        ));
        assert!(sim.flag("won_brass_sprint"));
        assert!(sim.flag("last_minigame_won"));
        assert_eq!(sim.gold(), 170);
        assert_eq!(sim.item_count("item.chrono_charm"), 1);

        // Dismiss race result -> resumes script, displays race_marshal.won, restores fairground music.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let race_dlg = sim.active_dialogue().expect("race_marshal.won dialogue");
        assert_eq!(race_dlg.dialogue_id, "race_marshal.won");
        assert_eq!(sim.current_map().id, "fairground_plaza");
        assert_eq!(sim.active_music(), Some("fairground_theme"));
    }

    #[test]
    fn minigame_item_reward_reports_actual_added_quantity_near_stack_cap() {
        let mut db = sandbox_db();
        db.minigames.insert(
            "mg.cap_bell".to_string(),
            MinigameDef {
                name: "Cap Bell".to_string(),
                description: String::new(),
                music: None,
                win_flag: Some("won_cap_bell".to_string()),
                result_flag: Some("last_minigame_won".to_string()),
                reward_gold: 25,
                reward_item: Some("item.ether".to_string()),
                reward_item_count: 3,
                first_win_only_item: false,
                kind: MinigameKind::TimedReflex(TimedReflexConfig {
                    rounds: 1,
                    target_score: 100,
                    cursor_speed: 20,
                    good_half_width: 140,
                    perfect_half_width: 55,
                    good_points: 60,
                    perfect_points: 100,
                    round_time_ticks: 120,
                }),
            },
        );
        let mut sim = WorldSim::new(db).expect("boot sim");
        let mut save = sim.to_save_data();
        save.inventory.insert("item.ether".to_string(), 98);
        sim.restore_save(&save).unwrap();

        let win_once = |sim: &mut WorldSim| -> MinigameResult {
            assert!(sim.start_minigame("mg.cap_bell"));
            loop {
                let reflex = sim.active_timed_reflex().expect("reflex active");
                let step = i32::from(reflex.base_cursor_speed.min(500));
                let next = (i32::from(reflex.cursor_pos) + i32::from(reflex.cursor_dir) * step)
                    .clamp(0, 1000) as u16;
                let press = next.abs_diff(500) <= reflex.perfect_half_width;
                sim.tick(InputFrame {
                    confirm_pressed: press,
                    ..InputFrame::default()
                });
                if press {
                    break;
                }
            }
            let ReflexPhase::Finished(res) = sim.active_timed_reflex().unwrap().phase.clone()
            else {
                panic!("expected finished phase");
            };
            sim.tick(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            });
            res
        };

        let first = win_once(&mut sim);
        assert!(first.won);
        assert_eq!(sim.item_count("item.ether"), 99);
        assert_eq!(first.item_awarded, Some(("item.ether".to_string(), 1)));

        let second = win_once(&mut sim);
        assert!(second.won);
        assert_eq!(sim.item_count("item.ether"), 99);
        assert_eq!(second.item_awarded, None);
    }
}
