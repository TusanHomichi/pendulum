use pendulum_schema::DialogueEntry;

use crate::battle::BattleState;
use crate::script::{FieldEnemy, ScriptCondition, ScriptHandlerKind, ScriptOp};
use crate::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};

use super::rpg::{add_inventory, decrement_inventory};
use super::types::{
    ActiveChoice, ActiveDialogue, ActiveMove, CameraOverride, CameraPanState, Direction, FadeTween,
    InputFrame, MoveTarget, step_point_toward, tile_center_subpx,
};
use super::{MAX_PARTY_SIZE, WorldSim};

/// Result of draining `WorldSim::pending_ops` synchronously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptDrainOutcome {
    /// Every queued instruction finished without yielding or transferring control.
    Completed,
    /// Execution paused on a blocking action (dialogue, wait, move, battle, etc.)
    /// and will resume remaining `pending_ops` on later ticks.
    Yielded,
    /// Execution transferred to another map or aborted the queue (`warp`, `travel_era`,
    /// or failed battle start); any previously queued ops are discarded.
    Interrupted,
}

impl WorldSim {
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
        pan.elapsed_ticks = pan.elapsed_ticks.saturating_add(1);
        if pan.elapsed_ticks >= pan.total_ticks {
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
        let t = (f32::from(pan.elapsed_ticks) / f32::from(pan.total_ticks)).clamp(0.0, 1.0);
        self.camera_override = Some(CameraOverride {
            x_px: pan.start_x_px + (pan.target_x_px - pan.start_x_px) * t,
            y_px: pan.start_y_px + (pan.target_y_px - pan.start_y_px) * t,
        });
        self.camera_pan = Some(pan);
        true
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

    pub(super) fn tick_active_choice(&mut self, input: InputFrame, prev_y: i8) -> bool {
        let Some(mut choice) = self.active_choice.take() else {
            return false;
        };
        if choice.options.is_empty() {
            self.active_choice_branches.clear();
            return false;
        }

        let len = choice.options.len();
        if input.move_y != 0 && input.move_y != prev_y {
            if input.move_y > 0 {
                choice.selected = (choice.selected + 1) % len;
            } else {
                choice.selected = (choice.selected + len - 1) % len;
            }
            self.queued_sfx.push("sfx.cursor".to_string());
        } else if input.cancel_pressed && choice.selected + 1 != len {
            choice.selected = len - 1;
            self.queued_sfx.push("sfx.cursor".to_string());
        } else if input.confirm_pressed {
            let branches = std::mem::take(&mut self.active_choice_branches);
            if let Some(ops) = branches.into_iter().nth(choice.selected) {
                for op in ops.into_iter().rev() {
                    self.pending_ops.push_front(op);
                }
            }
            self.queued_sfx.push("sfx.confirm".to_string());
            self.drain_script_queue();
            return true;
        }

        self.active_choice = Some(choice);
        true
    }

    fn resolve_dialogue_entry(&self, dialogue_id: &str) -> (Option<String>, Vec<String>) {
        let entry = self
            .db
            .dialogue
            .get(dialogue_id)
            .cloned()
            .unwrap_or_else(|| DialogueEntry {
                speaker: None,
                portrait: None,
                lines: vec![format!("[missing dialogue: {dialogue_id}]")],
            });
        let speaker = entry.speaker.map(|s| self.resolve_dialogue_text(&s));
        let lines = entry
            .lines
            .into_iter()
            .map(|line| self.resolve_dialogue_text(&line))
            .collect();
        (speaker, lines)
    }

    fn character_display_name(&self, character_id: &str) -> String {
        self.character_name(character_id)
    }

    pub(super) fn resolve_dialogue_text(&self, raw: &str) -> String {
        if !raw.contains('{') {
            return raw.to_string();
        }
        let leader = self
            .party
            .first()
            .map(|id| self.character_display_name(id))
            .unwrap_or_else(|| "Hero".to_string());
        let member1 = self
            .party
            .get(1)
            .map(|id| self.character_display_name(id))
            .unwrap_or_else(|| leader.clone());
        let member2 = self
            .party
            .get(2)
            .map(|id| self.character_display_name(id))
            .unwrap_or_else(|| leader.clone());
        let vehicle = self.vehicle_name();
        let era = self
            .current_era_def()
            .map(|e| {
                if e.year_label.is_empty() {
                    e.name.clone()
                } else {
                    format!("{} — {}", e.year_label, e.name)
                }
            })
            .unwrap_or_else(|| "Unknown Era".to_string());

        let mut out = raw
            .replace("{leader}", &leader)
            .replace("{nickname}", &leader)
            .replace("{member1}", &member1)
            .replace("{member2}", &member2)
            .replace("{vehicle}", &vehicle)
            .replace("{gold}", &self.gold.to_string())
            .replace("{era}", &era);

        if out.contains("{pc") {
            for idx in 0usize..=6 {
                let token = format!("{{pc{idx}}}");
                if out.contains(&token) {
                    let pc_key = format!("pc_{idx}");
                    let replacement = if self.db.characters.contains_key(&pc_key) {
                        self.character_display_name(&pc_key)
                    } else {
                        self.party
                            .get(idx)
                            .map(|id| self.character_display_name(id))
                            .unwrap_or_else(|| format!("Companion {}", idx + 1))
                    };
                    out = out.replace(&token, &replacement);
                }
            }
        }
        out
    }

    fn eval_condition(&self, condition: &ScriptCondition) -> bool {
        match condition {
            ScriptCondition::Flag(flag) => self.flag(flag),
            ScriptCondition::Var { name, op, value } => op.eval(self.var(name), *value),
            ScriptCondition::VarCmp { lhs, op, rhs } => op.eval(self.var(lhs), self.var(rhs)),
            ScriptCondition::HasItem { item_id, min_count } => {
                self.item_count(item_id) >= *min_count
            }
            ScriptCondition::InParty(character_id) => {
                self.party.iter().any(|id| id == character_id)
            }
            ScriptCondition::HasGold(amount) => self.gold >= *amount,
            ScriptCondition::Era(era_id) => self.current_era.as_deref() == Some(era_id.as_str()),
            ScriptCondition::ActorActive(actor_id) => {
                self.actors.iter().any(|a| a.id == *actor_id && a.visible)
            }
            ScriptCondition::ActorNear(actor_id) => self.is_actor_near_player(actor_id),
            ScriptCondition::InputHeld(btn) => self.is_script_input_held(btn),
            ScriptCondition::InputPressed(btn) => self.is_script_input_pressed(btn),
        }
    }

    // $C0:0617 tests whole metatiles, relative to the logical scroll origin.
    // The client may show a different area when it fits the map to a window.
    fn field_enemies(&self, candidates: &[FieldEnemy]) -> (Vec<String>, u8) {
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
        let mut mask = 0;
        let mut enemies = Vec::new();
        for (slot, enemy) in slots.into_iter().enumerate() {
            if let Some(enemy) = enemy {
                mask |= 1 << slot;
                enemies.push(enemy.clone());
            }
        }
        (enemies, mask)
    }

    /// Drains an entry map's optional `new_game` and `init` handlers in order.
    ///
    /// Runs `new_game` outside `in_init_drain` so `copy_tiles` edits from
    /// `new_game` are tagged as non-`init` (preserved across disk saves and hot
    /// reload), then drains `init` under `in_init_drain = true` unless
    /// `new_game` yielded (queueing `init` behind it) or transferred/aborted.
    /// Returns `true` when a `new_game` handler was present.
    pub(super) fn drain_map_entry_handlers(
        &mut self,
        script_id: Option<&str>,
        map_id: &str,
        new_game: bool,
    ) -> bool {
        let (new_game_ops, init_ops) = script_id
            .and_then(|id| self.db.scripts.get(id))
            .map(|program| {
                (
                    new_game
                        .then(|| program.handler(&ScriptHandlerKind::NewGame, map_id))
                        .flatten()
                        .map(ToOwned::to_owned),
                    program
                        .handler(&ScriptHandlerKind::Init, map_id)
                        .map(ToOwned::to_owned),
                )
            })
            .unwrap_or((None, None));
        let seed_story = new_game_ops.is_some();
        let mut run_init_now = true;
        if let Some(ops) = new_game_ops {
            self.pending_ops.extend(ops);
            match self.drain_script_queue_outcome() {
                ScriptDrainOutcome::Completed => {}
                ScriptDrainOutcome::Yielded => {
                    if let Some(ops) = init_ops.as_ref() {
                        self.pending_ops.extend(ops.iter().cloned());
                    }
                    run_init_now = false;
                }
                ScriptDrainOutcome::Interrupted => run_init_now = false,
            }
        }
        if run_init_now && let Some(ops) = init_ops {
            self.pending_ops.extend(ops);
            self.in_init_drain = true;
            self.drain_script_queue();
            self.in_init_drain = false;
        }
        seed_story
    }

    /// Returns true if an instruction yielded or transferred control, including
    /// a warp to another spawn on this same map. Otherwise the queue ran dry.
    pub(super) fn drain_script_queue(&mut self) -> bool {
        !matches!(
            self.drain_script_queue_outcome(),
            ScriptDrainOutcome::Completed
        )
    }

    fn drain_script_queue_outcome(&mut self) -> ScriptDrainOutcome {
        while let Some(op) = self.pending_ops.pop_front() {
            match op {
                ScriptOp::Say { dialogue_id } => {
                    let (speaker, lines) = self.resolve_dialogue_entry(&dialogue_id);
                    self.active_dialogue = Some(ActiveDialogue {
                        dialogue_id,
                        speaker,
                        lines,
                    });
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::Choice {
                    dialogue_id,
                    options,
                } => {
                    let (speaker, lines) = self.resolve_dialogue_entry(&dialogue_id);
                    let mut labels = Vec::with_capacity(options.len());
                    let mut branches = Vec::with_capacity(options.len());
                    for opt in options {
                        labels.push(self.resolve_dialogue_text(&opt.label));
                        branches.push(opt.ops);
                    }
                    self.active_choice = Some(ActiveChoice {
                        dialogue_id,
                        speaker,
                        lines,
                        options: labels,
                        selected: 0,
                    });
                    self.active_choice_branches = branches;
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::SetFlag { flag, value } => {
                    self.set_flag_value(&flag, value);
                }
                ScriptOp::SetVar { name, value } => {
                    self.set_var_value(&name, value);
                }
                ScriptOp::AddVar { name, delta } => {
                    let next = self.var(&name).saturating_add(delta);
                    self.set_var_value(&name, next);
                }
                ScriptOp::SubVar { name, delta } => {
                    let next = self.var(&name).saturating_sub(delta);
                    self.set_var_value(&name, next);
                }
                ScriptOp::CopyVar { dst, src } => {
                    let val = self.var(&src);
                    self.set_var_value(&dst, val);
                }
                ScriptOp::SetBits { name, mask } => {
                    let next = self.var(&name) | mask;
                    self.set_var_value(&name, next);
                }
                ScriptOp::ClearBits { name, mask } => {
                    let next = self.var(&name) & !mask;
                    self.set_var_value(&name, next);
                }
                ScriptOp::AddVarVar { dst, src } => {
                    let next = self.var(&dst).wrapping_add(self.var(&src));
                    self.set_var_value(&dst, next);
                }
                ScriptOp::SubVarVar { dst, src } => {
                    let next = self.var(&dst).wrapping_sub(self.var(&src));
                    self.set_var_value(&dst, next);
                }
                ScriptOp::AndVar { name, mask } => {
                    let next = self.var(&name) & mask;
                    self.set_var_value(&name, next);
                }
                ScriptOp::XorVar { name, mask } => {
                    let next = self.var(&name) ^ mask;
                    self.set_var_value(&name, next);
                }
                ScriptOp::ShrVar { name, shift } => {
                    let next = self.var(&name).checked_shr(u32::from(shift)).unwrap_or(0);
                    self.set_var_value(&name, next);
                }
                ScriptOp::RandomVar { name } => {
                    let val = self.script_rng_byte();
                    self.set_var_value(&name, val);
                }
                ScriptOp::GetActorPos {
                    actor_id,
                    dst_x,
                    dst_y,
                } => {
                    if let Some((tx, ty)) = self.script_actor_tile_coords(&actor_id) {
                        self.set_var_value(&dst_x, tx);
                        self.set_var_value(&dst_y, ty);
                    }
                }
                ScriptOp::GetPlayerPos { dst_x, dst_y } => {
                    let (tx, ty) = self.script_player_tile_coords();
                    self.set_var_value(&dst_x, tx);
                    self.set_var_value(&dst_y, ty);
                }
                ScriptOp::GetActorFacing { actor_id, dst } => {
                    if let Some(actor) = self.actors.iter().find(|a| a.id == actor_id) {
                        self.set_var_value(&dst, Self::script_facing_code(actor.facing));
                    }
                }
                ScriptOp::GetPlayerFacing { dst } => {
                    self.set_var_value(&dst, Self::script_facing_code(self.facing));
                }
                ScriptOp::GiveItem { item_id, count } => {
                    add_inventory(&mut self.inventory, &item_id, count);
                }
                ScriptOp::GiveItemVar { var_name } => {
                    let raw_id = self.var(&var_name);
                    let item_id = format!("item_{raw_id:03}");
                    if self.db.items.contains_key(&item_id) {
                        add_inventory(&mut self.inventory, &item_id, 1);
                    }
                }
                ScriptOp::EquipItem {
                    character_id,
                    item_id,
                } => {
                    self.script_equip_item(&character_id, &item_id);
                }
                ScriptOp::TakeItem { item_id, count } => {
                    decrement_inventory(&mut self.inventory, &item_id, count);
                }
                ScriptOp::CountItem { item_id, dst_var } => {
                    let count = self.item_count(&item_id);
                    self.set_var_value(&dst_var, count);
                }
                ScriptOp::GiveGold { amount } => {
                    self.gold = self.gold.saturating_add(amount);
                }
                ScriptOp::TakeGold { amount } => {
                    self.gold = self.gold.saturating_sub(amount);
                }
                ScriptOp::Warp { map_id, spawn_id } => {
                    let _ = self.enter_map(&map_id, Some(&spawn_id));
                    return ScriptDrainOutcome::Interrupted;
                }
                ScriptOp::PlayMusic { track_id } => {
                    self.active_music = Some(track_id);
                    self.reset_music_volume();
                }
                ScriptOp::StopMusic => {
                    self.active_music = None;
                    self.reset_music_volume();
                }
                ScriptOp::SetMusicVolume { volume_pct, ticks } => {
                    self.set_music_volume(volume_pct, ticks);
                }
                ScriptOp::PlaySfx { sfx_id } => {
                    self.queued_sfx.push(sfx_id);
                }
                ScriptOp::Wait { ticks } => {
                    self.wait_ticks = ticks;
                    if ticks > 0 {
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::MoveActor {
                    actor_id,
                    tile_x,
                    tile_y,
                    speed_subpx,
                } => {
                    let Some(eff_speed) = self.effective_actor_move_speed(&actor_id, speed_subpx)
                    else {
                        continue;
                    };
                    let tile_px = i32::from(self.current_map().tile_size);
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: tile_center_subpx(i32::from(tile_x), tile_px),
                        target_y_subpx: tile_center_subpx(i32::from(tile_y), tile_px),
                        speed_subpx: eff_speed,
                    });
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::MovePlayer {
                    tile_x,
                    tile_y,
                    speed_subpx,
                } => {
                    let tile_px = i32::from(self.current_map().tile_size);
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Player,
                        target_x_subpx: tile_center_subpx(i32::from(tile_x), tile_px),
                        target_y_subpx: tile_center_subpx(i32::from(tile_y), tile_px),
                        speed_subpx: i32::from(speed_subpx.max(1)),
                    });
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::FaceActor { actor_id, facing } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.facing = Direction::from_name(&facing);
                    }
                }
                ScriptOp::FacePlayer { facing } => {
                    self.facing = Direction::from_name(&facing);
                }
                ScriptOp::SetActorVisible { actor_id, visible } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.visible = visible;
                    }
                }
                ScriptOp::SetActorSprite {
                    actor_id,
                    sprite_id,
                } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.sprite = sprite_id;
                        if actor.sprite == "trigger" {
                            actor.tint = [0, 0, 0, 0];
                        } else if actor.tint[3] == 0 {
                            actor.tint = [255, 255, 255, 255];
                        }
                    }
                }
                ScriptOp::SetActorSolid { actor_id, solid } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.solid = solid;
                    }
                }
                ScriptOp::PlayActorAnim {
                    actor_id,
                    anim_id,
                    looping,
                } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.anim_override = Some(anim_id);
                        actor.anim_looping = looping;
                        actor.pose_override = None;
                    }
                }
                ScriptOp::SetActorPose { actor_id, pose_id } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.pose_override = Some(pose_id);
                        actor.anim_override = None;
                    }
                }
                ScriptOp::ResetActorAnim { actor_id } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.anim_override = None;
                        actor.anim_looping = false;
                        actor.pose_override = None;
                    }
                }
                ScriptOp::SetActorPriority { actor_id, priority } => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == actor_id) {
                        actor.sprite_priority = priority;
                    }
                }
                op @ (ScriptOp::FaceActorPlayer { .. }
                | ScriptOp::FaceActorActor { .. }
                | ScriptOp::MoveActorVector { .. }
                | ScriptOp::MovePlayerVector { .. }
                | ScriptOp::MoveActorToActor { .. }
                | ScriptOp::MoveActorToPlayer { .. }
                | ScriptOp::MoveActorVars { .. }
                | ScriptOp::SetActorPalette { .. }
                | ScriptOp::SetActorSpeedVar { .. }) => {
                    if self.exec_extended_actor_op(op) {
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::RegroupParty => {
                    self.rebuild_followers_snapped();
                }
                ScriptOp::CopyTiles(copy) => {
                    if !self.apply_tile_copy(copy) {
                        // The remaining handler can rely on the edited collision and tiles.
                        self.pending_ops.clear();
                        return ScriptDrainOutcome::Interrupted;
                    }
                }
                ScriptOp::CameraPan {
                    tile_x,
                    tile_y,
                    ticks,
                }
                | ScriptOp::CameraScroll {
                    tile_x,
                    tile_y,
                    ticks,
                } => {
                    let tile_px = f32::from(self.current_map().tile_size);
                    // CameraOverride stores the focus. Scroll coordinates are
                    // the visible origin before any client viewport adjustment.
                    let (target_x_px, target_y_px) = if matches!(op, ScriptOp::CameraScroll { .. })
                    {
                        (
                            f32::from(tile_x) * tile_px + SNES_LOGICAL_WIDTH as f32 / 2.0,
                            f32::from(tile_y) * tile_px + SNES_LOGICAL_HEIGHT as f32 / 2.0,
                        )
                    } else {
                        (
                            (f32::from(tile_x) + 0.5) * tile_px,
                            (f32::from(tile_y) + 0.5) * tile_px,
                        )
                    };
                    let (start_x_px, start_y_px) = self
                        .camera_override
                        .map(|c| (c.x_px, c.y_px))
                        .unwrap_or_else(|| self.player_pos_px());
                    if ticks == 0 {
                        self.camera_override = Some(CameraOverride {
                            x_px: target_x_px,
                            y_px: target_y_px,
                        });
                        self.camera_pan = None;
                    } else {
                        self.camera_override = Some(CameraOverride {
                            x_px: start_x_px,
                            y_px: start_y_px,
                        });
                        self.camera_pan = Some(CameraPanState {
                            start_x_px,
                            start_y_px,
                            target_x_px,
                            target_y_px,
                            elapsed_ticks: 0,
                            total_ticks: ticks,
                            clear_on_finish: false,
                        });
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::CameraReset { ticks } => {
                    if self.camera_override.is_none() && self.camera_pan.is_none() {
                        continue;
                    }
                    if ticks == 0 {
                        self.camera_override = None;
                        self.camera_pan = None;
                    } else {
                        let (start_x_px, start_y_px) = self
                            .camera_override
                            .map(|c| (c.x_px, c.y_px))
                            .unwrap_or_else(|| self.player_pos_px());
                        let (target_x_px, target_y_px) = self.player_pos_px();
                        self.camera_pan = Some(CameraPanState {
                            start_x_px,
                            start_y_px,
                            target_x_px,
                            target_y_px,
                            elapsed_ticks: 0,
                            total_ticks: ticks,
                            clear_on_finish: true,
                        });
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::FadeScreen {
                    alpha_pct,
                    ticks,
                    color,
                } => {
                    let target_alpha = (f32::from(alpha_pct.min(100)) / 100.0).clamp(0.0, 1.0);
                    self.screen_effect.fade_color = color;
                    if ticks == 0 {
                        self.screen_effect.fade_alpha = target_alpha;
                        self.fade_tween = None;
                    } else {
                        self.fade_tween = Some(FadeTween {
                            start_alpha: self.screen_effect.fade_alpha,
                            target_alpha,
                            elapsed_ticks: 0,
                            total_ticks: ticks,
                        });
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::ScreenShake {
                    intensity_px,
                    ticks,
                } => {
                    self.trigger_screen_shake(intensity_px, ticks);
                }
                ScriptOp::PortalEffect { ticks } => {
                    if ticks == 0 {
                        self.screen_effect.portal_ticks_remaining = 0;
                        self.screen_effect.portal_total_ticks = 0;
                    } else {
                        self.screen_effect.portal_ticks_remaining = ticks;
                        self.screen_effect.portal_total_ticks = ticks;
                        return ScriptDrainOutcome::Yielded;
                    }
                }
                ScriptOp::AddParty { character_id } => {
                    if !self.db.characters.contains_key(&character_id) {
                        continue;
                    }
                    self.ensure_party_vitals(&character_id);
                    self.ensure_character_equipment(&character_id);
                    if !self.roster.contains(&character_id) {
                        self.roster.push(character_id.clone());
                    }
                    if !self.party.contains(&character_id) && self.party.len() < MAX_PARTY_SIZE {
                        self.party.push(character_id.clone());
                        if self.party.len() > 1 {
                            let follower = self.make_follower(
                                &character_id,
                                self.player_x_subpx,
                                self.player_y_subpx,
                                self.facing,
                            );
                            self.followers.push(follower);
                        }
                    }
                }
                ScriptOp::RemoveParty { character_id } => {
                    if self.party.len() > 1
                        && let Some(pos) = self.party.iter().position(|id| *id == character_id)
                    {
                        self.party.remove(pos);
                        self.sync_followers_after_party_change();
                    }
                }
                ScriptOp::SetPartyLeader { character_id } => {
                    if !self.db.characters.contains_key(&character_id) {
                        continue;
                    }
                    self.ensure_party_vitals(&character_id);
                    self.ensure_character_equipment(&character_id);
                    if !self.roster.contains(&character_id) {
                        self.roster.push(character_id.clone());
                    }
                    if let Some(pos) = self.party.iter().position(|id| *id == character_id) {
                        if pos > 0 {
                            let leader = self.party.remove(pos);
                            self.party.insert(0, leader);
                        }
                    } else {
                        if self.party.len() >= MAX_PARTY_SIZE {
                            self.party.pop();
                        }
                        self.party.insert(0, character_id);
                    }
                    self.sync_followers_after_party_change();
                }
                ScriptOp::HealParty => self.heal_party_vitals(true, true),
                ScriptOp::HealPartyHp => self.heal_party_vitals(true, false),
                ScriptOp::HealPartyMp => self.heal_party_vitals(false, true),
                ScriptOp::SetEra { era_id } => {
                    if self.db.eras.contains_key(&era_id) {
                        self.current_era = Some(era_id);
                    }
                }
                ScriptOp::TravelEra { era_id, spawn_id } => {
                    if !self.is_era_unlocked(&era_id) {
                        self.queued_sfx.push("sfx.buzzer".to_string());
                        continue;
                    }
                    if let Some(era) = self.db.eras.get(&era_id).cloned() {
                        let target_spawn = spawn_id.or(era.default_spawn);
                        let _ = self.enter_map_with_era(
                            &era.overworld_map,
                            target_spawn.as_deref(),
                            Some(era_id),
                        );
                        return ScriptDrainOutcome::Interrupted;
                    }
                }
                ScriptOp::StartFieldBattle {
                    encounter_id,
                    candidates,
                    removed_slots,
                } => {
                    let (enemies, mask) = self.field_enemies(&candidates);
                    if !enemies.is_empty() {
                        // Victory requires every enemy to be gone. Only victory
                        // resumes the queue: defeat and a failed start clear it.
                        // Put the assignment before the rest of the handler.
                        if let Some(name) = removed_slots {
                            self.pending_ops.push_front(ScriptOp::SetVar {
                                name,
                                value: u16::from(mask),
                            });
                        }
                        self.pending_ops.push_front(ScriptOp::StartBattle {
                            encounter_id,
                            enemies,
                        });
                    }
                }
                ScriptOp::StartBattle {
                    encounter_id,
                    enemies,
                } => {
                    if self.dispatch_battle_start_hook(&encounter_id) {
                        self.pending_ops.clear();
                        return ScriptDrainOutcome::Interrupted;
                    }
                    for id in &self.party.clone() {
                        self.ensure_party_vitals(id);
                    }
                    let mut party_starts = vec![(self.player_x_subpx, self.player_y_subpx)];
                    for follower in &self.followers {
                        party_starts.push((follower.x_subpx, follower.y_subpx));
                    }
                    match BattleState::start(
                        &encounter_id,
                        &enemies,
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
                            for member in &mut battle.party {
                                member.name = self.character_name(&member.def_id);
                            }
                            self.pre_battle_music = self.active_music.clone();
                            self.active_music = Some("battle_theme".to_string());
                            self.active_battle = Some(battle);
                            return ScriptDrainOutcome::Yielded;
                        }
                        Err(_) => {
                            self.queued_sfx.push("sfx.buzzer".to_string());
                            self.pending_ops.clear();
                            return ScriptDrainOutcome::Interrupted;
                        }
                    }
                }
                ScriptOp::StartMinigame { minigame_id } => {
                    if self.start_minigame(&minigame_id) {
                        return ScriptDrainOutcome::Yielded;
                    }
                    self.queued_sfx.push("sfx.buzzer".to_string());
                }
                ScriptOp::OpenShop { shop_id } => {
                    if self.open_shop(&shop_id).is_ok() {
                        return ScriptDrainOutcome::Yielded;
                    }
                    self.queued_sfx.push("sfx.buzzer".to_string());
                }
                ScriptOp::OpenPartySwitch => {
                    self.active_special_screen = Some(super::SpecialScreen::PartySwitch);
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::OpenSaveMenu => {
                    self.active_special_screen = Some(super::SpecialScreen::SaveMenu);
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::RenameCharacter { character_id } => {
                    if self.db.characters.contains_key(&character_id) {
                        self.active_special_screen =
                            Some(super::SpecialScreen::RenameCharacter(character_id));
                        return ScriptDrainOutcome::Yielded;
                    }
                    self.queued_sfx.push("sfx.buzzer".to_string());
                }
                ScriptOp::RenameVehicle => {
                    self.active_special_screen = Some(super::SpecialScreen::RenameVehicle);
                    return ScriptDrainOutcome::Yielded;
                }
                ScriptOp::TriggerEnding { ending_id } => {
                    if self.start_ending(ending_id.as_deref()) {
                        return ScriptDrainOutcome::Yielded;
                    }
                    self.queued_sfx.push("sfx.buzzer".to_string());
                }
                ScriptOp::BoardVehicle => {
                    self.begin_overworld_takeoff();
                }
                ScriptOp::If {
                    condition,
                    negated,
                    then_ops,
                    else_ops,
                } => {
                    let cond = self.eval_condition(&condition) ^ negated;
                    let branch = if cond { then_ops } else { else_ops };
                    for nested in branch.into_iter().rev() {
                        self.pending_ops.push_front(nested);
                    }
                }
            }
        }
        ScriptDrainOutcome::Completed
    }
}
