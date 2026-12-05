use pendulum_schema::DialogueEntry;

use crate::battle::BattleState;
use crate::script::ScriptOp;

use super::types::{
    ActiveDialogue, ActiveMove, CameraOverride, CameraPanState, Direction, FadeTween, MoveTarget,
    step_point_toward, tile_center_subpx,
};
use super::{MAX_PARTY_SIZE, WorldSim};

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

    pub(super) fn drain_script_queue(&mut self) {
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
                    let _ = self.enter_map(&map_id, Some(&spawn_id));
                    return;
                }
                ScriptOp::PlayMusic { track_id } => {
                    self.active_music = Some(track_id);
                }
                ScriptOp::PlaySfx { sfx_id } => {
                    self.queued_sfx.push(sfx_id);
                }
                ScriptOp::Wait { ticks } => {
                    self.wait_ticks = ticks;
                    if ticks > 0 {
                        return;
                    }
                }
                ScriptOp::MoveActor {
                    actor_id,
                    tile_x,
                    tile_y,
                    speed_subpx,
                } => {
                    if !self.actors.iter().any(|a| a.id == actor_id) {
                        continue;
                    }
                    let tile_px = i32::from(self.current_map().tile_size);
                    self.active_move = Some(ActiveMove {
                        target: MoveTarget::Actor(actor_id),
                        target_x_subpx: tile_center_subpx(i32::from(tile_x), tile_px),
                        target_y_subpx: tile_center_subpx(i32::from(tile_y), tile_px),
                        speed_subpx: i32::from(speed_subpx.max(1)),
                    });
                    return;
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
                    return;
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
                ScriptOp::CameraPan {
                    tile_x,
                    tile_y,
                    ticks,
                } => {
                    let tile_px = f32::from(self.current_map().tile_size);
                    let target_x_px = (f32::from(tile_x) + 0.5) * tile_px;
                    let target_y_px = (f32::from(tile_y) + 0.5) * tile_px;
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
                        return;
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
                        return;
                    }
                }
                ScriptOp::FadeScreen { alpha_pct, ticks } => {
                    let target_alpha = (f32::from(alpha_pct.min(100)) / 100.0).clamp(0.0, 1.0);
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
                        return;
                    }
                }
                ScriptOp::PortalEffect { ticks } => {
                    if ticks == 0 {
                        self.screen_effect.portal_ticks_remaining = 0;
                        self.screen_effect.portal_total_ticks = 0;
                    } else {
                        self.screen_effect.portal_ticks_remaining = ticks;
                        self.screen_effect.portal_total_ticks = ticks;
                        return;
                    }
                }
                ScriptOp::AddParty { character_id } => {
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
                        let prev_followers = std::mem::take(&mut self.followers);
                        self.followers = self
                            .party
                            .iter()
                            .skip(1)
                            .map(|id| {
                                prev_followers
                                    .iter()
                                    .find(|f| f.character_id == *id)
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        self.make_follower(
                                            id,
                                            self.player_x_subpx,
                                            self.player_y_subpx,
                                            self.facing,
                                        )
                                    })
                            })
                            .collect();
                    }
                }
                ScriptOp::StartBattle {
                    encounter_id,
                    enemies,
                } => {
                    for id in &self.party.clone() {
                        self.ensure_party_vitals(id);
                    }
                    let mut party_starts = vec![(self.player_x_subpx, self.player_y_subpx)];
                    for follower in &self.followers {
                        party_starts.push((follower.x_subpx, follower.y_subpx));
                    }
                    match BattleState::start(
                        encounter_id,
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
                        Ok(battle) => {
                            self.pre_battle_music = self.active_music.clone();
                            self.active_music = Some("battle_theme".to_string());
                            self.active_battle = Some(battle);
                            return;
                        }
                        Err(_) => {
                            self.queued_sfx.push("sfx.buzzer".to_string());
                            self.pending_ops.clear();
                            return;
                        }
                    }
                }
                ScriptOp::OpenShop { shop_id } => {
                    if self.open_shop(&shop_id).is_ok() {
                        return;
                    }
                    self.queued_sfx.push("sfx.buzzer".to_string());
                }
                ScriptOp::BoardVehicle => {
                    self.begin_overworld_takeoff();
                }
                ScriptOp::IfFlag {
                    flag,
                    negated,
                    then_ops,
                    else_ops,
                } => {
                    let cond = self.flag(&flag) ^ negated;
                    let branch = if cond { then_ops } else { else_ops };
                    for nested in branch.into_iter().rev() {
                        self.pending_ops.push_front(nested);
                    }
                }
            }
        }
    }
}
