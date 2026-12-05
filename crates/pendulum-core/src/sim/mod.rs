mod script_exec;
pub mod types;

use std::collections::{BTreeMap, VecDeque};

use pendulum_schema::MapDef;

use crate::script::{ScriptHandlerKind, ScriptOp};
use crate::vfs::GameDatabase;

pub use types::{
    ActiveDialogue, ActorState, CameraOverride, Direction, InputFrame, PartyFollower,
    SUBPIXELS_PER_PIXEL, SaveData, ScreenEffectState, SimError, WALK_SPEED_SUBPX,
};
use types::{
    ActiveMove, CameraPanState, FadeTween, interpolate_subpx, subpx_to_px, tile_center_subpx,
};

/// Breadcrumb spacing (in movement ticks) between consecutive party followers.
const FOLLOWER_SPACING_TICKS: usize = 14;
/// Maximum retained breadcrumb entries for trailing party followers.
const FOLLOWER_TRAIL_CAPACITY: usize = 48;
/// Maximum number of active party members (leader + up to 2 followers).
pub(super) const MAX_PARTY_SIZE: usize = 3;

/// Pure-Rust, deterministic 60Hz world simulation decoupled from rendering.
#[derive(Debug, Clone)]
pub struct WorldSim {
    pub(super) db: GameDatabase,
    pub(super) tick: u64,
    pub(super) map_id: String,
    pub(super) player_x_subpx: i32,
    pub(super) player_y_subpx: i32,
    pub(super) prev_player_x_subpx: i32,
    pub(super) prev_player_y_subpx: i32,
    pub(super) facing: Direction,
    pub(super) actors: Vec<ActorState>,
    pub(super) party: Vec<String>,
    pub(super) followers: Vec<PartyFollower>,
    pub(super) trail: VecDeque<(i32, i32, Direction)>,
    pub(super) flags: BTreeMap<String, bool>,
    pub(super) inventory: BTreeMap<String, u16>,
    pub(super) active_music: Option<String>,
    pub(super) active_dialogue: Option<ActiveDialogue>,
    pub(super) pending_ops: VecDeque<ScriptOp>,
    pub(super) wait_ticks: u16,
    pub(super) active_move: Option<ActiveMove>,
    pub(super) camera_override: Option<CameraOverride>,
    pub(super) camera_pan: Option<CameraPanState>,
    pub(super) screen_effect: ScreenEffectState,
    pub(super) fade_tween: Option<FadeTween>,
    pub(super) queued_sfx: Vec<String>,
    pub(super) last_touched_actor: Option<String>,
}

impl WorldSim {
    pub fn new(db: GameDatabase) -> Result<Self, SimError> {
        let mut flags = BTreeMap::new();
        for (id, def) in &db.flags {
            flags.insert(id.clone(), def.default_value);
        }

        let party = initial_party(&db);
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
            party,
            followers: Vec::new(),
            trail: VecDeque::new(),
            flags,
            inventory: BTreeMap::new(),
            active_music: None,
            active_dialogue: None,
            pending_ops: VecDeque::new(),
            wait_ticks: 0,
            active_move: None,
            camera_override: None,
            camera_pan: None,
            screen_effect: ScreenEffectState::default(),
            fade_tween: None,
            queued_sfx: Vec::new(),
            last_touched_actor: None,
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

    pub fn party(&self) -> &[String] {
        &self.party
    }

    pub fn followers(&self) -> &[PartyFollower] {
        &self.followers
    }

    pub fn active_music(&self) -> Option<&str> {
        self.active_music.as_deref()
    }

    pub fn active_dialogue(&self) -> Option<&ActiveDialogue> {
        self.active_dialogue.as_ref()
    }

    pub fn camera_override(&self) -> Option<CameraOverride> {
        self.camera_override
    }

    pub fn screen_effect(&self) -> ScreenEffectState {
        self.screen_effect
    }

    pub fn queued_sfx(&self) -> &[String] {
        &self.queued_sfx
    }

    pub fn take_queued_sfx(&mut self) -> Vec<String> {
        std::mem::take(&mut self.queued_sfx)
    }

    pub fn is_script_busy(&self) -> bool {
        self.active_dialogue.is_some()
            || self.active_move.is_some()
            || self.camera_pan.is_some()
            || self.fade_tween.is_some()
            || self.screen_effect.portal_ticks_remaining > 0
            || self.wait_ticks > 0
            || !self.pending_ops.is_empty()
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
        subpx_to_px(self.player_x_subpx, self.player_y_subpx)
    }

    /// Interpolated player center in pixels for smooth high-refresh presentation.
    pub fn player_pos_interpolated_px(&self, alpha: f32) -> (f32, f32) {
        interpolate_subpx(
            self.prev_player_x_subpx,
            self.prev_player_y_subpx,
            self.player_x_subpx,
            self.player_y_subpx,
            alpha,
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
            party: self.party.clone(),
        }
    }

    pub fn restore_save(&mut self, save: &SaveData) -> Result<(), SimError> {
        if !self.db.maps.contains_key(&save.map_id) {
            return Err(SimError::UnknownMap(save.map_id.clone()));
        }
        self.flags = save.flags.clone();
        let mut party = Vec::new();
        for id in &save.party {
            if !party.contains(id) && party.len() < MAX_PARTY_SIZE {
                party.push(id.clone());
            }
        }
        if party.is_empty() {
            party = initial_party(&self.db);
        }
        self.party = party;
        self.enter_map(&save.map_id, None)?;
        self.tick = save.tick;
        self.player_x_subpx = save.player_x_subpx;
        self.player_y_subpx = save.player_y_subpx;
        self.prev_player_x_subpx = save.player_x_subpx;
        self.prev_player_y_subpx = save.player_y_subpx;
        self.facing = save.facing;
        self.flags = save.flags.clone();
        self.inventory = save.inventory.clone();
        self.rebuild_followers_snapped();
        self.active_dialogue = None;
        self.pending_ops.clear();
        self.wait_ticks = 0;
        self.active_move = None;
        self.camera_override = None;
        self.camera_pan = None;
        self.screen_effect = ScreenEffectState::default();
        self.fade_tween = None;
        self.queued_sfx.clear();
        self.last_touched_actor = None;
        Ok(())
    }

    /// Advances the deterministic world simulation by one 60Hz tick.
    pub fn tick(&mut self, input: InputFrame) {
        self.tick += 1;
        self.snapshot_prev_positions();

        if self.active_dialogue.is_some() {
            if input.confirm_pressed {
                self.active_dialogue = None;
                self.drain_script_queue();
            }
            return;
        }

        if let Some(mv) = self.active_move.take() {
            if !self.step_active_move(mv) {
                self.drain_script_queue();
            }
            return;
        }

        if let Some(pan) = self.camera_pan.take() {
            if !self.step_camera_pan(pan) {
                self.drain_script_queue();
            }
            return;
        }

        if let Some(fade) = self.fade_tween.take() {
            if !self.step_fade_tween(fade) {
                self.drain_script_queue();
            }
            return;
        }

        if self.screen_effect.portal_ticks_remaining > 0 {
            self.screen_effect.portal_ticks_remaining -= 1;
            if self.screen_effect.portal_ticks_remaining == 0 {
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

        let bumped_actor = self.apply_movement(input.move_x, input.move_y);

        if input.confirm_pressed {
            self.try_activate_in_front();
            self.drain_script_queue();
        } else if !self.try_touch_contact(bumped_actor) {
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

        self.pending_ops.clear();
        self.active_dialogue = None;
        self.wait_ticks = 0;
        self.active_move = None;
        self.camera_override = None;
        self.camera_pan = None;
        self.fade_tween = None;
        self.screen_effect = ScreenEffectState::default();
        self.last_touched_actor = None;

        self.map_id = map.id.clone();
        self.player_x_subpx = tile_center_subpx(tile_x, tile_px);
        self.player_y_subpx = tile_center_subpx(tile_y, tile_px);
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        self.facing = facing;
        self.active_music = map.music.clone();
        self.rebuild_followers_snapped();
        self.actors = map
            .actors
            .iter()
            .map(|a| {
                let x = tile_center_subpx(i32::from(a.tile_x), tile_px);
                let y = tile_center_subpx(i32::from(a.tile_y), tile_px);
                ActorState {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    sprite: a.sprite.clone(),
                    x_subpx: x,
                    y_subpx: y,
                    prev_x_subpx: x,
                    prev_y_subpx: y,
                    facing: Direction::Down,
                    solid: a.solid,
                    visible: true,
                    tint: a.tint,
                }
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

    fn snapshot_prev_positions(&mut self) {
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        for actor in &mut self.actors {
            actor.prev_x_subpx = actor.x_subpx;
            actor.prev_y_subpx = actor.y_subpx;
        }
        for follower in &mut self.followers {
            follower.prev_x_subpx = follower.x_subpx;
            follower.prev_y_subpx = follower.y_subpx;
        }
    }

    fn apply_movement(&mut self, move_x: i8, move_y: i8) -> Option<String> {
        let dx = i32::from(move_x.clamp(-1, 1));
        let dy = i32::from(move_y.clamp(-1, 1));
        if dx == 0 && dy == 0 {
            return None;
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

        let old_x = self.player_x_subpx;
        let old_y = self.player_y_subpx;
        let mut bumped_actor = None;

        if dx != 0 {
            let cand_x = self.player_x_subpx + dx * WALK_SPEED_SUBPX;
            if let Some(actor_id) = self.blocking_actor_at(cand_x, self.player_y_subpx) {
                bumped_actor = Some(actor_id);
            } else if !self.is_map_blocked(cand_x, self.player_y_subpx) {
                self.player_x_subpx = cand_x;
            }
        }

        if dy != 0 {
            let cand_y = self.player_y_subpx + dy * WALK_SPEED_SUBPX;
            if let Some(actor_id) = self.blocking_actor_at(self.player_x_subpx, cand_y) {
                bumped_actor.get_or_insert(actor_id);
            } else if !self.is_map_blocked(self.player_x_subpx, cand_y) {
                self.player_y_subpx = cand_y;
            }
        }

        if self.player_x_subpx != old_x || self.player_y_subpx != old_y {
            self.record_player_trail();
        }
        bumped_actor
    }

    fn is_map_blocked(&self, x_subpx: i32, y_subpx: i32) -> bool {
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

        false
    }

    fn blocking_actor_at(&self, x_subpx: i32, y_subpx: i32) -> Option<String> {
        let tile_subpx = i32::from(self.current_map().tile_size) * SUBPIXELS_PER_PIXEL;
        let actor_radius = (tile_subpx * 3) / 4;
        self.actors
            .iter()
            .find(|actor| {
                actor.visible
                    && actor.solid
                    && (actor.x_subpx - x_subpx).abs() < actor_radius
                    && (actor.y_subpx - y_subpx).abs() < actor_radius
            })
            .map(|actor| actor.id.clone())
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
            .find(|a| {
                a.visible
                    && (a.x_subpx - probe_x).abs() <= reach
                    && (a.y_subpx - probe_y).abs() <= reach
            })
            .map(|a| a.id.clone());

        if let Some(actor_id) = target_actor {
            let _ = self.enqueue_handler(
                map.script.as_deref(),
                ScriptHandlerKind::Activate,
                &actor_id,
            );
        }
    }

    fn has_handler(&self, script_id: Option<&str>, kind: &ScriptHandlerKind, target: &str) -> bool {
        let Some(script_id) = script_id else {
            return false;
        };
        self.db
            .scripts
            .get(script_id)
            .and_then(|prog| prog.handler(kind, target))
            .is_some_and(|ops| !ops.is_empty())
    }

    fn try_touch_contact(&mut self, bumped_actor: Option<String>) -> bool {
        let map = self.current_map().clone();
        let script_id = map.script.as_deref();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let touch_radius = tile_subpx / 2;

        let touched_id = self
            .actors
            .iter()
            .find(|a| {
                a.visible
                    && !a.solid
                    && (a.x_subpx - self.player_x_subpx).abs() <= touch_radius
                    && (a.y_subpx - self.player_y_subpx).abs() <= touch_radius
                    && self.has_handler(script_id, &ScriptHandlerKind::Touch, &a.id)
            })
            .map(|a| a.id.clone())
            .or_else(|| {
                bumped_actor.filter(|id| self.has_handler(script_id, &ScriptHandlerKind::Touch, id))
            });

        let Some(actor_id) = touched_id else {
            self.last_touched_actor = None;
            return false;
        };

        if self.last_touched_actor.as_deref() == Some(actor_id.as_str()) {
            return false;
        }
        self.last_touched_actor = Some(actor_id.clone());

        if self.enqueue_handler(script_id, ScriptHandlerKind::Touch, &actor_id) {
            self.drain_script_queue();
            return true;
        }
        false
    }

    fn enqueue_handler(
        &mut self,
        script_id: Option<&str>,
        kind: ScriptHandlerKind,
        target: &str,
    ) -> bool {
        let Some(script_id) = script_id else {
            return false;
        };
        let Some(ops) = self
            .db
            .scripts
            .get(script_id)
            .and_then(|prog| prog.handler(&kind, target))
        else {
            return false;
        };
        if ops.is_empty() {
            return false;
        }
        for op in ops {
            self.pending_ops.push_back(op.clone());
        }
        true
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

    pub(super) fn record_player_trail(&mut self) {
        self.trail
            .push_front((self.player_x_subpx, self.player_y_subpx, self.facing));
        if self.trail.len() > FOLLOWER_TRAIL_CAPACITY {
            self.trail.truncate(FOLLOWER_TRAIL_CAPACITY);
        }
        for (idx, follower) in self.followers.iter_mut().enumerate() {
            let sample_idx = ((idx + 1) * FOLLOWER_SPACING_TICKS).min(self.trail.len() - 1);
            if let Some(&(fx, fy, fdir)) = self.trail.get(sample_idx) {
                follower.x_subpx = fx;
                follower.y_subpx = fy;
                follower.facing = fdir;
            }
        }
    }

    fn rebuild_followers_snapped(&mut self) {
        self.trail.clear();
        self.followers = self
            .party
            .iter()
            .skip(1)
            .map(|id| self.make_follower(id, self.player_x_subpx, self.player_y_subpx, self.facing))
            .collect();
    }

    pub(super) fn make_follower(
        &self,
        character_id: &str,
        x_subpx: i32,
        y_subpx: i32,
        facing: Direction,
    ) -> PartyFollower {
        let (name, sprite) = self
            .db
            .characters
            .get(character_id)
            .map(|c| (c.name.clone(), c.sprite.clone()))
            .unwrap_or_else(|| (character_id.to_string(), character_id.to_string()));
        PartyFollower {
            character_id: character_id.to_string(),
            name,
            sprite,
            x_subpx,
            y_subpx,
            prev_x_subpx: x_subpx,
            prev_y_subpx: y_subpx,
            facing,
        }
    }
}

fn initial_party(db: &GameDatabase) -> Vec<String> {
    if db.characters.contains_key("pc_0") {
        vec!["pc_0".to_string()]
    } else if db.characters.contains_key("hero.traveler") {
        vec!["hero.traveler".to_string()]
    } else if let Some(first) = db.characters.keys().next() {
        vec![first.clone()]
    } else {
        Vec::new()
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

    #[test]
    fn sandbox_vertical_slice_walks_to_fairground_triggers_pan_recruits_follower_and_warps_through_portal()
     {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db).expect("boot sim");

        assert_eq!(sim.current_map().id, "clockwork_square");
        assert_eq!(sim.party(), &["hero.traveler"]);
        assert!(sim.followers().is_empty());

        // Step east past Clockmaker column, north onto the east-west avenue (y = 7), then east out the gate.
        for _ in 0..20 {
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        for _ in 0..32 {
            sim.tick(InputFrame {
                move_x: 0,
                move_y: -1,
                confirm_pressed: false,
            });
        }
        for _ in 0..120 {
            if sim.current_map().id == "fairground_plaza" {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        assert_eq!(sim.current_map().id, "fairground_plaza");
        assert_eq!(sim.active_music(), Some("fairground_theme"));

        // Walk east across welcome_mat to trigger Touch handler -> camera_pan(18, 7, 30) -> dialogue.
        for _ in 0..40 {
            if sim.is_script_busy() {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        assert!(sim.flag("fairground_visited"));
        assert!(sim.is_script_busy());

        for _ in 0..15 {
            sim.tick(InputFrame::default());
        }
        let mid_pan = sim
            .camera_override()
            .expect("mid-pan camera override active");
        assert!(mid_pan.x_px > 60.0 && mid_pan.x_px < 296.0);

        for _ in 0..20 {
            if sim.active_dialogue().is_some() {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert_eq!(
            sim.active_dialogue()
                .expect("welcome dialogue opens after pan")
                .dialogue_id,
            "fairground.welcome"
        );
        let arch_cam = sim.camera_override().expect("camera centered on arch");
        assert!((arch_cam.x_px - 296.0).abs() < 0.01);

        // Confirm dialogue -> camera_reset(20).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..25 {
            if !sim.is_script_busy() {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert!(sim.camera_override().is_none());

        // Walk east up to Mina ("tinkerer" at tile 11, 7) and recruit her.
        for _ in 0..70 {
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("join dialogue").dialogue_id,
            "tinkerer.join"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        let mut saw_actor_step = false;
        for _ in 0..40 {
            if !sim.is_script_busy() {
                break;
            }
            if let Some(tinkerer) = sim.actors().iter().find(|a| a.id == "tinkerer")
                && tinkerer.facing == Direction::Left
                && tinkerer.pos_px().0 < 11.5 * 16.0
            {
                saw_actor_step = true;
            }
            sim.tick(InputFrame::default());
        }
        assert!(
            saw_actor_step,
            "tinkerer should visibly step west before vanishing"
        );
        let tinkerer = sim
            .actors()
            .iter()
            .find(|a| a.id == "tinkerer")
            .expect("tinkerer actor");
        assert!(!tinkerer.visible);
        assert!(sim.flag("tinkerer_joined"));
        assert_eq!(sim.party(), &["hero.traveler", "hero.tinkerer"]);
        assert_eq!(sim.followers().len(), 1);
        assert_eq!(sim.take_queued_sfx(), vec!["sfx.join_chime"]);

        // Walk east past Mina's old position to Chronometer Arch ("portal_arch" at tile 18, 7).
        for _ in 0..80 {
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        let player_px = sim.player_pos_px();
        let follower_px = sim.followers()[0].pos_px();
        assert!(
            follower_px.0 < player_px.0 - 16.0,
            "follower ({follower_px:?}) should trail west of player ({player_px:?})"
        );

        // Activate portal arch -> SFX + 45-tick swirl + 15-tick fade + warp back to Clockwork Square.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue()
                .expect("portal open dialogue")
                .dialogue_id,
            "portal.open"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.take_queued_sfx(), vec!["sfx.portal_open"]);

        let mut saw_portal_swirl = false;
        let mut saw_fade = false;
        for _ in 0..80 {
            let fx = sim.screen_effect();
            if fx.portal_progress().is_some() {
                saw_portal_swirl = true;
            }
            if fx.fade_alpha > 0.1 {
                saw_fade = true;
            }
            if sim.current_map().id == "clockwork_square" {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert!(saw_portal_swirl);
        assert!(saw_fade);
        assert_eq!(sim.current_map().id, "clockwork_square");
        assert!(sim.flag("portal_activated"));
        assert_eq!(sim.screen_effect().fade_alpha, 0.0);
        assert!(sim.screen_effect().portal_progress().is_none());
        assert_eq!(sim.party(), &["hero.traveler", "hero.tinkerer"]);
        assert_eq!(sim.followers()[0].pos_px(), sim.player_pos_px());
        assert!((sim.player_pos_px().0 - 104.0).abs() < 0.01);

        // Save/restore preserves party and followers; legacy saves without `party` recover default leader.
        let save = sim.to_save_data();
        let mut save_val = serde_json::to_value(&save).expect("to json value");
        let saved_roundtrip: SaveData =
            serde_json::from_value(save_val.clone()).expect("roundtrip save");
        sim.restore_save(&saved_roundtrip).expect("restore save");
        assert_eq!(sim.party(), &["hero.traveler", "hero.tinkerer"]);
        assert_eq!(sim.followers().len(), 1);

        save_val
            .as_object_mut()
            .expect("save object")
            .remove("party");
        let legacy_save: SaveData = serde_json::from_value(save_val).expect("legacy save");
        sim.restore_save(&legacy_save).expect("restore legacy save");
        assert_eq!(sim.party(), &["hero.traveler"]);
        assert!(sim.followers().is_empty());
    }

    #[test]
    fn solid_actor_touch_handler_triggers_on_contact_and_debounces() {
        use pendulum_schema::{ActorSpawn, DialogueEntry, MapSpawn};

        use crate::script::ScriptProgram;

        let map = MapDef {
            id: "arena".to_string(),
            name: "Arena".to_string(),
            width: 8,
            height: 6,
            tile_size: 16,
            tileset: None,
            palette: None,
            music: None,
            script: Some("arena".to_string()),
            layers: Vec::new(),
            collision: vec![false; 8 * 6],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "right".to_string(),
            }],
            exits: Vec::new(),
            actors: vec![ActorSpawn {
                id: "sentry".to_string(),
                name: "Sentry".to_string(),
                sprite: "npc_001".to_string(),
                tile_x: 4,
                tile_y: 2,
                solid: true,
                tint: [255, 200, 100, 255],
            }],
        };

        let script = ScriptProgram::parse(
            r#"
            handler touch("sentry") {
                say("sentry.bump")
                set_flag("bumped", true)
            }
            "#,
        )
        .expect("parse script");

        let mut maps = BTreeMap::new();
        maps.insert("arena".to_string(), map);
        let mut scripts = BTreeMap::new();
        scripts.insert("arena".to_string(), script);
        let mut dialogue = BTreeMap::new();
        dialogue.insert(
            "sentry.bump".to_string(),
            DialogueEntry {
                speaker: Some("Sentry".to_string()),
                portrait: None,
                lines: vec!["Halt!".to_string()],
            },
        );

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "arena".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            enemies: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue,
            maps,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
        };

        let mut sim = WorldSim::new(db).expect("boot arena sim");

        // Walk east into the solid sentry until contact fires its touch handler.
        for _ in 0..30 {
            if sim.active_dialogue().is_some() {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        assert!(sim.player_pos_px().0 < 4.0 * 16.0);
        assert_eq!(
            sim.active_dialogue()
                .expect("contact opens sentry touch dialogue")
                .dialogue_id,
            "sentry.bump"
        );

        // Confirm dialogue -> flag sets.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_none());
        assert!(sim.flag("bumped"));

        // Holding movement into the same solid actor stays debounced without re-opening dialogue.
        sim.tick(InputFrame {
            move_x: 1,
            move_y: 0,
            confirm_pressed: false,
        });
        assert!(sim.active_dialogue().is_none());

        // Releasing movement clears contact so pushing into the sentry again re-triggers touch.
        sim.tick(InputFrame::default());
        sim.tick(InputFrame {
            move_x: 1,
            move_y: 0,
            confirm_pressed: false,
        });
        assert_eq!(
            sim.active_dialogue()
                .expect("re-entering contact re-triggers touch")
                .dialogue_id,
            "sentry.bump"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        // Hiding the actor prevents both blocking and touch dispatch.
        sim.actors[0].visible = false;
        sim.tick(InputFrame::default());
        for _ in 0..30 {
            sim.tick(InputFrame {
                move_x: 1,
                move_y: 0,
                confirm_pressed: false,
            });
        }
        assert!(sim.active_dialogue().is_none());
        assert!(sim.player_pos_px().0 > 4.0 * 16.0);
    }
}
