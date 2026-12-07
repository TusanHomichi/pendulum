use bevy::input::InputSystems;
use bevy::prelude::*;
use pendulum_schema::{ControllerGlyphs, InputBindings};

use crate::settings_store::SettingsState;

/// Per-frame gamepad/handheld input snapshot synchronized in `PreUpdate` after `InputSystems`.
#[derive(Resource, Debug, Default, Clone)]
pub struct GamepadInputState {
    pub connected: bool,
    pub detected_glyphs: Option<ControllerGlyphs>,
    pub move_x: i8,
    pub move_y: i8,
    pub nav_up: bool,
    pub nav_down: bool,
    pub nav_left: bool,
    pub nav_right: bool,
    pub confirm: bool,
    pub cancel: bool,
    pub menu: bool,
    pub settings: bool,
    pub turbo: bool,
    pub tab_prev: bool,
    pub tab_next: bool,
    pub launcher: bool,
    pub rescan: bool,
    pub apply: bool,
    prev_stick_x: i8,
    prev_stick_y: i8,
}

pub fn plugin(app: &mut App) {
    app.init_resource::<GamepadInputState>()
        .add_systems(PreUpdate, sync_gamepad_input.after(InputSystems));
}

pub fn detect_controller_glyphs(name: Option<&str>) -> ControllerGlyphs {
    let lower = name.unwrap_or_default().to_ascii_lowercase();
    if lower.contains("playstation")
        || lower.contains("dualshock")
        || lower.contains("dualsense")
        || lower.contains("sony")
    {
        ControllerGlyphs::PlayStation
    } else if lower.contains("nintendo")
        || lower.contains("switch")
        || lower.contains("pro controller")
        || lower.contains("joy-con")
        || lower.contains("snes")
    {
        ControllerGlyphs::Nintendo
    } else if lower.contains("steam")
        || lower.contains("deck")
        || lower.contains("valve")
        || lower.contains("rog ally")
        || lower.contains("legion go")
    {
        ControllerGlyphs::Handheld
    } else {
        ControllerGlyphs::Xbox
    }
}

pub fn resolve_effective_glyphs(
    setting: ControllerGlyphs,
    detected: Option<ControllerGlyphs>,
) -> ControllerGlyphs {
    match setting {
        ControllerGlyphs::Auto => detected.unwrap_or(ControllerGlyphs::Keyboard),
        explicit => explicit,
    }
}

fn step_stick_axis(value: f32, prev: i8) -> i8 {
    if value <= -0.55 {
        -1
    } else if value >= 0.55 {
        1
    } else if prev < 0 && value <= -0.35 {
        -1
    } else if prev > 0 && value >= 0.35 {
        1
    } else {
        0
    }
}

impl GamepadInputState {
    pub fn update_from_gamepads(
        &mut self,
        gamepads: &[(&Gamepad, Option<&str>)],
        glyph_setting: ControllerGlyphs,
    ) {
        self.connected = !gamepads.is_empty();

        let prev_stick_x = self.prev_stick_x;
        let prev_stick_y = self.prev_stick_y;

        let mut move_x = 0i8;
        let mut move_y = 0i8;
        let mut stick_x = 0i8;
        let mut stick_y = 0i8;
        let mut dpad_up_edge = false;
        let mut dpad_down_edge = false;
        let mut dpad_left_edge = false;
        let mut dpad_right_edge = false;

        let mut confirm = false;
        let mut cancel = false;
        let mut menu = false;
        let mut settings = false;
        let mut turbo = false;
        let mut tab_prev = false;
        let mut tab_next = false;
        let mut launcher = false;
        let mut rescan = false;
        let mut apply = false;
        let mut active_pad_glyphs: Option<ControllerGlyphs> = None;

        for &(gp, name) in gamepads {
            let pad_glyphs = detect_controller_glyphs(name);
            let effective_glyphs = resolve_effective_glyphs(glyph_setting, Some(pad_glyphs));
            let (confirm_btn, cancel_btn) = if effective_glyphs == ControllerGlyphs::Nintendo {
                (GamepadButton::East, GamepadButton::South)
            } else {
                (GamepadButton::South, GamepadButton::East)
            };

            let stick = gp.left_stick();
            if gp.pressed(GamepadButton::DPadLeft) || stick.x <= -0.45 {
                move_x = move_x.saturating_sub(1);
            }
            if gp.pressed(GamepadButton::DPadRight) || stick.x >= 0.45 {
                move_x = move_x.saturating_add(1);
            }
            if gp.pressed(GamepadButton::DPadUp) || stick.y >= 0.45 {
                move_y = move_y.saturating_sub(1);
            }
            if gp.pressed(GamepadButton::DPadDown) || stick.y <= -0.45 {
                move_y = move_y.saturating_add(1);
            }

            let sx = step_stick_axis(stick.x, prev_stick_x);
            let sy = step_stick_axis(-stick.y, prev_stick_y);
            if sx != 0 {
                stick_x = sx;
            }
            if sy != 0 {
                stick_y = sy;
            }

            dpad_up_edge |= gp.just_pressed(GamepadButton::DPadUp);
            dpad_down_edge |= gp.just_pressed(GamepadButton::DPadDown);
            dpad_left_edge |= gp.just_pressed(GamepadButton::DPadLeft);
            dpad_right_edge |= gp.just_pressed(GamepadButton::DPadRight);

            confirm |= gp.just_pressed(confirm_btn);
            cancel |= gp.just_pressed(cancel_btn);
            menu |= gp.just_pressed(GamepadButton::North);
            settings |= gp.just_pressed(GamepadButton::Start);
            launcher |= gp.just_pressed(GamepadButton::Select);
            turbo |= gp.just_pressed(GamepadButton::RightTrigger2);
            tab_prev |= gp.just_pressed(GamepadButton::LeftTrigger);
            tab_next |= gp.just_pressed(GamepadButton::RightTrigger);
            rescan |= gp.just_pressed(GamepadButton::West);
            apply |= gp.just_pressed(GamepadButton::North);

            let has_pad_input = gp.get_just_pressed().next().is_some()
                || gp.get_pressed().next().is_some()
                || stick.x.abs() >= 0.45
                || stick.y.abs() >= 0.45;
            if has_pad_input && active_pad_glyphs.is_none() {
                active_pad_glyphs = Some(pad_glyphs);
            }
        }

        self.detected_glyphs = if gamepads.is_empty() {
            None
        } else if let Some(active) = active_pad_glyphs {
            Some(active)
        } else if let Some(prev) = self.detected_glyphs
            && gamepads
                .iter()
                .any(|(_, name)| detect_controller_glyphs(*name) == prev)
        {
            Some(prev)
        } else {
            gamepads
                .first()
                .map(|(_, name)| detect_controller_glyphs(*name))
        };

        self.move_x = move_x.clamp(-1, 1);
        self.move_y = move_y.clamp(-1, 1);
        self.nav_left = dpad_left_edge || (stick_x == -1 && prev_stick_x != -1);
        self.nav_right = dpad_right_edge || (stick_x == 1 && prev_stick_x != 1);
        self.nav_up = dpad_up_edge || (stick_y == -1 && prev_stick_y != -1);
        self.nav_down = dpad_down_edge || (stick_y == 1 && prev_stick_y != 1);
        self.prev_stick_x = stick_x;
        self.prev_stick_y = stick_y;

        self.confirm = confirm;
        self.cancel = cancel;
        self.menu = menu;
        self.settings = settings;
        self.turbo = turbo;
        self.tab_prev = tab_prev;
        self.tab_next = tab_next;
        self.launcher = launcher;
        self.rescan = rescan;
        self.apply = apply;
    }
}

fn sync_gamepad_input(
    gamepads: Query<(&Gamepad, Option<&Name>)>,
    settings: Option<Res<SettingsState>>,
    mut state: ResMut<GamepadInputState>,
) {
    let glyph_setting = settings
        .as_ref()
        .map_or(ControllerGlyphs::Auto, |s| s.settings.input.glyphs);
    let collected: Vec<(&Gamepad, Option<&str>)> = gamepads
        .iter()
        .map(|(gp, name)| (gp, name.map(Name::as_str)))
        .collect();
    state.update_from_gamepads(&collected, glyph_setting);
}

/// Player actions that can be customized via Settings -> Bind ... rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindAction {
    Confirm,
    Cancel,
    Menu,
    Settings,
}

impl RebindAction {
    pub const ALL: [Self; 4] = [Self::Confirm, Self::Cancel, Self::Menu, Self::Settings];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirm => "Confirm",
            Self::Cancel => "Cancel",
            Self::Menu => "Menu",
            Self::Settings => "Settings",
        }
    }
}

const KEY_TABLE: &[(KeyCode, &str, &str)] = &[
    (KeyCode::KeyA, "KeyA", "A"),
    (KeyCode::KeyB, "KeyB", "B"),
    (KeyCode::KeyC, "KeyC", "C"),
    (KeyCode::KeyD, "KeyD", "D"),
    (KeyCode::KeyE, "KeyE", "E"),
    (KeyCode::KeyF, "KeyF", "F"),
    (KeyCode::KeyG, "KeyG", "G"),
    (KeyCode::KeyH, "KeyH", "H"),
    (KeyCode::KeyI, "KeyI", "I"),
    (KeyCode::KeyJ, "KeyJ", "J"),
    (KeyCode::KeyK, "KeyK", "K"),
    (KeyCode::KeyL, "KeyL", "L"),
    (KeyCode::KeyM, "KeyM", "M"),
    (KeyCode::KeyN, "KeyN", "N"),
    (KeyCode::KeyO, "KeyO", "O"),
    (KeyCode::KeyP, "KeyP", "P"),
    (KeyCode::KeyQ, "KeyQ", "Q"),
    (KeyCode::KeyR, "KeyR", "R"),
    (KeyCode::KeyS, "KeyS", "S"),
    (KeyCode::KeyT, "KeyT", "T"),
    (KeyCode::KeyU, "KeyU", "U"),
    (KeyCode::KeyV, "KeyV", "V"),
    (KeyCode::KeyW, "KeyW", "W"),
    (KeyCode::KeyX, "KeyX", "X"),
    (KeyCode::KeyY, "KeyY", "Y"),
    (KeyCode::KeyZ, "KeyZ", "Z"),
    (KeyCode::Digit0, "Digit0", "0"),
    (KeyCode::Digit1, "Digit1", "1"),
    (KeyCode::Digit2, "Digit2", "2"),
    (KeyCode::Digit3, "Digit3", "3"),
    (KeyCode::Digit4, "Digit4", "4"),
    (KeyCode::Digit5, "Digit5", "5"),
    (KeyCode::Digit6, "Digit6", "6"),
    (KeyCode::Digit7, "Digit7", "7"),
    (KeyCode::Digit8, "Digit8", "8"),
    (KeyCode::Digit9, "Digit9", "9"),
    (KeyCode::Enter, "Enter", "Enter"),
    (KeyCode::Space, "Space", "Space"),
    (KeyCode::Escape, "Escape", "Esc"),
    (KeyCode::Tab, "Tab", "Tab"),
    (KeyCode::Backspace, "Backspace", "Bksp"),
    (KeyCode::ShiftLeft, "ShiftLeft", "LShift"),
    (KeyCode::ShiftRight, "ShiftRight", "RShift"),
    (KeyCode::ControlLeft, "ControlLeft", "LCtrl"),
    (KeyCode::ControlRight, "ControlRight", "RCtrl"),
    (KeyCode::ArrowUp, "ArrowUp", "Up"),
    (KeyCode::ArrowDown, "ArrowDown", "Down"),
    (KeyCode::ArrowLeft, "ArrowLeft", "Left"),
    (KeyCode::ArrowRight, "ArrowRight", "Right"),
    (KeyCode::BracketLeft, "BracketLeft", "["),
    (KeyCode::BracketRight, "BracketRight", "]"),
    (KeyCode::Comma, "Comma", ","),
    (KeyCode::Period, "Period", "."),
    (KeyCode::Slash, "Slash", "/"),
    (KeyCode::Semicolon, "Semicolon", ";"),
    (KeyCode::Quote, "Quote", "'"),
    (KeyCode::Minus, "Minus", "-"),
    (KeyCode::Equal, "Equal", "="),
    (KeyCode::F1, "F1", "F1"),
    (KeyCode::F2, "F2", "F2"),
    (KeyCode::F3, "F3", "F3"),
    (KeyCode::F4, "F4", "F4"),
    (KeyCode::F5, "F5", "F5"),
    (KeyCode::F6, "F6", "F6"),
    (KeyCode::F7, "F7", "F7"),
    (KeyCode::F8, "F8", "F8"),
    (KeyCode::F9, "F9", "F9"),
    (KeyCode::F10, "F10", "F10"),
    (KeyCode::F11, "F11", "F11"),
    (KeyCode::F12, "F12", "F12"),
];

pub fn parse_key_code(name: &str) -> Option<KeyCode> {
    let trimmed = name.trim();
    KEY_TABLE
        .iter()
        .find(|(_, canonical, _)| canonical.eq_ignore_ascii_case(trimmed))
        .map(|(code, _, _)| *code)
}

pub fn key_code_name(key: KeyCode) -> Option<&'static str> {
    KEY_TABLE
        .iter()
        .find(|(code, _, _)| *code == key)
        .map(|(_, canonical, _)| *canonical)
}

pub fn key_display_label(name: &str) -> String {
    let trimmed = name.trim();
    if let Some((_, _, short)) = KEY_TABLE
        .iter()
        .find(|(_, canonical, _)| canonical.eq_ignore_ascii_case(trimmed))
    {
        return (*short).to_string();
    }
    trimmed.to_string()
}

/// Function keys reserved for engine tools/overlays (`F1`..`F6`).
pub fn is_reserved_system_key(key: KeyCode) -> bool {
    matches!(
        key,
        KeyCode::F1 | KeyCode::F2 | KeyCode::F3 | KeyCode::F4 | KeyCode::F5 | KeyCode::F6
    )
}

fn primary_keys(bindings: &InputBindings) -> [KeyCode; 4] {
    [
        parse_key_code(&bindings.confirm).unwrap_or(KeyCode::KeyZ),
        parse_key_code(&bindings.cancel).unwrap_or(KeyCode::KeyX),
        parse_key_code(&bindings.menu).unwrap_or(KeyCode::KeyC),
        parse_key_code(&bindings.settings).unwrap_or(KeyCode::Escape),
    ]
}

fn key_short_label(key: KeyCode) -> String {
    key_code_name(key)
        .map(key_display_label)
        .unwrap_or_else(|| format!("{key:?}"))
}

fn is_secondary_unclaimed(candidate: KeyCode, primaries: [KeyCode; 4], owner_idx: usize) -> bool {
    !primaries
        .iter()
        .enumerate()
        .any(|(idx, &key)| idx != owner_idx && key == candidate)
}

fn secondary_unclaimed(
    keys: &ButtonInput<KeyCode>,
    candidate: KeyCode,
    primaries: [KeyCode; 4],
    owner_idx: usize,
) -> bool {
    is_secondary_unclaimed(candidate, primaries, owner_idx) && keys.just_pressed(candidate)
}

pub fn confirm_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[0])
        || secondary_unclaimed(keys, KeyCode::Enter, p, 0)
        || secondary_unclaimed(keys, KeyCode::Space, p, 0)
}

pub fn cancel_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[1]) || secondary_unclaimed(keys, KeyCode::Backspace, p, 1)
}

pub fn menu_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[2])
        || secondary_unclaimed(keys, KeyCode::Tab, p, 2)
        || secondary_unclaimed(keys, KeyCode::KeyM, p, 2)
}

pub fn settings_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[3]) || keys.just_pressed(KeyCode::F1)
}

/// Returns `true` when `Escape` is not bound as primary key for Confirm, Cancel, or Menu.
pub fn escape_dismiss_available(bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    p[0] != KeyCode::Escape && p[1] != KeyCode::Escape && p[2] != KeyCode::Escape
}

/// Returns `true` when `Escape` is pressed and not bound as primary key for Confirm, Cancel, or Menu.
pub fn escape_dismiss_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    escape_dismiss_available(bindings) && keys.just_pressed(KeyCode::Escape)
}

pub fn action_primary_label(bindings: &InputBindings, action: RebindAction) -> String {
    let p = primary_keys(bindings);
    let idx = match action {
        RebindAction::Confirm => 0,
        RebindAction::Cancel => 1,
        RebindAction::Menu => 2,
        RebindAction::Settings => 3,
    };
    key_short_label(p[idx])
}

pub fn confirm_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    let mut label = key_short_label(p[0]);
    if p[0] != KeyCode::Enter && is_secondary_unclaimed(KeyCode::Enter, p, 0) {
        label.push_str("/Enter");
    }
    label
}

pub fn confirm_full_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    let mut label = key_short_label(p[0]);
    if p[0] != KeyCode::Enter && is_secondary_unclaimed(KeyCode::Enter, p, 0) {
        label.push_str(" / Enter");
    }
    if p[0] != KeyCode::Space && is_secondary_unclaimed(KeyCode::Space, p, 0) {
        label.push_str(" / Space");
    }
    label
}

pub fn cancel_hint_label(bindings: &InputBindings) -> String {
    action_primary_label(bindings, RebindAction::Cancel)
}

pub fn cancel_or_escape_hint_label(bindings: &InputBindings) -> String {
    let mut label = cancel_hint_label(bindings);
    if escape_dismiss_available(bindings) {
        label.push_str("/Esc");
    }
    label
}

pub fn menu_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    let mut label = key_short_label(p[2]);
    if p[2] != KeyCode::Tab && is_secondary_unclaimed(KeyCode::Tab, p, 2) {
        label.push_str("/Tab");
    }
    label
}

pub fn menu_close_hint_label(bindings: &InputBindings) -> String {
    let mut label = menu_hint_label(bindings);
    if escape_dismiss_available(bindings) {
        label.push_str("/Esc");
    }
    label
}

pub fn settings_close_hint_label(bindings: &InputBindings) -> String {
    format!(
        "{}/F1",
        action_primary_label(bindings, RebindAction::Settings)
    )
}

fn binding_slot_mut(bindings: &mut InputBindings, action: RebindAction) -> &mut String {
    match action {
        RebindAction::Confirm => &mut bindings.confirm,
        RebindAction::Cancel => &mut bindings.cancel,
        RebindAction::Menu => &mut bindings.menu,
        RebindAction::Settings => &mut bindings.settings,
    }
}

/// Assigns `key` to `action`, rejecting reserved keys and swapping duplicate action bindings cleanly.
pub fn assign_binding(
    bindings: &mut InputBindings,
    action: RebindAction,
    key: KeyCode,
) -> Result<String, String> {
    if is_reserved_system_key(key) {
        let label = key_code_name(key).unwrap_or("Key");
        return Err(format!("{label} is reserved for system overlays/tools."));
    }
    let Some(new_name) = key_code_name(key) else {
        return Err("Unsupported key for binding.".to_string());
    };
    let old_name = binding_slot_mut(bindings, action).clone();
    if old_name.eq_ignore_ascii_case(new_name) {
        return Ok(format!(
            "{} kept as {}.",
            action.label(),
            key_display_label(new_name)
        ));
    }

    let mut swapped_with: Option<RebindAction> = None;
    for other in RebindAction::ALL {
        if other == action {
            continue;
        }
        let slot = binding_slot_mut(bindings, other);
        if slot.eq_ignore_ascii_case(new_name) {
            *slot = old_name.clone();
            swapped_with = Some(other);
        }
    }
    *binding_slot_mut(bindings, action) = new_name.to_string();

    Ok(match swapped_with {
        Some(other) => format!(
            "Bound {} to {} (swapped with {}).",
            action.label(),
            key_display_label(new_name),
            other.label()
        ),
        None => format!(
            "Bound {} to {}.",
            action.label(),
            key_display_label(new_name)
        ),
    })
}

/// Restores default Confirm/Cancel/Menu/Settings key names while preserving controller glyph preference.
pub fn reset_default_bindings(bindings: &mut InputBindings) {
    let defaults = InputBindings::default();
    bindings.confirm = defaults.confirm;
    bindings.cancel = defaults.cancel;
    bindings.menu = defaults.menu;
    bindings.settings = defaults.settings;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: KeyCode) -> ButtonInput<KeyCode> {
        let mut keys = ButtonInput::default();
        keys.press(key);
        keys
    }

    #[test]
    fn key_table_roundtrips_and_formats_labels() {
        for &(code, name, _short) in KEY_TABLE {
            assert_eq!(parse_key_code(name), Some(code));
            assert_eq!(key_code_name(code), Some(name));
        }
        assert_eq!(key_display_label("KeyZ"), "Z");
        assert_eq!(key_display_label("Escape"), "Esc");
        assert_eq!(key_display_label("Backspace"), "Bksp");
        assert_eq!(key_display_label("BracketLeft"), "[");
    }

    #[test]
    fn secondary_keys_stay_conflict_free_when_rebound() {
        let mut bindings = InputBindings::default();
        assign_binding(&mut bindings, RebindAction::Cancel, KeyCode::Space).unwrap();

        let space_press = press(KeyCode::Space);
        assert!(cancel_just_pressed(&space_press, &bindings));
        assert!(
            !confirm_just_pressed(&space_press, &bindings),
            "secondary Space must not trigger Confirm when bound to Cancel"
        );

        let enter_press = press(KeyCode::Enter);
        assert!(confirm_just_pressed(&enter_press, &bindings));
    }

    #[test]
    fn duplicate_rebind_swaps_actions_and_rejects_reserved_keys() {
        let mut bindings = InputBindings::default();
        let err = assign_binding(&mut bindings, RebindAction::Confirm, KeyCode::F3).unwrap_err();
        assert!(err.contains("F3"));
        assert_eq!(bindings.confirm, "KeyZ");

        let msg = assign_binding(&mut bindings, RebindAction::Confirm, KeyCode::KeyX).unwrap();
        assert!(msg.contains("swapped"));
        assert_eq!(bindings.confirm, "KeyX");
        assert_eq!(bindings.cancel, "KeyZ");

        reset_default_bindings(&mut bindings);
        assert_eq!(bindings.confirm, "KeyZ");
        assert_eq!(bindings.cancel, "KeyX");
    }

    #[test]
    fn escape_dismiss_respects_rebound_actions() {
        let esc = press(KeyCode::Escape);
        let mut bindings = InputBindings::default();
        assert!(escape_dismiss_just_pressed(&esc, &bindings));

        assign_binding(&mut bindings, RebindAction::Confirm, KeyCode::Escape).unwrap();
        assert!(!escape_dismiss_just_pressed(&esc, &bindings));
        assert!(confirm_just_pressed(&esc, &bindings));

        assign_binding(&mut bindings, RebindAction::Cancel, KeyCode::Escape).unwrap();
        assert!(!escape_dismiss_just_pressed(&esc, &bindings));
        assert!(cancel_just_pressed(&esc, &bindings));

        assign_binding(&mut bindings, RebindAction::Menu, KeyCode::Escape).unwrap();
        assert!(!escape_dismiss_just_pressed(&esc, &bindings));
        assert!(menu_just_pressed(&esc, &bindings));
    }

    #[test]
    fn hint_labels_reflect_rebound_keys_and_omit_claimed_secondaries() {
        let defaults = InputBindings::default();
        assert_eq!(confirm_hint_label(&defaults), "Z/Enter");
        assert_eq!(confirm_full_hint_label(&defaults), "Z / Enter / Space");
        assert_eq!(cancel_hint_label(&defaults), "X");
        assert_eq!(cancel_or_escape_hint_label(&defaults), "X/Esc");
        assert_eq!(menu_hint_label(&defaults), "C/Tab");
        assert_eq!(menu_close_hint_label(&defaults), "C/Tab/Esc");
        assert_eq!(settings_close_hint_label(&defaults), "Esc/F1");

        let mut clean = InputBindings::default();
        assign_binding(&mut clean, RebindAction::Confirm, KeyCode::KeyJ).unwrap();
        assign_binding(&mut clean, RebindAction::Cancel, KeyCode::KeyQ).unwrap();
        assign_binding(&mut clean, RebindAction::Menu, KeyCode::KeyK).unwrap();
        assign_binding(&mut clean, RebindAction::Settings, KeyCode::KeyO).unwrap();
        assert_eq!(confirm_hint_label(&clean), "J/Enter");
        assert_eq!(confirm_full_hint_label(&clean), "J / Enter / Space");
        assert_eq!(cancel_hint_label(&clean), "Q");
        assert_eq!(cancel_or_escape_hint_label(&clean), "Q/Esc");
        assert_eq!(menu_hint_label(&clean), "K/Tab");
        assert_eq!(menu_close_hint_label(&clean), "K/Tab/Esc");
        assert_eq!(settings_close_hint_label(&clean), "O/F1");

        let mut conflict = InputBindings::default();
        assign_binding(&mut conflict, RebindAction::Confirm, KeyCode::Escape).unwrap();
        assert_eq!(confirm_hint_label(&conflict), "Esc/Enter");
        assert_eq!(cancel_or_escape_hint_label(&conflict), "X");
        assert_eq!(menu_close_hint_label(&conflict), "C/Tab");
        assert_eq!(settings_close_hint_label(&conflict), "Z/F1");

        let mut secondary_claimed = InputBindings::default();
        assign_binding(&mut secondary_claimed, RebindAction::Cancel, KeyCode::Enter).unwrap();
        assign_binding(&mut secondary_claimed, RebindAction::Menu, KeyCode::Tab).unwrap();
        assign_binding(
            &mut secondary_claimed,
            RebindAction::Settings,
            KeyCode::Space,
        )
        .unwrap();
        assert_eq!(confirm_hint_label(&secondary_claimed), "Z");
        assert_eq!(confirm_full_hint_label(&secondary_claimed), "Z");
        assert_eq!(cancel_hint_label(&secondary_claimed), "Enter");
        assert_eq!(menu_hint_label(&secondary_claimed), "Tab");
        assert_eq!(settings_close_hint_label(&secondary_claimed), "Space/F1");
    }

    #[test]
    fn detect_and_resolve_controller_glyphs_across_devices() {
        assert_eq!(
            detect_controller_glyphs(Some("Sony DualSense Wireless Controller")),
            ControllerGlyphs::PlayStation
        );
        assert_eq!(
            detect_controller_glyphs(Some("Nintendo Switch Pro Controller")),
            ControllerGlyphs::Nintendo
        );
        assert_eq!(
            detect_controller_glyphs(Some("Steam Deck Controller")),
            ControllerGlyphs::Handheld
        );
        assert_eq!(
            detect_controller_glyphs(Some("Xbox Series X Controller")),
            ControllerGlyphs::Xbox
        );
        assert_eq!(detect_controller_glyphs(None), ControllerGlyphs::Xbox);

        assert_eq!(
            resolve_effective_glyphs(ControllerGlyphs::Auto, None),
            ControllerGlyphs::Keyboard
        );
        assert_eq!(
            resolve_effective_glyphs(ControllerGlyphs::Auto, Some(ControllerGlyphs::PlayStation)),
            ControllerGlyphs::PlayStation
        );
        assert_eq!(
            resolve_effective_glyphs(
                ControllerGlyphs::Nintendo,
                Some(ControllerGlyphs::PlayStation)
            ),
            ControllerGlyphs::Nintendo
        );
    }

    #[test]
    fn gamepad_input_state_maps_buttons_nintendo_swap_and_stick_hysteresis() {
        use bevy::input::gamepad::GamepadAxis;

        let mut state = GamepadInputState::default();
        let mut gp = Gamepad::default();
        gp.digital_mut().press(GamepadButton::South);
        gp.digital_mut().press(GamepadButton::Start);
        gp.digital_mut().press(GamepadButton::Select);
        gp.digital_mut().press(GamepadButton::North);
        gp.digital_mut().press(GamepadButton::West);
        gp.digital_mut().press(GamepadButton::LeftTrigger);
        gp.digital_mut().press(GamepadButton::RightTrigger);
        gp.digital_mut().press(GamepadButton::RightTrigger2);
        gp.digital_mut().press(GamepadButton::DPadLeft);
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.75);

        state.update_from_gamepads(
            &[(&gp, Some("Xbox One Controller"))],
            ControllerGlyphs::Auto,
        );
        assert!(state.connected);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));
        assert!(state.confirm);
        assert!(!state.cancel);
        assert!(state.menu);
        assert!(state.settings);
        assert!(state.launcher);
        assert!(state.rescan);
        assert!(state.apply);
        assert!(state.tab_prev);
        assert!(state.tab_next);
        assert!(state.turbo);
        assert_eq!(state.move_x, -1);
        assert_eq!(state.move_y, -1);
        assert!(state.nav_left);
        assert!(state.nav_up);

        // Next frame: stick stays at 0.45 (within hysteresis band >= 0.35) -> must NOT retrigger nav_up.
        gp.digital_mut().clear();
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.45);
        state.update_from_gamepads(
            &[(&gp, Some("Xbox One Controller"))],
            ControllerGlyphs::Auto,
        );
        assert!(!state.nav_up);
        assert_eq!(state.move_y, -1);

        // Release stick below hysteresis band -> clears stick latch without firing nav_up.
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.10);
        state.update_from_gamepads(
            &[(&gp, Some("Xbox One Controller"))],
            ControllerGlyphs::Auto,
        );
        assert!(!state.nav_up);
        assert_eq!(state.move_y, 0);

        // Push up past 0.55 again -> retriggers nav_up cleanly.
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.65);
        state.update_from_gamepads(
            &[(&gp, Some("Xbox One Controller"))],
            ControllerGlyphs::Auto,
        );
        assert!(state.nav_up);
        assert_eq!(state.move_y, -1);

        // Nintendo swaps Confirm (East) and Cancel (South).
        let mut nintendo = Gamepad::default();
        nintendo.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(
            &[(&nintendo, Some("Nintendo Switch Pro Controller"))],
            ControllerGlyphs::Auto,
        );
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Nintendo));
        assert!(state.confirm);
        assert!(!state.cancel);

        nintendo.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(
            &[(&nintendo, Some("Nintendo Switch Pro Controller"))],
            ControllerGlyphs::Auto,
        );
        assert!(state.cancel);
        assert!(!state.confirm);
    }

    #[test]
    fn mixed_controllers_resolve_face_buttons_per_pad() {
        let mut state = GamepadInputState::default();
        let mut nintendo = Gamepad::default();
        let mut xbox = Gamepad::default();
        fn pads<'a>(n: &'a Gamepad, x: &'a Gamepad) -> [(&'a Gamepad, Option<&'static str>); 2] {
            [
                (n, Some("Nintendo Switch Pro Controller")),
                (x, Some("Xbox Series X Controller")),
            ]
        }

        // Xbox (second in slice) South must Confirm, not Cancel, even with Nintendo first.
        xbox.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(&pads(&nintendo, &xbox), ControllerGlyphs::Auto);
        assert!(state.confirm);
        assert!(!state.cancel);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));

        // Next idle frame retains the last active controller's glyph layout.
        xbox.digital_mut().clear();
        state.update_from_gamepads(&pads(&nintendo, &xbox), ControllerGlyphs::Auto);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));

        // Xbox East must Cancel, not Confirm.
        xbox.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(&pads(&nintendo, &xbox), ControllerGlyphs::Auto);
        assert!(state.cancel);
        assert!(!state.confirm);

        // Nintendo (first in slice) East confirms and switches detected_glyphs back to Nintendo.
        xbox.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(&pads(&nintendo, &xbox), ControllerGlyphs::Auto);
        assert!(state.confirm);
        assert!(!state.cancel);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Nintendo));

        // Nintendo South cancels.
        nintendo.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(&pads(&nintendo, &xbox), ControllerGlyphs::Auto);
        assert!(state.cancel);
        assert!(!state.confirm);
    }
}
