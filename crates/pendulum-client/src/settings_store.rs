use std::path::Path;
use std::sync::Arc;

use bevy::prelude::*;
use kit_settings::{
    LockReason, MigrationContext, MigrationInput, MigrationScan, ModSettings, Notice, SaveOutcome,
    Store,
};
use pendulum_schema::{ControllerGlyphs, PlayerSettings};

use crate::input_map::{
    GamepadRebindAction, RebindAction, assign_binding, assign_gamepad_binding,
    cycle_gamepad_binding, gamepad_binding_display_label, key_display_label,
    reset_default_bindings, reset_default_gamepad_bindings,
};

pub const GENERAL_SETTINGS_ROW_COUNT: usize = 16;

/// Category tabs inside the Settings overlay so all rows fit cleanly on 720p and handheld screens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    Keyboard,
    Gamepad,
}

impl SettingsTab {
    pub const ALL: [Self; 3] = [Self::General, Self::Keyboard, Self::Gamepad];

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Keyboard => "Keyboard",
            Self::Gamepad => "Gamepad",
        }
    }

    pub const fn row_count(self) -> usize {
        match self {
            Self::General => GENERAL_SETTINGS_ROW_COUNT,
            Self::Keyboard => RebindAction::ALL.len(),
            Self::Gamepad => GamepadRebindAction::ALL.len(),
        }
    }
}

/// Active live-capture target while waiting for a keyboard key or gamepad button press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindTarget {
    Keyboard(RebindAction),
    Gamepad(GamepadRebindAction),
}

/// Why a save did not reach the disk, for a status line.
pub fn save_problem(outcome: &SaveOutcome) -> Option<String> {
    match outcome {
        SaveOutcome::Locked(reason) => Some(format!("{reason}")),
        SaveOutcome::Failed(error) => Some(format!("{error}")),
        _ => None,
    }
}

/// The player's settings for this session: the live game block and mod list
/// every system reads, the settings overlay's navigation state, and the
/// kit-settings store that alone reads, migrates and writes `settings.json`.
#[derive(Resource, Debug)]
pub struct SettingsState {
    pub settings: PlayerSettings,
    pub mods: ModSettings,
    store: Store<PlayerSettings>,
    pub menu_open: bool,
    pub active_tab: SettingsTab,
    pub selected_row: usize,
    /// Changes not yet handed to the store.
    pub dirty: bool,
    pub awaiting_rebind: Option<RebindTarget>,
    pub status_note: Option<String>,
}

impl SettingsState {
    /// Logs any startup settings-file notice. Must be called after Bevy's
    /// `LogPlugin` is added so the global log subscriber is installed.
    pub fn log_load_notice(&self) {
        if let Some(notice) = self.load_notice() {
            error!("{notice}");
        }
    }

    /// Opens the player's settings (see [`kit_settings::load`]): a version 1
    /// file is upgraded in memory against the discovered packs in `input`, and
    /// a file that can't be used is kept with a notice. Without a usable file
    /// the settings are the defaults and the mod list names every total
    /// conversion and overlay discovered, disabled, so a shipped template never
    /// replaces the game on first launch. Nothing is written until the first
    /// save.
    ///
    /// When `input` carries an incomplete-scan gap (see [`MigrationScan`] and
    /// `PackDirs::open_settings`), an upgrade or the initial list lasts only
    /// for this session. A current file stays writable because it already
    /// records the player's choices.
    pub fn open<'a>(path: impl AsRef<Path>, input: impl Into<MigrationInput<'a>>) -> Self {
        let store = Store::<PlayerSettings>::open(path.as_ref(), input);
        Self {
            settings: store.settings().game.clone(),
            mods: store.settings().mods.clone(),
            store,
            menu_open: false,
            active_tab: SettingsTab::General,
            selected_row: 0,
            dirty: false,
            awaiting_rebind: None,
            status_note: None,
        }
    }

    /// Start with explicit settings at a fresh, isolated path.
    pub(crate) fn in_memory(settings: PlayerSettings, path: impl AsRef<Path>) -> Self {
        let mut state = Self::open(path, &MigrationContext::default());
        state.settings = settings;
        state
    }

    /// Whether the settings came from the player's file (not defaults).
    pub fn loaded_from_file(&self) -> bool {
        match &self.store {
            Store::Writable(store) => store.from_file(),
            Store::Locked(store) => store.from_file(),
        }
    }

    /// Only a legacy list needs to be resolved against newly discovered
    /// folders. A current file already distinguishes roots and overlays.
    pub(crate) fn upgrading(&self) -> bool {
        match &self.store {
            Store::Writable(store) => store
                .notices()
                .iter()
                .any(|n| matches!(n, Notice::Migrated { .. })),
            Store::Locked(store) => {
                store.from_file() && matches!(store.reason(), LockReason::IncompleteContext { .. })
            }
        }
    }

    /// The completed scan can still leave a legacy folder unresolved.
    /// Keep a more specific lock from the store if it already refused.
    pub(crate) fn keep_legacy_file(&mut self, reason: String) {
        self.store.lock(LockReason::IncompleteContext {
            reason,
            error: None,
        });
    }

    /// Boot can discover more packs after opening the settings file. Only
    /// defaults need a list built here. Keep any earlier lock and notices.
    pub fn finish_initial_mods(&mut self, scan: &MigrationScan) {
        if self.loaded_from_file() {
            return;
        }
        pendulum_schema::settings_migrate::include_disabled_packs(
            &mut self.mods.entries,
            scan.packs(),
        );
        if let Some(reason) = scan.gap() {
            self.store.lock(LockReason::IncompleteDefaults {
                reason: reason.to_owned(),
            });
        }
    }

    /// What loading the file and resolving the startup list had to say.
    pub fn load_notice(&self) -> Option<String> {
        let prior = self.store.load_notice();
        if let Store::Locked(locked) = &self.store
            && !locked
                .notices()
                .iter()
                .any(|n| matches!(n, Notice::Locked(_)))
        {
            let lock = Notice::Locked(Arc::new(locked.reason().clone()));
            return Some(match prior {
                Some(note) => format!("{lock}; {note}"),
                None => lock.to_string(),
            });
        }
        prior
    }

    /// Notice shown in the Settings overlay footer while saving is locked or
    /// failing, else the load notice.
    pub fn persistence_notice(&self) -> Option<String> {
        if self.store.last_save_error().is_some() {
            return self.store.status_note();
        }
        self.load_notice().or_else(|| self.store.status_note())
    }

    /// Hands pending changes to the store and writes them. When saving is
    /// locked or the write fails the changes stay pending. The player sees
    /// the reason in [`Self::persistence_notice`].
    pub fn save_if_dirty(&mut self) -> SaveOutcome {
        if !self.dirty {
            return SaveOutcome::Clean;
        }
        let (game, mods) = (self.settings.clone(), self.mods.clone());
        self.store.edit(|file| {
            file.game = game;
            file.mods = mods;
        });
        let outcome = self.store.save_if_dirty();
        match &outcome {
            SaveOutcome::Saved | SaveOutcome::SavedWithWarning(_) => self.dirty = false,
            other => {
                if let Some(problem) = save_problem(other) {
                    error!("settings not saved: {problem}");
                }
            }
        }
        outcome
    }

    pub fn switch_tab(&mut self, delta: isize) {
        let idx = SettingsTab::ALL
            .iter()
            .position(|&tab| tab == self.active_tab)
            .unwrap_or(0);
        let len = SettingsTab::ALL.len() as isize;
        let next = (idx as isize + delta).rem_euclid(len) as usize;
        self.active_tab = SettingsTab::ALL[next];
        self.selected_row = 0;
        self.awaiting_rebind = None;
        self.status_note = None;
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.active_tab.row_count() as isize;
        let next = (self.selected_row as isize + delta).rem_euclid(len);
        self.selected_row = next as usize;
        self.status_note = None;
    }

    pub fn selected_rebind_target(&self) -> Option<RebindTarget> {
        match self.active_tab {
            SettingsTab::General => None,
            SettingsTab::Keyboard => RebindAction::ALL
                .get(self.selected_row)
                .copied()
                .map(RebindTarget::Keyboard),
            SettingsTab::Gamepad => GamepadRebindAction::ALL
                .get(self.selected_row)
                .copied()
                .map(RebindTarget::Gamepad),
        }
    }

    pub fn begin_rebind(&mut self) -> bool {
        let Some(target) = self.selected_rebind_target() else {
            return false;
        };
        self.awaiting_rebind = Some(target);
        self.status_note = Some(match target {
            RebindTarget::Keyboard(action) => {
                format!("Press a key for {} (F1 cancels)...", action.label())
            }
            RebindTarget::Gamepad(action) => format!(
                "Press a gamepad button for {} (Esc/F1 cancels)...",
                action.label()
            ),
        });
        true
    }

    pub fn apply_rebind_key(&mut self, key: KeyCode) -> bool {
        let Some(RebindTarget::Keyboard(action)) = self.awaiting_rebind else {
            return false;
        };
        match assign_binding(&mut self.settings.input, action, key) {
            Ok(msg) => {
                self.awaiting_rebind = None;
                self.dirty = true;
                self.status_note = Some(msg);
                true
            }
            Err(err) => {
                self.status_note = Some(err);
                false
            }
        }
    }

    pub fn apply_rebind_gamepad(
        &mut self,
        button: GamepadButton,
        effective_glyphs: ControllerGlyphs,
    ) -> bool {
        let Some(RebindTarget::Gamepad(action)) = self.awaiting_rebind else {
            return false;
        };
        match assign_gamepad_binding(
            &mut self.settings.input.gamepad,
            action,
            button,
            effective_glyphs,
        ) {
            Ok(msg) => {
                self.awaiting_rebind = None;
                self.dirty = true;
                self.status_note = Some(msg);
                true
            }
            Err(err) => {
                self.status_note = Some(err);
                false
            }
        }
    }

    pub fn cycle_selected_gamepad_binding(
        &mut self,
        delta: i8,
        effective_glyphs: ControllerGlyphs,
    ) -> bool {
        let Some(RebindTarget::Gamepad(action)) = self.selected_rebind_target() else {
            return false;
        };
        let msg = cycle_gamepad_binding(
            &mut self.settings.input.gamepad,
            action,
            delta,
            effective_glyphs,
        );
        self.awaiting_rebind = None;
        self.dirty = true;
        self.status_note = Some(msg);
        true
    }

    pub fn reset_keybinds(&mut self) {
        match self.active_tab {
            SettingsTab::Keyboard => {
                reset_default_bindings(&mut self.settings.input);
                self.status_note = Some("Restored default keyboard bindings.".to_string());
            }
            SettingsTab::Gamepad => {
                reset_default_gamepad_bindings(&mut self.settings.input);
                self.status_note = Some("Restored default gamepad bindings.".to_string());
            }
            SettingsTab::General => {
                reset_default_bindings(&mut self.settings.input);
                reset_default_gamepad_bindings(&mut self.settings.input);
                self.status_note =
                    Some("Restored default keyboard & gamepad bindings.".to_string());
            }
        }
        self.awaiting_rebind = None;
        self.dirty = true;
    }

    /// Applies an increment (`+1`) or decrement (`-1`) to the selected General option row.
    pub fn adjust_selected(&mut self, delta: i8) {
        if self.active_tab != SettingsTab::General {
            return;
        }
        let g = &mut self.settings.graphics;
        let a = &mut self.settings.audio;
        let gp = &mut self.settings.gameplay;
        let i = &mut self.settings.input;

        match self.selected_row {
            0 => g.aspect_mode = g.aspect_mode.next(),
            1 => g.scaling = g.scaling.next(),
            2 => g.shader = g.shader.next(),
            3 => g.frame_pacing = g.frame_pacing.next(),
            4 => g.font_style = g.font_style.next(),
            5 => a.source = a.source.next(),
            6 => a.master_volume = step_clamped(a.master_volume, 10, 0, 100, delta),
            7 => a.music_volume = step_clamped(a.music_volume, 10, 0, 100, delta),
            8 => a.sfx_volume = step_clamped(a.sfx_volume, 10, 0, 100, delta),
            9 => i.glyphs = i.glyphs.next(),
            10 => g.fullscreen = !g.fullscreen,
            11 => g.vsync = !g.vsync,
            12 => a.ambient_volume = step_clamped(a.ambient_volume, 10, 0, 100, delta),
            13 => gp.text_speed = step_clamped(gp.text_speed, 1, 0, 4, delta),
            14 => gp.wait_mode_atb = !gp.wait_mode_atb,
            15 => gp.turbo_multiplier = step_clamped(gp.turbo_multiplier, 1, 2, 4, delta),
            _ => return,
        }
        self.status_note = None;
        self.dirty = true;
    }

    pub fn rows_for_glyphs(
        &self,
        effective_glyphs: ControllerGlyphs,
    ) -> Vec<(&'static str, String)> {
        let g = &self.settings.graphics;
        let a = &self.settings.audio;
        let gp = &self.settings.gameplay;
        let i = &self.settings.input;
        match self.active_tab {
            SettingsTab::General => {
                let speed_label = match gp.text_speed {
                    0 => "Instant",
                    1 => "Slow (1)",
                    2 => "Normal (2)",
                    3 => "Fast (3)",
                    _ => "Very Fast (4)",
                };
                vec![
                    ("Aspect Ratio", g.aspect_mode.label().to_string()),
                    ("Scaling Filter", g.scaling.label().to_string()),
                    ("Display Shader", g.shader.label().to_string()),
                    ("Frame Pacing", g.frame_pacing.label().to_string()),
                    ("UI Font Style", g.font_style.label().to_string()),
                    ("Audio Source", a.source.label().to_string()),
                    ("Master Volume", format!("{}%", a.master_volume)),
                    ("Music Volume", format!("{}%", a.music_volume)),
                    ("SFX Volume", format!("{}%", a.sfx_volume)),
                    ("Prompt Glyphs", i.glyphs.label().to_string()),
                    (
                        "Fullscreen",
                        if g.fullscreen {
                            "Borderless"
                        } else {
                            "Windowed"
                        }
                        .to_string(),
                    ),
                    ("VSync", if g.vsync { "On" } else { "Off" }.to_string()),
                    ("Ambient Volume", format!("{}%", a.ambient_volume)),
                    ("Text Speed", speed_label.to_string()),
                    (
                        "Battle ATB Mode",
                        if gp.wait_mode_atb { "Wait" } else { "Active" }.to_string(),
                    ),
                    (
                        "Turbo Speed",
                        format!("{}x", gp.turbo_multiplier.clamp(2, 4)),
                    ),
                ]
            }
            SettingsTab::Keyboard => {
                let bind_value = |action: RebindAction, key_name: &str| {
                    if self.awaiting_rebind == Some(RebindTarget::Keyboard(action)) {
                        "[Press key... F1 cancels]".to_string()
                    } else {
                        key_display_label(key_name)
                    }
                };
                vec![
                    ("Confirm", bind_value(RebindAction::Confirm, &i.confirm)),
                    ("Cancel", bind_value(RebindAction::Cancel, &i.cancel)),
                    ("Menu", bind_value(RebindAction::Menu, &i.menu)),
                    ("Settings", bind_value(RebindAction::Settings, &i.settings)),
                    ("Move Up", bind_value(RebindAction::MoveUp, &i.move_up)),
                    (
                        "Move Down",
                        bind_value(RebindAction::MoveDown, &i.move_down),
                    ),
                    (
                        "Move Left",
                        bind_value(RebindAction::MoveLeft, &i.move_left),
                    ),
                    (
                        "Move Right",
                        bind_value(RebindAction::MoveRight, &i.move_right),
                    ),
                    ("Turbo", bind_value(RebindAction::Turbo, &i.turbo)),
                ]
            }
            SettingsTab::Gamepad => GamepadRebindAction::ALL
                .iter()
                .map(|&action| {
                    let val = if self.awaiting_rebind == Some(RebindTarget::Gamepad(action)) {
                        "[Press button... Esc/F1 cancels]".to_string()
                    } else {
                        gamepad_binding_display_label(&i.gamepad, action, effective_glyphs)
                    };
                    (action.label(), val)
                })
                .collect(),
        }
    }

    #[cfg(test)]
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        self.rows_for_glyphs(self.settings.input.glyphs)
    }
}

fn step_clamped(current: u8, step: i16, min: i16, max: i16, delta: i8) -> u8 {
    let signed = if delta < 0 { -step } else { step };
    (i16::from(current) + signed).clamp(min, max) as u8
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kit_pack::manifest::{PackId, PackKind};
    use kit_settings::KnownPack;
    use pendulum_schema::{AspectMode, ShaderPreset};
    use serde_json::Value;

    use super::*;

    struct ScratchDir(PathBuf);

    impl std::ops::Deref for ScratchDir {
        type Target = Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch_dir(name: &str) -> ScratchDir {
        let dir = std::env::temp_dir().join(format!(
            "pendulum-settings-store-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ScratchDir(dir)
    }

    /// Every file in `dir` holding exactly `bytes`.
    fn files_holding(dir: &Path, bytes: &[u8]) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| std::fs::read(path).is_ok_and(|held| held == bytes))
            .collect()
    }

    fn packs() -> MigrationContext {
        let known = |id: &str, kind| KnownPack {
            id: PackId::new(id).unwrap(),
            kind,
            path: PathBuf::from(format!("/game/packs/{id}")),
            enabled_by_default: true,
        };
        MigrationContext {
            packs: vec![
                known("sandbox", PackKind::Sandbox),
                known("template", PackKind::TotalConversion),
                known("hard_mode", PackKind::Overlay),
            ],
        }
    }

    fn saved(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn a_missing_file_gives_defaults_without_creating_it() {
        let dir = scratch_dir("missing");
        let path = dir.join("settings.json");
        let state = SettingsState::open(&path, &packs());
        assert!(!state.loaded_from_file());
        assert_eq!(state.settings, PlayerSettings::default());
        assert!(state.load_notice().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn a_damaged_settings_file_survives_a_settings_change() {
        let dir = scratch_dir("damaged");
        let path = dir.join("settings.json");
        let damaged = b"{\"version\": 1, \"input\": {\"confirm\": \"KeyZ\",}}";
        std::fs::write(&path, damaged).unwrap();

        let mut state = SettingsState::open(&path, &packs());
        assert!(state.load_notice().is_some(), "the player is told");
        assert!(state.persistence_notice().is_some());

        state.move_selection(1);
        assert!(
            state.persistence_notice().is_some(),
            "cursor movement must not discard the load notice"
        );

        state.settings.audio.master_volume = 10;
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
        assert!(!state.dirty);

        assert_eq!(files_holding(&dir, damaged).len(), 1, "original bytes kept");
        assert_eq!(saved(&path)["game"]["audio"]["master_volume"], 10);
    }

    #[test]
    fn a_late_boot_lock_preserves_prior_damaged_file_notice_in_footer() {
        let dir = scratch_dir("damaged-then-locked");
        let path = dir.join("settings.json");
        let damaged = b"{\"version\": 1, \"input\": {\"confirm\": \"KeyZ\",}}";
        std::fs::write(&path, damaged).unwrap();

        let mut state = SettingsState::open(&path, &packs());
        let prior_notice = state.load_notice().expect("damaged file notice");
        state.finish_initial_mods(&MigrationScan::unscanned("packs dir unreadable"));

        let footer = state
            .persistence_notice()
            .expect("footer shows lock and damaged notice");
        assert!(
            footer.contains("packs dir unreadable") && footer.contains(&prior_notice),
            "{footer}"
        );
        state.settings.audio.master_volume = 10;
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Locked(_)));
    }

    #[test]
    fn a_newer_builds_settings_file_is_never_overwritten() {
        let dir = scratch_dir("newer");
        let path = dir.join("settings.json");
        let newer = r#"{"format_version": 99, "game": {"future_field": [1, 2, 3]}}"#;
        std::fs::write(&path, newer).unwrap();

        let mut state = SettingsState::open(&path, &packs());
        state.settings.audio.master_volume = 10;
        state.dirty = true;
        let outcome = state.save_if_dirty();

        assert!(matches!(outcome, SaveOutcome::Locked(_)), "{outcome:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
        assert!(state.dirty, "the change is still pending");
        assert!(state.persistence_notice().is_some(), "the player is told");
    }

    #[test]
    fn a_failed_save_is_reported_and_stays_pending() {
        let dir = scratch_dir("failed-write");
        let missing_sub = dir.join("sub");
        let mut state = SettingsState::open(missing_sub.join("settings.json"), &packs());

        // Replace the yet-to-be-created directory with a regular file so save fails on write.
        std::fs::write(&missing_sub, b"blocker").unwrap();
        state.settings.audio.master_volume = 10;
        state.dirty = true;
        let outcome = state.save_if_dirty();

        assert!(matches!(outcome, SaveOutcome::Failed(_)), "{outcome:?}");
        assert!(state.dirty, "the change is still pending");
        assert!(state.persistence_notice().is_some(), "the player is told");
    }

    #[test]
    fn a_version_1_file_upgrades_keeping_every_setting() {
        let dir = scratch_dir("v1");
        let path = dir.join("settings.json");
        let v1 = r#"{
  "version": 1,
  "graphics": {"fullscreen": true},
  "audio": {"master_volume": 30},
  "input": {"confirm": "Space"},
  "pack_order": ["sandbox", "hard_mode"]
}"#;
        std::fs::write(&path, v1).unwrap();

        let mut state = SettingsState::open(&path, &packs());
        assert!(state.loaded_from_file());
        assert!(state.settings.graphics.fullscreen);
        assert_eq!(state.settings.audio.master_volume, 30);
        assert_eq!(state.settings.input.confirm, "Space");
        assert_eq!(
            state.mods.root.as_ref().map(PackId::as_str),
            Some("sandbox")
        );
        let entries: Vec<(&str, bool)> = state
            .mods
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e.enabled))
            .collect();
        assert_eq!(entries, [("hard_mode", true), ("template", false)]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            v1,
            "loading writes nothing"
        );

        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
        assert_eq!(saved(&path)["format_version"], 2);
        assert_eq!(
            files_holding(&dir, v1.as_bytes()).len(),
            1,
            "the version 1 file is kept on the first save"
        );
    }

    #[test]
    fn a_version_1_file_naming_a_missing_pack_keeps_its_settings() {
        let dir = scratch_dir("v1-missing");
        let path = dir.join("settings.json");
        let v1 =
            r#"{"version": 1, "audio": {"master_volume": 30}, "pack_order": ["base", "gone_mod"]}"#;
        std::fs::write(&path, v1).unwrap();

        let state = SettingsState::open(&path, &packs());
        assert!(state.loaded_from_file(), "not set aside as damaged");
        assert_eq!(state.settings.audio.master_volume, 30);
        let listed: Vec<&str> = state
            .mods
            .entries
            .iter()
            .filter(|e| e.enabled)
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            listed,
            ["base", "gone_mod"],
            "left for the resolver to report"
        );
    }

    #[test]
    fn rebind_note_survives_a_locked_save_attempt() {
        let dir = scratch_dir("locked-rebind");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"format_version": 99}"#).unwrap();

        let mut state = SettingsState::open(&path, &packs());
        state.switch_tab(1);
        assert_eq!(state.active_tab, SettingsTab::Keyboard);
        state.selected_row = 0;
        assert!(state.begin_rebind());
        assert!(state.apply_rebind_key(KeyCode::Space));
        let rebind_note = state.status_note.clone().expect("rebind confirmation");
        let outcome = state.save_if_dirty();

        assert!(matches!(outcome, SaveOutcome::Locked(_)));
        assert_eq!(state.status_note.as_deref(), Some(rebind_note.as_str()));
        assert!(state.persistence_notice().is_some());
    }

    #[test]
    fn cycles_graphics_options_and_clamps_volumes() {
        let mut state =
            SettingsState::in_memory(PlayerSettings::default(), "nonexistent-test-settings.json");
        state.menu_open = true;

        assert_eq!(state.active_tab, SettingsTab::General);
        assert_eq!(state.rows().len(), GENERAL_SETTINGS_ROW_COUNT);
        assert_eq!(state.settings.graphics.aspect_mode, AspectMode::Widescreen);
        state.adjust_selected(1);
        assert_eq!(
            state.settings.graphics.aspect_mode,
            AspectMode::FourByThreeSquare
        );
        assert!(state.dirty);

        state.selected_row = 2;
        state.adjust_selected(1);
        assert_eq!(state.settings.graphics.shader, ShaderPreset::CrtSubtle);

        state.selected_row = 6;
        state.settings.audio.master_volume = 0;
        state.adjust_selected(-1);
        assert_eq!(state.settings.audio.master_volume, 0);
        state.adjust_selected(1);
        assert_eq!(state.settings.audio.master_volume, 10);

        state.selected_row = 10;
        state.adjust_selected(1);
        assert!(state.settings.graphics.fullscreen);

        state.selected_row = 11;
        state.adjust_selected(1);
        assert!(!state.settings.graphics.vsync);

        state.selected_row = 12;
        state.adjust_selected(1);
        assert_eq!(state.settings.audio.ambient_volume, 90);

        state.selected_row = 13;
        state.adjust_selected(-1);
        assert_eq!(state.settings.gameplay.text_speed, 1);

        state.selected_row = 14;
        state.adjust_selected(1);
        assert!(state.settings.gameplay.wait_mode_atb);

        state.selected_row = 15;
        state.adjust_selected(1);
        assert_eq!(state.settings.gameplay.turbo_multiplier, 3);

        // Switch to Keyboard tab: verify core + directional + Turbo rebind & reset.
        state.switch_tab(1);
        assert_eq!(state.active_tab, SettingsTab::Keyboard);
        assert_eq!(state.rows().len(), RebindAction::ALL.len());
        state.selected_row = 0;
        assert!(state.begin_rebind());
        assert_eq!(
            state.awaiting_rebind,
            Some(RebindTarget::Keyboard(RebindAction::Confirm))
        );
        assert!(state.apply_rebind_key(KeyCode::Space));
        assert_eq!(state.settings.input.confirm, "Space");
        assert!(state.awaiting_rebind.is_none());

        state.selected_row = 8; // Turbo
        assert!(state.begin_rebind());
        assert!(state.apply_rebind_key(KeyCode::KeyT));
        assert_eq!(state.settings.input.turbo, "KeyT");

        // Switch to Gamepad tab: verify live capture + Left/Right cycling + per-tab reset.
        state.switch_tab(1);
        assert_eq!(state.active_tab, SettingsTab::Gamepad);
        assert_eq!(state.rows().len(), GamepadRebindAction::ALL.len());
        state.selected_row = 4; // Turbo
        assert!(state.begin_rebind());
        assert_eq!(
            state.awaiting_rebind,
            Some(RebindTarget::Gamepad(GamepadRebindAction::Turbo))
        );
        assert!(state.apply_rebind_gamepad(GamepadButton::LeftTrigger2, ControllerGlyphs::Xbox));
        assert_eq!(state.settings.input.gamepad.turbo, "LeftTrigger2");
        assert!(state.cycle_selected_gamepad_binding(1, ControllerGlyphs::Xbox));
        assert_ne!(state.settings.input.gamepad.turbo, "LeftTrigger2");

        // Resetting on Gamepad tab restores gamepad defaults without clobbering keyboard binds.
        state.reset_keybinds();
        assert_eq!(state.settings.input.gamepad.turbo, "RightTrigger2");
        assert_eq!(state.settings.input.confirm, "Space");

        // Resetting on Keyboard tab restores keyboard defaults.
        state.switch_tab(-1);
        assert_eq!(state.active_tab, SettingsTab::Keyboard);
        state.reset_keybinds();
        assert_eq!(state.settings.input.confirm, "KeyZ");
        assert_eq!(state.settings.input.turbo, "F4");
    }
}
