use std::collections::{BTreeMap, VecDeque};

use pendulum_schema::{DialogueEntry, MapDef};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::script::{ScriptHandlerKind, ScriptOp};
use crate::vfs::GameDatabase;

/// Fixed-point subpixels per logical pixel (16 subpixels = 1 pixel).
pub const SUBPIXELS_PER_PIXEL: i32 = 16;

/// Player walk speed in subpixels per 60Hz tick (1.5 px/tick = 90 px/sec).
pub const WALK_SPEED_SUBPX: i32 = 24;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    #[default]
    Down,
    Left,
    Right,
}

impl Direction {
    pub fn from_name(name: &str) -> Self {
        match name {
            "up" => Self::Up,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Down,
        }
    }

    pub const fn unit_delta(self) -> (i32, i32) {
        match self {
            Self::Up => (0, -1),
            Self::Down => (0, 1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
        }
    }
}

/// Deterministic per-tick player input snapshot consumed by [`WorldSim::tick`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputFrame {
    pub move_x: i8,
    pub move_y: i8,
    pub confirm_pressed: bool,
}

/// Active dialogue box awaiting player confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDialogue {
    pub dialogue_id: String,
    pub speaker: Option<String>,
    pub lines: Vec<String>,
}

/// Runtime actor instance on the active map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorState {
    pub id: String,
    pub name: String,
    pub sprite: String,
    pub x_subpx: i32,
    pub y_subpx: i32,
    pub solid: bool,
    pub tint: [u8; 4],
}

impl ActorState {
    pub fn pos_px(&self) -> (f32, f32) {
        (
            self.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
            self.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
        )
    }
}

/// Portable save game payload keyed by string IDs and active pack list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveData {
    pub pack_ids: Vec<String>,
    pub tick: u64,
    pub map_id: String,
    pub player_x_subpx: i32,
    pub player_y_subpx: i32,
    pub facing: Direction,
    pub flags: BTreeMap<String, bool>,
    pub inventory: BTreeMap<String, u16>,
}

#[derive(Debug, Error)]
pub enum SimError {
    #[error("map '{0}' does not exist in loaded database")]
    UnknownMap(String),
}

/// Pure-Rust, deterministic 60Hz world simulation decoupled from rendering.
#[derive(Debug, Clone)]
pub struct WorldSim {
    db: GameDatabase,
    tick: u64,
    map_id: String,
    player_x_subpx: i32,
    player_y_subpx: i32,
    prev_player_x_subpx: i32,
    prev_player_y_subpx: i32,
    facing: Direction,
    actors: Vec<ActorState>,
    flags: BTreeMap<String, bool>,
    inventory: BTreeMap<String, u16>,
    active_music: Option<String>,
    active_dialogue: Option<ActiveDialogue>,
    pending_ops: VecDeque<ScriptOp>,
    wait_ticks: u16,
}

impl WorldSim {
    pub fn new(db: GameDatabase) -> Result<Self, SimError> {
        let mut flags = BTreeMap::new();
        for (id, def) in &db.flags {
            flags.insert(id.clone(), def.default_value);
        }

        let entry_map = db.entry_map.clone();
        let entry_spawn = db.entry_spawn.clone();
        let mut sim = Self {
            db,
            tick: 0,
            map_id: String::new(),
            player_x_subpx: 0,
            player_y_subpx: 0,
            prev_player_x_subpx: 0,
            prev_player_y_subpx: 0,
            facing: Direction::Down,
            actors: Vec::new(),
            flags,
            inventory: BTreeMap::new(),
            active_music: None,
            active_dialogue: None,
            pending_ops: VecDeque::new(),
            wait_ticks: 0,
        };
        sim.enter_map(&entry_map, entry_spawn.as_deref())?;
        Ok(sim)
    }

    pub fn db(&self) -> &GameDatabase {
        &self.db
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    pub fn current_map(&self) -> &MapDef {
        self.db
            .maps
            .get(&self.map_id)
            .expect("active map is always valid")
    }

    pub fn actors(&self) -> &[ActorState] {
        &self.actors
    }

    pub fn facing(&self) -> Direction {
        self.facing
    }

    pub fn active_music(&self) -> Option<&str> {
        self.active_music.as_deref()
    }

    pub fn active_dialogue(&self) -> Option<&ActiveDialogue> {
        self.active_dialogue.as_ref()
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }

    pub fn item_count(&self, item_id: &str) -> u16 {
        self.inventory.get(item_id).copied().unwrap_or(0)
    }

    pub fn inventory(&self) -> &BTreeMap<String, u16> {
        &self.inventory
    }

    /// Logical player center in pixels (current tick).
    pub fn player_pos_px(&self) -> (f32, f32) {
        (
            self.player_x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
            self.player_y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
        )
    }

    /// Interpolated player center in pixels for smooth high-refresh presentation.
    pub fn player_pos_interpolated_px(&self, alpha: f32) -> (f32, f32) {
        let a = alpha.clamp(0.0, 1.0);
        let prev_x = self.prev_player_x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let prev_y = self.prev_player_y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let (curr_x, curr_y) = self.player_pos_px();
        (
            prev_x + (curr_x - prev_x) * a,
            prev_y + (curr_y - prev_y) * a,
        )
    }

    pub fn to_save_data(&self) -> SaveData {
        SaveData {
            pack_ids: self.db.pack_ids.clone(),
            tick: self.tick,
            map_id: self.map_id.clone(),
            player_x_subpx: self.player_x_subpx,
            player_y_subpx: self.player_y_subpx,
            facing: self.facing,
            flags: self.flags.clone(),
            inventory: self.inventory.clone(),
        }
    }

    pub fn restore_save(&mut self, save: &SaveData) -> Result<(), SimError> {
        self.enter_map(&save.map_id, None)?;
        self.tick = save.tick;
        self.player_x_subpx = save.player_x_subpx;
        self.player_y_subpx = save.player_y_subpx;
        self.prev_player_x_subpx = save.player_x_subpx;
        self.prev_player_y_subpx = save.player_y_subpx;
        self.facing = save.facing;
        self.flags = save.flags.clone();
        self.inventory = save.inventory.clone();
        self.active_dialogue = None;
        self.pending_ops.clear();
        self.wait_ticks = 0;
        Ok(())
    }

    /// Advances the deterministic world simulation by one 60Hz tick.
    pub fn tick(&mut self, input: InputFrame) {
        self.tick += 1;
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;

        if self.active_dialogue.is_some() {
            if input.confirm_pressed {
                self.active_dialogue = None;
                self.drain_script_queue();
            }
            return;
        }

        if self.wait_ticks > 0 {
            self.wait_ticks -= 1;
            if self.wait_ticks == 0 {
                self.drain_script_queue();
            }
            return;
        }

        if !self.pending_ops.is_empty() {
            self.drain_script_queue();
            return;
        }

        self.apply_movement(input.move_x, input.move_y);

        if input.confirm_pressed {
            self.try_activate_in_front();
            self.drain_script_queue();
        } else {
            self.check_map_exits();
        }
    }

    pub fn enter_map(&mut self, map_id: &str, spawn_id: Option<&str>) -> Result<(), SimError> {
        let map = self
            .db
            .maps
            .get(map_id)
            .ok_or_else(|| SimError::UnknownMap(map_id.to_string()))?
            .clone();

        let tile_px = i32::from(map.tile_size);
        let spawn = spawn_id
            .and_then(|sid| map.spawns.iter().find(|s| s.id == sid))
            .or_else(|| map.spawns.first());

        let (tile_x, tile_y, facing) = match spawn {
            Some(sp) => (
                i32::from(sp.tile_x),
                i32::from(sp.tile_y),
                Direction::from_name(&sp.facing),
            ),
            None => (1, 1, Direction::Down),
        };

        self.map_id = map.id.clone();
        self.player_x_subpx = (tile_x * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL;
        self.player_y_subpx = (tile_y * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL;
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        self.facing = facing;
        self.active_music = map.music.clone();
        self.actors = map
            .actors
            .iter()
            .map(|a| ActorState {
                id: a.id.clone(),
                name: a.name.clone(),
                sprite: a.sprite.clone(),
                x_subpx: (i32::from(a.tile_x) * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL,
                y_subpx: (i32::from(a.tile_y) * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL,
                solid: a.solid,
                tint: a.tint,
            })
            .collect();

        if let Some(script_id) = map.script.as_deref()
            && let Some(ops) = self
                .db
                .scripts
                .get(script_id)
                .and_then(|prog| prog.handler(&ScriptHandlerKind::Init, &map.id))
        {
            for op in ops {
                self.pending_ops.push_back(op.clone());
            }
        }
        self.drain_script_queue();
        Ok(())
    }

    fn apply_movement(&mut self, move_x: i8, move_y: i8) {
        let dx = i32::from(move_x.clamp(-1, 1));
        let dy = i32::from(move_y.clamp(-1, 1));
        if dx == 0 && dy == 0 {
            return;
        }

        if dx < 0 {
            self.facing = Direction::Left;
        } else if dx > 0 {
            self.facing = Direction::Right;
        } else if dy < 0 {
            self.facing = Direction::Up;
        } else if dy > 0 {
            self.facing = Direction::Down;
        }

        let cand_x = self.player_x_subpx + dx * WALK_SPEED_SUBPX;
        if !self.is_blocked(cand_x, self.player_y_subpx) {
            self.player_x_subpx = cand_x;
        }

        let cand_y = self.player_y_subpx + dy * WALK_SPEED_SUBPX;
        if !self.is_blocked(self.player_x_subpx, cand_y) {
            self.player_y_subpx = cand_y;
        }
    }

    fn is_blocked(&self, x_subpx: i32, y_subpx: i32) -> bool {
        let map = self.current_map();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let half_box = tile_subpx / 3;

        let corners = [
            (x_subpx - half_box, y_subpx - half_box),
            (x_subpx + half_box, y_subpx - half_box),
            (x_subpx - half_box, y_subpx + half_box),
            (x_subpx + half_box, y_subpx + half_box),
        ];

        for (cx, cy) in corners {
            if cx < 0 || cy < 0 {
                return true;
            }
            let tx = cx / tile_subpx;
            let ty = cy / tile_subpx;
            if tx >= i32::from(map.width) || ty >= i32::from(map.height) {
                return true;
            }
            let idx = (ty as usize) * usize::from(map.width) + (tx as usize);
            if map.collision.get(idx).copied().unwrap_or(true) {
                return true;
            }
        }

        let actor_radius = (tile_subpx * 3) / 4;
        for actor in &self.actors {
            if !actor.solid {
                continue;
            }
            if (actor.x_subpx - x_subpx).abs() < actor_radius
                && (actor.y_subpx - y_subpx).abs() < actor_radius
            {
                return true;
            }
        }

        false
    }

    fn try_activate_in_front(&mut self) {
        let map = self.current_map().clone();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let (dx, dy) = self.facing.unit_delta();
        let probe_x = self.player_x_subpx + dx * tile_subpx;
        let probe_y = self.player_y_subpx + dy * tile_subpx;
        let reach = tile_subpx;

        let target_actor = self
            .actors
            .iter()
            .find(|a| (a.x_subpx - probe_x).abs() <= reach && (a.y_subpx - probe_y).abs() <= reach)
            .map(|a| a.id.clone());

        let (Some(actor_id), Some(script_id)) = (target_actor, map.script.as_deref()) else {
            return;
        };

        if let Some(ops) = self
            .db
            .scripts
            .get(script_id)
            .and_then(|prog| prog.handler(&ScriptHandlerKind::Activate, &actor_id))
        {
            for op in ops {
                self.pending_ops.push_back(op.clone());
            }
        }
    }

    fn check_map_exits(&mut self) {
        let map = self.current_map();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let tx = (self.player_x_subpx / tile_subpx).max(0) as u16;
        let ty = (self.player_y_subpx / tile_subpx).max(0) as u16;

        let triggered = map.exits.iter().find(|exit| {
            tx >= exit.tile_x
                && tx < exit.tile_x.saturating_add(exit.width)
                && ty >= exit.tile_y
                && ty < exit.tile_y.saturating_add(exit.height)
        });

        if let Some(exit) = triggered.cloned() {
            let _ = self.enter_map(&exit.target_map, Some(&exit.target_spawn));
        }
    }

    fn drain_script_queue(&mut self) {
        while let Some(op) = self.pending_ops.pop_front() {
            match op {
                ScriptOp::Say { dialogue_id } => {
                    let entry = self
                        .db
                        .dialogue
                        .get(&dialogue_id)
                        .cloned()
                        .unwrap_or_else(|| DialogueEntry {
                            speaker: None,
                            portrait: None,
                            lines: vec![format!("[missing dialogue: {dialogue_id}]")],
                        });
                    self.active_dialogue = Some(ActiveDialogue {
                        dialogue_id,
                        speaker: entry.speaker,
                        lines: entry.lines,
                    });
                    return;
                }
                ScriptOp::SetFlag { flag, value } => {
                    self.flags.insert(flag, value);
                }
                ScriptOp::GiveItem { item_id, count } => {
                    let entry = self.inventory.entry(item_id).or_insert(0);
                    *entry = entry.saturating_add(count);
                }
                ScriptOp::Warp { map_id, spawn_id } => {
                    self.pending_ops.clear();
                    let _ = self.enter_map(&map_id, Some(&spawn_id));
                    return;
                }
                ScriptOp::PlayMusic { track_id } => {
                    self.active_music = Some(track_id);
                }
                ScriptOp::Wait { ticks } => {
                    self.wait_ticks = ticks;
                    if ticks > 0 {
                        return;
                    }
                }
                ScriptOp::IfFlag {
                    flag,
                    then_ops,
                    else_ops,
                } => {
                    let branch = if self.flag(&flag) { then_ops } else { else_ops };
                    for nested in branch.into_iter().rev() {
                        self.pending_ops.push_front(nested);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::vfs::ContentStack;

    use super::*;

    #[test]
    fn sandbox_boots_walks_talks_sets_flag_and_roundtrips_save() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db).expect("boot sim");

        assert_eq!(sim.current_map().id, "clockwork_square");
        assert!(!sim.flag("met_clockmaker"));
        assert_eq!(sim.item_count("item.brass_key"), 0);

        // Walk up toward the clockmaker standing 2 tiles north of the default spawn.
        for _ in 0..20 {
            sim.tick(InputFrame {
                move_x: 0,
                move_y: -1,
                confirm_pressed: false,
            });
        }

        // Talk to the clockmaker (first greeting grants the brass key and sets flag).
        sim.tick(InputFrame {
            move_x: 0,
            move_y: 0,
            confirm_pressed: true,
        });
        let first = sim
            .active_dialogue()
            .expect("clockmaker greeting dialogue should open");
        assert_eq!(first.dialogue_id, "clockmaker.greeting");

        // Confirm dialogue to resume script.
        sim.tick(InputFrame {
            move_x: 0,
            move_y: 0,
            confirm_pressed: true,
        });
        assert!(sim.active_dialogue().is_none());
        assert!(sim.flag("met_clockmaker"));
        assert_eq!(sim.item_count("item.brass_key"), 1);

        // Talk again to verify conditional branch.
        sim.tick(InputFrame {
            move_x: 0,
            move_y: 0,
            confirm_pressed: true,
        });
        assert_eq!(
            sim.active_dialogue().expect("repeat dialogue").dialogue_id,
            "clockmaker.again"
        );

        // Verify save/restore roundtrip.
        let save_json = serde_json::to_string(&sim.to_save_data()).expect("serialize save");
        let parsed: SaveData = serde_json::from_str(&save_json).expect("deserialize save");
        sim.restore_save(&parsed).expect("restore save");
        assert!(sim.flag("met_clockmaker"));
        assert_eq!(sim.item_count("item.brass_key"), 1);
    }
}
