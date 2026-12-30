//! Extended script VM helpers for vector movement, coordinate queries, and RNG.

use crate::battle::BattleState;
use crate::script::{FieldEnemy, ScriptHandlerKind, ScriptOp};
use crate::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use pendulum_schema::MapDef;

use super::WorldSim;
use super::rpg::add_inventory;
use super::types::{
    ActiveMove, CameraOverride, CameraPanMode, CameraPanState, Direction, EquipmentSlot, FadeTween,
    MoveTarget, MusicVolumeTween, SUBPIXELS_PER_PIXEL, step_point_toward,
};

impl WorldSim {
    pub(super) fn blocking_actor_at(&self, x_subpx: i32, y_subpx: i32) -> Option<String> {
        let tile_subpx = i32::from(self.current_map().tile_size) * SUBPIXELS_PER_PIXEL;
        let actor_radius = ((tile_subpx * 3) / 4) as u32;
        self.actors
            .iter()
            .find(|actor| {
                if !actor.visible || !actor.solid {
                    return false;
                }
                let next_dx = actor.x_subpx.abs_diff(x_subpx);
                let next_dy = actor.y_subpx.abs_diff(y_subpx);
                if next_dx >= actor_radius || next_dy >= actor_radius {
                    return false;
                }
                // Allow stepping away from a solid actor when a scripted cutscene leaves the
                // player overlapping it (prevents permanent cutscene softlocks).
                let cur_dx = actor.x_subpx.abs_diff(self.player_x_subpx);
                let cur_dy = actor.y_subpx.abs_diff(self.player_y_subpx);
                !(cur_dx < actor_radius
                    && cur_dy < actor_radius
                    && (next_dx > cur_dx || next_dy > cur_dy))
            })
            .map(|actor| actor.id.clone())
    }

    pub(super) fn try_activate_in_front(&mut self) -> bool {
        let map = self.current_map().clone();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let (dx, dy) = self.facing.unit_delta();
        let probe_x = self.player_x_subpx + dx * tile_subpx;
        let probe_y = self.player_y_subpx + dy * tile_subpx;
        let reach = tile_subpx;

        let script_id = map.script.as_deref();
        // Prefer solid actors (NPCs/bosses like `loc_169` Armed Slash `obj_11`) over non-solid
        // floor triggers occupying the same tile (like `loc_169` Slasher drop `obj_10`).
        let matches_probe = |a: &&super::ActorState| {
            a.visible
                && (a.x_subpx - probe_x).abs() <= reach
                && (a.y_subpx - probe_y).abs() <= reach
                && self.has_handler(script_id, &ScriptHandlerKind::Activate, &a.id)
        };
        let target_actor = self
            .actors
            .iter()
            .find(|a| a.solid && matches_probe(a))
            .or_else(|| self.actors.iter().find(|a| !a.solid && matches_probe(a)))
            .map(|a| a.id.clone());

        if let Some(actor_id) = target_actor {
            return self.enqueue_handler(script_id, ScriptHandlerKind::Activate, &actor_id);
        }

        // Retail walk-on interactive triggers (e.g., End of Time warp pillars) poll Confirm
        // (`0x31`) inside their `touch` handler while the player stands on them.
        let underfoot_reach = tile_subpx * 2;
        let underfoot_touch = self
            .actors
            .iter()
            .find(|a| {
                a.visible
                    && !a.solid
                    && (a.x_subpx - self.player_x_subpx).abs() <= underfoot_reach
                    && (a.y_subpx - self.player_y_subpx).abs() <= underfoot_reach
                    && self.has_handler(script_id, &ScriptHandlerKind::Touch, &a.id)
            })
            .map(|a| a.id.clone());
        if let Some(actor_id) = underfoot_touch {
            return self.enqueue_handler(script_id, ScriptHandlerKind::Touch, &actor_id);
        }
        false
    }

    /// Finds a visible non-solid `Touch` trigger sitting on a solid map tile within one
    /// 16px metatile in front of the player (e.g., retail dynamic closed-door triggers like
    /// `loc_120` `obj_09` that open via `copy_tiles`).
    pub(super) fn find_facing_solid_door_trigger(
        &self,
        map: &MapDef,
        script_id: Option<&str>,
        tile_subpx: i32,
    ) -> Option<String> {
        let (fx, fy) = self.facing.unit_delta();
        // A 16x16 closed-door metatile spans 2 tiles plus the player's collision half-box and
        // one movement step (`~2.5` tiles from player center to the metatile's top-left 8px tile).
        let reach = tile_subpx * 3;
        let perp_reach = tile_subpx * 2;
        let w = usize::from(map.width);
        let h = usize::from(map.height);
        self.actors
            .iter()
            .find(|a| {
                if !a.visible
                    || a.solid
                    || !self.has_handler(script_id, &ScriptHandlerKind::Touch, &a.id)
                {
                    return false;
                }
                let atx = a.x_subpx.div_euclid(tile_subpx);
                let aty = a.y_subpx.div_euclid(tile_subpx);
                let on_solid_tile = atx >= 0
                    && aty >= 0
                    && (atx as usize) < w
                    && (aty as usize) < h
                    && map
                        .collision
                        .get(aty as usize * w + atx as usize)
                        .copied()
                        .unwrap_or(false);
                if !on_solid_tile {
                    return false;
                }
                let dx = a.x_subpx - self.player_x_subpx;
                let dy = a.y_subpx - self.player_y_subpx;
                let ahead = dx * fx + dy * fy;
                let perp = (dx * fy - dy * fx).abs();
                ahead > 0 && ahead <= reach && perp <= perp_reach
            })
            .map(|a| a.id.clone())
    }

    pub(super) fn is_actor_near_player(&self, actor_id: &str) -> bool {
        let Some(actor) = self.actors.iter().find(|a| a.id == actor_id && a.visible) else {
            return false;
        };
        let reach = 24 * SUBPIXELS_PER_PIXEL;
        (actor.x_subpx - self.player_x_subpx).abs() <= reach
            && (actor.y_subpx - self.player_y_subpx).abs() <= reach
    }

    pub(super) fn check_map_exits(&mut self, allow_suppressed: bool) {
        let map = self.current_map();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let tx = (self.player_x_subpx / tile_subpx).max(0) as u16;
        let ty = (self.player_y_subpx / tile_subpx).max(0) as u16;

        let overlapping: Vec<_> = map
            .exits
            .iter()
            .filter(|exit| {
                tx >= exit.tile_x
                    && tx < exit.tile_x.saturating_add(exit.width)
                    && ty >= exit.tile_y
                    && ty < exit.tile_y.saturating_add(exit.height)
            })
            .cloned()
            .collect();

        if overlapping.is_empty() {
            self.suppressed_exit_ids.clear();
            self.latched_doorway_guards.clear();
            return;
        }

        if let Some(exit) = overlapping
            .iter()
            .find(|exit| allow_suppressed || !self.suppressed_exit_ids.contains(&exit.id))
            .cloned()
        {
            // Doorway boss/story triggers (e.g., Arris Dome Guardian `loc_219` `obj_08`/`obj_09`)
            // sit inside the exit rectangle; latch each fired guard until the player leaves the
            // exit region so `try_touch_contact` cannot clear the latch and retrigger every tick.
            let script_id = self.current_map().script.clone();
            let guard_trigger = self
                .actors
                .iter()
                .find(|a| {
                    if !a.visible || a.solid || self.latched_doorway_guards.contains(&a.id) {
                        return false;
                    }
                    let ax = (a.x_subpx / tile_subpx).max(0) as u16;
                    let ay = (a.y_subpx / tile_subpx).max(0) as u16;
                    ax >= exit.tile_x
                        && ax < exit.tile_x.saturating_add(exit.width)
                        && ay >= exit.tile_y
                        && ay < exit.tile_y.saturating_add(exit.height)
                        && self.has_handler(
                            script_id.as_deref(),
                            &crate::script::ScriptHandlerKind::Touch,
                            &a.id,
                        )
                })
                .map(|a| a.id.clone());
            if let Some(actor_id) = guard_trigger {
                self.latched_doorway_guards.insert(actor_id.clone());
                self.last_touched_actor = Some(actor_id.clone());
                if self.enqueue_handler(
                    script_id.as_deref(),
                    crate::script::ScriptHandlerKind::Touch,
                    &actor_id,
                ) {
                    self.drain_script_queue();
                    return;
                }
            }
            self.suppressed_exit_ids.clear();
            self.latched_doorway_guards.clear();
            let _ = self.enter_map(&exit.target_map, Some(&exit.target_spawn));
        }
    }

    pub(super) fn is_script_input_held(&self, btn: &str) -> bool {
        let i = self.last_input;
        match btn {
            "confirm" => i.confirm_held || i.confirm_pressed,
            "cancel" => i.cancel_held || i.cancel_pressed,
            "dash" => i.dash_held || i.dash_pressed,
            "up" => i.move_y < 0,
            "down" => i.move_y > 0,
            "left" => i.move_x < 0,
            "right" => i.move_x > 0,
            "any" => {
                i.confirm_held
                    || i.confirm_pressed
                    || i.cancel_held
                    || i.cancel_pressed
                    || i.dash_held
                    || i.dash_pressed
                    || i.move_x != 0
                    || i.move_y != 0
            }
            _ => false,
        }
    }

    pub(super) fn is_script_input_pressed(&self, btn: &str) -> bool {
        let i = self.last_input;
        let p = self.prev_input;
        let confirm =
            i.confirm_pressed || (i.confirm_held && !p.confirm_held && !p.confirm_pressed);
        let cancel = i.cancel_pressed || (i.cancel_held && !p.cancel_held && !p.cancel_pressed);
        let dash = i.dash_pressed || (i.dash_held && !p.dash_held && !p.dash_pressed);
        let up = i.move_y < 0 && p.move_y >= 0;
        let down = i.move_y > 0 && p.move_y <= 0;
        let left = i.move_x < 0 && p.move_x >= 0;
        let right = i.move_x > 0 && p.move_x <= 0;
        match btn {
            "confirm" => confirm,
            "cancel" => cancel,
            "dash" => dash,
            "up" => up,
            "down" => down,
            "left" => left,
            "right" => right,
            "any" => confirm || cancel || dash || up || down || left || right,
            _ => false,
        }
    }

    pub(super) fn script_equip_item(&mut self, character_id: &str, item_id: &str) {
        let Some(item_def) = self.db.items.get(item_id) else {
            return;
        };
        let Some(slot) = EquipmentSlot::from_item_kind(item_def.kind) else {
            return;
        };
        let loadout = self.equipment.entry(character_id.to_string()).or_default();
        if let Some(prev) = loadout.get_mut(slot).replace(item_id.to_string())
            && prev != item_id
        {
            add_inventory(&mut self.inventory, &prev, 1);
        }
    }

    pub(super) fn script_facing_code(dir: Direction) -> u16 {
        match dir {
            Direction::Up => 0,
            Direction::Down => 1,
            Direction::Left => 2,
            Direction::Right => 3,
        }
    }

    /// Computes a deterministic 8-bit RNG value (`0..=255`) from the simulation tick and map state.
    pub(super) fn script_rng_byte(&self) -> u16 {
        let mixed = self
            .tick
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.map_tick.wrapping_mul(1_442_695_040_888_963_407))
            .wrapping_add(u64::from(self.player_x_subpx as u32));
        ((mixed >> 24) & 0xFF) as u16
    }

    pub(super) fn script_actor_tile_coords(&self, actor_id: &str) -> Option<(u16, u16)> {
        let actor = self.actors.iter().find(|a| a.id == actor_id)?;
        // Retail SNES Bank $C0 (`0x21`/`0x22`) queries 16x16 metatile coordinates; maps with
        // `tile_size = 16` use 1:1 tiles, while `tile_size = 8` indoor maps use 16px metatiles.
        let unit_subpx = i32::from(self.current_map().tile_size.max(16)) * SUBPIXELS_PER_PIXEL;
        let tx = actor.x_subpx.div_euclid(unit_subpx).max(0) as u16;
        let ty = actor.y_subpx.div_euclid(unit_subpx).max(0) as u16;
        Some((tx, ty))
    }

    pub(super) fn script_player_tile_coords(&self) -> (u16, u16) {
        let unit_subpx = i32::from(self.current_map().tile_size.max(16)) * SUBPIXELS_PER_PIXEL;
        let tx = self.player_x_subpx.div_euclid(unit_subpx).max(0) as u16;
        let ty = self.player_y_subpx.div_euclid(unit_subpx).max(0) as u16;
        (tx, ty)
    }

    pub(super) fn script_face_actor_toward_player(&mut self, actor_id: &str) {
        let px = self.player_x_subpx;
        let py = self.player_y_subpx;
        if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
            let dx = px - actor.x_subpx;
            let dy = py - actor.y_subpx;
            actor.facing = Direction::from_delta(dx, dy, actor.facing);
        }
    }

    /// Computes a clamped destination `(target_x_subpx, target_y_subpx)` from an SNES `$C0:4EC7`
    /// vector move (`angle` in `0..=255`, `0 = up`, clockwise; `steps` is the SNES `$1A01,X`
    /// step count at ~2 px/step under standard `$C0:ACFD` velocity).
    /// Resolves the effective movement speed (in subpixels/tick) for `actor_id`, honoring
    /// `set_actor_speed_var` (`speed_override_subpx`) for all non-instant (`< 256`) moves.
    pub(super) fn effective_actor_move_speed(
        &self,
        actor_id: &str,
        literal_speed_subpx: u16,
    ) -> Option<i32> {
        let actor = self.actors.iter().find(|a| a.id == actor_id)?;
        let speed = if literal_speed_subpx < 256 {
            actor.speed_override_subpx.unwrap_or(literal_speed_subpx)
        } else {
            literal_speed_subpx
        };
        Some(i32::from(speed.max(1)))
    }

    pub(super) fn script_vector_move(
        &self,
        target: MoveTarget,
        angle: u8,
        steps: u8,
        speed_subpx: u16,
    ) -> Option<ActiveMove> {
        let (start_x, start_y) = match &target {
            MoveTarget::Player => (self.player_x_subpx, self.player_y_subpx),
            MoveTarget::Actor(id) => {
                let actor = self.actors.iter().find(|a| a.id == *id)?;
                (actor.x_subpx, actor.y_subpx)
            }
        };
        let map = self.current_map();
        let tile_subpx = i32::from(map.tile_size.max(1)) * SUBPIXELS_PER_PIXEL;
        let max_x = (i32::from(map.width) * tile_subpx).saturating_sub(1).max(0);
        let max_y = (i32::from(map.height) * tile_subpx)
            .saturating_sub(1)
            .max(0);
        let rad = (f32::from(angle) / 256.0) * std::f32::consts::TAU;
        let dist_subpx = f32::from(steps) * 2.0 * SUBPIXELS_PER_PIXEL as f32;
        let dx = (rad.sin() * dist_subpx).round() as i32;
        let dy = (-rad.cos() * dist_subpx).round() as i32;
        Some(ActiveMove {
            target,
            target_x_subpx: start_x.saturating_add(dx).clamp(0, max_x),
            target_y_subpx: start_y.saturating_add(dy).clamp(0, max_y),
            speed_subpx: i32::from(speed_subpx.max(1)),
        })
    }

    /// Executes extended actor facing/movement script opcodes; returns `true` if the op yields
    /// to an active movement animation.
    pub(super) fn exec_extended_actor_op(&mut self, op: ScriptOp) -> bool {
        match op {
            ScriptOp::FaceActorPlayer { actor_id } => {
                self.script_face_actor_toward_player(&actor_id);
                false
            }
            ScriptOp::FaceActorActor {
                actor_id,
                target_actor_id,
            } => {
                if let Some((tx, ty)) = self
                    .actors
                    .iter()
                    .find(|a| a.id == target_actor_id)
                    .map(|a| (a.x_subpx, a.y_subpx))
                    && let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id)
                {
                    actor.facing =
                        Direction::from_delta(tx - actor.x_subpx, ty - actor.y_subpx, actor.facing);
                }
                false
            }
            ScriptOp::MoveActorVector {
                actor_id,
                angle,
                steps,
                speed_subpx,
            } => {
                let Some(eff_speed) = self.effective_actor_move_speed(&actor_id, speed_subpx)
                else {
                    return false;
                };
                if let Some(mv) = self.script_vector_move(
                    MoveTarget::Actor(actor_id),
                    angle,
                    steps,
                    eff_speed as u16,
                ) {
                    self.active_move = Some(mv);
                    return true;
                }
                false
            }
            ScriptOp::MovePlayerVector {
                angle,
                steps,
                speed_subpx,
            } => {
                if let Some(mv) =
                    self.script_vector_move(MoveTarget::Player, angle, steps, speed_subpx)
                {
                    self.active_move = Some(mv);
                    return true;
                }
                false
            }
            ScriptOp::MoveActorToActor {
                actor_id,
                target_actor_id,
                speed_subpx,
            } => {
                if let Some((tx, ty)) = self
                    .actors
                    .iter()
                    .find(|a| a.id == target_actor_id)
                    .map(|a| (a.x_subpx, a.y_subpx))
                    && let Some(eff_speed) = self.effective_actor_move_speed(&actor_id, speed_subpx)
                {
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: tx,
                        target_y_subpx: ty,
                        speed_subpx: eff_speed,
                    });
                    return true;
                }
                false
            }
            ScriptOp::MoveActorToPlayer {
                actor_id,
                speed_subpx,
            } => {
                if let Some(eff_speed) = self.effective_actor_move_speed(&actor_id, speed_subpx) {
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: self.player_x_subpx,
                        target_y_subpx: self.player_y_subpx,
                        speed_subpx: eff_speed,
                    });
                    return true;
                }
                false
            }
            ScriptOp::MoveActorVars {
                actor_id,
                x_var,
                y_var,
                speed_subpx,
            } => {
                if let Some(eff_speed) = self.effective_actor_move_speed(&actor_id, speed_subpx) {
                    let map = self.current_map();
                    let unit_px = i32::from(map.tile_size.max(16));
                    let scale = (unit_px / i32::from(map.tile_size.max(1))).max(1) as u16;
                    let tx = self
                        .var(&x_var)
                        .saturating_mul(scale)
                        .min(map.width.saturating_sub(1));
                    let ty = self
                        .var(&y_var)
                        .saturating_mul(scale)
                        .min(map.height.saturating_sub(1));
                    let tile_size = map.tile_size;
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: super::types::tile_center_subpx(
                            i32::from(tx),
                            i32::from(tile_size),
                        ),
                        target_y_subpx: super::types::tile_center_subpx(
                            i32::from(ty),
                            i32::from(tile_size),
                        ),
                        speed_subpx: eff_speed,
                    });
                    return true;
                }
                false
            }
            ScriptOp::SetActorPalette {
                actor_id,
                palette_slot,
            } => {
                if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                    actor.palette_override = Some(palette_slot & 0x07);
                }
                false
            }
            ScriptOp::SetActorSpeedVar { actor_id, var_name } => {
                let raw = self.var(&var_name);
                let spd = raw.saturating_mul(8).clamp(8, 128);
                if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                    actor.speed_override_subpx = Some(spd);
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn reset_music_volume(&mut self) {
        self.music_volume_scale = 1.0;
        self.music_volume_tween = None;
    }

    pub(super) fn set_music_volume(&mut self, volume_pct: u8, ticks: u16) {
        let target_scale = (f32::from(volume_pct.min(100)) / 100.0).clamp(0.0, 1.0);
        if ticks == 0 {
            self.music_volume_scale = target_scale;
            self.music_volume_tween = None;
        } else {
            self.music_volume_tween = Some(MusicVolumeTween {
                start_scale: self.music_volume_scale,
                target_scale,
                elapsed_ticks: 0,
                total_ticks: ticks,
            });
        }
    }

    pub(super) fn step_music_volume_tween(&mut self) {
        let Some(mut tween) = self.music_volume_tween.take() else {
            return;
        };
        tween.elapsed_ticks = tween.elapsed_ticks.saturating_add(1);
        if tween.elapsed_ticks >= tween.total_ticks {
            self.music_volume_scale = tween.target_scale;
            return;
        }
        let t = (f32::from(tween.elapsed_ticks) / f32::from(tween.total_ticks)).clamp(0.0, 1.0);
        self.music_volume_scale =
            (tween.start_scale + (tween.target_scale - tween.start_scale) * t).clamp(0.0, 1.0);
        self.music_volume_tween = Some(tween);
    }

    pub(super) fn heal_party_vitals(&mut self, heal_hp: bool, heal_mp: bool) {
        for id in self.roster.clone() {
            self.ensure_party_vitals(&id);
            if let Some(vitals) = self.party_vitals.get_mut(&id) {
                if heal_hp {
                    vitals.hp = vitals.max_hp;
                }
                if heal_mp {
                    vitals.mp = vitals.max_mp;
                }
            }
        }
        self.queued_sfx.push("sfx.heal".to_string());
    }

    pub(super) fn step_active_move(&mut self, mv: ActiveMove) -> bool {
        match &mv.target {
            MoveTarget::Player => {
                let (nx, ny, arrived) = step_point_toward(
                    self.player_x_subpx,
                    self.player_y_subpx,
                    mv.target_x_subpx,
                    mv.target_y_subpx,
                    mv.speed_subpx,
                );
                let dx = nx - self.player_x_subpx;
                let dy = ny - self.player_y_subpx;
                self.facing = Direction::from_delta(dx, dy, self.facing);
                self.player_x_subpx = nx;
                self.player_y_subpx = ny;
                if dx != 0 || dy != 0 {
                    self.record_player_trail();
                }
                if !arrived {
                    self.active_move = Some(mv);
                }
                !arrived
            }
            MoveTarget::Actor(actor_id) => {
                let Some(actor) = self.actors.iter_mut().find(|a| a.id == *actor_id) else {
                    return false;
                };
                let (nx, ny, arrived) = step_point_toward(
                    actor.x_subpx,
                    actor.y_subpx,
                    mv.target_x_subpx,
                    mv.target_y_subpx,
                    mv.speed_subpx,
                );
                actor.facing =
                    Direction::from_delta(nx - actor.x_subpx, ny - actor.y_subpx, actor.facing);
                actor.x_subpx = nx;
                actor.y_subpx = ny;
                if !arrived {
                    self.active_move = Some(mv);
                }
                !arrived
            }
        }
    }

    pub(super) fn step_camera_pan(&mut self, mut pan: CameraPanState) -> bool {
        match &mut pan.mode {
            CameraPanMode::Duration {
                start_x_px,
                start_y_px,
                elapsed_ticks,
                total_ticks,
            } => {
                *elapsed_ticks = elapsed_ticks.saturating_add(1);
                if *elapsed_ticks >= *total_ticks {
                    self.camera_override = if pan.clear_on_finish {
                        None
                    } else {
                        Some(CameraOverride {
                            x_px: pan.target_x_px,
                            y_px: pan.target_y_px,
                        })
                    };
                    return false;
                }
                let t = (f32::from(*elapsed_ticks) / f32::from(*total_ticks)).clamp(0.0, 1.0);
                self.camera_override = Some(CameraOverride {
                    x_px: *start_x_px + (pan.target_x_px - *start_x_px) * t,
                    y_px: *start_y_px + (pan.target_y_px - *start_y_px) * t,
                });
                self.camera_pan = Some(pan);
                true
            }
            CameraPanMode::StepPerTick {
                current_x_px,
                current_y_px,
                speed_px,
            } => {
                let step_axis = |cur: f32, target: f32, spd: f32| -> (f32, bool) {
                    let delta = target - cur;
                    if delta.abs() <= spd {
                        (target, true)
                    } else {
                        (cur + delta.signum() * spd, false)
                    }
                };
                let (nx, x_done) = step_axis(*current_x_px, pan.target_x_px, *speed_px);
                let (ny, y_done) = step_axis(*current_y_px, pan.target_y_px, *speed_px);
                *current_x_px = nx;
                *current_y_px = ny;
                if x_done && y_done {
                    self.camera_override = if pan.clear_on_finish {
                        None
                    } else {
                        Some(CameraOverride {
                            x_px: pan.target_x_px,
                            y_px: pan.target_y_px,
                        })
                    };
                    return false;
                }
                self.camera_override = Some(CameraOverride { x_px: nx, y_px: ny });
                self.camera_pan = Some(pan);
                true
            }
        }
    }

    pub(super) fn step_fade_tween(&mut self, mut fade: FadeTween) -> bool {
        fade.elapsed_ticks = fade.elapsed_ticks.saturating_add(1);
        if fade.elapsed_ticks >= fade.total_ticks {
            self.screen_effect.fade_alpha = fade.target_alpha;
            return false;
        }
        let t = (f32::from(fade.elapsed_ticks) / f32::from(fade.total_ticks)).clamp(0.0, 1.0);
        self.screen_effect.fade_alpha =
            (fade.start_alpha + (fade.target_alpha - fade.start_alpha) * t).clamp(0.0, 1.0);
        self.fade_tween = Some(fade);
        true
    }

    pub(super) fn step_screen_shake(&mut self) {
        if self.screen_effect.shake_ticks_remaining == 0 {
            self.screen_effect.shake_offset_x_px = 0.0;
            self.screen_effect.shake_offset_y_px = 0.0;
            return;
        }
        self.screen_effect.shake_ticks_remaining -= 1;
        if self.screen_effect.shake_ticks_remaining == 0 {
            self.screen_effect.shake_intensity_px = 0;
            self.screen_effect.shake_total_ticks = 0;
            self.screen_effect.shake_offset_x_px = 0.0;
            self.screen_effect.shake_offset_y_px = 0.0;
        } else {
            self.apply_screen_shake_offset();
        }
    }

    pub(super) fn trigger_screen_shake(&mut self, intensity_px: u8, ticks: u16) {
        if intensity_px == 0 || ticks == 0 {
            self.screen_effect.shake_intensity_px = 0;
            self.screen_effect.shake_ticks_remaining = 0;
            self.screen_effect.shake_total_ticks = 0;
            self.screen_effect.shake_offset_x_px = 0.0;
            self.screen_effect.shake_offset_y_px = 0.0;
        } else {
            self.screen_effect.shake_intensity_px = intensity_px;
            self.screen_effect.shake_ticks_remaining = ticks;
            self.screen_effect.shake_total_ticks = ticks;
            self.apply_screen_shake_offset();
        }
    }

    fn apply_screen_shake_offset(&mut self) {
        let total = self.screen_effect.shake_total_ticks.max(1);
        let rem = self.screen_effect.shake_ticks_remaining;
        let elapsed = total.saturating_sub(rem);
        let amp =
            f32::from(self.screen_effect.shake_intensity_px) * (f32::from(rem) / f32::from(total));
        let sx = if elapsed.is_multiple_of(2) { 1.0 } else { -1.0 };
        let sy = if (elapsed / 2).is_multiple_of(2) {
            1.0
        } else {
            -1.0
        };
        self.screen_effect.shake_offset_x_px = sx * amp;
        self.screen_effect.shake_offset_y_px = sy * (amp * 0.5);
    }

    // $C0:0617 tests whole metatiles, relative to the logical scroll origin.
    // The client may show a different area when it fits the map to a window.
    pub(super) fn field_enemies(&self, candidates: &[FieldEnemy]) -> Vec<(u8, String)> {
        let (left, top) = if let Some(cam) = self.camera_override {
            (
                ((cam.x_px - SNES_LOGICAL_WIDTH as f32 / 2.0) / 16.0).floor() as i32,
                ((cam.y_px - SNES_LOGICAL_HEIGHT as f32 / 2.0) / 16.0).floor() as i32,
            )
        } else {
            let (x, y) = self.player_pos_px();
            let map = self.current_map();
            let tile_px = i32::from(map.tile_size.max(1));
            let max_left =
                ((i32::from(map.width) * tile_px - SNES_LOGICAL_WIDTH as i32).max(0)) / 16;
            let max_top =
                ((i32::from(map.height) * tile_px - SNES_LOGICAL_HEIGHT as i32).max(0)) / 16;
            (
                (((x - SNES_LOGICAL_WIDTH as f32 / 2.0) / 16.0).floor() as i32).clamp(0, max_left),
                (((y - SNES_LOGICAL_HEIGHT as f32 / 2.0) / 16.0).floor() as i32).clamp(0, max_top),
            )
        };
        let eligible = candidates.iter().filter(|candidate| {
            self.actors.iter().any(|actor| {
                if actor.id != candidate.actor_id || !actor.visible {
                    return false;
                }
                let (px, py) = actor.pos_px();
                let dx = (px / 16.0).floor() as i32 - left;
                let dy = (py / 16.0).floor() as i32 - top;
                (1..=14).contains(&dx) && (1..=13).contains(&dy)
            })
        });

        // $C0:04ED consumes six entries before resolving slot collisions.
        // Later writes win. BattleState expects a dense list in slot order.
        let mut slots = [None; 8];
        for candidate in eligible.take(6) {
            slots[usize::from(candidate.slot)] = Some(&candidate.enemy_id);
        }
        let mut slotted = Vec::new();
        for (slot, enemy) in slots.into_iter().enumerate() {
            if let Some(enemy) = enemy {
                slotted.push((slot as u8, enemy.clone()));
            }
        }
        slotted
    }

    pub(super) fn start_battle_with_slots(
        &mut self,
        encounter_id: &str,
        enemies: &[String],
        field_slots: Option<&[u8]>,
        removed_slots: Option<String>,
    ) -> bool {
        if self.dispatch_battle_start_hook(encounter_id) {
            self.pending_ops.clear();
            return false;
        }
        for id in &self.party.clone() {
            self.ensure_party_vitals(id);
        }
        let mut party_starts = vec![(self.player_x_subpx, self.player_y_subpx)];
        for follower in &self.followers {
            party_starts.push((follower.x_subpx, follower.y_subpx));
        }
        match BattleState::start(
            encounter_id,
            enemies,
            self.battle_mode,
            &self.party,
            &self.party_vitals,
            &self.equipment,
            &party_starts,
            self.facing,
            self.current_map(),
            &self.db,
        ) {
            Ok(mut battle) => {
                if let Some(slots) = field_slots {
                    battle = battle.with_field_slots(slots);
                }
                for member in &mut battle.party {
                    member.name = self.character_name(&member.def_id);
                }
                self.pre_battle_music = self.active_music.clone();
                self.active_music = Some("battle_theme".to_string());
                self.active_battle_removed_slots_var = removed_slots;
                self.active_battle = Some(battle);
                true
            }
            Err(_) => {
                self.queued_sfx.push("sfx.buzzer".to_string());
                self.pending_ops.clear();
                self.active_battle_removed_slots_var = None;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::script::ScriptProgram;
    use crate::sim::InputFrame;
    use crate::vfs::ContentStack;

    use super::*;

    #[test]
    fn set_actor_speed_var_changes_actual_move_duration() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let run_with_speed = |speed_val: u16| -> usize {
            let mut db = ContentStack::mount([&pack])
                .expect("mount sandbox")
                .load_database()
                .expect("load sandbox");
            let src = format!(
                r#"
handler init("clockwork_square") {{
  set_var("rom_7f02_01", {speed_val})
  set_actor_speed_var("clockmaker", "rom_7f02_01")
  move_actor("clockmaker", 15, 8)
}}
"#
            );
            db.scripts.insert(
                "clockwork_square".to_string(),
                ScriptProgram::parse(&src).expect("parse speed script"),
            );
            let mut sim = WorldSim::new(db).expect("boot sim");
            let mut ticks = 0usize;
            while sim.is_script_busy() && ticks < 500 {
                sim.tick(InputFrame::default());
                ticks += 1;
            }
            assert!(!sim.is_script_busy(), "move did not finish");
            ticks
        };

        let slow_ticks = run_with_speed(1); // 8 subpx/tick
        let fast_ticks = run_with_speed(8); // 64 subpx/tick
        assert!(
            slow_ticks > fast_ticks * 3,
            "set_actor_speed_var must visibly affect movement duration: slow={slow_ticks}, fast={fast_ticks}"
        );
    }

    #[test]
    fn extended_script_vm_ops_execute_math_coords_anims_and_vector_moves() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let src = r#"
handler init("clockwork_square") {
  set_var("rom_7f02_00", 10)
  set_var("rom_7f02_02", 6)
  add_var_var("rom_7f02_00", "rom_7f02_02")
  sub_var_var("rom_7f02_00", "rom_7f02_02")
  set_var("rom_7f02_04", 15)
  and_var("rom_7f02_04", 6)
  xor_var("rom_7f02_04", 3)
  shr_var("rom_7f02_04", 1)
  random_var("rom_7f02_06")
  get_player_pos("rom_7f02_08", "rom_7f02_0a")
  get_player_facing("rom_7f02_0c")
  get_actor_pos("clockmaker", "rom_7f02_0e", "rom_7f02_10")
  get_actor_facing("clockmaker", "rom_7f02_12")
  play_actor_anim("clockmaker", 7, true)
  set_actor_priority("clockmaker", 3)
  face_actor_player("clockmaker")
  move_player_vector(64, 2, 128)
}

handler activate("clockmaker") {
  set_actor_pose("clockmaker", 4)
  reset_actor_anim("clockmaker")
  move_actor_vector("clockmaker", 128, 1, 128)
}
"#;
        let program = ScriptProgram::parse(src).expect("parse extended script");
        db.scripts.insert("clockwork_square".to_string(), program);

        let mut sim = WorldSim::new(db).expect("boot sim");
        for _ in 0..10 {
            sim.tick(InputFrame::default());
        }

        // 10 + 6 - 6 = 10
        assert_eq!(sim.var("rom_7f02_00"), 10);
        // (15 & 6) = 6; 6 ^ 3 = 5; 5 >> 1 = 2
        assert_eq!(sim.var("rom_7f02_04"), 2);
        assert!(sim.var("rom_7f02_06") <= 255);
        // Player spawned at (12, 10) facing up (0); vector angle 64 (east) moved X right.
        assert_eq!(sim.var("rom_7f02_08"), 12);
        assert_eq!(sim.var("rom_7f02_0a"), 10);
        assert_eq!(sim.var("rom_7f02_0c"), 0);
        assert_eq!(sim.var("rom_7f02_0e"), 12);
        assert_eq!(sim.var("rom_7f02_10"), 8);
        assert!(sim.player_pos_px().0 > 12.5 * 16.0);

        let cm = sim
            .actors()
            .iter()
            .find(|a| a.id == "clockmaker")
            .expect("clockmaker");
        assert_eq!(cm.anim_override, Some(7));
        assert!(cm.anim_looping);
        assert_eq!(cm.sprite_priority, 3);
        assert_eq!(cm.facing, Direction::Down);
    }

    #[test]
    fn extended_actor_facing_and_dynamic_move_ops_execute_deterministically() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let src = r#"
handler init("clockwork_square") {
  face_actor_actor("clockmaker", "warden")
  set_var("rom_7f02_00", 6)
  set_var("rom_7f02_02", 5)
  move_actor_vars("clockmaker", "rom_7f02_00", "rom_7f02_02", 256)
  move_actor_to_actor("warden", "clockmaker", 256)
  move_actor_to_player("clockmaker", 256)
}
"#;
        let program = ScriptProgram::parse(src).expect("parse extended actor move script");
        db.scripts.insert("clockwork_square".to_string(), program);

        let mut sim = WorldSim::new(db).expect("boot sim");
        for _ in 0..40 {
            sim.tick(InputFrame::default());
        }

        let (px, py) = sim.player_pos_px();
        let cm = sim
            .actors()
            .iter()
            .find(|a| a.id == "clockmaker")
            .expect("clockmaker");
        assert!((cm.pos_px().0 - px).abs() < 1.0 && (cm.pos_px().1 - py).abs() < 1.0);
        let warden = sim
            .actors()
            .iter()
            .find(|a| a.id == "warden")
            .expect("warden");
        assert!((warden.pos_px().0 - 6.5 * 16.0).abs() < 1.0);
        assert!((warden.pos_px().1 - 5.5 * 16.0).abs() < 1.0);
    }

    #[test]
    fn map_load_clears_local_scratch_vars_and_co_located_activate_and_solid_door_work() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        // Place a non-activatable visual prop before a co-located activate trigger, and a
        // non-solid touch door trigger sitting on a solid map wall tile.
        let map = db
            .maps
            .get_mut("clockwork_square")
            .expect("clockwork_square");
        let w = usize::from(map.width);
        // Wall tile at (12, 9) directly north of player spawn (12, 10) facing up.
        map.collision[9 * w + 12] = true;
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "door_trigger".to_string(),
            name: "Door Trigger".to_string(),
            sprite: "trigger".to_string(),
            tile_x: 12,
            tile_y: 9,
            solid: false,
            tint: [255, 255, 255, 128],
        });
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "prop_overlay".to_string(),
            name: "Prop".to_string(),
            sprite: "trigger".to_string(),
            tile_x: 13,
            tile_y: 10,
            solid: true,
            tint: [255, 255, 255, 255],
        });
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "hidden_switch".to_string(),
            name: "Switch".to_string(),
            sprite: "trigger".to_string(),
            tile_x: 13,
            tile_y: 10,
            solid: false,
            tint: [255, 255, 255, 128],
        });

        let src = r#"
handler init("clockwork_square") {
  set_var("rom_7f02_06", 7)
}
handler touch("door_trigger") {
  set_flag("door_opened", true)
}
handler activate("hidden_switch") {
  set_flag("switch_pulled", true)
}
"#;
        let program = ScriptProgram::parse(src).expect("parse door & switch script");
        db.scripts.insert("clockwork_square".to_string(), program);

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert_eq!(sim.var("rom_7f02_06"), 7);

        // Step north into the solid wall at (12, 9): fires `door_trigger` touch handler!
        for _ in 0..8 {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        assert!(sim.flag("door_opened"));

        // Face east toward (13, 10) where `prop_overlay` precedes `hidden_switch`: Confirm activates `hidden_switch`!
        sim.tick(InputFrame {
            move_x: 1,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("switch_pulled"));

        // Entering another map clears `rom_7f02_*` local scratch RAM (`$C0:5684`).
        sim.enter_map("fairground_plaza", None)
            .expect("enter fairground");
        assert_eq!(sim.var("rom_7f02_06"), 0);
    }

    #[test]
    fn extended_conditions_give_item_var_equip_item_and_underfoot_confirm_work() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let map = db.maps.get_mut("clockwork_square").expect("map");
        let spawn = &map.spawns[0];
        let (sx, sy) = (spawn.tile_x, spawn.tile_y);
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "pillar_pad".to_string(),
            name: "Pillar".to_string(),
            sprite: "npc.villager".to_string(),
            tile_x: sx,
            tile_y: sy,
            solid: false,
            tint: [255, 255, 255, 255],
        });
        let script_id = map.script.clone().expect("script id");
        let sword_id = db
            .items
            .iter()
            .find(|(_, d)| d.kind == pendulum_schema::ItemKind::Weapon)
            .map(|(k, _)| k.clone())
            .expect("weapon item");
        db.items
            .insert("item_042".to_string(), db.items[&sword_id].clone());
        let src = format!(
            "handler touch(\"pillar_pad\") {{\n  if actor_active(\"pillar_pad\") {{\n    if actor_near(\"pillar_pad\") {{\n      if input_held(\"confirm\") {{\n        set_var(\"rom_7f02_04\", 42)\n        give_item_var(\"rom_7f02_04\")\n        equip_item(\"hero.traveler\", \"{sword_id}\")\n        set_actor_palette(\"pillar_pad\", 5)\n        set_actor_speed_var(\"pillar_pad\", \"rom_7f02_04\")\n        set_flag(\"pillar_confirmed\", true)\n      }}\n    }}\n  }}\n}}\n"
        );
        let parsed = crate::script::parse_with_diagnostics(&src, None)
            .0
            .expect("parse script");
        db.scripts.insert(script_id, parsed);

        let mut sim = WorldSim::new(db).expect("boot sim");
        // Standing on the pad without pressing Confirm does not trigger the confirm-gated body.
        sim.tick(InputFrame::default());
        assert!(!sim.flag("pillar_confirmed"));

        // Pressing Confirm while standing on the pad triggers the Touch handler with input_held.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("pillar_confirmed"));
        assert_eq!(sim.item_count("item_042"), 1);
        assert_eq!(
            sim.equipment("hero.traveler").weapon.as_deref(),
            Some(sword_id.as_str())
        );
        let pad = sim
            .actors()
            .iter()
            .find(|a| a.id == "pillar_pad")
            .expect("pillar_pad");
        assert_eq!(pad.palette_override, Some(5));
        assert_eq!(pad.speed_override_subpx, Some(128));
    }

    #[test]
    fn doorway_guard_latches_until_player_exits_and_does_not_retrigger_every_tick() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let map = db.maps.get_mut("clockwork_square").expect("map");
        let spawn = map.spawns[0].clone();
        // Place a 3-tile wide exit right below spawn and a doorway guard actor at the far right
        // tile of that exit so the player overlaps the exit without overlapping the actor's
        // personal `touch_radius`.
        let exit_y = spawn.tile_y + 1;
        let exit_x = spawn.tile_x;
        map.exits.push(pendulum_schema::MapExit {
            id: "guarded_exit".to_string(),
            tile_x: exit_x,
            tile_y: exit_y,
            width: 3,
            height: 1,
            target_map: "fairground_plaza".to_string(),
            target_spawn: "from_square".to_string(),
        });
        map.actors.push(pendulum_schema::ActorSpawn {
            id: "door_guard".to_string(),
            name: "Door Guard".to_string(),
            sprite: "trigger".to_string(),
            tile_x: exit_x + 2,
            tile_y: exit_y,
            solid: false,
            tint: [0, 0, 0, 0],
        });
        let script_id = map.script.clone().expect("script id");
        let parsed = crate::script::parse_with_diagnostics(
            r#"handler touch("door_guard") {
  add_var("guard_fires", 1)
}
"#,
            None,
        )
        .0
        .expect("parse script");
        db.scripts.insert(script_id, parsed);

        let mut sim = WorldSim::new(db).expect("boot sim");
        // Walk south into the guarded exit rectangle.
        let mut left_map = false;
        for _ in 0..30 {
            sim.tick(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            });
            if sim.current_map().id == "fairground_plaza" {
                left_map = true;
                break;
            }
        }
        assert!(
            left_map,
            "player must pass through exit after doorway guard fires once"
        );
        assert_eq!(
            sim.var("guard_fires"),
            1,
            "doorway guard must latch and fire exactly once instead of retriggering every tick"
        );
    }

    #[test]
    fn input_held_vs_pressed_tracks_rising_edges_and_separates_dash_from_cancel() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");
        let mut sim = WorldSim::new(db).expect("boot sim");

        // Tick 1: press and hold Up -> both held and pressed fire.
        sim.tick(InputFrame {
            move_y: -1,
            ..InputFrame::default()
        });
        assert!(sim.is_script_input_held("up"));
        assert!(sim.is_script_input_pressed("up"));

        // Tick 2: continue holding Up -> held stays true, pressed becomes false (no repeat).
        sim.tick(InputFrame {
            move_y: -1,
            ..InputFrame::default()
        });
        assert!(sim.is_script_input_held("up"));
        assert!(!sim.is_script_input_pressed("up"));

        // Cancel must not alias dash; dash responds only to dash fields.
        sim.tick(InputFrame {
            cancel_pressed: true,
            cancel_held: true,
            ..InputFrame::default()
        });
        assert!(sim.is_script_input_pressed("cancel"));
        assert!(sim.is_script_input_held("cancel"));
        assert!(!sim.is_script_input_pressed("dash"));
        assert!(!sim.is_script_input_held("dash"));

        sim.tick(InputFrame {
            dash_pressed: true,
            dash_held: true,
            ..InputFrame::default()
        });
        assert!(sim.is_script_input_pressed("dash"));
        assert!(sim.is_script_input_held("dash"));
        assert!(!sim.is_script_input_pressed("cancel"));

        // Held dash on next tick without dash_pressed stays held, not pressed.
        sim.tick(InputFrame {
            dash_held: true,
            ..InputFrame::default()
        });
        assert!(sim.is_script_input_held("dash"));
        assert!(!sim.is_script_input_pressed("dash"));
    }

    #[test]
    fn camera_scroll_without_ticks_pans_at_one_px_per_tick_per_axis_from_clamped_edge() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let map = db.maps.get_mut("clockwork_square").expect("entry map");
        // Ensure map is strictly wider/taller than 256x224 so scroll origin (0,0) -> (32,16) moves.
        let tile_px = map.tile_size;
        assert!(map.width * tile_px >= 256 + 32);
        assert!(map.height * tile_px >= 224 + 16);
        // Spawn player near the top-left corner so live follow camera is edge-clamped at (0, 0)
        // (`focus = (128, 112)`), NOT centered on raw player coordinates `(24, 24)`.
        map.spawns[0].tile_x = 1;
        map.spawns[0].tile_y = 1;
        map.script = Some("cam_scroll_speed_test".to_string());
        db.scripts.insert(
            "cam_scroll_speed_test".to_string(),
            ScriptProgram::parse(
                r#"
handler init("clockwork_square") {
  camera_scroll(2, 1)
  set_flag("scroll_done", true)
}
"#,
            )
            .expect("parse camera_scroll script"),
        );

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(!sim.flag("scroll_done"));
        let start = sim.camera_override().expect("camera override active");
        assert_eq!(
            (start.x_px, start.y_px),
            (128.0, 112.0),
            "pan from edge-clamped player must start at clamped focus (128, 112), not raw player pos"
        );

        let dx_px = 2 * usize::from(tile_px); // 32 px
        let dy_px = usize::from(tile_px); // 16 px
        // After `dy_px` ticks, Y has reached target while X is halfway (`1 px/tick` per axis).
        for _ in 0..dy_px {
            sim.tick(InputFrame::default());
        }
        assert!(!sim.flag("scroll_done"));
        let mid = sim.camera_override().expect("camera override mid-pan");
        assert_eq!(mid.x_px, 128.0 + dy_px as f32);
        assert_eq!(mid.y_px, 112.0 + dy_px as f32);

        // Remaining `dx_px - dy_px` ticks finish X and resume the script immediately.
        for _ in dy_px..dx_px {
            sim.tick(InputFrame::default());
        }
        assert!(
            sim.flag("scroll_done"),
            "scroll must finish on exact tick max(dx, dy) = {dx_px}"
        );
        let end = sim.camera_override().expect("camera override settled");
        assert_eq!(end.x_px, 128.0 + dx_px as f32);
        assert_eq!(end.y_px, 112.0 + dy_px as f32);
    }

    #[test]
    fn field_battle_removed_slots_tracks_flee_defeat_poison_ko_and_revive() {
        use crate::battle::BattlePhase;
        use pendulum_schema::StatusEffect;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let setup_sim = || {
            let mut db = ContentStack::mount([&pack])
                .expect("mount sandbox")
                .load_database()
                .expect("load sandbox");
            let map = db.maps.get_mut("clockwork_square").expect("entry map");
            map.actors.push(pendulum_schema::ActorSpawn {
                id: "slot1_foe".to_string(),
                name: "Slot 1 Foe".to_string(),
                sprite: "npc_01".to_string(),
                tile_x: 4,
                tile_y: 4,
                solid: false,
                tint: [255, 255, 255, 255],
            });
            map.actors.push(pendulum_schema::ActorSpawn {
                id: "slot5_foe".to_string(),
                name: "Slot 5 Foe".to_string(),
                sprite: "npc_01".to_string(),
                tile_x: 6,
                tile_y: 4,
                solid: false,
                tint: [255, 255, 255, 255],
            });
            map.script = Some("field_slot_exit_test".to_string());
            db.scripts.insert(
                "field_slot_exit_test".to_string(),
                ScriptProgram::parse(
                    r#"
handler init("clockwork_square") {
  camera_scroll(0, 0, 0)
  start_field_battle("enc_slots", "slot1_foe", "enemy.clockwork_beetle", 1, "slot5_foe", "enemy.clockwork_beetle", 5, removed_slots="rom_7f01ee")
  set_flag("after_battle", true)
}
"#,
                )
                .expect("parse field battle script"),
            );
            WorldSim::new(db).expect("boot sim")
        };

        // 1. Zero-kill flee with a non-lethal status (`Stop`) on slot 1:
        //    `$7F:01EC = 0` ($C1:81F9) and `$7F:01EE = 0` ($FD:AAB0 clears stale bits).
        let mut sim = setup_sim();
        sim.set_var_value("rom_7f01ee", 0xFF);
        {
            let battle = sim.active_battle.as_mut().expect("active battle");
            battle.enemies[0].statuses.insert(StatusEffect::Stop, 300);
            battle.pending_flee = true;
            battle.phase = BattlePhase::ActionAnim {
                actor_name: "Hero".to_string(),
                label: "Run".to_string(),
                ticks_remaining: 1,
            };
        }
        sim.tick(InputFrame::default());
        assert!(sim.active_battle().is_none());
        assert_eq!(sim.var("rom_7f01ec"), 0);
        assert_eq!(sim.var("rom_7f01ee"), 0);
        assert!(!sim.flag("after_battle"));

        // 2. Partial-kill flee: kill slot 1, leave slot 5 alive -> `$7F:01EE = 1 << 1`, `$7F:01EC = 0`.
        let mut sim = setup_sim();
        {
            let battle = sim.active_battle.as_mut().expect("active battle");
            battle.enemies[0].hp = 0;
            battle.pending_flee = true;
            battle.phase = BattlePhase::ActionAnim {
                actor_name: "Hero".to_string(),
                label: "Run".to_string(),
                ticks_remaining: 1,
            };
        }
        sim.tick(InputFrame::default());
        assert_eq!(sim.var("rom_7f01ec"), 0);
        assert_eq!(sim.var("rom_7f01ee"), 1 << 1);

        // 3. Non-lethal status ticks (`Poison` draining to 1 HP) do NOT mark slot 5 removed,
        //    whereas enemy AI self-flee (`EnemyAiAction::Flee`) marks slot 5 removed (`1 << 5`).
        let mut sim = setup_sim();
        {
            let battle = sim.active_battle.as_mut().expect("active battle");
            battle.phase = BattlePhase::Active;
            battle.enemies[1].hp = 2;
            battle.enemies[1].statuses.insert(StatusEffect::Poison, 600);
            battle.enemies[1].poison_tick_accum = 119;
        }
        sim.tick(InputFrame::default());
        {
            let battle = sim.active_battle.as_mut().expect("active battle");
            assert_eq!(battle.enemies[1].hp, 1, "poison drains down to 1 HP");
            assert_eq!(
                battle.removed_slots_mask(),
                0,
                "non-lethal status drain must not set removed_slots bit"
            );
            // Simulate enemy in slot 5 fleeing via AI (sets hp = 0, clears rewards) -> bit 5 set.
            battle.enemies[1].hp = 0;
            battle.enemies[1].exp_reward = 0;
            assert_eq!(battle.removed_slots_mask(), 1 << 5);
            // Reviving slot 5 clears its removal bit ($C1:9ED5), then KOing again sets it back.
            battle.enemies[1].hp = 10;
            assert_eq!(battle.removed_slots_mask(), 0);
            battle.enemies[1].hp = 0;
            assert_eq!(battle.removed_slots_mask(), 1 << 5);
            battle.pending_flee = true;
            battle.phase = BattlePhase::ActionAnim {
                actor_name: "Hero".to_string(),
                label: "Run".to_string(),
                ticks_remaining: 1,
            };
        }
        sim.tick(InputFrame::default());
        assert_eq!(sim.var("rom_7f01ec"), 0);
        assert_eq!(sim.var("rom_7f01ee"), 1 << 5);

        // 4. Partial-kill defeat: slot 1 dies before party wipe -> `$7F:01EC = 1`, `$7F:01EE = 1 << 1`.
        let mut sim = setup_sim();
        {
            let battle = sim.active_battle.as_mut().expect("active battle");
            battle.enemies[0].hp = 0;
            battle.phase = BattlePhase::Defeat;
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.is_game_over());
        assert_eq!(sim.var("rom_7f01ec"), 1);
        assert_eq!(sim.var("rom_7f01ee"), 1 << 1);
    }
}
