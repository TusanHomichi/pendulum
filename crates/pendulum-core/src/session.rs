//! Pure-Rust front-door session state machine (`Title` → `Naming` / `LoadSlot` → `Playing` → `GameOver`).

use crate::{SAVE_SLOT_COUNT, SaveSlotSummary, SaveStore, SimError, SpecialScreen, WorldSim};

/// Maximum printable ASCII length of a player-chosen character or vehicle name.
pub const MAX_CHARACTER_NAME_LEN: usize = 12;

/// Selectable choices on the Title screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleOption {
    NewGame,
    Continue,
    NewGamePlus,
    OpenLauncher,
}

/// Selectable choices on the Game Over screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameOverOption {
    LoadSave,
    RetryArea,
    ReturnToTitle,
}

/// Where canceling out of the save-slot picker returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSlotReturn {
    Title,
    GameOver,
}

/// Which naming workflow owns an active [`NamingState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamingTarget {
    NewGameLeader,
    InGameCharacter,
    InGameVehicle,
}

/// Active character- or vehicle-naming prompt state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingState {
    pub target: NamingTarget,
    pub character_id: String,
    pub default_name: String,
    pub buffer: String,
    pub max_len: usize,
}

/// Front-door session lifecycle phase wrapping [`WorldSim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPhase {
    Title {
        selected: usize,
    },
    Naming(NamingState),
    LoadSlot {
        selected_slot: usize,
        new_game_plus: bool,
        return_to: LoadSlotReturn,
    },
    Playing,
    GameOver {
        selected: usize,
    },
}

/// Outcome returned when confirming an action on the front door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionActionOutcome {
    None,
    EnteredPlaying,
    RequestedLauncher,
}

/// Deterministic, Bevy-free front-door controller for Title, Naming, Continue, NG+, and Game Over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFrontDoor {
    pub phase: SessionPhase,
    pub status_message: Option<String>,
}

impl Default for SessionFrontDoor {
    fn default() -> Self {
        Self::playing()
    }
}

impl SessionFrontDoor {
    /// Starts on the interactive Title screen (desktop client boot).
    pub fn at_title() -> Self {
        Self {
            phase: SessionPhase::Title { selected: 0 },
            status_message: None,
        }
    }

    /// Starts directly in live play (offscreen capture, oracle replay, and headless tests).
    pub fn playing() -> Self {
        Self {
            phase: SessionPhase::Playing,
            status_message: None,
        }
    }

    /// Returns `true` whenever a front-door screen owns input and pauses world simulation.
    pub fn blocks_world(&self) -> bool {
        !matches!(self.phase, SessionPhase::Playing)
    }

    /// Returns to the Title screen and clears any transient status message.
    pub fn return_to_title(&mut self) {
        self.phase = SessionPhase::Title { selected: 0 };
        self.status_message = None;
    }

    /// Synchronizes [`SessionPhase::Playing`] with [`WorldSim::is_game_over`] and
    /// script-triggered rename prompts (`rename_character` / `rename_vehicle`).
    pub fn sync_with_sim(&mut self, sim: &WorldSim) {
        if !matches!(self.phase, SessionPhase::Playing) {
            return;
        }
        if sim.is_game_over() {
            self.phase = SessionPhase::GameOver { selected: 0 };
            self.status_message = None;
            return;
        }
        match sim.active_special_screen() {
            Some(SpecialScreen::RenameCharacter(character_id)) => {
                let current = sim.character_name(character_id);
                self.phase = SessionPhase::Naming(NamingState {
                    target: NamingTarget::InGameCharacter,
                    character_id: character_id.clone(),
                    default_name: current.clone(),
                    buffer: current,
                    max_len: MAX_CHARACTER_NAME_LEN,
                });
                self.status_message = None;
            }
            Some(SpecialScreen::RenameVehicle) => {
                let current = sim.vehicle_name();
                self.phase = SessionPhase::Naming(NamingState {
                    target: NamingTarget::InGameVehicle,
                    character_id: String::new(),
                    default_name: current.clone(),
                    buffer: current,
                    max_len: MAX_CHARACTER_NAME_LEN,
                });
                self.status_message = None;
            }
            Some(SpecialScreen::PartySwitch | SpecialScreen::SaveMenu) | None => {}
        }
    }

    /// Available Title screen options based on the currently populated save slots.
    pub fn title_options(&self, slots: &[SaveSlotSummary]) -> Vec<TitleOption> {
        let mut options = vec![TitleOption::NewGame];
        if slots.iter().any(|s| s.occupied && s.compatible) {
            options.push(TitleOption::Continue);
        }
        if slots
            .iter()
            .any(|s| s.occupied && s.compatible && s.clear_count > 0)
        {
            options.push(TitleOption::NewGamePlus);
        }
        options.push(TitleOption::OpenLauncher);
        options
    }

    /// Available Game Over options based on the currently populated save slots.
    pub fn game_over_options(&self, slots: &[SaveSlotSummary]) -> Vec<GameOverOption> {
        let mut options = Vec::new();
        if slots.iter().any(|s| s.occupied && s.compatible) {
            options.push(GameOverOption::LoadSave);
        }
        options.push(GameOverOption::RetryArea);
        options.push(GameOverOption::ReturnToTitle);
        options
    }

    /// Moves the selection cursor up (`delta = -1`) or down (`delta = 1`) in menu phases.
    pub fn move_selection(&mut self, delta: isize, slots: &[SaveSlotSummary]) {
        let title_count = self.title_options(slots).len().max(1);
        let game_over_count = self.game_over_options(slots).len().max(1);
        match &mut self.phase {
            SessionPhase::Title { selected } => {
                *selected = wrap_index(*selected, delta, title_count);
            }
            SessionPhase::LoadSlot { selected_slot, .. } => {
                *selected_slot = wrap_index(*selected_slot, delta, usize::from(SAVE_SLOT_COUNT));
            }
            SessionPhase::GameOver { selected } => {
                *selected = wrap_index(*selected, delta, game_over_count);
            }
            SessionPhase::Naming(_) | SessionPhase::Playing => {}
        }
    }

    /// Appends one printable ASCII character while in [`SessionPhase::Naming`].
    pub fn push_name_char(&mut self, ch: char) -> bool {
        let SessionPhase::Naming(naming) = &mut self.phase else {
            return false;
        };
        if !(ch.is_ascii_graphic() || ch == ' ') || naming.buffer.len() >= naming.max_len {
            return false;
        }
        naming.buffer.push(ch);
        true
    }

    /// Deletes the trailing character while in [`SessionPhase::Naming`].
    pub fn pop_name_char(&mut self) -> bool {
        let SessionPhase::Naming(naming) = &mut self.phase else {
            return false;
        };
        naming.buffer.pop().is_some()
    }

    /// Cycles the last character through `A..=Z` (gamepad-friendly fallback during naming).
    pub fn cycle_name_char(&mut self, delta: isize) -> bool {
        let SessionPhase::Naming(naming) = &mut self.phase else {
            return false;
        };
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 ";
        let current = naming.buffer.pop().unwrap_or('A') as u8;
        let idx = ALPHABET.iter().position(|&b| b == current).unwrap_or(0);
        let next = ALPHABET[wrap_index(idx, delta, ALPHABET.len())] as char;
        naming.buffer.push(next);
        true
    }

    /// Cancels out of Naming or LoadSlot back to its parent front-door screen.
    pub fn cancel(&mut self) {
        self.status_message = None;
        match &self.phase {
            SessionPhase::Naming(naming) => match naming.target {
                NamingTarget::NewGameLeader => {
                    self.phase = SessionPhase::Title { selected: 0 };
                }
                NamingTarget::InGameCharacter | NamingTarget::InGameVehicle => {
                    self.phase = SessionPhase::Playing;
                }
            },
            SessionPhase::LoadSlot { return_to, .. } => {
                self.phase = match return_to {
                    LoadSlotReturn::Title => SessionPhase::Title { selected: 0 },
                    LoadSlotReturn::GameOver => SessionPhase::GameOver { selected: 0 },
                };
            }
            SessionPhase::Title { .. } | SessionPhase::Playing | SessionPhase::GameOver { .. } => {}
        }
    }

    /// Cancels out of Naming or LoadSlot, also dismissing any active in-game rename prompt.
    pub fn cancel_with_sim(&mut self, sim: &mut WorldSim) {
        let dismiss_sim_rename = matches!(
            &self.phase,
            SessionPhase::Naming(NamingState {
                target: NamingTarget::InGameCharacter | NamingTarget::InGameVehicle,
                ..
            })
        );
        self.cancel();
        if dismiss_sim_rename {
            sim.close_special_screen();
        }
    }

    /// Confirms the active front-door selection, mutating `sim` when starting/loading/retrying.
    pub fn confirm(
        &mut self,
        sim: &mut WorldSim,
        store: &SaveStore,
        slots: &[SaveSlotSummary],
    ) -> Result<SessionActionOutcome, SimError> {
        self.status_message = None;
        match self.phase.clone() {
            SessionPhase::Title { selected } => {
                let options = self.title_options(slots);
                let chosen = options.get(selected % options.len()).copied();
                match chosen {
                    Some(TitleOption::NewGame) => {
                        let (char_id, default_name) = lead_character_default(sim);
                        self.phase = SessionPhase::Naming(NamingState {
                            target: NamingTarget::NewGameLeader,
                            character_id: char_id,
                            default_name: default_name.clone(),
                            buffer: default_name,
                            max_len: MAX_CHARACTER_NAME_LEN,
                        });
                        Ok(SessionActionOutcome::None)
                    }
                    Some(TitleOption::Continue) => {
                        let first_occupied = slots
                            .iter()
                            .position(|s| s.occupied && s.compatible)
                            .unwrap_or(0);
                        self.phase = SessionPhase::LoadSlot {
                            selected_slot: first_occupied,
                            new_game_plus: false,
                            return_to: LoadSlotReturn::Title,
                        };
                        Ok(SessionActionOutcome::None)
                    }
                    Some(TitleOption::NewGamePlus) => {
                        let first_cleared = slots
                            .iter()
                            .position(|s| s.occupied && s.compatible && s.clear_count > 0)
                            .unwrap_or(0);
                        self.phase = SessionPhase::LoadSlot {
                            selected_slot: first_cleared,
                            new_game_plus: true,
                            return_to: LoadSlotReturn::Title,
                        };
                        Ok(SessionActionOutcome::None)
                    }
                    Some(TitleOption::OpenLauncher) | None => {
                        Ok(SessionActionOutcome::RequestedLauncher)
                    }
                }
            }
            SessionPhase::Naming(naming) => {
                let chosen = naming.buffer.trim();
                let final_name = if chosen.is_empty() {
                    naming.default_name.as_str()
                } else {
                    chosen
                };
                match naming.target {
                    NamingTarget::NewGameLeader => {
                        sim.reset_new_game()?;
                        if !naming.character_id.is_empty() {
                            sim.set_character_name(naming.character_id, final_name);
                        }
                        self.phase = SessionPhase::Playing;
                        Ok(SessionActionOutcome::EnteredPlaying)
                    }
                    NamingTarget::InGameCharacter | NamingTarget::InGameVehicle => {
                        sim.confirm_rename_special_screen(final_name);
                        self.phase = SessionPhase::Playing;
                        Ok(SessionActionOutcome::None)
                    }
                }
            }
            SessionPhase::LoadSlot {
                selected_slot,
                new_game_plus,
                ..
            } => {
                let slot_num = u8::try_from(selected_slot + 1).unwrap_or(1);
                let result = if new_game_plus {
                    store.load_slot_new_game_plus(slot_num, sim)
                } else {
                    store.load_slot(slot_num, sim)
                };
                match result {
                    Ok(()) => {
                        self.phase = SessionPhase::Playing;
                        Ok(SessionActionOutcome::EnteredPlaying)
                    }
                    Err(err) => {
                        self.status_message = Some(err.to_string());
                        Ok(SessionActionOutcome::None)
                    }
                }
            }
            SessionPhase::GameOver { selected } => {
                let options = self.game_over_options(slots);
                let chosen = options.get(selected % options.len()).copied();
                match chosen {
                    Some(GameOverOption::LoadSave) => {
                        let first_occupied = slots.iter().position(|s| s.occupied).unwrap_or(0);
                        self.phase = SessionPhase::LoadSlot {
                            selected_slot: first_occupied,
                            new_game_plus: false,
                            return_to: LoadSlotReturn::GameOver,
                        };
                        Ok(SessionActionOutcome::None)
                    }
                    Some(GameOverOption::RetryArea) => {
                        sim.retry_after_game_over()?;
                        self.phase = SessionPhase::Playing;
                        Ok(SessionActionOutcome::EnteredPlaying)
                    }
                    Some(GameOverOption::ReturnToTitle) | None => {
                        sim.reset_new_game()?;
                        self.return_to_title();
                        Ok(SessionActionOutcome::None)
                    }
                }
            }
            SessionPhase::Playing => Ok(SessionActionOutcome::None),
        }
    }
}

fn lead_character_default(sim: &WorldSim) -> (String, String) {
    if let Some(id) = sim.party().first() {
        let name = sim
            .db()
            .characters
            .get(id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| id.clone());
        return (id.clone(), name);
    }
    if let Some((id, def)) = sim.db().characters.iter().next() {
        return (id.clone(), def.name.clone());
    }
    (String::new(), "Hero".to_string())
}

fn wrap_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(len as isize) as usize
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::{ContentStack, InputFrame, SaveStore, WorldSim};

    use super::*;

    fn sandbox_sim() -> WorldSim {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let db = ContentStack::mount([sandbox])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db");
        WorldSim::new(db).expect("boot sandbox sim")
    }

    fn temp_save_store(tag: &str) -> (SaveStore, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-session-{tag}-{}-{nanos}",
            std::process::id()
        ));
        (SaveStore::new(&dir), dir)
    }

    #[test]
    fn title_naming_continue_game_over_and_ng_plus_roundtrip_custom_names() {
        let mut sim = sandbox_sim();
        let (store, save_dir) = temp_save_store("flow");
        let mut front = SessionFrontDoor::at_title();
        assert!(front.blocks_world());

        // Title -> New Game -> Naming
        let empty_slots = store.list_slots(sim.db());
        assert_eq!(
            front.title_options(&empty_slots),
            vec![TitleOption::NewGame, TitleOption::OpenLauncher]
        );
        assert_eq!(
            front.confirm(&mut sim, &store, &empty_slots).unwrap(),
            SessionActionOutcome::None
        );
        assert!(matches!(front.phase, SessionPhase::Naming(_)));

        // Replace default lead name with "ChronoX" and confirm.
        while front.pop_name_char() {}
        for ch in "ChronoX".chars() {
            assert!(front.push_name_char(ch));
        }
        assert_eq!(
            front.confirm(&mut sim, &store, &empty_slots).unwrap(),
            SessionActionOutcome::EnteredPlaying
        );
        assert!(!front.blocks_world());

        let lead_id = sim.party()[0].clone();
        assert_eq!(sim.character_name(&lead_id), "ChronoX");
        assert_eq!(sim.character_status(&lead_id).unwrap().name, "ChronoX");

        // Dialogue token expansion reflects custom name.
        assert!(
            sim.to_save_data()
                .custom_names
                .get(&lead_id)
                .map(String::as_str)
                == Some("ChronoX")
        );

        // Save to slot 1, return to title, verify Continue appears and restores custom name.
        store.save_slot(1, &sim).expect("save slot 1");
        let slots = store.list_slots(sim.db());
        assert_eq!(slots[0].leader_name, "ChronoX");
        assert_eq!(
            front.title_options(&slots),
            vec![
                TitleOption::NewGame,
                TitleOption::Continue,
                TitleOption::OpenLauncher
            ]
        );

        sim.reset_new_game().unwrap();
        assert_ne!(sim.character_name(&lead_id), "ChronoX");

        front.return_to_title();
        front.move_selection(1, &slots); // Continue
        front.confirm(&mut sim, &store, &slots).unwrap();
        assert!(matches!(
            front.phase,
            SessionPhase::LoadSlot {
                new_game_plus: false,
                ..
            }
        ));
        assert_eq!(
            front.confirm(&mut sim, &store, &slots).unwrap(),
            SessionActionOutcome::EnteredPlaying
        );
        assert_eq!(sim.character_name(&lead_id), "ChronoX");

        // Trigger battle defeat -> GameOver pauses sim -> Retry recovers & resumes Playing.
        sim.enter_map("fairground_plaza", None).unwrap();
        sim.force_test_battle_defeat();
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..Default::default()
        });
        assert!(sim.is_game_over());
        front.sync_with_sim(&sim);
        assert!(matches!(front.phase, SessionPhase::GameOver { .. }));
        assert!(front.blocks_world());

        // Move from LoadSave (0) -> RetryArea (1) and confirm.
        front.move_selection(1, &slots);
        assert_eq!(
            front.confirm(&mut sim, &store, &slots).unwrap(),
            SessionActionOutcome::EnteredPlaying
        );
        assert!(!sim.is_game_over());
        assert!(!front.blocks_world());

        // Cleared save unlocks New Game+ on Title and carries custom name forward.
        let mut cleared = sim.to_save_data();
        cleared.clear_count = 1;
        sim.restore_save(&cleared).unwrap();
        store.save_slot(2, &sim).expect("save cleared slot 2");
        let cleared_slots = store.list_slots(sim.db());
        assert!(
            front
                .title_options(&cleared_slots)
                .contains(&TitleOption::NewGamePlus)
        );
        front.return_to_title();
        front.move_selection(2, &cleared_slots); // NewGamePlus
        front.confirm(&mut sim, &store, &cleared_slots).unwrap();
        assert!(matches!(
            front.phase,
            SessionPhase::LoadSlot {
                selected_slot: 1,
                new_game_plus: true,
                ..
            }
        ));
        assert_eq!(
            front.confirm(&mut sim, &store, &cleared_slots).unwrap(),
            SessionActionOutcome::EnteredPlaying
        );
        assert_eq!(sim.character_name(&lead_id), "ChronoX");

        let _ = fs::remove_dir_all(&save_dir);
    }

    #[test]
    fn script_special_screens_count_item_solidity_and_in_game_rename_resume_cleanly() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let mut db = ContentStack::mount([sandbox])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox db");
        let lead_id = db
            .characters
            .keys()
            .next()
            .expect("sandbox character")
            .clone();
        let item_id = db.items.keys().next().expect("sandbox item").clone();
        let entry_map = db.entry_map.clone();
        let actor_id = db
            .maps
            .get(&entry_map)
            .and_then(|m| m.actors.first().map(|a| a.id.clone()))
            .expect("sandbox actor");

        let script_src = format!(
            r#"
handler init("{entry_map}") {{
  give_item("{item_id}", 3)
  count_item("{item_id}", "rom_7f02_10")
  set_actor_solid("{actor_id}", false)
  regroup_party()
  open_party_switch()
  open_save_menu()
  rename_character("{lead_id}")
  rename_vehicle()
  set_flag("after_specials", true)
}}
"#
        );
        let program = crate::ScriptProgram::parse(&script_src).expect("parse special script");
        let script_key = db
            .maps
            .get(&entry_map)
            .and_then(|m| m.script.clone())
            .expect("entry map script");
        db.scripts.insert(script_key, program);

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert_eq!(sim.var("rom_7f02_10"), 3);
        assert!(
            !sim.actors()
                .iter()
                .find(|a| a.id == actor_id)
                .expect("actor")
                .solid
        );
        assert_eq!(
            sim.active_special_screen(),
            Some(&SpecialScreen::PartySwitch)
        );
        assert!(!sim.flag("after_specials"));

        // Dismiss party switch -> advances to save menu.
        sim.close_special_screen();
        assert_eq!(sim.active_special_screen(), Some(&SpecialScreen::SaveMenu));

        // Dismiss save menu -> advances to rename_character -> synced into SessionFrontDoor.
        sim.close_special_screen();
        assert_eq!(
            sim.active_special_screen(),
            Some(&SpecialScreen::RenameCharacter(lead_id.clone()))
        );

        let (store, save_dir) = temp_save_store("special");
        let slots = store.list_slots(sim.db());

        let mut front = SessionFrontDoor::playing();
        front.sync_with_sim(&sim);
        assert!(matches!(
            front.phase,
            SessionPhase::Naming(NamingState {
                target: NamingTarget::InGameCharacter,
                ..
            })
        ));
        while front.pop_name_char() {}
        for ch in "Astra".chars() {
            front.push_name_char(ch);
        }
        // Confirming in-game rename updates name without resetting the simulation.
        assert_eq!(
            front.confirm(&mut sim, &store, &slots).unwrap(),
            SessionActionOutcome::None
        );
        assert_eq!(front.phase, SessionPhase::Playing);
        assert_eq!(sim.character_name(&lead_id), "Astra");
        assert_eq!(sim.var("rom_7f02_10"), 3);

        // Script immediately advanced to rename_vehicle.
        assert_eq!(
            sim.active_special_screen(),
            Some(&SpecialScreen::RenameVehicle)
        );
        front.sync_with_sim(&sim);
        assert!(matches!(
            front.phase,
            SessionPhase::Naming(NamingState {
                target: NamingTarget::InGameVehicle,
                ..
            })
        ));
        while front.pop_name_char() {}
        for ch in "EpochX".chars() {
            front.push_name_char(ch);
        }
        assert_eq!(
            front.confirm(&mut sim, &store, &slots).unwrap(),
            SessionActionOutcome::None
        );
        assert_eq!(sim.vehicle_name(), "EpochX");
        assert!(sim.active_special_screen().is_none());
        assert!(sim.flag("after_specials"));

        let _ = fs::remove_dir_all(&save_dir);
    }
}
