use pendulum_schema::{TileZone, WindHazardConfig};

use super::WorldSim;
use super::types::{SUBPIXELS_PER_PIXEL, WALK_SPEED_SUBPX, resolve_map_spawn};

/// Active phase of a periodic map wind-gust hazard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindPhase {
    Calm,
    Warning,
    Gusting,
}

/// Deterministic 60Hz wind-gust and cliff-slip hazard state for the active map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindHazardState {
    pub phase: WindPhase,
    pub phase_ticks_remaining: u16,
    pub sheltered: bool,
    pub suppressed_by_flag: bool,
    pub push_x_subpx: i16,
    pub push_y_subpx: i16,
    pub slip_count: u32,
}

impl WorldSim {
    pub fn wind_hazard(&self) -> Option<WindHazardState> {
        self.wind_hazard
    }

    pub(super) fn init_wind_hazard_for_current_map(&mut self) {
        let map = self.current_map().clone();
        let Some(cfg) = &map.wind_hazard else {
            self.wind_hazard = None;
            return;
        };
        let suppressed = self.is_wind_suppressed(cfg);
        let (phase, ticks) = if suppressed || cfg.calm_ticks > 0 {
            (WindPhase::Calm, cfg.calm_ticks)
        } else if cfg.warning_ticks > 0 {
            (WindPhase::Warning, cfg.warning_ticks)
        } else {
            (WindPhase::Gusting, cfg.gust_ticks)
        };
        let sheltered = self.player_in_shelter_zone(&map, cfg);
        self.wind_hazard = Some(WindHazardState {
            phase,
            phase_ticks_remaining: ticks,
            sheltered,
            suppressed_by_flag: suppressed,
            push_x_subpx: cfg.push_x_subpx,
            push_y_subpx: cfg.push_y_subpx,
            slip_count: 0,
        });
    }

    pub(super) fn tick_wind_hazard(&mut self) -> bool {
        let map = self.current_map().clone();
        let Some(cfg) = map.wind_hazard.clone() else {
            self.wind_hazard = None;
            return false;
        };
        let Some(mut state) = self.wind_hazard else {
            self.init_wind_hazard_for_current_map();
            return false;
        };

        let suppressed = self.is_wind_suppressed(&cfg);
        state.suppressed_by_flag = suppressed;
        state.push_x_subpx = cfg.push_x_subpx;
        state.push_y_subpx = cfg.push_y_subpx;

        if suppressed {
            state.phase = WindPhase::Calm;
            state.phase_ticks_remaining = cfg.calm_ticks;
            state.sheltered = self.player_in_shelter_zone(&map, &cfg);
            self.wind_hazard = Some(state);
            return false;
        }

        let sheltered = self.player_in_shelter_zone(&map, &cfg);
        state.sheltered = sheltered;

        if state.phase == WindPhase::Gusting && !sheltered {
            self.apply_wind_push(i32::from(cfg.push_x_subpx), i32::from(cfg.push_y_subpx));
            state.sheltered = self.player_in_shelter_zone(&map, &cfg);
        }

        if state.phase_ticks_remaining > 1 {
            state.phase_ticks_remaining -= 1;
        } else {
            let (next_phase, next_ticks) = next_wind_phase(state.phase, &cfg);
            if next_phase == WindPhase::Gusting && state.phase != WindPhase::Gusting {
                self.queued_sfx.push("sfx.wind_gust".to_string());
            }
            state.phase = next_phase;
            state.phase_ticks_remaining = next_ticks;
        }

        let slipped = if self.player_in_slip_zone(&map, &cfg)
            && let Some(spawn_id) = cfg.slip_reset_spawn.clone()
        {
            state.slip_count = state.slip_count.saturating_add(1);
            self.queued_sfx.push("sfx.buzzer".to_string());
            let target_other_map = cfg
                .slip_reset_map
                .as_deref()
                .filter(|target| *target != self.map_id);
            if let Some(target_map) = target_other_map {
                let target_map_owned = target_map.to_string();
                self.wind_hazard = Some(state);
                let _ = self.enter_map(&target_map_owned, Some(&spawn_id));
                return true;
            }
            self.reset_player_to_current_map_spawn(&spawn_id);
            state.sheltered = self.player_in_shelter_zone(&map, &cfg);
            true
        } else {
            false
        };

        self.wind_hazard = Some(state);
        slipped
    }

    fn is_wind_suppressed(&self, cfg: &WindHazardConfig) -> bool {
        cfg.calm_flag.as_deref().is_some_and(|f| self.flag(f))
    }

    fn player_tile_coords(&self, tile_size: u16) -> Option<(u16, u16)> {
        let tile_subpx = i32::from(tile_size) * SUBPIXELS_PER_PIXEL;
        if tile_subpx <= 0 {
            return None;
        }
        let tx = self.player_x_subpx.div_euclid(tile_subpx);
        let ty = self.player_y_subpx.div_euclid(tile_subpx);
        if tx < 0 || ty < 0 {
            return None;
        }
        Some((tx as u16, ty as u16))
    }

    fn player_in_shelter_zone(
        &self,
        map: &pendulum_schema::MapDef,
        cfg: &WindHazardConfig,
    ) -> bool {
        self.player_tile_coords(map.tile_size)
            .is_some_and(|(tx, ty)| point_in_any_zone(tx, ty, &cfg.shelter_zones))
    }

    fn player_in_slip_zone(&self, map: &pendulum_schema::MapDef, cfg: &WindHazardConfig) -> bool {
        self.player_tile_coords(map.tile_size)
            .is_some_and(|(tx, ty)| point_in_any_zone(tx, ty, &cfg.slip_zones))
    }

    fn apply_wind_push(&mut self, push_x_subpx: i32, push_y_subpx: i32) {
        let old_x = self.player_x_subpx;
        let old_y = self.player_y_subpx;

        let mut rem_x = push_x_subpx;
        while rem_x != 0 {
            let step = rem_x.signum() * rem_x.abs().min(WALK_SPEED_SUBPX);
            rem_x -= step;
            let cand_x = self.player_x_subpx + step;
            if self
                .blocking_actor_at(cand_x, self.player_y_subpx)
                .is_none()
                && !self.is_map_blocked(cand_x, self.player_y_subpx)
            {
                self.player_x_subpx = cand_x;
            } else {
                break;
            }
        }

        let mut rem_y = push_y_subpx;
        while rem_y != 0 {
            let step = rem_y.signum() * rem_y.abs().min(WALK_SPEED_SUBPX);
            rem_y -= step;
            let cand_y = self.player_y_subpx + step;
            if self
                .blocking_actor_at(self.player_x_subpx, cand_y)
                .is_none()
                && !self.is_map_blocked(self.player_x_subpx, cand_y)
            {
                self.player_y_subpx = cand_y;
            } else {
                break;
            }
        }

        if self.player_x_subpx != old_x || self.player_y_subpx != old_y {
            self.record_player_trail();
        }
    }

    fn reset_player_to_current_map_spawn(&mut self, spawn_id: &str) {
        let map = self.current_map().clone();
        let (player_x_subpx, player_y_subpx, facing) = resolve_map_spawn(&map, Some(spawn_id));
        self.player_x_subpx = player_x_subpx;
        self.player_y_subpx = player_y_subpx;
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        self.facing = facing;
        self.rebuild_followers_snapped();
        self.trigger_screen_shake(3, 12);
    }
}

fn next_wind_phase(current: WindPhase, cfg: &WindHazardConfig) -> (WindPhase, u16) {
    match current {
        WindPhase::Calm => {
            if cfg.warning_ticks > 0 {
                (WindPhase::Warning, cfg.warning_ticks)
            } else {
                (WindPhase::Gusting, cfg.gust_ticks)
            }
        }
        WindPhase::Warning => (WindPhase::Gusting, cfg.gust_ticks),
        WindPhase::Gusting => {
            if cfg.calm_ticks > 0 {
                (WindPhase::Calm, cfg.calm_ticks)
            } else if cfg.warning_ticks > 0 {
                (WindPhase::Warning, cfg.warning_ticks)
            } else {
                (WindPhase::Gusting, cfg.gust_ticks)
            }
        }
    }
}

fn point_in_any_zone(tx: u16, ty: u16, zones: &[TileZone]) -> bool {
    zones.iter().any(|zone| {
        tx >= zone.tile_x
            && tx < zone.tile_x.saturating_add(zone.width)
            && ty >= zone.tile_y
            && ty < zone.tile_y.saturating_add(zone.height)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pendulum_schema::{MapDef, MapKind, MapSpawn, SpawnAnchor};

    use crate::sim::types::tile_center_subpx;
    use crate::sim::{Direction, InputFrame};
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

    fn custom_wind_sim(cfg: WindHazardConfig, block_row_10: bool) -> WorldSim {
        let mut db = sandbox_db();
        let w = 10u16;
        let h = 14u16;
        let mut collision = vec![false; usize::from(w) * usize::from(h)];
        for x in 0..w {
            collision[usize::from(x)] = true;
            collision[usize::from(h - 1) * usize::from(w) + usize::from(x)] = true;
        }
        for y in 0..h {
            collision[usize::from(y) * usize::from(w)] = true;
            collision[usize::from(y) * usize::from(w) + usize::from(w - 1)] = true;
        }
        if block_row_10 {
            for x in 1..w - 1 {
                collision[10 * usize::from(w) + usize::from(x)] = true;
            }
        }

        let map = MapDef {
            id: "wind_test".to_string(),
            name: "Wind Test".to_string(),
            width: w,
            height: h,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: Some(cfg),
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision,
            spawns: vec![
                MapSpawn {
                    id: "climb_start".to_string(),
                    tile_x: 5,
                    tile_y: 6,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                },
                MapSpawn {
                    id: "slip_base".to_string(),
                    tile_x: 5,
                    tile_y: 8,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                },
            ],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let mut maps = BTreeMap::new();
        maps.insert("wind_test".to_string(), map);
        db.entry_map = "wind_test".to_string();
        db.entry_spawn = Some("climb_start".to_string());
        db.maps = maps;
        db.scripts.clear();
        WorldSim::new(db).expect("boot wind sim")
    }

    fn hold(sim: &mut WorldSim, move_x: i8, move_y: i8, ticks: usize) {
        for _ in 0..ticks {
            sim.tick(InputFrame {
                move_x,
                move_y,
                confirm_pressed: false,
                cancel_pressed: false,
            });
        }
    }

    #[test]
    fn wind_gust_cycles_pushes_downhill_respects_shelters_and_resets_on_slip() {
        let cfg = WindHazardConfig {
            calm_ticks: 10,
            warning_ticks: 5,
            gust_ticks: 8,
            push_x_subpx: 0,
            push_y_subpx: 32,
            calm_flag: Some("gale_calmed".to_string()),
            shelter_zones: vec![TileZone {
                id: "rock_alcove".to_string(),
                tile_x: 2,
                tile_y: 6,
                width: 2,
                height: 2,
            }],
            slip_zones: vec![TileZone {
                id: "ledge_drop".to_string(),
                tile_x: 1,
                tile_y: 11,
                width: 8,
                height: 1,
            }],
            slip_reset_spawn: Some("slip_base".to_string()),
            slip_reset_map: None,
        };
        let mut sim = custom_wind_sim(cfg, false);

        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Calm);
        hold(&mut sim, 0, 0, 10);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Warning);
        hold(&mut sim, 0, 0, 5);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Gusting);
        assert!(sim.queued_sfx().iter().any(|s| s == "sfx.wind_gust"));

        let y_before_gust = sim.player_pos_px().1;
        // Player holding Up (24 subpx/tick) against 32 subpx/tick south gust still slides downhill!
        hold(&mut sim, 0, -1, 6);
        assert!(sim.player_pos_px().1 > y_before_gust);

        // Wait until gust ends -> back to Calm.
        hold(&mut sim, 0, 0, 2);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Calm);

        // Move into shelter alcove (tile x=2..=3, y=6..=7), then let gust run -> position stays locked!
        let mut save = sim.to_save_data();
        save.player_x_subpx = tile_center_subpx(2, 16);
        save.player_y_subpx = tile_center_subpx(6, 16);
        sim.restore_save(&save).unwrap();
        hold(&mut sim, 0, 0, 15);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Gusting);
        assert!(sim.wind_hazard().unwrap().sheltered);
        let sheltered_pos = sim.player_pos_px();
        hold(&mut sim, 0, 0, 8);
        assert_eq!(sim.player_pos_px(), sheltered_pos);

        // Leave shelter and wait for another gust -> blows down onto slip zone y=11 -> resets to slip_base (tile y=8)!
        let mut exposed_save = sim.to_save_data();
        exposed_save.player_x_subpx = tile_center_subpx(5, 16);
        exposed_save.player_y_subpx = tile_center_subpx(10, 16);
        sim.restore_save(&exposed_save).unwrap();
        for _ in 0..23 {
            sim.tick(InputFrame::default());
            if sim.wind_hazard().unwrap().slip_count == 1 {
                break;
            }
        }
        let wind = sim.wind_hazard().unwrap();
        assert_eq!(wind.slip_count, 1);
        assert!((sim.player_pos_px().1 - 136.0).abs() < 1.0);
        assert!(sim.queued_sfx().iter().any(|s| s == "sfx.buzzer"));
        // Finish remainder of gust cycle before testing calm_flag.
        hold(&mut sim, 0, 0, 10);

        // Setting calm_flag suppresses gusts completely and leaves player stationary.
        let mut calmed = sim.to_save_data();
        calmed.flags.insert("gale_calmed".to_string(), true);
        sim.restore_save(&calmed).unwrap();
        let before_calm_wait = sim.player_pos_px();
        hold(&mut sim, 0, 0, 30);
        let calmed_state = sim.wind_hazard().unwrap();
        assert!(calmed_state.suppressed_by_flag);
        assert_eq!(calmed_state.phase, WindPhase::Calm);
        assert_eq!(sim.player_pos_px(), before_calm_wait);
    }

    #[test]
    fn high_speed_wind_gust_cannot_tunnel_through_solid_wall() {
        let cfg = WindHazardConfig {
            calm_ticks: 0,
            warning_ticks: 0,
            gust_ticks: 10,
            push_x_subpx: 0,
            push_y_subpx: 128, // 8 px/tick across 1-tile solid row 10!
            calm_flag: None,
            shelter_zones: Vec::new(),
            slip_zones: Vec::new(),
            slip_reset_spawn: None,
            slip_reset_map: None,
        };
        // Player starts at (5, 6); row 10 is solid collision.
        let mut sim = custom_wind_sim(cfg, true);
        hold(&mut sim, 0, 0, 12);
        let tile_y = (sim.player_pos_px().1 / 16.0).floor() as u16;
        assert!(
            tile_y < 10,
            "wind push must stop north of solid row 10, got tile_y={tile_y}"
        );
    }

    #[test]
    fn sandbox_gale_ridge_wind_climb_shelter_slip_and_summit_vane() {
        let mut sim = WorldSim::new(sandbox_db()).expect("boot sandbox");
        sim.enter_map("fairground_plaza", Some("from_ridge"))
            .expect("enter fairground from_ridge");

        // Walk north out of the fairground gate onto Gale Ridge.
        hold(&mut sim, 0, -1, 35);
        assert_eq!(sim.current_map().id, "gale_ridge");
        let init_wind = sim.wind_hazard().expect("wind hazard active on gale_ridge");
        assert_eq!(init_wind.phase, WindPhase::Calm);
        assert!(!init_wind.suppressed_by_flag);

        // Advance through Calm (90) and Warning (30) -> Gusting.
        hold(&mut sim, 0, 0, 90);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Warning);
        hold(&mut sim, 0, 0, 30);
        assert_eq!(sim.wind_hazard().unwrap().phase, WindPhase::Gusting);

        // Place player in lower_boulder_alcove shelter (5..=6, 13..=14) and verify zero gust drift.
        let mut sheltered_save = sim.to_save_data();
        sheltered_save.player_x_subpx = tile_center_subpx(5, 16);
        sheltered_save.player_y_subpx = tile_center_subpx(13, 16);
        sim.restore_save(&sheltered_save).unwrap();
        let locked_pos = sim.player_pos_px();
        hold(&mut sim, 0, 0, 180);
        assert!(sim.wind_hazard().unwrap().sheltered);
        assert_eq!(sim.player_pos_px(), locked_pos);

        // Place player exposed just north of cliff_drop at (8, 17) and wait through gust -> slip reset!
        let mut exposed_save = sim.to_save_data();
        exposed_save.player_x_subpx = tile_center_subpx(8, 16);
        exposed_save.player_y_subpx = tile_center_subpx(17, 16);
        sim.restore_save(&exposed_save).unwrap();
        for _ in 0..180 {
            sim.tick(InputFrame::default());
            if sim.wind_hazard().unwrap().slip_count >= 1 {
                break;
            }
        }
        let after_slip = sim.wind_hazard().unwrap();
        assert_eq!(after_slip.slip_count, 1);
        let reset_pos = sim.player_pos_px();
        assert!((reset_pos.0 - (8.5 * 16.0)).abs() < 1.0);
        assert!((reset_pos.1 - (16.5 * 16.0)).abs() < 1.0);

        // Step before the Summit Wind Vane at (8, 2) from (8, 3) facing Up and lock the brake.
        let mut summit_save = sim.to_save_data();
        summit_save.player_x_subpx = tile_center_subpx(8, 16);
        summit_save.player_y_subpx = tile_center_subpx(3, 16);
        summit_save.facing = Direction::Up;
        sim.restore_save(&summit_save).unwrap();
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_some());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("gale_ridge_calmed"));
        assert_eq!(sim.item_count("item.ether"), 1);

        hold(&mut sim, 0, 0, 200);
        let calmed = sim.wind_hazard().unwrap();
        assert!(calmed.suppressed_by_flag);
        assert_eq!(calmed.phase, WindPhase::Calm);
    }

    #[test]
    fn wind_slip_reset_honors_origin_spawn_anchor() {
        let cfg = WindHazardConfig {
            calm_ticks: 0,
            warning_ticks: 0,
            gust_ticks: 20,
            push_x_subpx: 0,
            push_y_subpx: 24,
            calm_flag: None,
            shelter_zones: Vec::new(),
            slip_zones: vec![TileZone {
                id: "edge".to_string(),
                tile_x: 0,
                tile_y: 9,
                width: 12,
                height: 2,
            }],
            slip_reset_map: None,
            slip_reset_spawn: Some("slip_base".to_string()),
        };
        let mut sim = custom_wind_sim(cfg, false);
        let slip_spawn = sim
            .db
            .maps
            .get_mut("wind_test")
            .expect("wind_test")
            .spawns
            .iter_mut()
            .find(|s| s.id == "slip_base")
            .expect("slip_base");
        slip_spawn.anchor = SpawnAnchor::Origin;

        for _ in 0..40 {
            sim.tick(InputFrame::default());
            if sim.wind_hazard().expect("wind hazard").slip_count == 1 {
                break;
            }
        }
        assert_eq!(sim.wind_hazard().expect("wind hazard").slip_count, 1);
        assert_eq!(sim.player_pos_px(), (80.0, 128.0));
    }
}
