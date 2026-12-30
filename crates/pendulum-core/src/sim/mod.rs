mod endings;
mod front_door;
mod hazards;
mod minigames;
mod mod_hooks;
mod overworld;
mod rpg;
mod script_exec;
mod script_ext;
mod start;
mod tile_copy;
pub mod types;
mod vars;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use pendulum_schema::{EraDef, MapDef};

use crate::battle::{BattleMode, BattleState, BattleTickOutcome, compute_party_vitals};
use crate::mode7::OverworldFlightState;
use crate::script::{ScriptHandlerKind, ScriptOp};
use crate::vfs::GameDatabase;

pub use endings::{ActiveEnding, CREDITS_TICKS_PER_LINE, EndingPhase};

pub use hazards::{WindHazardState, WindPhase};
pub use minigames::{
    ActiveMinigame, ActiveMode7Race, ActiveTimedReflex, MinigameResult, RacePhase, ReflexJudgment,
    ReflexPhase,
};
pub(crate) use rpg::can_character_equip;
pub use rpg::validate_save_for_db;
use start::initial_party;
pub use tile_copy::{
    COPYABLE_LAYER_NAMES, HotReloadRestore, HotReloadSnapshot, HotReloadTileEditPolicy,
    MAX_SAVED_TILE_COPIES, TileCopyError, validate_tile_copy_op_for_map,
};
pub(crate) use tile_copy::{collect_map_tile_copy_errors, validate_map_tile_copy};
pub use types::{
    ActiveChoice, ActiveDialogue, ActiveShop, ActorState, AppliedTileCopy, CameraOverride,
    CharacterStatusView, Direction, EquipmentLoadout, EquipmentSlot, GameOverState, InputFrame,
    PartyFollower, PartyVitals, RpgActionError, SUBPIXELS_PER_PIXEL, SaveData, ScreenEffectState,
    SimError, SpecialScreen, WALK_SPEED_SUBPX,
};
use types::{
    ActiveMove, CameraPanState, FadeTween, MusicVolumeTween, interpolate_subpx, resolve_map_spawn,
    subpx_to_px,
};
pub use vars::{parse_rom_flag_name, parse_rom_var_name};

/// Breadcrumb spacing (in movement ticks) between consecutive party followers.
const FOLLOWER_SPACING_TICKS: usize = 14;
/// Maximum retained breadcrumb entries for trailing party followers.
const FOLLOWER_TRAIL_CAPACITY: usize = 48;
/// Maximum number of active party members (leader + up to 2 followers).
pub(super) const MAX_PARTY_SIZE: usize = 3;

/// Pure-Rust, deterministic 60Hz world simulation decoupled from rendering.
#[derive(Debug)]
pub struct WorldSim {
    pub(super) db: GameDatabase,
    pub(super) tick: u64,
    pub(super) map_tick: u64,
    pub(super) map_entry_generation: u64,
    pub(super) overlay_cam_delta_px: (i32, i32),
    pub(super) overlay_last_cam_px: (i32, i32),
    pub(super) map_id: String,
    pub(super) active_map: Option<Box<MapDef>>,
    active_tile_canvas: Option<tile_copy::RuntimeTileCanvas>,
    pub(super) map_tile_revision: u64,
    pub(super) map_tile_copies: Vec<AppliedTileCopy>,
    map_tile_copy_provenance: tile_copy::TileCopyProvenance,
    pub(super) in_init_drain: bool,
    pub(super) current_era: Option<String>,
    pub(super) player_x_subpx: i32,
    pub(super) player_y_subpx: i32,
    pub(super) prev_player_x_subpx: i32,
    pub(super) prev_player_y_subpx: i32,
    pub(super) facing: Direction,
    pub(super) actors: Vec<ActorState>,
    pub(super) party: Vec<String>,
    pub(super) roster: Vec<String>,
    pub(super) followers: Vec<PartyFollower>,
    pub(super) trail: VecDeque<(i32, i32, Direction)>,
    pub(super) flags: BTreeMap<String, bool>,
    pub(super) vars: BTreeMap<String, u16>,
    opening_story: Option<endings::OpeningStory>,
    pub(super) inventory: BTreeMap<String, u16>,
    pub(super) gold: u32,
    pub(super) party_vitals: BTreeMap<String, PartyVitals>,
    pub(super) equipment: BTreeMap<String, EquipmentLoadout>,
    pub(super) custom_names: BTreeMap<String, String>,
    pub(super) vehicle_name_override: Option<String>,
    pub(super) active_music: Option<String>,
    pub(super) pre_battle_music: Option<String>,
    pub(super) music_volume_scale: f32,
    pub(super) music_volume_tween: Option<MusicVolumeTween>,
    pub(super) active_dialogue: Option<ActiveDialogue>,
    pub(super) active_choice: Option<ActiveChoice>,
    pub(super) active_choice_branches: Vec<Vec<ScriptOp>>,
    pub(super) active_shop: Option<ActiveShop>,
    pub(super) active_special_screen: Option<SpecialScreen>,
    pub(super) active_battle: Option<BattleState>,
    pub(super) active_game_over: Option<GameOverState>,
    pub(super) battle_mode: BattleMode,
    pub(super) pending_ops: VecDeque<ScriptOp>,
    pub(super) wait_ticks: u16,
    pub(super) active_move: Option<ActiveMove>,
    pub(super) camera_override: Option<CameraOverride>,
    pub(super) camera_pan: Option<CameraPanState>,
    pub(super) screen_effect: ScreenEffectState,
    pub(super) fade_tween: Option<FadeTween>,
    pub(super) queued_sfx: Vec<String>,
    pub(super) last_touched_actor: Option<String>,
    pub(super) latched_doorway_guards: BTreeSet<String>,
    pub(super) suppressed_exit_ids: BTreeSet<String>,
    pub(super) prev_move_x: i8,
    pub(super) prev_move_y: i8,
    pub(super) prev_input: InputFrame,
    pub(super) last_input: InputFrame,
    pub(super) parked_vehicles: BTreeMap<String, (i32, i32)>,
    pub(super) overworld_flight: Option<OverworldFlightState>,
    pub(super) wind_hazard: Option<WindHazardState>,
    pub(super) active_minigame: Option<ActiveMinigame>,
    pub(super) pre_minigame_music: Option<String>,
    pub(super) clear_count: u8,
    pub(super) unlocked_endings: Vec<String>,
    pub(super) active_ending: Option<ActiveEnding>,
    pub(super) pre_ending_music: Option<String>,
    pub(super) mod_state: kit_state::ModStateFile,
    pub(super) mod_runtime: Option<Box<crate::mod_runtime::PendulumModRuntime>>,
}

impl WorldSim {
    pub fn db(&self) -> &GameDatabase {
        &self.db
    }

    /// Applies authorized simulation commands committed by [`crate::PendulumModRuntime`].
    pub fn apply_mod_commands(
        &mut self,
        commands: &[kit_runtime::CommandEnvelope<crate::mod_runtime::PendulumModCommand>],
    ) {
        use crate::mod_runtime::PendulumModCommand;
        for env in commands {
            match &env.command {
                PendulumModCommand::QueueSfx { sfx_id } => {
                    self.queued_sfx.push(sfx_id.clone());
                }
                PendulumModCommand::GrantGold { amount } => {
                    self.gold = self.gold.saturating_add(*amount);
                }
                PendulumModCommand::GrantItem { item_id, count } => {
                    if *count > 0 && self.db.items.contains_key(item_id) {
                        let slot = self.inventory.entry(item_id.clone()).or_insert(0);
                        *slot = slot.saturating_add(*count).min(99);
                    }
                }
                PendulumModCommand::SetFlag { .. }
                | PendulumModCommand::SetVar { .. }
                | PendulumModCommand::EmitNotice { .. } => {}
            }
        }
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    /// Active 60Hz ticks elapsed since entering the current map (resets on map load,
    /// pauses during modal overlays, and persists across saves and hot reloads).
    pub fn map_tick_count(&self) -> u64 {
        self.map_tick
    }

    #[cfg(test)]
    pub(crate) fn force_test_battle_defeat(&mut self) {
        let enemy_id = self
            .db
            .enemies
            .keys()
            .next()
            .expect("pack has at least one enemy")
            .clone();
        let party_starts = vec![(self.player_x_subpx, self.player_y_subpx)];
        let mut battle = BattleState::start(
            "session_defeat_test",
            &[enemy_id],
            self.battle_mode,
            &self.party,
            &self.party_vitals,
            &self.equipment,
            &party_starts,
            self.facing,
            self.current_map(),
            &self.db,
        )
        .expect("start test battle");
        battle.phase = crate::battle::BattlePhase::Defeat;
        self.active_battle = Some(battle);
    }

    /// Returns the single animation clock tick for `palette`: active map ticks when
    /// `palette.reset_on_map_enter` is set, otherwise the global simulation tick.
    pub fn palette_tick_for(&self, palette: Option<&pendulum_schema::PaletteDef>) -> u64 {
        if palette.is_some_and(|p| p.reset_on_map_enter) {
            self.map_tick
        } else {
            self.tick
        }
    }

    /// Returns `true` when the active map or any live rendered sprite on it uses a
    /// palette whose keyframes reset on map entry (`reset_on_map_enter`).
    pub(super) fn current_map_uses_map_clock(&self) -> bool {
        let palette_uses_map_clock = |palette_id: Option<&str>| {
            palette_id
                .and_then(|id| self.db.palettes.get(id))
                .is_some_and(|palette| palette.reset_on_map_enter)
        };
        let sprite_uses_map_clock = |sprite_id: &str| {
            self.db
                .sprite_anims
                .get(sprite_id)
                .is_some_and(|anim| palette_uses_map_clock(anim.palette.as_deref()))
        };
        if palette_uses_map_clock(self.current_map().palette.as_deref())
            || self
                .current_map()
                .layers
                .iter()
                .any(|l| l.overlay.as_ref().is_some_and(|o| o.reset_on_map_enter))
        {
            return true;
        }
        let leader_sprite = self
            .party
            .first()
            .and_then(|id| self.db.characters.get(id))
            .map(|c| c.sprite.as_str())
            .unwrap_or("sprites/hero");
        if sprite_uses_map_clock(leader_sprite)
            || self
                .followers
                .iter()
                .any(|f| sprite_uses_map_clock(&f.sprite))
            || self.actors.iter().any(|a| sprite_uses_map_clock(&a.sprite))
        {
            return true;
        }
        self.active_battle.as_ref().is_some_and(|battle| {
            battle
                .party
                .iter()
                .chain(&battle.enemies)
                .any(|c| sprite_uses_map_clock(&c.sprite))
        })
    }

    pub fn current_map(&self) -> &MapDef {
        self.active_map.as_deref().unwrap_or_else(|| {
            self.db
                .maps
                .get(&self.map_id)
                .expect("active map is always valid")
        })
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

    pub fn roster(&self) -> &[String] {
        &self.roster
    }

    pub fn followers(&self) -> &[PartyFollower] {
        &self.followers
    }

    pub fn gold(&self) -> u32 {
        self.gold
    }

    pub fn party_vitals(&self, character_id: &str) -> Option<&PartyVitals> {
        self.party_vitals.get(character_id)
    }

    pub fn equipment(&self, character_id: &str) -> EquipmentLoadout {
        self.equipment
            .get(character_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn active_shop(&self) -> Option<&ActiveShop> {
        self.active_shop.as_ref()
    }

    pub fn active_battle(&self) -> Option<&BattleState> {
        self.active_battle.as_ref()
    }

    pub fn active_hdma(&self) -> Option<&pendulum_schema::HdmaEffectConfig> {
        let candidate = self
            .active_battle
            .as_ref()
            .and_then(|battle| battle.hdma_override.as_ref())
            .or_else(|| self.current_map().hdma.as_ref());
        candidate.filter(|cfg| cfg.preset != pendulum_schema::HdmaPreset::None)
    }

    pub fn battle_mode(&self) -> BattleMode {
        self.battle_mode
    }

    pub fn set_battle_mode(&mut self, mode: BattleMode) {
        self.battle_mode = mode;
        if let Some(battle) = &mut self.active_battle {
            battle.mode = mode;
        }
    }

    pub fn active_music(&self) -> Option<&str> {
        self.active_music.as_deref()
    }

    /// Script-driven linear music volume multiplier in `0.0..=1.0` (`0xEB` volume ramp).
    pub fn music_volume_scale(&self) -> f32 {
        self.music_volume_scale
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

    pub fn active_dialogue(&self) -> Option<&ActiveDialogue> {
        self.active_dialogue.as_ref()
    }

    pub fn active_choice(&self) -> Option<&ActiveChoice> {
        self.active_choice.as_ref()
    }

    pub fn current_era(&self) -> Option<&str> {
        self.current_era.as_deref()
    }

    pub fn current_era_def(&self) -> Option<&EraDef> {
        self.current_era
            .as_deref()
            .and_then(|id| self.db.eras.get(id))
    }

    pub fn is_era_unlocked(&self, era_id: &str) -> bool {
        self.db.eras.get(era_id).is_some_and(|era| {
            era.unlock_flag
                .as_deref()
                .is_none_or(|flag| self.flag(flag))
        })
    }

    pub fn unlocked_eras(&self) -> Vec<(&str, &EraDef)> {
        let mut unlocked: Vec<(&str, &EraDef)> = self
            .db
            .eras
            .iter()
            .filter(|(id, _)| self.is_era_unlocked(id))
            .map(|(id, era)| (id.as_str(), era))
            .collect();
        unlocked.sort_by(|(id_a, era_a), (id_b, era_b)| {
            era_a
                .sort_order
                .cmp(&era_b.sort_order)
                .then_with(|| id_a.cmp(id_b))
        });
        unlocked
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
        self.active_battle.is_some()
            || self.active_ending.is_some()
            || self.active_minigame.is_some()
            || self.active_choice.is_some()
            || self.active_dialogue.is_some()
            || self.active_shop.is_some()
            || self.active_special_screen.is_some()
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

    /// Advances the deterministic world simulation by one 60Hz tick.
    pub fn tick(&mut self, input: InputFrame) {
        let prev_x = self.prev_move_x;
        let prev_y = self.prev_move_y;
        self.prev_move_x = input.move_x;
        self.prev_move_y = input.move_y;
        self.prev_input = self.last_input;
        self.last_input = input;

        self.tick += 1;
        self.snapshot_prev_positions();
        self.step_screen_shake();
        self.step_music_volume_tween();

        if self.active_game_over.is_some() {
            return;
        }

        if self.active_ending.is_some() {
            self.tick_ending(input);
            return;
        }

        if let Some(mut battle) = self.active_battle.take() {
            let mut rt = self.mod_runtime.take();
            let outcome = battle.tick_battle_with_runtime(
                input,
                prev_x,
                prev_y,
                &self.db,
                &mut self.inventory,
                &mut self.queued_sfx,
                rt.as_deref_mut(),
            );
            if let Some(mut runtime) = rt {
                if runtime.commit_commands(Some(self)).is_err() {
                    runtime.clear_pending_commands();
                }
                self.mod_runtime = Some(runtime);
            }
            match outcome {
                BattleTickOutcome::Ongoing => {
                    if let Some(track) = battle.phase_music_override.take() {
                        self.active_music = Some(track);
                    }
                    if let Some((intensity, ticks)) = battle.phase_shake_request.take() {
                        self.trigger_screen_shake(intensity, ticks);
                    }
                    self.active_battle = Some(battle);
                }
                BattleTickOutcome::FinishedVictory(rewards) => {
                    self.apply_battle_victory(&battle, &rewards);
                    self.active_music = self.pre_battle_music.take();
                    self.drain_script_queue();
                }
                BattleTickOutcome::FinishedFled => {
                    self.pending_ops.clear();
                    self.apply_battle_flee(&battle);
                }
                BattleTickOutcome::FinishedDefeat => {
                    // Re-entry can enqueue a fresh init handler, including a retry.
                    self.pending_ops.clear();
                    self.apply_battle_defeat(&battle);
                }
            }
            return;
        }

        if self.active_shop.is_some() || self.tick_special_screen(input) {
            return;
        }

        if self.tick_active_minigame(input) {
            return;
        }

        let entry_gen = self.map_entry_generation;
        self.step_active_map_tick(input, prev_y);
        if self.map_entry_generation == entry_gen {
            self.accumulate_overlay_camera_delta();
        }
        self.step_field_mod_runtime();
    }

    fn step_active_map_tick(&mut self, input: InputFrame, prev_y: i8) {
        self.map_tick = self.map_tick.saturating_add(1);

        if self.tick_active_choice(input, prev_y) {
            return;
        }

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

        if self.tick_overworld_flight(input) {
            return;
        }

        let bumped_actor = self.apply_movement(input.move_x, input.move_y);

        if self.prev_player_y_subpx != self.player_y_subpx {
            let scale = i32::from(self.current_map().tile_size) * SUBPIXELS_PER_PIXEL;
            let row = self.player_y_subpx / scale;
            if row != self.prev_player_y_subpx / scale
                && let Some(script) = self.current_map().script.clone()
                && self.enqueue_handler(
                    Some(&script),
                    ScriptHandlerKind::EnterRow(row as u16),
                    &self.map_id.clone(),
                )
                && self.drain_script_queue()
            {
                return;
            }
        }

        if input.confirm_pressed {
            let activated = self.try_activate_in_front() || self.try_board_overworld_vehicle();
            if activated {
                self.drain_script_queue();
            } else if !self.tick_wind_hazard() {
                self.check_map_exits(true);
            }
        } else if !self.try_touch_contact(bumped_actor) && !self.tick_wind_hazard() {
            self.check_map_exits(false);
        }
    }

    pub fn enter_map(&mut self, map_id: &str, spawn_id: Option<&str>) -> Result<(), SimError> {
        self.enter_map_with_era(map_id, spawn_id, None)
    }

    pub(super) fn enter_map_with_era(
        &mut self,
        map_id: &str,
        spawn_id: Option<&str>,
        era_override: Option<String>,
    ) -> Result<(), SimError> {
        self.enter_map_inner(map_id, spawn_id, era_override, false)
    }

    fn enter_map_inner(
        &mut self,
        map_id: &str,
        spawn_id: Option<&str>,
        era_override: Option<String>,
        new_game: bool,
    ) -> Result<(), SimError> {
        let map = self
            .db
            .maps
            .get(map_id)
            .ok_or_else(|| SimError::UnknownMap(map_id.to_string()))?
            .clone();

        let tile_px = i32::from(map.tile_size);
        let (player_x_subpx, player_y_subpx, facing) = resolve_map_spawn(&map, spawn_id);

        self.pending_ops.clear();
        self.active_dialogue = None;
        self.active_choice = None;
        self.active_choice_branches.clear();
        self.active_shop = None;
        self.active_special_screen = None;
        self.active_battle = None;
        self.pre_battle_music = None;
        self.active_minigame = None;
        self.pre_minigame_music = None;
        self.wait_ticks = 0;
        self.active_move = None;
        self.camera_override = None;
        self.camera_pan = None;
        self.fade_tween = None;
        self.screen_effect = ScreenEffectState::default();
        self.last_touched_actor = None;
        self.latched_doorway_guards.clear();
        self.suppressed_exit_ids.clear();
        self.reset_active_map_tiles();
        self.map_tick = 0;
        self.map_entry_generation = self.map_entry_generation.wrapping_add(1);
        self.overlay_cam_delta_px = (0, 0);
        self.in_init_drain = false;

        self.map_id = map.id.clone();
        if let Some(era_id) = era_override.or_else(|| map.era.clone()) {
            self.current_era = Some(era_id);
        }
        self.player_x_subpx = player_x_subpx;
        self.player_y_subpx = player_y_subpx;
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        self.facing = facing;
        self.capture_suppressed_exits_at_player();
        self.active_music = map.music.clone();
        self.reset_music_volume();
        self.rebuild_followers_snapped();
        self.actors = map
            .actors
            .iter()
            .map(|a| ActorState::from_spawn(a, tile_px))
            .collect();

        self.sync_overworld_flight_for_current_map();
        self.init_wind_hazard_for_current_map();

        // Retail Bank $7F:0200..$7F:02FF (`rom_7f02_*`) is per-map local scratch RAM cleared
        // on every room load (`$C0:5684`) before `init` runs.
        self.vars.retain(|k, _| !k.starts_with("rom_7f02_"));
        let seed_story = self.drain_map_entry_handlers(map.script.as_deref(), &map.id, new_game);
        // New Game+ takes only the flags and variables from fresh startup.
        // The cleared save supplies the wallet, inventory and progression.
        if seed_story {
            self.opening_story = Some(endings::OpeningStory {
                flags: self.flags.clone(),
                vars: self.vars.clone(),
            });
        }
        self.overlay_last_cam_px = self.logical_camera_top_left_px();
        self.dispatch_map_enter_hook();
        Ok(())
    }

    pub(super) fn snapshot_prev_positions(&mut self) {
        self.prev_player_x_subpx = self.player_x_subpx;
        self.prev_player_y_subpx = self.player_y_subpx;
        self.snapshot_prev_flight();
        self.snapshot_prev_minigame();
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

        let left = x_subpx.saturating_sub(half_box);
        let right = x_subpx.saturating_add(half_box);
        let top = y_subpx.saturating_sub(half_box);
        let bottom = y_subpx.saturating_add(half_box);
        let corners = [(left, top), (right, top), (left, bottom), (right, bottom)];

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

    pub(super) fn has_handler(
        &self,
        script_id: Option<&str>,
        kind: &ScriptHandlerKind,
        target: &str,
    ) -> bool {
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
            })
            .or_else(|| self.find_facing_solid_door_trigger(&map, script_id, tile_subpx));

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

    pub(super) fn enqueue_handler(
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

    pub(super) fn capture_suppressed_exits_at_player(&mut self) {
        let map = self.current_map();
        let tile_subpx = i32::from(map.tile_size) * SUBPIXELS_PER_PIXEL;
        let tx = (self.player_x_subpx / tile_subpx).max(0) as u16;
        let ty = (self.player_y_subpx / tile_subpx).max(0) as u16;
        self.suppressed_exit_ids = map
            .exits
            .iter()
            .filter(|exit| {
                tx >= exit.tile_x
                    && tx < exit.tile_x.saturating_add(exit.width)
                    && ty >= exit.tile_y
                    && ty < exit.tile_y.saturating_add(exit.height)
            })
            .map(|exit| exit.id.clone())
            .collect();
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

    pub(super) fn rebuild_followers_snapped(&mut self) {
        self.trail.clear();
        self.followers = self
            .party
            .iter()
            .skip(1)
            .map(|id| self.make_follower(id, self.player_x_subpx, self.player_y_subpx, self.facing))
            .collect();
    }

    pub(super) fn sync_followers_after_party_change(&mut self) {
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

    // At first control the records at $7E:2600 already include future recruits.
    // Only the roster determines who has joined and receives equipment.
    fn seed_missing_vitals(&mut self) {
        for (id, def) in &self.db.characters {
            self.party_vitals
                .entry(id.clone())
                .or_insert_with(|| compute_party_vitals(def, None));
        }
    }

    pub(super) fn ensure_party_vitals(&mut self, character_id: &str) {
        if let Some(def) = self.db.characters.get(character_id) {
            let existing = self.party_vitals.get(character_id).cloned();
            let computed = compute_party_vitals(def, existing.as_ref());
            self.party_vitals.insert(character_id.to_string(), computed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::sim::types::tile_center_subpx;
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
                ..InputFrame::default()
            });
        }

        // Talk to the clockmaker (first greeting grants the brass key and sets flag).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let first = sim
            .active_dialogue()
            .expect("clockmaker greeting dialogue should open");
        assert_eq!(first.dialogue_id, "clockmaker.greeting");

        // Confirm dialogue to resume script.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_none());
        assert!(sim.flag("met_clockmaker"));
        assert_eq!(sim.item_count("item.brass_key"), 1);

        // Talk again to verify conditional branch.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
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
                ..InputFrame::default()
            });
        }
        for _ in 0..32 {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        for _ in 0..120 {
            if sim.current_map().id == "fairground_plaza" {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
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
                ..InputFrame::default()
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
                ..InputFrame::default()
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
                ..InputFrame::default()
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
        use pendulum_schema::{ActorSpawn, DialogueEntry, MapKind, MapSpawn, SpawnAnchor};

        use crate::script::ScriptProgram;

        let map = MapDef {
            id: "arena".to_string(),
            name: "Arena".to_string(),
            width: 8,
            height: 6,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: Some("arena".to_string()),
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 8 * 6],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "right".to_string(),
                anchor: SpawnAnchor::Center,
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
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue,
            maps,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot arena sim");

        // Walk east into the solid sentry until contact fires its touch handler.
        for _ in 0..30 {
            if sim.active_dialogue().is_some() {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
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
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_none());

        // Releasing movement clears contact so pushing into the sentry again re-triggers touch.
        sim.tick(InputFrame::default());
        sim.tick(InputFrame {
            move_x: 1,
            ..InputFrame::default()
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
                ..InputFrame::default()
            });
        }
        assert!(sim.active_dialogue().is_none());
        assert!(sim.player_pos_px().0 > 4.0 * 16.0);
    }

    #[test]
    fn defeat_discards_only_the_lost_battles_continuation() {
        use crate::{ScriptProgram, battle::BattlePhase};

        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let mut db = ContentStack::mount([pack])
            .unwrap()
            .load_database()
            .unwrap();
        let map = db.maps.get_mut(&db.entry_map).unwrap();
        let actor = &mut map.actors[0];
        actor.tile_x = 4;
        actor.tile_y = 4;
        db.scripts.insert(
            map.script.clone().unwrap(),
            ScriptProgram::parse(&format!(
                r#"handler init("{}") {{
                    camera_scroll(0, 0, 0)
                    start_field_battle("retry", "{}", "enemy.clockwork_beetle", 5, removed_slots="mask")
                    add_var("returns", 1)
                }}"#, map.id, actor.id
            )).unwrap(),
        );
        let mut sim = WorldSim::new(db).unwrap();
        sim.set_var_value("mask", 7);
        let confirm = InputFrame {
            confirm_pressed: true,
            ..Default::default()
        };
        sim.active_battle.as_mut().unwrap().phase = BattlePhase::Defeat;
        sim.tick(confirm);
        assert!(sim.is_game_over());
        assert_eq!(sim.var("mask"), 7);
        assert_eq!(sim.var("returns"), 0);

        // Retrying after game over re-runs init. The new battle owns the new queue.
        sim.retry_after_game_over().expect("retry after game over");
        assert!(!sim.is_game_over());
        sim.active_battle.as_mut().unwrap().phase = BattlePhase::Victory {
            rewards: Default::default(),
            ticks_elapsed: 0,
        };
        sim.tick(confirm);
        assert_eq!(sim.var("mask"), 1 << 5);
        assert_eq!(sim.var("returns"), 1);
    }

    #[test]
    fn sandbox_seamless_atb_battle_runs_on_map_uses_aoe_tech_awards_loot_and_resumes_script() {
        use crate::battle::BattlePhase;

        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");

        sim.enter_map("fairground_plaza", Some("from_square"))
            .expect("enter fairground");

        // Trigger welcome pan, confirm, reset, then recruit Mina to gain party follower + 2 Tonics.
        for _ in 0..40 {
            if sim.is_script_busy() {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        for _ in 0..35 {
            if sim.active_dialogue().is_some() {
                break;
            }
            sim.tick(InputFrame::default());
        }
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

        for _ in 0..70 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..40 {
            if !sim.is_script_busy() {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.party(), &["hero.traveler", "hero.tinkerer"]);
        assert_eq!(sim.item_count("item.tonic"), 2);

        // Walk east to beetle column (tile x = 14) then south to bump beetle_patrol at (14, 10).
        for _ in 0..80 {
            if sim.player_pos_px().0 >= 14.25 * 16.0 {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        for _ in 0..60 {
            if sim.active_dialogue().is_some() {
                break;
            }
            sim.tick(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            });
        }
        assert_eq!(
            sim.active_dialogue()
                .expect("ambush dialogue opens on contact")
                .dialogue_id,
            "beetle.ambush"
        );

        // Confirm ambush -> battle starts seamlessly right on fairground_plaza.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "fairground_plaza");
        assert_eq!(sim.active_music(), Some("battle_theme"));
        let initial_battle = sim.active_battle().expect("battle started seamlessly");
        assert_eq!(initial_battle.party.len(), 2);
        assert_eq!(initial_battle.enemies.len(), 2);

        // Drive ATB turns casting AoE Techs (Whirlwind / Spark Bolt) until Victory.
        let mut saw_aoe_popups = false;
        for _ in 0..400 {
            let Some(battle) = sim.active_battle() else {
                break;
            };
            if matches!(battle.phase, BattlePhase::Victory { .. }) {
                break;
            }
            if battle.popups.len() >= 2 {
                saw_aoe_popups = true;
            }
            if !matches!(battle.phase, BattlePhase::Active) {
                sim.tick(InputFrame::default());
                continue;
            }
            match &battle.menu {
                Some(crate::battle::BattleMenuFocus::Command { selected: 0 }) => {
                    sim.tick(InputFrame {
                        move_y: 1,
                        ..InputFrame::default()
                    });
                }
                Some(
                    crate::battle::BattleMenuFocus::Command { .. }
                    | crate::battle::BattleMenuFocus::TechSelect { .. }
                    | crate::battle::BattleMenuFocus::TargetEnemy { .. },
                ) => {
                    sim.tick(InputFrame {
                        confirm_pressed: true,
                        ..InputFrame::default()
                    });
                }
                _ => {
                    sim.tick(InputFrame::default());
                }
            }
        }
        assert!(saw_aoe_popups, "AoE tech should spawn popups on both foes");

        let rewards = match &sim.active_battle().expect("victory state").phase {
            BattlePhase::Victory { rewards, .. } => rewards.clone(),
            other => panic!("expected BattlePhase::Victory, got {other:?}"),
        };
        assert_eq!(rewards.exp, 24);
        assert_eq!(rewards.gold, 50);
        assert_eq!(rewards.tech_points, 4);
        assert_eq!(rewards.level_ups.len(), 2);

        // Confirm victory -> resumes script, hides patrol, sets flag, opens victory line, restores music.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_battle().is_none());
        assert_eq!(sim.active_music(), Some("fairground_theme"));
        assert!(sim.flag("beetle_cleared"));
        assert_eq!(sim.gold(), 50);
        let patrol = sim
            .actors()
            .iter()
            .find(|a| a.id == "beetle_patrol")
            .expect("beetle patrol actor");
        assert!(!patrol.visible);
        assert_eq!(
            sim.active_dialogue()
                .expect("post-battle victory line")
                .dialogue_id,
            "beetle.victory"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.active_dialogue().is_none());

        // Check vitals progression and save/restore roundtrip into a fresh WorldSim.
        assert_eq!(
            sim.party_vitals("hero.traveler")
                .expect("rowan vitals")
                .level,
            2
        );
        assert_eq!(
            sim.party_vitals("hero.tinkerer")
                .expect("mina vitals")
                .level,
            2
        );
        let save_json = serde_json::to_string(&sim.to_save_data()).expect("serialize save");
        let parsed: SaveData = serde_json::from_str(&save_json).expect("deserialize save");
        let mut restored = WorldSim::new(db).expect("boot fresh sim");
        restored.restore_save(&parsed).expect("restore battle save");
        assert_eq!(restored.gold(), 50);
        assert!(restored.flag("beetle_cleared"));
        assert_eq!(
            restored
                .party_vitals("hero.traveler")
                .expect("restored vitals")
                .level,
            2
        );
        let restored_patrol = restored
            .actors()
            .iter()
            .find(|a| a.id == "beetle_patrol")
            .expect("patrol on restored map");
        assert!(!restored_patrol.visible);
    }

    #[test]
    fn sandbox_warden_stays_hidden_after_reentering_clockwork_square_and_loading_save() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");

        // Walk west to column x=8, then south to stand north of warden at (8, 12).
        for _ in 0..80 {
            if sim.player_pos_px().0 <= 8.5 * 16.0 {
                break;
            }
            sim.tick(InputFrame {
                move_x: -1,
                ..InputFrame::default()
            });
        }
        for _ in 0..40 {
            sim.tick(InputFrame {
                move_y: 1,
                ..InputFrame::default()
            });
        }

        // Recruit Kael.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue()
                .expect("warden join dialogue")
                .dialogue_id,
            "warden.join"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("warden_joined"));
        assert!(sim.party().iter().any(|id| id == "hero.warden"));
        assert!(
            !sim.actors()
                .iter()
                .find(|a| a.id == "warden")
                .expect("warden actor")
                .visible
        );

        let save = sim.to_save_data();

        // Leave to fairground_plaza and return to clockwork_square: warden must remain hidden.
        sim.enter_map("fairground_plaza", None)
            .expect("enter fairground");
        sim.enter_map("clockwork_square", Some("from_fairground"))
            .expect("reenter clockwork_square");
        assert!(
            !sim.actors()
                .iter()
                .find(|a| a.id == "warden")
                .expect("warden actor after reentry")
                .visible
        );

        // Restoring save on clockwork_square must also keep warden hidden.
        let mut reloaded = WorldSim::new(db).expect("boot second sim");
        reloaded.restore_save(&save).expect("restore save");
        assert!(
            !reloaded
                .actors()
                .iter()
                .find(|a| a.id == "warden")
                .expect("warden actor after save restore")
                .visible
        );
    }

    #[test]
    fn sandbox_sentinel_multipart_boss_combo_and_tp_learning_flow() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sandbox sim");

        // Prepare 3-hero active party in Fairground Plaza via SaveData.
        let mut save = sim.to_save_data();
        save.map_id = "fairground_plaza".to_string();
        save.player_x_subpx = tile_center_subpx(18, 16);
        save.player_y_subpx = tile_center_subpx(11, 16);
        save.facing = Direction::Down;
        save.party = vec![
            "hero.traveler".to_string(),
            "hero.tinkerer".to_string(),
            "hero.warden".to_string(),
        ];
        save.roster = save.party.clone();
        sim.restore_save(&save).expect("restore near sentinel");
        assert_eq!(
            sim.active_party_combo_techs(),
            vec![
                "tech.bulwark_surge",
                "tech.pendulum_convergence",
                "tech.volt_cyclone"
            ]
        );

        // Activate Chronos Sentinel at (18, 12).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("challenge line").dialogue_id,
            "sentinel.challenge"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let battle = sim.active_battle().expect("sentinel boss started");
        assert_eq!(battle.enemies.len(), 3);
        assert_eq!(battle.enemies[1].name, "Chronos Sentinel");

        // Hold turns in Command until all 3 heroes reach ATB_MAX, then unleash Pendulum Convergence.
        let mut saw_combo = false;
        for _ in 0..1_200 {
            let Some(battle) = sim.active_battle() else {
                break;
            };
            match &battle.phase {
                crate::battle::BattlePhase::ActionAnim { label, .. } => {
                    if label == "Pendulum Convergence" {
                        saw_combo = true;
                    }
                    sim.tick(InputFrame::default());
                }
                crate::battle::BattlePhase::Victory { .. } => {
                    sim.tick(InputFrame {
                        confirm_pressed: true,
                        ..InputFrame::default()
                    });
                    break;
                }
                crate::battle::BattlePhase::Active => match &battle.menu {
                    Some(crate::battle::BattleMenuFocus::Command { selected }) => {
                        let ready_for_combo = battle.active_turn_party_idx.is_some_and(|p| {
                            battle.can_cast_tech(p, "tech.pendulum_convergence", sim.db())
                        });
                        if ready_for_combo {
                            if *selected == 1 {
                                sim.tick(InputFrame {
                                    confirm_pressed: true,
                                    ..InputFrame::default()
                                });
                            } else {
                                sim.tick(InputFrame {
                                    move_y: 1,
                                    ..InputFrame::default()
                                });
                            }
                        } else {
                            sim.tick(InputFrame::default());
                        }
                    }
                    Some(crate::battle::BattleMenuFocus::TechSelect { selected }) => {
                        let p_idx = battle.active_turn_party_idx.unwrap_or(0);
                        let list = battle.selectable_techs(p_idx, sim.db());
                        let target_pos = list
                            .iter()
                            .position(|t| t == "tech.pendulum_convergence")
                            .unwrap_or(0);
                        if *selected == target_pos {
                            sim.tick(InputFrame {
                                confirm_pressed: true,
                                ..InputFrame::default()
                            });
                        } else {
                            sim.tick(InputFrame {
                                move_y: 1,
                                ..InputFrame::default()
                            });
                        }
                    }
                    Some(crate::battle::BattleMenuFocus::TargetEnemy {
                        selected_enemy, ..
                    }) => {
                        if battle
                            .enemies
                            .get(*selected_enemy)
                            .is_some_and(|e| e.def_id == "enemy.sentinel_core" && e.is_alive())
                            || !battle
                                .enemies
                                .iter()
                                .any(|e| e.def_id == "enemy.sentinel_core" && e.is_alive())
                        {
                            sim.tick(InputFrame {
                                confirm_pressed: true,
                                ..InputFrame::default()
                            });
                        } else {
                            sim.tick(InputFrame {
                                move_y: 1,
                                ..InputFrame::default()
                            });
                        }
                    }
                    _ => sim.tick(InputFrame::default()),
                },
                _ => sim.tick(InputFrame::default()),
            }
        }
        assert!(
            saw_combo,
            "battle should execute Pendulum Convergence combo"
        );

        assert!(
            sim.active_battle().is_none(),
            "sentinel battle should conclude"
        );
        assert!(sim.flag("sentinel_cleared"));
        assert_eq!(
            sim.active_dialogue().expect("victory line").dialogue_id,
            "sentinel.victory"
        );
        assert!(sim.item_count("item.panacea") >= 1);
        assert!(
            sim.character_techs("hero.traveler")
                .iter()
                .any(|t| t == "tech.chrono_slash")
        );
        assert!(
            sim.character_techs("hero.tinkerer")
                .iter()
                .any(|t| t == "tech.stasis_field")
        );
        assert!(
            sim.character_techs("hero.warden")
                .iter()
                .any(|t| t == "tech.aegis_ward")
        );
        assert!(
            !sim.actors()
                .iter()
                .find(|a| a.id == "sentinel_guardian")
                .expect("sentinel actor")
                .visible
        );

        let cleared_save = sim.to_save_data();
        let mut reloaded = WorldSim::new(db).expect("boot reload");
        reloaded
            .restore_save(&cleared_save)
            .expect("restore cleared save");
        assert!(
            reloaded
                .character_techs("hero.traveler")
                .iter()
                .any(|t| t == "tech.chrono_slash")
        );
        assert!(
            !reloaded
                .actors()
                .iter()
                .find(|a| a.id == "sentinel_guardian")
                .expect("sentinel actor after save restore")
                .visible
        );
    }

    #[test]
    fn sandbox_chronokeeper_choices_era_travel_tokens_shake_and_save_roundtrip() {
        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir]).expect("mount sandbox pack");
        let db = stack.load_database().expect("load sandbox db");

        let mut sim = WorldSim::new(db.clone()).expect("boot sandbox sim");
        assert_eq!(sim.current_era(), Some("era.clockwork_present"));
        assert_eq!(
            sim.unlocked_eras()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec!["era.clockwork_present"]
        );

        // Walk right to tile 18 center (296 px), then up toward Chronokeeper at (18, 4).
        for _ in 0..80 {
            if sim.player_pos_px().0 >= 295.0 {
                break;
            }
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        for _ in 0..80 {
            if sim.player_pos_px().1 <= 89.0 {
                break;
            }
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        let menu = sim.active_choice().expect("chronokeeper choice opens");
        assert_eq!(menu.speaker.as_deref(), Some("Chronokeeper"));
        assert!(
            menu.lines[0].contains("Rowan")
                && menu.lines[0].contains("1000 C.E. — Clockwork Present"),
            "expected leader/era tokens resolved: {:?}",
            menu.lines
        );
        assert!(menu.lines[1].contains("0 GP"), "{:?}", menu.lines);
        assert_eq!(menu.options[2], "Stay in 1000 C.E. — Clockwork Present");
        assert!(sim.is_script_busy());

        // Select option 0 ("Rest at inn") with 0 GP -> shows broke message.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("broke dialogue").dialogue_id,
            "chronokeeper.broke"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(!sim.is_script_busy());

        // Locked portal option ("Time-step to 2300 C.E.") reports rift locked.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_choice().expect("choice").selected, 1);
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("locked dialogue").dialogue_id,
            "chronokeeper.rift_locked"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        // Grant gold, lower party HP/MP, unlock portal_activated via save restore, and re-test both paths.
        let mut save = sim.to_save_data();
        save.gold = 25;
        save.flags.insert("portal_activated".to_string(), true);
        if let Some(vitals) = save.party_vitals.get_mut("hero.traveler") {
            vitals.hp = 12;
            vitals.mp = 2;
        }
        sim.restore_save(&save).expect("restore prepared save");
        assert_eq!(
            sim.unlocked_eras()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec!["era.clockwork_present", "era.aether_horizon"]
        );

        // Talk to chronokeeper and pick inn rest (option 0): deducts 10 GP, applies warm fade tint, heals full.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.gold(), 15);
        assert_eq!(sim.screen_effect().fade_color, [255, 250, 220]);
        for _ in 0..32 {
            sim.tick(InputFrame::default());
        }
        let rested = sim.active_dialogue().expect("rested dialogue");
        assert_eq!(rested.dialogue_id, "chronokeeper.rested");
        let traveler_vitals = sim.party_vitals("hero.traveler").expect("traveler vitals");
        assert_eq!(traveler_vitals.hp, traveler_vitals.max_hp);
        assert_eq!(traveler_vitals.mp, traveler_vitals.max_mp);
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        // Now test wrap Up -> option 2, Cancel stays at last option, Down wraps to 0, release + Down -> option 1 ("Time-step").
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            cancel_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_choice().expect("cancel selects last").selected,
            2
        );
        sim.tick(InputFrame::default());
        sim.tick(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_choice().expect("wrapped to first").selected, 0);
        sim.tick(InputFrame {
            move_y: -1,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_choice().expect("wrapped up").selected, 2);
        sim.tick(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_choice().expect("reversal to first").selected, 0);
        sim.tick(InputFrame::default());
        sim.tick(InputFrame {
            move_y: 1,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_choice().expect("option 1").selected, 1);
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue()
                .expect("rift jump dialogue")
                .dialogue_id,
            "chronokeeper.rift_jump"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(
            sim.screen_effect().shake_offset_x_px.abs() > 0.1,
            "expected non-zero shake offset when resonance starts"
        );
        for _ in 0..40 {
            sim.tick(InputFrame::default());
            if sim.current_map().id == "clockwork_overworld" {
                break;
            }
        }
        assert_eq!(sim.current_map().id, "clockwork_overworld");
        assert_eq!(sim.current_era(), Some("era.aether_horizon"));
        assert!((sim.player_pos_px().0 - 392.0).abs() < 1.0);
        assert!((sim.player_pos_px().1 - 248.0).abs() < 1.0);

        // Save/restore round-trip preserves active era override even when overworld map defaults to present era.
        let horizon_save = sim.to_save_data();
        assert_eq!(
            horizon_save.current_era.as_deref(),
            Some("era.aether_horizon")
        );
        let mut reloaded = WorldSim::new(db).expect("boot reload");
        reloaded
            .restore_save(&horizon_save)
            .expect("restore horizon save");
        assert_eq!(reloaded.current_era(), Some("era.aether_horizon"));

        let mut bad_save = horizon_save;
        bad_save.current_era = Some("era.missing".to_string());
        assert!(matches!(
            reloaded.restore_save(&bad_save),
            Err(SimError::UnknownEra(era)) if era == "era.missing"
        ));
    }

    #[test]
    fn script_economy_leader_swap_stop_music_and_shake_decay_behave_deterministically() {
        use pendulum_schema::{
            ActorSpawn, CharacterDef, CharacterStats, DialogueEntry, ItemDef, ItemKind, MapKind,
            MapSpawn, SpawnAnchor,
        };

        use crate::script::ScriptProgram;

        let make_hero = |name: &str| CharacterDef {
            name: name.to_string(),
            sprite: name.to_lowercase(),
            portrait: None,
            level: 1,
            base_stats: CharacterStats {
                hp: 80,
                mp: 12,
                power: 10,
                speed: 10,
                magic: 8,
                defense: 8,
                magic_defense: 8,
            },
            hit: 0,
            evade: 0,
            starting_techs: Vec::new(),
            learnable_techs: Vec::new(),
            starting_equipment: Vec::new(),
            growth: None,
            exp_to_next: Vec::new(),
        };

        let mut characters = BTreeMap::new();
        characters.insert("pc_0".to_string(), make_hero("Alpha"));
        characters.insert("pc_1".to_string(), make_hero("Beta"));
        characters.insert("pc_2".to_string(), make_hero("Gamma"));
        characters.insert("pc_3".to_string(), make_hero("Delta"));

        let mut items = BTreeMap::new();
        items.insert(
            "item.token".to_string(),
            ItemDef {
                name: "Token".to_string(),
                kind: ItemKind::KeyItem,
                ..ItemDef::default()
            },
        );

        let mut dialogue = BTreeMap::new();
        dialogue.insert(
            "roster.summary".to_string(),
            DialogueEntry {
                speaker: None,
                portrait: None,
                lines: vec![
                    "{leader}/{member1}/{member2}/{pc3}".to_string(),
                    "Vehicle={vehicle}".to_string(),
                ],
            },
        );

        let map = MapDef {
            id: "stage".to_string(),
            name: "Stage".to_string(),
            width: 8,
            height: 6,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: Some("stage_bgm".to_string()),
            script: Some("stage".to_string()),
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 8 * 6],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "right".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: vec![ActorSpawn {
                id: "console".to_string(),
                name: "Console".to_string(),
                sprite: "console".to_string(),
                tile_x: 3,
                tile_y: 2,
                solid: true,
                tint: [200, 200, 200, 255],
            }],
        };
        let mut maps = BTreeMap::new();
        maps.insert("stage".to_string(), map);

        let script = ScriptProgram::parse(
            r#"
            handler activate("console") {
                add_party("pc_1")
                add_party("pc_2")
                add_party("pc_3")
                set_party_leader("pc_3")
                give_item("item.token", 3)
                take_item("item.token", 2)
                take_item("item.token", 5)
                give_gold(100)
                take_gold(35)
                stop_music()
                screen_shake(6, 5)
                say("roster.summary")
            }
            "#,
        )
        .expect("parse stage script");
        let mut scripts = BTreeMap::new();
        scripts.insert("stage".to_string(), script);

        let db = GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "stage".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items,
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue,
            maps,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot stage sim");
        assert_eq!(sim.active_music(), Some("stage_bgm"));

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        assert_eq!(sim.party(), &["pc_3", "pc_0", "pc_1"]);
        assert_eq!(sim.roster(), &["pc_0", "pc_1", "pc_2", "pc_3"]);
        assert_eq!(sim.followers().len(), 2);
        assert_eq!(sim.followers()[0].character_id, "pc_0");
        assert_eq!(sim.followers()[1].character_id, "pc_1");
        assert_eq!(sim.item_count("item.token"), 0);
        assert!(!sim.inventory().contains_key("item.token"));
        assert_eq!(sim.gold(), 65);
        assert_eq!(sim.active_music(), None);
        assert_eq!(sim.screen_effect().shake_ticks_remaining, 5);
        assert!(sim.screen_effect().shake_offset_x_px.abs() > 5.0);

        let dlg = sim.active_dialogue().expect("summary dialogue");
        assert_eq!(dlg.lines[0], "Delta/Alpha/Beta/Delta");
        assert_eq!(dlg.lines[1], "Vehicle=Craft");

        // Advance 5 ticks so screen shake decays back to zero while dialogue stays open.
        for _ in 0..5 {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.screen_effect().shake_ticks_remaining, 0);
        assert_eq!(sim.screen_effect().shake_offset_x_px, 0.0);
        assert_eq!(sim.screen_effect().shake_offset_y_px, 0.0);
        assert!(sim.active_dialogue().is_some());
    }

    #[test]
    fn scripted_travel_era_enforces_era_unlock_flag() {
        use crate::script::ScriptProgram;

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir]).expect("mount sandbox pack");
        let mut db = stack.load_database().expect("load sandbox db");
        db.scripts.insert(
            "clockwork_square".to_string(),
            ScriptProgram::parse(
                r#"
                handler activate("clockmaker") {
                    travel_era("era.aether_horizon")
                }
                "#,
            )
            .expect("parse direct travel_era script"),
        );

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(!sim.flag("portal_activated"));
        assert!(!sim.is_era_unlocked("era.aether_horizon"));
        assert_eq!(sim.current_era(), Some("era.clockwork_present"));

        // Confirm directly facing clockmaker at (12, 8) from default spawn (12, 10).
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "clockwork_square");
        assert_eq!(sim.current_era(), Some("era.clockwork_present"));
        assert!(sim.take_queued_sfx().iter().any(|s| s == "sfx.buzzer"));

        // Unlock portal_activated and retry: travel_era now succeeds.
        let mut save = sim.to_save_data();
        save.flags.insert("portal_activated".to_string(), true);
        sim.restore_save(&save).expect("restore unlocked save");
        assert!(sim.is_era_unlocked("era.aether_horizon"));

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "clockwork_overworld");
        assert_eq!(sim.current_era(), Some("era.aether_horizon"));
    }

    #[test]
    fn spawn_on_exit_suppresses_immediate_retrigger_until_clear_or_confirm() {
        use pendulum_schema::{
            CharacterDef, CharacterStats, MapDef, MapExit, MapKind, MapSpawn, SpawnAnchor,
        };

        let mut characters = BTreeMap::new();
        characters.insert(
            "pc_0".to_string(),
            CharacterDef {
                name: "Hero".to_string(),
                sprite: "pc_0".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 80,
                    mp: 10,
                    power: 10,
                    speed: 10,
                    magic: 8,
                    defense: 8,
                    magic_defense: 8,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );

        let map_a = MapDef {
            id: "map_a".to_string(),
            name: "Map A".to_string(),
            width: 8,
            height: 8,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 64],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 2,
                tile_y: 2,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: vec![MapExit {
                id: "exit_to_b".to_string(),
                tile_x: 2,
                tile_y: 2,
                width: 1,
                height: 1,
                target_map: "map_b".to_string(),
                target_spawn: "default".to_string(),
            }],
            actors: Vec::new(),
        };
        let map_b = MapDef {
            id: "map_b".to_string(),
            name: "Map B".to_string(),
            width: 8,
            height: 8,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 64],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 4,
                tile_y: 4,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let mut maps = BTreeMap::new();
        maps.insert("map_a".to_string(), map_a);
        maps.insert("map_b".to_string(), map_b);

        let db = GameDatabase {
            pack_ids: vec!["synthetic".to_string()],
            entry_map: "map_a".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            scripts: BTreeMap::new(),
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert_eq!(sim.current_map().id, "map_a");

        // 1. Standing idle on spawn overlapping exit must NOT ping-pong warp.
        for _ in 0..30 {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.current_map().id, "map_a");

        // 2. Pressing Confirm while standing on suppressed exit re-enters intentionally.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "map_b");

        // 3. Re-enter map_a, step off (2, 2) onto (3, 2) to clear suppression, then walk back onto (2, 2).
        sim.enter_map("map_a", Some("default"))
            .expect("re-enter map_a");
        for _ in 0..12 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        assert_eq!(sim.current_map().id, "map_a");
        assert!(sim.player_pos_px().0 >= 48.0);
        for _ in 0..12 {
            sim.tick(InputFrame {
                move_x: -1,
                ..InputFrame::default()
            });
        }
        assert_eq!(sim.current_map().id, "map_b");

        // 4. Restoring a save positioned on (2, 2) of map_a also suppresses idle retrigger.
        let mut save = sim.to_save_data();
        save.map_id = "map_a".to_string();
        save.player_x_subpx = tile_center_subpx(2, 16);
        save.player_y_subpx = tile_center_subpx(2, 16);
        sim.restore_save(&save).expect("restore save on exit tile");
        for _ in 0..10 {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.current_map().id, "map_a");
    }

    #[test]
    fn spawn_anchor_origin_and_center_preserve_bounds_exits_and_saves() {
        use pendulum_schema::{
            CharacterDef, CharacterStats, MapDef, MapExit, MapKind, MapSpawn, SpawnAnchor,
        };

        let ow_w = 64u16;
        let ow_h = 48u16;
        let ow_map = MapDef {
            id: "ow_test".to_string(),
            name: "Synthetic Overworld".to_string(),
            width: ow_w,
            height: ow_h,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; usize::from(ow_w) * usize::from(ow_h)],
            spawns: vec![
                MapSpawn {
                    id: "origin_55_35".to_string(),
                    tile_x: 55,
                    tile_y: 35,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Origin,
                },
                MapSpawn {
                    id: "center_55_35".to_string(),
                    tile_x: 55,
                    tile_y: 35,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                },
                MapSpawn {
                    id: "origin_far_corner".to_string(),
                    tile_x: ow_w - 1,
                    tile_y: ow_h - 1,
                    facing: "left".to_string(),
                    anchor: SpawnAnchor::Origin,
                },
            ],
            exits: vec![MapExit {
                id: "to_interior".to_string(),
                tile_x: 54,
                tile_y: 35,
                width: 2,
                height: 2,
                target_map: "room".to_string(),
                target_spawn: "from_ow".to_string(),
            }],
            actors: Vec::new(),
        };

        let room_map = MapDef {
            id: "room".to_string(),
            name: "Interior Room".to_string(),
            width: 16,
            height: 16,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 16],
            spawns: vec![MapSpawn {
                id: "from_ow".to_string(),
                tile_x: 6,
                tile_y: 4,
                facing: "up".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let ow16_map = MapDef {
            id: "mod_ow16".to_string(),
            name: "Mod Overworld 16px".to_string(),
            width: 16,
            height: 16,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false; 16 * 16],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 5,
                tile_y: 7,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let mut maps = BTreeMap::new();
        maps.insert("ow_test".to_string(), ow_map);
        maps.insert("room".to_string(), room_map);
        maps.insert("mod_ow16".to_string(), ow16_map);

        let mut characters = BTreeMap::new();
        characters.insert(
            "hero".to_string(),
            CharacterDef {
                name: "Hero".to_string(),
                sprite: "sprites/hero".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 80,
                    mp: 10,
                    power: 10,
                    speed: 10,
                    magic: 8,
                    defense: 8,
                    magic_defense: 8,
                },
                hit: 0,
                evade: 0,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );

        let db = GameDatabase {
            pack_ids: vec!["spawn_anchor_test".to_string()],
            entry_map: "ow_test".to_string(),
            entry_spawn: Some("origin_55_35".to_string()),
            characters,
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            techs: BTreeMap::new(),
            items: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            palettes: BTreeMap::new(),
            scripts: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        for (x, y) in [(0, 0), (1, 0), (0, 1), (ow_w, 1), (1, ow_h)] {
            let mut bad = db.clone();
            let spawn = &mut bad.maps.get_mut("ow_test").unwrap().spawns[0];
            spawn.tile_x = x;
            spawn.tile_y = y;
            assert!(
                matches!(
                    WorldSim::new(bad),
                    Err(super::SimError::InvalidSpawn { .. })
                ),
                "vertex ({x}, {y})"
            );
        }
        let mut sim = WorldSim::new(db).expect("boot spawn anchor test");
        // Origin anchor on 8px overworld lands at exact grid vertex (55*8, 35*8) = (440, 280).
        assert_eq!(sim.player_pos_px(), (440.0, 280.0));
        assert!(!sim.is_map_blocked(sim.player_x_subpx, sim.player_y_subpx));

        // Overlapping exit [54..56, 35..37] is suppressed on spawn and while stepping within it.
        for _ in 0..4 {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.current_map().id, "ow_test");
        sim.tick(InputFrame {
            move_x: -1,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "ow_test");

        // Save/restore round-trip preserves exact Origin subpixel coordinates and exit suppression.
        let origin_save = sim.to_save_data();
        sim.enter_map("room", Some("from_ow")).expect("enter room");
        assert_eq!(sim.player_pos_px(), (52.0, 36.0)); // interior Center: (6*8+4, 4*8+4)
        sim.restore_save(&origin_save).expect("restore origin save");
        assert_eq!(sim.current_map().id, "ow_test");
        assert_eq!(sim.player_x_subpx, origin_save.player_x_subpx);
        assert_eq!(sim.player_y_subpx, origin_save.player_y_subpx);
        sim.tick(InputFrame::default());
        assert_eq!(sim.current_map().id, "ow_test");

        // Explicit confirm re-enters the suppressed exit immediately.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.current_map().id, "room");
        assert_eq!(sim.player_pos_px(), (52.0, 36.0));

        // Negative controls: Center anchor on 8px overworld lands at (444, 284);
        // 16px custom/mod overworld defaults to Center (5*16+8, 7*16+8) = (88, 120).
        sim.enter_map("ow_test", Some("center_55_35"))
            .expect("enter center spawn");
        assert_eq!(sim.player_pos_px(), (444.0, 284.0));
        sim.enter_map("mod_ow16", Some("default"))
            .expect("enter 16px overworld");
        assert_eq!(sim.player_pos_px(), (88.0, 120.0));

        // Legacy save with pre-fix center coordinates (444, 284) still restores cleanly.
        let mut legacy_save = origin_save;
        legacy_save.player_x_subpx = tile_center_subpx(55, 8);
        legacy_save.player_y_subpx = tile_center_subpx(35, 8);
        sim.restore_save(&legacy_save).expect("restore legacy save");
        assert_eq!(sim.player_pos_px(), (444.0, 284.0));

        // The last interior vertex is walkable.
        sim.enter_map("ow_test", Some("origin_far_corner"))
            .expect("enter far corner");
        assert_eq!(
            sim.player_pos_px(),
            (f32::from(ow_w - 1) * 8.0, f32::from(ow_h - 1) * 8.0)
        );
        assert!(!sim.is_map_blocked(sim.player_x_subpx, sim.player_y_subpx));
    }

    #[test]
    fn doorway_guard_touch_trigger_fires_before_exit_warp() {
        use pendulum_schema::{ActorSpawn, MapExit, MapKind, MapSpawn, SpawnAnchor};

        let mut maps = BTreeMap::new();
        maps.insert(
            "hall".to_string(),
            MapDef {
                id: "hall".to_string(),
                name: "Boss Hall".to_string(),
                width: 10,
                height: 10,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: Some("hall".to_string()),
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 100],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 5,
                    tile_y: 4,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: vec![MapExit {
                    id: "north_door".to_string(),
                    tile_x: 4,
                    tile_y: 1,
                    width: 3,
                    height: 2,
                    target_map: "vault".to_string(),
                    target_spawn: "default".to_string(),
                }],
                actors: vec![ActorSpawn {
                    id: "guard_trigger".to_string(),
                    name: "Guardian".to_string(),
                    sprite: "hero".to_string(),
                    tile_x: 4,
                    tile_y: 1,
                    solid: false,
                    tint: [255, 255, 255, 255],
                }],
            },
        );
        maps.insert(
            "vault".to_string(),
            MapDef {
                id: "vault".to_string(),
                name: "Vault".to_string(),
                width: 6,
                height: 6,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: None,
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 36],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 3,
                    tile_y: 3,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );

        let mut scripts = BTreeMap::new();
        scripts.insert(
            "hall".to_string(),
            crate::ScriptProgram::parse(
                r#"
handler touch("guard_trigger") {
  set_flag("guardian_triggered", true)
  set_actor_visible("guard_trigger", false)
}
"#,
            )
            .expect("parse hall script"),
        );

        let db = GameDatabase {
            pack_ids: vec!["doorway_guard_test".to_string()],
            entry_map: "hall".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            items: BTreeMap::new(),
            techs: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            palettes: BTreeMap::new(),
            scripts,
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot hall");
        // Walk north into exit tile (5, 2) while guard_trigger sits at (4, 1) inside the same exit.
        for _ in 0..32 {
            if sim.flag("guardian_triggered") {
                break;
            }
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        assert!(
            sim.flag("guardian_triggered"),
            "doorway guard trigger must fire before warping out"
        );
        assert_eq!(
            sim.current_map().id,
            "hall",
            "player must stay in hall when doorway guard trigger intercepts exit"
        );

        // Once the guard trigger is hidden, continuing north passes cleanly through the exit.
        for _ in 0..24 {
            if sim.current_map().id == "vault" {
                break;
            }
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        assert_eq!(sim.current_map().id, "vault");
    }

    #[test]
    fn activate_prefers_solid_actor_over_colocated_floor_trigger() {
        use pendulum_schema::{ActorSpawn, MapKind, MapSpawn, SpawnAnchor};

        let mut maps = BTreeMap::new();
        maps.insert(
            "arena".to_string(),
            MapDef {
                id: "arena".to_string(),
                name: "Arena".to_string(),
                width: 8,
                height: 8,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: Some("arena".to_string()),
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 64],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 4,
                    tile_y: 4,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: vec![
                    ActorSpawn {
                        id: "floor_drop".to_string(),
                        name: "Floor Drop".to_string(),
                        sprite: "trigger".to_string(),
                        tile_x: 4,
                        tile_y: 3,
                        solid: false,
                        tint: [255, 255, 255, 255],
                    },
                    ActorSpawn {
                        id: "boss_actor".to_string(),
                        name: "Boss".to_string(),
                        sprite: "hero".to_string(),
                        tile_x: 4,
                        tile_y: 3,
                        solid: true,
                        tint: [255, 255, 255, 255],
                    },
                ],
            },
        );
        let mut scripts = BTreeMap::new();
        scripts.insert(
            "arena".to_string(),
            crate::ScriptProgram::parse(
                r#"
handler activate("floor_drop") {
  set_flag("got_drop", true)
}
handler activate("boss_actor") {
  set_flag("fought_boss", true)
  set_actor_visible("boss_actor", false)
}
"#,
            )
            .expect("parse arena script"),
        );
        let db = GameDatabase {
            pack_ids: vec!["solid_activate_test".to_string()],
            entry_map: "arena".to_string(),
            entry_spawn: Some("default".to_string()),
            characters: BTreeMap::new(),
            items: BTreeMap::new(),
            techs: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            palettes: BTreeMap::new(),
            scripts,
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };
        let mut sim = WorldSim::new(db).expect("boot arena");
        // First confirm hits the solid boss actor despite floor_drop appearing earlier.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("fought_boss"));
        assert!(!sim.flag("got_drop"));
        // Once the solid boss is hidden, confirm activates the floor drop underneath.
        sim.tick(InputFrame::default());
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(sim.flag("got_drop"));
    }

    #[test]
    fn script_partial_party_heals_and_music_volume_ramp_execute_cleanly() {
        use pendulum_schema::{
            ActorSpawn, CharacterDef, CharacterStats, MapKind, MapSpawn, SpawnAnchor,
        };

        // Reject out-of-range music volume (> 100).
        assert!(
            crate::ScriptProgram::parse("handler init(\"m\") {\n  set_music_volume(101, 2)\n}\n")
                .is_err()
        );

        let mut characters = BTreeMap::new();
        characters.insert(
            "pc_0".to_string(),
            CharacterDef {
                name: "Hero".to_string(),
                sprite: "hero".to_string(),
                portrait: None,
                level: 1,
                base_stats: CharacterStats {
                    hp: 100,
                    mp: 20,
                    power: 10,
                    speed: 10,
                    magic: 10,
                    defense: 10,
                    magic_defense: 10,
                },
                hit: 10,
                evade: 10,
                starting_techs: Vec::new(),
                learnable_techs: Vec::new(),
                starting_equipment: Vec::new(),
                growth: None,
                exp_to_next: Vec::new(),
            },
        );
        let mut maps = BTreeMap::new();
        maps.insert(
            "clinic".to_string(),
            MapDef {
                id: "clinic".to_string(),
                name: "Clinic".to_string(),
                width: 8,
                height: 6,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: Some("clinic_bgm".to_string()),
                script: Some("clinic".to_string()),
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 8 * 6],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 2,
                    tile_y: 2,
                    facing: "right".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: vec![
                    ActorSpawn {
                        id: "nurse".to_string(),
                        name: "Nurse".to_string(),
                        sprite: "npc".to_string(),
                        tile_x: 3,
                        tile_y: 2,
                        solid: true,
                        tint: [255; 4],
                    },
                    ActorSpawn {
                        id: "sage".to_string(),
                        name: "Sage".to_string(),
                        sprite: "npc".to_string(),
                        tile_x: 1,
                        tile_y: 2,
                        solid: true,
                        tint: [255; 4],
                    },
                ],
            },
        );
        let mut scripts = BTreeMap::new();
        scripts.insert(
            "clinic".to_string(),
            crate::ScriptProgram::parse(
                r#"
handler activate("nurse") {
  set_music_volume(40, 4)
  heal_party_hp()
}
handler activate("sage") {
  heal_party_mp()
  play_music("stage_bgm")
}
"#,
            )
            .expect("parse clinic script"),
        );
        let db = GameDatabase {
            pack_ids: vec!["partial_heal_test".to_string()],
            entry_map: "clinic".to_string(),
            entry_spawn: Some("default".to_string()),
            characters,
            items: BTreeMap::new(),
            techs: BTreeMap::new(),
            enemies: BTreeMap::new(),
            enemy_ai: BTreeMap::new(),
            shops: BTreeMap::new(),
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue: BTreeMap::new(),
            maps,
            palettes: BTreeMap::new(),
            scripts,
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        };

        let mut sim = WorldSim::new(db).expect("boot sim");
        let hero_id = sim.party()[0].clone();
        sim.ensure_party_vitals(&hero_id);
        let (max_hp, max_mp) = {
            let v = sim.party_vitals.get_mut(&hero_id).expect("vitals");
            v.hp = 1;
            v.mp = 0;
            (v.max_hp, v.max_mp)
        };
        assert_eq!((max_hp, max_mp), (100, 20));
        assert!((sim.music_volume_scale() - 1.0).abs() < 1e-6);

        // Activate nurse (facing right toward x=3,y=2): heals HP only and starts non-blocking 4-tick ramp to 40%.
        sim.facing = Direction::Right;
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let v_after_hp = sim.party_vitals.get(&hero_id).expect("vitals");
        assert_eq!(v_after_hp.hp, max_hp);
        assert_eq!(v_after_hp.mp, 0);
        assert!(
            !sim.is_script_busy(),
            "set_music_volume must not block script drain"
        );
        // Advance 2 ticks: halfway between 1.0 and 0.4 -> 0.70.
        sim.tick(InputFrame::default());
        sim.tick(InputFrame::default());
        assert!((sim.music_volume_scale() - 0.70).abs() < 0.01);
        // Advance 2 more ticks: reaches target 0.40.
        sim.tick(InputFrame::default());
        sim.tick(InputFrame::default());
        assert!((sim.music_volume_scale() - 0.40).abs() < 1e-5);

        // Damage HP again, then activate sage (facing left toward x=1,y=2): heals MP only and resets music volume via play_music.
        sim.party_vitals.get_mut(&hero_id).expect("vitals").hp = 2;
        sim.facing = Direction::Left;
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        let v_after_mp = sim.party_vitals.get(&hero_id).expect("vitals");
        assert_eq!(v_after_mp.hp, 2);
        assert_eq!(v_after_mp.mp, max_mp);
        assert!((sim.music_volume_scale() - 1.0).abs() < 1e-6);
    }
}
