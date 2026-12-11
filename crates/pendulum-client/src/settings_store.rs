use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::prelude::*;
use pendulum_schema::PlayerSettings;

use crate::input_map::{RebindAction, assign_binding, key_display_label, reset_default_bindings};
use crate::settings_file::{self, Persistence, SettingsFileError};

pub const SETTINGS_ROW_COUNT: usize = 20;

/// Result of [`SettingsState::save_if_dirty`].
#[derive(Debug, Clone)]
pub enum SaveOutcome {
    Clean,
    Saved,
    Locked(Arc<SettingsFileError>),
    Failed(Arc<SettingsFileError>),
}

impl SaveOutcome {
    pub fn error(&self) -> Option<&SettingsFileError> {
        match self {
            Self::Locked(err) | Self::Failed(err) => Some(err),
            Self::Clean | Self::Saved => None,
        }
    }
}

/// Live player settings resource + settings overlay navigation state.
#[derive(Resource, Debug, Clone)]
pub struct SettingsState {
    pub settings: PlayerSettings,
    pub path: PathBuf,
    /// True when `settings` came from the player's file rather than defaults.
    pub loaded_from_file: bool,
    /// Whether changes may be written back to `path` this session.
    pub persistence: Persistence,
    /// Startup notice when `path` could not be used as-is.
    pub load_notice: Option<String>,
    /// Latest save lock or write error, retained until a subsequent save succeeds.
    pub last_save_error: Option<Arc<SettingsFileError>>,
    pub menu_open: bool,
    pub selected_row: usize,
    pub dirty: bool,
    pub awaiting_rebind: Option<RebindAction>,
    pub status_note: Option<String>,
}

impl SettingsState {
    /// Logs any startup settings-file load notice. Must be called after Bevy's
    /// `LogPlugin` is added so the global log subscriber is installed.
    pub fn log_load_notice(&self) {
        if let Some(notice) = &self.load_notice {
            error!("{notice}");
        }
    }

    /// Loads the player's settings. A missing file gives defaults; a file that
    /// can't be used is kept (see [`settings_file::load`]) and [`Self::load_notice`]
    /// tells the player why.
    pub fn load_or_default(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let loaded = settings_file::load(&path);
        Self {
            settings: loaded.settings,
            path,
            loaded_from_file: loaded.from_file,
            persistence: loaded.persistence,
            load_notice: loaded.notice,
            last_save_error: None,
            menu_open: false,
            selected_row: 0,
            dirty: false,
            awaiting_rebind: None,
            status_note: None,
        }
    }

    /// Settings held only in memory, for tests that never touch disk.
    #[cfg(test)]
    pub fn in_memory(settings: PlayerSettings, path: impl Into<PathBuf>) -> Self {
        Self {
            settings,
            path: path.into(),
            loaded_from_file: false,
            persistence: Persistence::Writable,
            load_notice: None,
            last_save_error: None,
            menu_open: false,
            selected_row: 0,
            dirty: false,
            awaiting_rebind: None,
            status_note: None,
        }
    }

    /// Notice shown in the Settings overlay footer when loading or saving failed.
    pub fn persistence_notice(&self) -> Option<String> {
        if let Some(err) = &self.last_save_error {
            return Some(format!("Settings not saved: {err}."));
        }
        self.load_notice.clone()
    }

    /// Writes pending changes. When saving is locked or the write fails, the
    /// changes stay pending, [`Self::last_save_error`] records why, and callers
    /// receive the typed [`SaveOutcome`].
    pub fn save_if_dirty(&mut self) -> SaveOutcome {
        if !self.dirty {
            return SaveOutcome::Clean;
        }
        if let Persistence::Locked(reason) = &self.persistence {
            let reason = Arc::clone(reason);
            self.last_save_error = Some(Arc::clone(&reason));
            return SaveOutcome::Locked(reason);
        }
        match settings_file::save(&self.path, &self.settings) {
            Ok(()) => {
                self.dirty = false;
                self.last_save_error = None;
                SaveOutcome::Saved
            }
            Err(err) => {
                error!("{err}");
                let err = Arc::new(err);
                self.last_save_error = Some(Arc::clone(&err));
                SaveOutcome::Failed(err)
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = SETTINGS_ROW_COUNT as isize;
        let next = (self.selected_row as isize + delta).rem_euclid(len);
        self.selected_row = next as usize;
        self.status_note = None;
    }

    pub fn selected_rebind_action(&self) -> Option<RebindAction> {
        match self.selected_row {
            16 => Some(RebindAction::Confirm),
            17 => Some(RebindAction::Cancel),
            18 => Some(RebindAction::Menu),
            19 => Some(RebindAction::Settings),
            _ => None,
        }
    }

    pub fn begin_rebind(&mut self) -> bool {
        let Some(action) = self.selected_rebind_action() else {
            return false;
        };
        self.awaiting_rebind = Some(action);
        self.status_note = Some(format!(
            "Press a key for {} (F1 cancels)...",
            action.label()
        ));
        true
    }

    pub fn apply_rebind_key(&mut self, key: KeyCode) -> bool {
        let Some(action) = self.awaiting_rebind else {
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

    pub fn reset_keybinds(&mut self) {
        reset_default_bindings(&mut self.settings.input);
        self.awaiting_rebind = None;
        self.dirty = true;
        self.status_note = Some("Restored default keybindings.".to_string());
    }

    /// Applies an increment (`+1`) or decrement (`-1`) to the selected option row.
    pub fn adjust_selected(&mut self, delta: i8) {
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

    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let g = &self.settings.graphics;
        let a = &self.settings.audio;
        let gp = &self.settings.gameplay;
        let i = &self.settings.input;
        let bind_value = |action: RebindAction, key_name: &str| {
            if self.awaiting_rebind == Some(action) {
                "[Press key... F1 cancels]".to_string()
            } else {
                key_display_label(key_name)
            }
        };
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
            (
                "Bind Confirm",
                bind_value(RebindAction::Confirm, &i.confirm),
            ),
            ("Bind Cancel", bind_value(RebindAction::Cancel, &i.cancel)),
            ("Bind Menu", bind_value(RebindAction::Menu, &i.menu)),
            (
                "Bind Settings",
                bind_value(RebindAction::Settings, &i.settings),
            ),
        ]
    }
}

fn step_clamped(current: u8, step: i16, min: i16, max: i16, delta: i8) -> u8 {
    let signed = if delta < 0 { -step } else { step };
    (i16::from(current) + signed).clamp(min, max) as u8
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{AspectMode, ShaderPreset};

    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pendulum-settings-store-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every file in `dir` holding exactly `bytes`.
    fn files_holding(dir: &Path, bytes: &[u8]) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| std::fs::read(path).is_ok_and(|held| held == bytes))
            .collect()
    }

    #[test]
    fn a_damaged_settings_file_survives_a_settings_change() {
        let dir = scratch_dir("damaged");
        let path = dir.join("settings.json");
        let damaged = b"{\"version\": 1, \"input\": {\"confirm\": \"KeyZ\",}}";
        std::fs::write(&path, damaged).unwrap();

        let mut state = SettingsState::load_or_default(&path);
        assert!(state.load_notice.is_some(), "the player is told");
        assert!(state.persistence_notice().is_some());
        assert!(matches!(state.persistence, Persistence::Writable));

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
        let saved: PlayerSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.audio.master_volume, 10);
    }

    #[test]
    fn a_newer_builds_settings_file_is_never_overwritten() {
        let dir = scratch_dir("newer");
        let path = dir.join("settings.json");
        let newer = format!(
            "{{\"version\": {}, \"future_field\": [1, 2, 3]}}",
            pendulum_schema::PLAYER_SETTINGS_VERSION + 1
        );
        std::fs::write(&path, &newer).unwrap();

        let mut state = SettingsState::load_or_default(&path);
        assert!(matches!(
            &state.persistence,
            Persistence::Locked(err) if matches!(**err, SettingsFileError::NewerVersion { .. })
        ));
        state.settings.audio.master_volume = 10;
        state.dirty = true;
        let outcome = state.save_if_dirty();

        assert!(matches!(
            outcome,
            SaveOutcome::Locked(ref err) if matches!(**err, SettingsFileError::NewerVersion { .. })
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
        assert!(state.dirty, "the change is still pending");
        assert!(matches!(
            state.last_save_error.as_deref(),
            Some(SettingsFileError::NewerVersion { .. })
        ));
        assert!(state.persistence_notice().is_some(), "the player is told");
    }

    #[test]
    fn a_failed_save_is_reported_and_stays_pending() {
        let dir = scratch_dir("failed-write");
        let missing_sub = dir.join("sub");
        let mut state = SettingsState::load_or_default(missing_sub.join("settings.json"));
        assert!(
            matches!(state.persistence, Persistence::Writable),
            "missing file must start writable so save_if_dirty exercises the write path"
        );

        // Replace the yet-to-be-created directory with a regular file so save fails on write.
        std::fs::write(&missing_sub, b"blocker").unwrap();
        state.settings.audio.master_volume = 10;
        state.dirty = true;
        let outcome = state.save_if_dirty();

        assert!(matches!(
            outcome,
            SaveOutcome::Failed(ref err) if matches!(**err, SettingsFileError::Write { .. })
        ));
        assert!(state.dirty, "the change is still pending");
        assert!(matches!(
            state.last_save_error.as_deref(),
            Some(SettingsFileError::Write { .. })
        ));
        assert!(state.persistence_notice().is_some(), "the player is told");
    }

    #[test]
    fn rebind_note_survives_a_locked_save_attempt() {
        let dir = scratch_dir("locked-rebind");
        let path = dir.join("settings.json");
        let newer = format!(
            "{{\"version\": {}}}",
            pendulum_schema::PLAYER_SETTINGS_VERSION + 1
        );
        std::fs::write(&path, &newer).unwrap();

        let mut state = SettingsState::load_or_default(&path);
        state.selected_row = 16;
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

        state.selected_row = 16;
        assert!(state.begin_rebind());
        assert_eq!(state.awaiting_rebind, Some(RebindAction::Confirm));
        assert!(state.apply_rebind_key(KeyCode::Space));
        assert_eq!(state.settings.input.confirm, "Space");
        assert!(state.awaiting_rebind.is_none());

        state.reset_keybinds();
        assert_eq!(state.settings.input.confirm, "KeyZ");
        assert_eq!(state.rows().len(), SETTINGS_ROW_COUNT);
    }
}
