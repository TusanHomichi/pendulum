//! Extended script VM helpers for vector movement, coordinate queries, and RNG.

use crate::script::ScriptOp;

use super::WorldSim;
use super::types::{ActiveMove, Direction, MoveTarget, SUBPIXELS_PER_PIXEL};

impl WorldSim {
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
        let tile_subpx = i32::from(self.current_map().tile_size.max(1)) * SUBPIXELS_PER_PIXEL;
        let tx = actor.x_subpx.div_euclid(tile_subpx).max(0) as u16;
        let ty = actor.y_subpx.div_euclid(tile_subpx).max(0) as u16;
        Some((tx, ty))
    }

    pub(super) fn script_player_tile_coords(&self) -> (u16, u16) {
        let tile_subpx = i32::from(self.current_map().tile_size.max(1)) * SUBPIXELS_PER_PIXEL;
        let tx = self.player_x_subpx.div_euclid(tile_subpx).max(0) as u16;
        let ty = self.player_y_subpx.div_euclid(tile_subpx).max(0) as u16;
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
                if let Some(mv) =
                    self.script_vector_move(MoveTarget::Actor(actor_id), angle, steps, speed_subpx)
                {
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
                    && self.actors.iter().any(|a| a.id == actor_id)
                {
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: tx,
                        target_y_subpx: ty,
                        speed_subpx: i32::from(speed_subpx.max(1)),
                    });
                    return true;
                }
                false
            }
            ScriptOp::MoveActorToPlayer {
                actor_id,
                speed_subpx,
            } => {
                if self.actors.iter().any(|a| a.id == actor_id) {
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: self.player_x_subpx,
                        target_y_subpx: self.player_y_subpx,
                        speed_subpx: i32::from(speed_subpx.max(1)),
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
                if self.actors.iter().any(|a| a.id == actor_id) {
                    let map = self.current_map();
                    let tx = self.var(&x_var).min(map.width.saturating_sub(1));
                    let ty = self.var(&y_var).min(map.height.saturating_sub(1));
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
                        speed_subpx: i32::from(speed_subpx.max(1)),
                    });
                    return true;
                }
                false
            }
            _ => false,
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
}
