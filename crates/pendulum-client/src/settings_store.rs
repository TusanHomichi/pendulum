use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::*;
use pendulum_schema::PlayerSettings;

pub const SETTINGS_ROW_COUNT: usize = 10;

/// Live player settings resource + settings overlay navigation state.
#[derive(Resource, Debug, Clone)]
pub struct SettingsState {
    pub settings: PlayerSettings,
    pub path: PathBuf,
    pub menu_open: bool,
    pub selected_row: usize,
    pub dirty: bool,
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
    }

    /// Applies an increment (`+1`) or decrement (`-1`) to the selected option row.
    pub fn adjust_selected(&mut self, delta: i8) {
        let g = &mut self.settings.graphics;
        let a = &mut self.settings.audio;
        let i = &mut self.settings.input;

        match self.selected_row {
            0 => g.aspect_mode = g.aspect_mode.next(),
            1 => g.scaling = g.scaling.next(),
            2 => g.shader = g.shader.next(),
            3 => g.frame_pacing = g.frame_pacing.next(),
            4 => g.font_style = g.font_style.next(),
            5 => a.source = a.source.next(),
            6 => a.master_volume = step_volume(a.master_volume, delta),
            7 => a.music_volume = step_volume(a.music_volume, delta),
            8 => a.sfx_volume = step_volume(a.sfx_volume, delta),
            9 => i.glyphs = i.glyphs.next(),
            _ => return,
        }
        self.dirty = true;
    }

    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let g = &self.settings.graphics;
        let a = &self.settings.audio;
        let i = &self.settings.input;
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
        ]
    }
}

fn step_volume(current: u8, delta: i8) -> u8 {
    let step: i16 = if delta < 0 { -10 } else { 10 };
    (i16::from(current) + step).clamp(0, 100) as u8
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
    }
}
