use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::*;
use pendulum_schema::PlayerSettings;

use crate::input_map::{RebindAction, assign_binding, key_display_label, reset_default_bindings};

pub const SETTINGS_ROW_COUNT: usize = 20;

/// Live player settings resource + settings overlay navigation state.
#[derive(Resource, Debug, Clone)]
pub struct SettingsState {
    pub settings: PlayerSettings,
    pub path: PathBuf,
    pub menu_open: bool,
    pub selected_row: usize,
    pub dirty: bool,
    pub awaiting_rebind: Option<RebindAction>,
    pub status_note: Option<String>,
}

impl SettingsState {
    pub fn load_or_default(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let settings = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<PlayerSettings>(&text).ok())
            .unwrap_or_default();
        Self {
            settings,
            path,
            menu_open: false,
            selected_row: 0,
            dirty: false,
            awaiting_rebind: None,
            status_note: None,
        }
    }

    pub fn save_if_dirty(&mut self) {
        if !self.dirty {
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.settings) {
            if let Some(parent) = self.path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&self.path, format!("{json}\n"));
        }
        self.dirty = false;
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

    #[test]
    fn cycles_graphics_options_and_clamps_volumes() {
        let mut state = SettingsState {
            settings: PlayerSettings::default(),
            path: PathBuf::from("nonexistent-test-settings.json"),
            menu_open: true,
            selected_row: 0,
            dirty: false,
            awaiting_rebind: None,
            status_note: None,
        };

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
