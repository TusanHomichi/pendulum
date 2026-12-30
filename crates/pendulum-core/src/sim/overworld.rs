use pendulum_schema::{LayerOverlaySpec, LayerScrollOrigin, Mode7Config};

use crate::mode7::{
    FLIGHT_CRUISE_SPEED_SUBPX, FLIGHT_REVERSE_SPEED_SUBPX, FLIGHT_TRANSITION_TICKS,
    FLIGHT_TURN_STEP_ANGLE, FlightPhase, Mode7Camera, OverworldFlightState, direction_to_yaw_angle,
    yaw_angle_to_direction,
};
use crate::ppu_overlay::eval_overlay_scroll_px;
use crate::vfs::GameDatabase;
use crate::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH, clamp_camera};

use super::WorldSim;
use super::types::{InputFrame, SUBPIXELS_PER_PIXEL, SaveData, SimError, tile_center_subpx};

impl WorldSim {
    /// Accumulated integer camera movement deltas `(dx, dy)` since entering the current map.
    /// Resets on map entry, freezes while paused, and persists across saves and hot reloads.
    #[must_use]
    pub fn overlay_cam_delta_px(&self) -> (i32, i32) {
        self.overlay_cam_delta_px
    }

    /// Clamped logical camera center `(cx, cy)` for `focus_px` within the active map's
    /// `256x224` SNES viewport bounds (matching normal follow clamping `$C0:99DE`).
    pub(super) fn clamped_camera_focus_for(&self, focus_x: f32, focus_y: f32) -> (f32, f32) {
        let map = self.current_map();
        let tile_px = f32::from(map.tile_size);
        let map_w_px = f32::from(map.width) * tile_px;
        let map_h_px = f32::from(map.height) * tile_px;
        if map_w_px <= 0.0 || map_h_px <= 0.0 {
            return (focus_x, focus_y);
        }
        let view_w = (SNES_LOGICAL_WIDTH as f32).min(map_w_px);
        let view_h = (SNES_LOGICAL_HEIGHT as f32).min(map_h_px);
        clamp_camera(focus_x, focus_y, map_w_px, map_h_px, view_w, view_h)
    }

    /// Clamped logical camera focus `(cx, cy)` when following the player at map edges.
    pub(super) fn player_camera_focus_px(&self) -> (f32, f32) {
        let (px, py) = self.player_pos_px();
        self.clamped_camera_focus_for(px, py)
    }

    /// Starting camera focus `(tl_x + 128, tl_y + 112)` in `CameraScroll` coordinate space
    /// derived from the active `camera_override` or the clamped live scroll origin.
    pub(super) fn scroll_camera_start_focus_px(&self) -> (f32, f32) {
        if let Some(cam) = self.camera_override {
            return (cam.x_px, cam.y_px);
        }
        let (tl_x, tl_y) = self.logical_camera_top_left_px();
        (
            tl_x as f32 + SNES_LOGICAL_WIDTH as f32 / 2.0,
            tl_y as f32 + SNES_LOGICAL_HEIGHT as f32 / 2.0,
        )
    }

    /// Snapped integer logical top-left camera origin `(BGHOFS, BGVOFS)` for the current map
    /// under the standard `256x224` SNES viewport clamped to map bounds.
    #[must_use]
    pub fn logical_camera_top_left_px(&self) -> (i32, i32) {
        let map = self.current_map();
        let tile_px = f32::from(map.tile_size);
        let map_w_px = f32::from(map.width) * tile_px;
        let map_h_px = f32::from(map.height) * tile_px;
        if map_w_px <= 0.0 || map_h_px <= 0.0 {
            return (0, 0);
        }
        let view_w = (SNES_LOGICAL_WIDTH as f32).min(map_w_px);
        let view_h = (SNES_LOGICAL_HEIGHT as f32).min(map_h_px);
        let (focus_x, focus_y) = self
            .camera_override
            .map(|c| (c.x_px, c.y_px))
            .unwrap_or_else(|| self.player_pos_px());
        let (cam_cx, cam_cy) = self.clamped_camera_focus_for(focus_x, focus_y);
        (
            (cam_cx - view_w * 0.5).round() as i32,
            (cam_cy - view_h * 0.5).round() as i32,
        )
    }

    /// Evaluates the pixel scroll offset for an overlay layer on the current map.
    #[must_use]
    pub fn overlay_scroll_px(&self, spec: &LayerOverlaySpec) -> (i32, i32) {
        eval_overlay_scroll_px(
            spec,
            self.current_map().tile_size,
            self.logical_camera_top_left_px(),
            self.overlay_cam_delta_px,
            self.map_tick,
            self.tick,
        )
    }

    pub(super) fn current_map_uses_overlay_cam_delta(&self) -> bool {
        self.current_map().layers.iter().any(|layer| {
            layer
                .overlay
                .as_ref()
                .is_some_and(|spec| spec.scroll_origin == LayerScrollOrigin::MapEntryCamera)
        })
    }

    pub(super) fn accumulate_overlay_camera_delta(&mut self) {
        let cam_tl = self.logical_camera_top_left_px();
        if !self.is_mode7_active() {
            let dx = cam_tl.0.wrapping_sub(self.overlay_last_cam_px.0);
            let dy = cam_tl.1.wrapping_sub(self.overlay_last_cam_px.1);
            self.overlay_cam_delta_px = (
                self.overlay_cam_delta_px.0.wrapping_add(dx),
                self.overlay_cam_delta_px.1.wrapping_add(dy),
            );
        }
        self.overlay_last_cam_px = cam_tl;
    }

    pub fn overworld_flight(&self) -> Option<&OverworldFlightState> {
        self.overworld_flight.as_ref()
    }

    pub fn is_mode7_flight_active(&self) -> bool {
        self.overworld_flight
            .as_ref()
            .is_some_and(OverworldFlightState::is_airborne)
    }

    pub fn parked_vehicles(&self) -> &std::collections::BTreeMap<String, (i32, i32)> {
        &self.parked_vehicles
    }

    pub fn can_board_overworld_vehicle(&self) -> bool {
        let Some(flight) = &self.overworld_flight else {
            return false;
        };
        let map = self.current_map();
        if flight.phase != FlightPhase::Docked || map.mode7.is_none() || self.is_script_busy() {
            return false;
        }
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let reach = (tile_subpx * 5) / 4;
        (self.player_x_subpx - flight.craft_x_subpx).abs() <= reach
            && (self.player_y_subpx - flight.craft_y_subpx).abs() <= reach
    }

    pub fn can_land_overworld_vehicle(&self) -> bool {
        let map = self.current_map();
        let Some(cfg) = &map.mode7 else {
            return false;
        };
        let Some(flight) = &self.overworld_flight else {
            return false;
        };
        if flight.phase != FlightPhase::Cruising {
            return false;
        }
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        if tile_subpx <= 0 {
            return false;
        }
        let tx = flight.craft_x_subpx.div_euclid(tile_subpx);
        let ty = flight.craft_y_subpx.div_euclid(tile_subpx);
        if tx < 0 || ty < 0 || tx >= i32::from(map.width) || ty >= i32::from(map.height) {
            return false;
        }
        let idx = (ty as usize) * usize::from(map.width) + (tx as usize);
        if map.collision.get(idx).copied().unwrap_or(true) {
            return false;
        }
        let actor_blocks = self.actors.iter().any(|actor| {
            actor.visible
                && actor.solid
                && actor.x_subpx.div_euclid(tile_subpx) == tx
                && actor.y_subpx.div_euclid(tile_subpx) == ty
        });
        if actor_blocks {
            return false;
        }
        if !cfg.landable.is_empty() {
            return cfg.landable.get(idx).copied().unwrap_or(false);
        }
        if cfg.landing_zones.is_empty() {
            return true;
        }
        let tx_u16 = tx as u16;
        let ty_u16 = ty as u16;
        cfg.landing_zones.iter().any(|zone| {
            tx_u16 >= zone.tile_x
                && tx_u16 < zone.tile_x.saturating_add(zone.width)
                && ty_u16 >= zone.tile_y
                && ty_u16 < zone.tile_y.saturating_add(zone.height)
        })
    }

    /// Returns the interpolated Mode 7 camera and configuration while flying or racing.
    pub fn active_mode7_camera(&self, alpha: f32) -> Option<(Mode7Camera, &Mode7Config)> {
        self.active_mode7_view(alpha)
            .map(|(_, cam, cfg)| (cam, cfg))
    }

    pub(super) fn sync_overworld_flight_for_current_map(&mut self) {
        let map = self.current_map().clone();
        let Some(cfg) = &map.mode7 else {
            self.overworld_flight = None;
            return;
        };
        let parked = if let Some(&pos) = self.parked_vehicles.get(&map.id) {
            Some(pos)
        } else if let Some([vx, vy]) = cfg.vehicle_spawn {
            let tile_px = i32::from(map.tile_size);
            let pos = (
                tile_center_subpx(i32::from(vx), tile_px),
                tile_center_subpx(i32::from(vy), tile_px),
            );
            self.parked_vehicles.insert(map.id.clone(), pos);
            Some(pos)
        } else {
            None
        };
        self.overworld_flight = parked.map(|(x, y)| OverworldFlightState::docked_at(x, y));
    }

    pub(super) fn snapshot_prev_flight(&mut self) {
        if let Some(flight) = &mut self.overworld_flight {
            flight.prev_craft_x_subpx = flight.craft_x_subpx;
            flight.prev_craft_y_subpx = flight.craft_y_subpx;
            flight.prev_yaw_angle = flight.yaw_angle;
            flight.prev_altitude_subpx = flight.altitude_subpx;
        }
    }

    pub(super) fn try_board_overworld_vehicle(&mut self) -> bool {
        if self.can_board_overworld_vehicle() {
            self.begin_overworld_takeoff()
        } else {
            false
        }
    }

    pub(super) fn begin_overworld_takeoff(&mut self) -> bool {
        let map = self.current_map();
        if map.mode7.is_none() {
            return false;
        }
        if self
            .overworld_flight
            .as_ref()
            .is_some_and(OverworldFlightState::is_airborne)
        {
            return false;
        }
        let yaw = direction_to_yaw_angle(self.facing);
        if self.overworld_flight.is_none() {
            self.overworld_flight = Some(OverworldFlightState::docked_at(
                self.player_x_subpx,
                self.player_y_subpx,
            ));
            self.parked_vehicles.insert(
                self.map_id.clone(),
                (self.player_x_subpx, self.player_y_subpx),
            );
        }
        let flight = self
            .overworld_flight
            .as_mut()
            .expect("flight initialized above");
        flight.phase = FlightPhase::TakingOff;
        flight.transition_ticks = 0;
        flight.altitude_subpx = 0;
        flight.prev_altitude_subpx = 0;
        flight.yaw_angle = yaw;
        flight.prev_yaw_angle = yaw;
        flight.turn_input = 0;
        self.player_x_subpx = flight.craft_x_subpx;
        self.player_y_subpx = flight.craft_y_subpx;
        self.queued_sfx.push("sfx.portal".to_string());
        true
    }

    pub(super) fn tick_overworld_flight(&mut self, input: InputFrame) -> bool {
        let Some(phase) = self.overworld_flight.as_ref().map(|f| f.phase) else {
            return false;
        };
        if phase == FlightPhase::Docked {
            return false;
        }
        let map = self.current_map().clone();
        let Some(cfg) = &map.mode7 else {
            self.overworld_flight = None;
            return false;
        };
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let map_w_subpx = i32::from(map.width) * tile_subpx;
        let map_h_subpx = i32::from(map.height) * tile_subpx;
        let cruise_alt_subpx = (cfg.cruise_altitude_px * SUBPIXELS_PER_PIXEL as f32).round() as i32;

        match phase {
            FlightPhase::Docked => false,
            FlightPhase::TakingOff => {
                let flight = self.overworld_flight.as_mut().expect("flight present");
                flight.transition_ticks = flight.transition_ticks.saturating_add(1);
                let t = (f32::from(flight.transition_ticks) / f32::from(FLIGHT_TRANSITION_TICKS))
                    .clamp(0.0, 1.0);
                flight.altitude_subpx = ((cruise_alt_subpx as f32) * t).round() as i32;
                flight.turn_input = 0;
                if flight.transition_ticks >= FLIGHT_TRANSITION_TICKS {
                    flight.phase = FlightPhase::Cruising;
                    flight.altitude_subpx = cruise_alt_subpx;
                    flight.transition_ticks = 0;
                }
                true
            }
            FlightPhase::Cruising => {
                let turn = input.move_x.clamp(-1, 1);
                {
                    let flight = self.overworld_flight.as_mut().expect("flight present");
                    flight.turn_input = turn;
                    flight.yaw_angle = match turn {
                        -1 => flight.yaw_angle.wrapping_sub(FLIGHT_TURN_STEP_ANGLE),
                        1 => flight.yaw_angle.wrapping_add(FLIGHT_TURN_STEP_ANGLE),
                        _ => flight.yaw_angle,
                    };
                    let speed = if input.move_y < 0 {
                        FLIGHT_CRUISE_SPEED_SUBPX
                    } else if input.move_y > 0 {
                        -FLIGHT_REVERSE_SPEED_SUBPX
                    } else {
                        0
                    };
                    if speed != 0 {
                        let rad = flight.yaw_rad();
                        let dx = (rad.sin() * speed as f32).round() as i32;
                        let dy = (-rad.cos() * speed as f32).round() as i32;
                        let mut nx = flight.craft_x_subpx + dx;
                        let mut ny = flight.craft_y_subpx + dy;
                        if cfg.wrap_edges {
                            nx = nx.rem_euclid(map_w_subpx.max(1));
                            ny = ny.rem_euclid(map_h_subpx.max(1));
                        } else {
                            let margin = tile_subpx / 2;
                            nx = nx.clamp(margin, (map_w_subpx - margin).max(margin));
                            ny = ny.clamp(margin, (map_h_subpx - margin).max(margin));
                        }
                        flight.craft_x_subpx = nx;
                        flight.craft_y_subpx = ny;
                    }
                    self.player_x_subpx = flight.craft_x_subpx;
                    self.player_y_subpx = flight.craft_y_subpx;
                    self.facing = yaw_angle_to_direction(flight.yaw_angle);
                }

                if input.confirm_pressed || input.cancel_pressed {
                    if self.can_land_overworld_vehicle() {
                        let flight = self.overworld_flight.as_mut().expect("flight present");
                        let tx = flight.craft_x_subpx.div_euclid(tile_subpx);
                        let ty = flight.craft_y_subpx.div_euclid(tile_subpx);
                        let tile_px = i32::from(map.tile_size);
                        flight.phase = FlightPhase::Landing;
                        flight.transition_ticks = 0;
                        flight.turn_input = 0;
                        flight.landing_start_x_subpx = flight.craft_x_subpx;
                        flight.landing_start_y_subpx = flight.craft_y_subpx;
                        flight.landing_target_x_subpx = tile_center_subpx(tx, tile_px);
                        flight.landing_target_y_subpx = tile_center_subpx(ty, tile_px);
                        self.queued_sfx.push("sfx.confirm".to_string());
                    } else {
                        self.queued_sfx.push("sfx.buzzer".to_string());
                    }
                }
                true
            }
            FlightPhase::Landing => {
                let flight = self.overworld_flight.as_mut().expect("flight present");
                flight.transition_ticks = flight.transition_ticks.saturating_add(1);
                let t = (f32::from(flight.transition_ticks) / f32::from(FLIGHT_TRANSITION_TICKS))
                    .clamp(0.0, 1.0);
                flight.altitude_subpx = ((cruise_alt_subpx as f32) * (1.0 - t)).round() as i32;
                let dx = flight.landing_target_x_subpx - flight.landing_start_x_subpx;
                let dy = flight.landing_target_y_subpx - flight.landing_start_y_subpx;
                flight.craft_x_subpx =
                    flight.landing_start_x_subpx + ((dx as f32) * t).round() as i32;
                flight.craft_y_subpx =
                    flight.landing_start_y_subpx + ((dy as f32) * t).round() as i32;
                self.player_x_subpx = flight.craft_x_subpx;
                self.player_y_subpx = flight.craft_y_subpx;

                if flight.transition_ticks >= FLIGHT_TRANSITION_TICKS {
                    flight.phase = FlightPhase::Docked;
                    flight.altitude_subpx = 0;
                    flight.transition_ticks = 0;
                    flight.craft_x_subpx = flight.landing_target_x_subpx;
                    flight.craft_y_subpx = flight.landing_target_y_subpx;
                    let landed_pos = (flight.craft_x_subpx, flight.craft_y_subpx);
                    self.player_x_subpx = landed_pos.0;
                    self.player_y_subpx = landed_pos.1;
                    self.facing = yaw_angle_to_direction(flight.yaw_angle);
                    self.parked_vehicles.insert(map.id, landed_pos);
                    self.rebuild_followers_snapped();
                    self.capture_suppressed_exits_at_player();
                }
                true
            }
        }
    }
}

pub(super) fn validate_saved_parked_vehicles(
    save: &SaveData,
    db: &GameDatabase,
) -> Result<(), SimError> {
    for (map_id, &(x_subpx, y_subpx)) in &save.parked_vehicles {
        let Some(map) = db.maps.get(map_id) else {
            return Err(SimError::UnknownMap(map_id.clone()));
        };
        let map_w_subpx = i32::from(map.width) * i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let map_h_subpx = i32::from(map.height) * i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        if x_subpx < 0 || y_subpx < 0 || x_subpx >= map_w_subpx || y_subpx >= map_h_subpx {
            return Err(SimError::InvalidParkedVehicle {
                map: map_id.clone(),
                x_subpx,
                y_subpx,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pendulum_schema::{LandingZone, MapDef, MapKind, MapSpawn, Mode7Config, SpawnAnchor};

    use crate::script::ScriptProgram;
    use crate::sim::Direction;
    use crate::vfs::ContentStack;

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

    fn hold(sim: &mut WorldSim, move_x: i8, move_y: i8, ticks: usize) {
        for _ in 0..ticks {
            sim.tick(InputFrame {
                move_x,
                move_y,
                ..InputFrame::default()
            });
        }
    }

    fn custom_overworld_sim(mode7: Mode7Config, script_src: Option<&str>) -> WorldSim {
        let mut db = sandbox_db();
        let w = 12u16;
        let h = 12u16;
        let mut collision = vec![false; usize::from(w) * usize::from(h)];
        // Block column 6 so ocean test works if needed.
        for y in 0..h {
            collision[usize::from(y) * usize::from(w) + 6] = true;
        }
        let mut scripts = BTreeMap::new();
        let script_id = if let Some(src) = script_src {
            scripts.insert(
                "ow_test".to_string(),
                ScriptProgram::parse(src).expect("parse script"),
            );
            Some("ow_test".to_string())
        } else {
            None
        };
        let mut maps = BTreeMap::new();
        maps.insert(
            "ow_test".to_string(),
            MapDef {
                id: "ow_test".to_string(),
                name: "OW Test".to_string(),
                width: w,
                height: h,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Overworld,
                era: None,
                mode7: Some(mode7),
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: script_id,
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision,
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 3,
                    tile_y: 5,
                    facing: "right".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );
        db.entry_map = "ow_test".to_string();
        db.entry_spawn = Some("default".to_string());
        db.maps = maps;
        db.scripts = scripts;
        WorldSim::new(db).expect("boot custom overworld")
    }

    #[test]
    fn sandbox_overworld_flight_crosses_sea_lands_on_isle_and_persists_in_save() {
        let mut sim = WorldSim::new(sandbox_db()).expect("boot sandbox");
        assert_eq!(sim.current_map().id, "clockwork_square");

        // Walk south out the clockwork_square south gate into clockwork_overworld.
        hold(&mut sim, 0, 1, 70);
        assert_eq!(sim.current_map().id, "clockwork_overworld");
        let ow_pos = sim.player_pos_px();
        assert!((ow_pos.0 - 168.0).abs() < 4.0);

        // Central Sea blocks walking straight east on foot from West Continent to Skyward Isle.
        hold(&mut sim, 1, 0, 90);
        let tile_x_before_flight = (sim.player_pos_px().0 / 16.0).floor() as u16;
        assert!(
            tile_x_before_flight <= 15,
            "sea must block walking across to Skyward Isle, got tile_x={tile_x_before_flight}"
        );

        // Walk East onto Brass Glider parked at tile (12, 15); verify steering and East heading.
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("reset to from_square");
        hold(&mut sim, 1, 0, 22);
        assert!(sim.can_board_overworld_vehicle());

        // Press Confirm to board -> TakingOff -> wait transitions to Cruising facing East.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.is_mode7_flight_active());
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::TakingOff)
        );
        hold(&mut sim, 0, 0, usize::from(FLIGHT_TRANSITION_TICKS));
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Cruising)
        );
        assert!(sim.active_mode7_camera(1.0).is_some());
        assert_eq!(sim.overworld_flight().expect("flight").compass_label(), "E");

        // Turn toward North and back to East to verify deterministic yaw steering.
        hold(&mut sim, -1, 0, 22);
        assert_eq!(sim.overworld_flight().expect("flight").compass_label(), "N");
        hold(&mut sim, 1, 0, 22);
        assert_eq!(sim.overworld_flight().expect("flight").compass_label(), "E");

        // Fly slightly over Central Sea (tiles x=16..=19) and try landing: must buzz and stay Cruising!
        hold(&mut sim, 0, -1, 22);
        let sea_tx = (sim.overworld_flight().unwrap().craft_pos_px().0 / 16.0).floor() as i32;
        assert!(
            (15..=20).contains(&sea_tx),
            "expected craft over Central Sea, got tile_x={sea_tx}"
        );
        assert!(!sim.can_land_overworld_vehicle());
        let mid_air_save = sim.to_save_data();
        assert_eq!(mid_air_save.player_x_subpx / (16 * 16), 12);
        let _ = sim.take_queued_sfx();
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.queued_sfx().iter().any(|s| s == "sfx.buzzer"));
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Cruising)
        );

        // Continue East onto Skyward Isle (x=22..25).
        hold(&mut sim, 0, -1, 32);
        let isle_pos = sim.overworld_flight().unwrap().craft_pos_px();
        let isle_tx = (isle_pos.0 / 16.0).floor() as i32;
        assert!(
            (21..=25).contains(&isle_tx),
            "expected craft on Skyward Isle, got tile_x={isle_tx}"
        );
        assert!(sim.can_land_overworld_vehicle());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Landing)
        );
        hold(&mut sim, 0, 0, usize::from(FLIGHT_TRANSITION_TICKS));
        assert!(!sim.is_mode7_flight_active());
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Docked)
        );

        // Save docked state on Skyward Isle, then leave to town and restore save.
        let save = sim.to_save_data();
        assert!(save.parked_vehicles.contains_key("clockwork_overworld"));
        let parked_tile_x = (save.parked_vehicles["clockwork_overworld"].0 / (16 * 16)) as u16;
        assert!((21..=25).contains(&parked_tile_x));

        // Walk/warp back to square and re-enter overworld: parked Brass Glider stays on Skyward Isle.
        sim.enter_map("clockwork_square", Some("default"))
            .expect("enter town");
        assert!(!sim.is_mode7_flight_active());
        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("reenter overworld");
        let craft_x_after_return = sim.overworld_flight().unwrap().craft_pos_px().0;
        assert!((craft_x_after_return / 16.0) >= 21.0);

        // Restore save from town -> returns to Skyward Isle with parked craft intact!
        sim.enter_map("clockwork_square", Some("default")).unwrap();
        sim.restore_save(&save).expect("restore overworld save");
        assert_eq!(sim.current_map().id, "clockwork_overworld");
        assert_eq!(
            sim.parked_vehicles()["clockwork_overworld"],
            save.parked_vehicles["clockwork_overworld"]
        );

        // Walk to Skyward Obelisk at tile (24, 14) and activate it.
        hold(&mut sim, 0, -1, 12);
        hold(&mut sim, 1, 0, 20);
        // Directly place adjacent facing right so test isn't brittle to exact cruise stop pixel.
        let mut s = sim.to_save_data();
        s.player_x_subpx = tile_center_subpx(23, 16);
        s.player_y_subpx = tile_center_subpx(14, 16);
        s.facing = Direction::Right;
        sim.restore_save(&s).unwrap();
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_some());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("visited_skyward_isle"));
        assert_eq!(sim.item_count("item.ether"), 1);
    }

    #[test]
    fn toroidal_wrap_explicit_landing_zones_board_script_and_save_validation_work() {
        let mut sim = custom_overworld_sim(
            Mode7Config {
                wrap_edges: true,
                vehicle_spawn: Some([3, 5]),
                landing_zones: vec![LandingZone {
                    id: "pad".to_string(),
                    tile_x: 1,
                    tile_y: 5,
                    width: 2,
                    height: 1,
                }],
                ..Mode7Config::default()
            },
            Some(
                r#"
                handler init("ow_test") {
                    board_vehicle()
                }
                "#,
            ),
        );
        // board_vehicle() in init handler puts player straight into TakingOff!
        assert!(sim.is_mode7_flight_active());
        hold(&mut sim, 0, 0, usize::from(FLIGHT_TRANSITION_TICKS));
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Cruising)
        );

        // At spawn tile (3, 5), outside explicit landing zone x=1..=2, landing must be blocked!
        assert!(!sim.can_land_overworld_vehicle());

        // Fly East (facing right -> yaw = East): cross x=11 -> wraps to x=0..1!
        hold(&mut sim, 0, -1, 55);
        let x_after = (sim.overworld_flight().unwrap().craft_pos_px().0 / 16.0).floor() as u16;
        assert!(
            x_after < 4,
            "expected toroidal wrap around East edge, got {x_after}"
        );
        assert!(
            sim.can_land_overworld_vehicle(),
            "wrapped onto landing zone (1..2, 5)"
        );

        // Save validation rejects unknown map and out-of-bounds parked_vehicles without mutating sim.
        let before_gold = sim.gold();
        let mut bad_map_save = sim.to_save_data();
        bad_map_save.gold = 777;
        bad_map_save
            .parked_vehicles
            .insert("missing_world".to_string(), (100, 100));
        assert!(matches!(
            sim.restore_save(&bad_map_save),
            Err(SimError::UnknownMap(_))
        ));
        assert_eq!(sim.gold(), before_gold);

        let mut bad_coord_save = sim.to_save_data();
        bad_coord_save
            .parked_vehicles
            .insert("ow_test".to_string(), (99999, 100));
        assert!(matches!(
            sim.restore_save(&bad_coord_save),
            Err(SimError::InvalidParkedVehicle { .. })
        ));
        assert_eq!(sim.gold(), before_gold);
    }

    #[test]
    fn explicit_landable_mask_overrides_landing_zones_when_populated() {
        // 12x10 custom overworld: mark (3, 5) unlandable and (5, 5) landable, while placing
        // a legacy landing_zone at (3, 5) to verify `landable` takes precedence.
        let mut landable = vec![false; 12 * 10];
        landable[5 * 12 + 5] = true;
        let mut sim = custom_overworld_sim(
            Mode7Config {
                wrap_edges: true,
                vehicle_spawn: Some([3, 5]),
                landing_zones: vec![LandingZone {
                    id: "blocked_by_mask".to_string(),
                    tile_x: 3,
                    tile_y: 5,
                    width: 1,
                    height: 1,
                }],
                landable,
                ..Mode7Config::default()
            },
            Some(
                r#"
                handler init("ow_test") {
                    board_vehicle()
                }
                "#,
            ),
        );
        hold(&mut sim, 0, 0, usize::from(FLIGHT_TRANSITION_TICKS));
        assert_eq!(
            sim.overworld_flight().map(|f| f.phase),
            Some(FlightPhase::Cruising)
        );
        // Spawn tile (3, 5) has landable=false despite landing_zones -> blocked.
        assert!(!sim.can_land_overworld_vehicle());

        // Fly East onto tile (5, 5) where landable=true (outside landing_zones) -> allowed.
        hold(&mut sim, 0, -1, 12);
        let tx = (sim.overworld_flight().unwrap().craft_pos_px().0 / 16.0).floor() as u16;
        assert_eq!(tx, 5);
        assert!(sim.can_land_overworld_vehicle());
    }
}
