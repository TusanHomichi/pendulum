mod gamepad;

use bevy::prelude::*;
use pendulum_schema::InputBindings;

pub use gamepad::*;

/// Player keyboard actions that can be customized via Settings -> Keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindAction {
    Confirm,
    Cancel,
    Menu,
    Settings,
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    Turbo,
}

impl RebindAction {
    pub const ALL: [Self; 9] = [
        Self::Confirm,
        Self::Cancel,
        Self::Menu,
        Self::Settings,
        Self::MoveUp,
        Self::MoveDown,
        Self::MoveLeft,
        Self::MoveRight,
        Self::Turbo,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirm => "Confirm",
            Self::Cancel => "Cancel",
            Self::Menu => "Menu",
            Self::Settings => "Settings",
            Self::MoveUp => "Move Up",
            Self::MoveDown => "Move Down",
            Self::MoveLeft => "Move Left",
            Self::MoveRight => "Move Right",
            Self::Turbo => "Turbo",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Confirm => 0,
            Self::Cancel => 1,
            Self::Menu => 2,
            Self::Settings => 3,
            Self::MoveUp => 4,
            Self::MoveDown => 5,
            Self::MoveLeft => 6,
            Self::MoveRight => 7,
            Self::Turbo => 8,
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

/// Function keys reserved for engine tools/overlays (`F1`, `F2`, `F3`, `F5`, `F6`).
/// (`F4` is the default `Turbo` binding and may be remapped freely.)
pub fn is_reserved_system_key(key: KeyCode) -> bool {
    matches!(
        key,
        KeyCode::F1 | KeyCode::F2 | KeyCode::F3 | KeyCode::F5 | KeyCode::F6
    )
}

fn primary_keys(bindings: &InputBindings) -> [KeyCode; 9] {
    [
        parse_key_code(&bindings.confirm).unwrap_or(KeyCode::KeyZ),
        parse_key_code(&bindings.cancel).unwrap_or(KeyCode::KeyX),
        parse_key_code(&bindings.menu).unwrap_or(KeyCode::KeyC),
        parse_key_code(&bindings.settings).unwrap_or(KeyCode::Escape),
        parse_key_code(&bindings.move_up).unwrap_or(KeyCode::ArrowUp),
        parse_key_code(&bindings.move_down).unwrap_or(KeyCode::ArrowDown),
        parse_key_code(&bindings.move_left).unwrap_or(KeyCode::ArrowLeft),
        parse_key_code(&bindings.move_right).unwrap_or(KeyCode::ArrowRight),
        parse_key_code(&bindings.turbo).unwrap_or(KeyCode::F4),
    ]
}

fn key_short_label(key: KeyCode) -> String {
    key_code_name(key)
        .map(key_display_label)
        .unwrap_or_else(|| format!("{key:?}"))
}

fn is_secondary_unclaimed(candidate: KeyCode, primaries: [KeyCode; 9], owner_idx: usize) -> bool {
    !primaries
        .iter()
        .enumerate()
        .any(|(idx, &key)| idx != owner_idx && key == candidate)
}

/// Returns `true` when `candidate` is not bound as the primary key of any keyboard action.
pub fn is_unclaimed_key(candidate: KeyCode, bindings: &InputBindings) -> bool {
    !primary_keys(bindings).contains(&candidate)
}

fn secondary_unclaimed(
    keys: &ButtonInput<KeyCode>,
    candidate: KeyCode,
    primaries: [KeyCode; 9],
    owner_idx: usize,
) -> bool {
    is_secondary_unclaimed(candidate, primaries, owner_idx) && keys.just_pressed(candidate)
}

fn secondary_unclaimed_pressed(
    keys: &ButtonInput<KeyCode>,
    candidate: KeyCode,
    primaries: [KeyCode; 9],
    owner_idx: usize,
) -> bool {
    is_secondary_unclaimed(candidate, primaries, owner_idx) && keys.pressed(candidate)
}

pub fn confirm_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[0])
        || secondary_unclaimed(keys, KeyCode::Enter, p, 0)
        || secondary_unclaimed(keys, KeyCode::Space, p, 0)
}

pub fn confirm_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[0])
        || secondary_unclaimed_pressed(keys, KeyCode::Enter, p, 0)
        || secondary_unclaimed_pressed(keys, KeyCode::Space, p, 0)
}

pub fn cancel_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[1]) || secondary_unclaimed(keys, KeyCode::Backspace, p, 1)
}

pub fn cancel_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[1]) || secondary_unclaimed_pressed(keys, KeyCode::Backspace, p, 1)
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

pub fn move_up_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[4])
        || secondary_unclaimed_pressed(keys, KeyCode::KeyW, p, 4)
        || secondary_unclaimed_pressed(keys, KeyCode::ArrowUp, p, 4)
}

pub fn move_down_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[5])
        || secondary_unclaimed_pressed(keys, KeyCode::KeyS, p, 5)
        || secondary_unclaimed_pressed(keys, KeyCode::ArrowDown, p, 5)
}

pub fn move_left_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[6])
        || secondary_unclaimed_pressed(keys, KeyCode::KeyA, p, 6)
        || secondary_unclaimed_pressed(keys, KeyCode::ArrowLeft, p, 6)
}

pub fn move_right_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.pressed(p[7])
        || secondary_unclaimed_pressed(keys, KeyCode::KeyD, p, 7)
        || secondary_unclaimed_pressed(keys, KeyCode::ArrowRight, p, 7)
}

pub fn move_up_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[4])
        || secondary_unclaimed(keys, KeyCode::KeyW, p, 4)
        || secondary_unclaimed(keys, KeyCode::ArrowUp, p, 4)
}

pub fn move_down_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[5])
        || secondary_unclaimed(keys, KeyCode::KeyS, p, 5)
        || secondary_unclaimed(keys, KeyCode::ArrowDown, p, 5)
}

pub fn move_left_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[6])
        || secondary_unclaimed(keys, KeyCode::KeyA, p, 6)
        || secondary_unclaimed(keys, KeyCode::ArrowLeft, p, 6)
}

pub fn move_right_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[7])
        || secondary_unclaimed(keys, KeyCode::KeyD, p, 7)
        || secondary_unclaimed(keys, KeyCode::ArrowRight, p, 7)
}

pub fn move_axes(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> (i8, i8) {
    let mut mx = 0i8;
    let mut my = 0i8;
    if move_left_pressed(keys, bindings) {
        mx -= 1;
    }
    if move_right_pressed(keys, bindings) {
        mx += 1;
    }
    if move_up_pressed(keys, bindings) {
        my -= 1;
    }
    if move_down_pressed(keys, bindings) {
        my += 1;
    }
    (mx, my)
}

pub fn turbo_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    keys.just_pressed(p[8])
}

/// Returns `true` when `Escape` is not bound as primary key for any action other than Settings.
pub fn escape_dismiss_available(bindings: &InputBindings) -> bool {
    let p = primary_keys(bindings);
    p.iter()
        .enumerate()
        .all(|(idx, &key)| idx == RebindAction::Settings.index() || key != KeyCode::Escape)
}

/// Returns `true` when `Escape` is pressed and not bound as primary key for another action.
pub fn escape_dismiss_just_pressed(keys: &ButtonInput<KeyCode>, bindings: &InputBindings) -> bool {
    escape_dismiss_available(bindings) && keys.just_pressed(KeyCode::Escape)
}

pub fn action_primary_label(bindings: &InputBindings, action: RebindAction) -> String {
    let p = primary_keys(bindings);
    key_short_label(p[action.index()])
}

pub fn move_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    if p[4] == KeyCode::ArrowUp
        && p[5] == KeyCode::ArrowDown
        && p[6] == KeyCode::ArrowLeft
        && p[7] == KeyCode::ArrowRight
    {
        if is_secondary_unclaimed(KeyCode::KeyW, p, 4)
            && is_secondary_unclaimed(KeyCode::KeyS, p, 5)
            && is_secondary_unclaimed(KeyCode::KeyA, p, 6)
            && is_secondary_unclaimed(KeyCode::KeyD, p, 7)
        {
            return "WASD/Arrows".to_string();
        }
        return "Arrows".to_string();
    }
    format!(
        "{}/{}/{}/{}",
        key_short_label(p[4]),
        key_short_label(p[6]),
        key_short_label(p[5]),
        key_short_label(p[7]),
    )
}

pub fn move_vertical_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    format!("{}/{}", key_short_label(p[4]), key_short_label(p[5]))
}

pub fn move_horizontal_hint_label(bindings: &InputBindings) -> String {
    let p = primary_keys(bindings);
    format!("{}/{}", key_short_label(p[6]), key_short_label(p[7]))
}

pub fn turbo_hint_label(bindings: &InputBindings) -> String {
    action_primary_label(bindings, RebindAction::Turbo)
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
        RebindAction::MoveUp => &mut bindings.move_up,
        RebindAction::MoveDown => &mut bindings.move_down,
        RebindAction::MoveLeft => &mut bindings.move_left,
        RebindAction::MoveRight => &mut bindings.move_right,
        RebindAction::Turbo => &mut bindings.turbo,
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

/// Restores default keyboard bindings while preserving gamepad bindings and glyph style.
pub fn reset_default_bindings(bindings: &mut InputBindings) {
    let defaults = InputBindings::default();
    bindings.confirm = defaults.confirm;
    bindings.cancel = defaults.cancel;
    bindings.menu = defaults.menu;
    bindings.settings = defaults.settings;
    bindings.move_up = defaults.move_up;
    bindings.move_down = defaults.move_down;
    bindings.move_left = defaults.move_left;
    bindings.move_right = defaults.move_right;
    bindings.turbo = defaults.turbo;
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
    fn directional_turbo_and_held_confirm_cancel_bindings_stay_conflict_free() {
        let mut bindings = InputBindings::default();
        assert_eq!(move_hint_label(&bindings), "WASD/Arrows");
        assert_eq!(move_vertical_hint_label(&bindings), "Up/Down");
        assert_eq!(move_horizontal_hint_label(&bindings), "Left/Right");
        assert_eq!(turbo_hint_label(&bindings), "F4");

        // Rebind movement to IJKL and Turbo to T; bind Confirm to W so W does NOT move up.
        assign_binding(&mut bindings, RebindAction::MoveUp, KeyCode::KeyI).unwrap();
        assign_binding(&mut bindings, RebindAction::MoveDown, KeyCode::KeyK).unwrap();
        assign_binding(&mut bindings, RebindAction::MoveLeft, KeyCode::KeyJ).unwrap();
        assign_binding(&mut bindings, RebindAction::MoveRight, KeyCode::KeyL).unwrap();
        assign_binding(&mut bindings, RebindAction::Turbo, KeyCode::KeyT).unwrap();
        assign_binding(&mut bindings, RebindAction::Confirm, KeyCode::KeyW).unwrap();
        assign_binding(&mut bindings, RebindAction::Cancel, KeyCode::KeyQ).unwrap();

        assert_eq!(move_hint_label(&bindings), "I/J/K/L");
        assert_eq!(move_vertical_hint_label(&bindings), "I/K");
        assert_eq!(move_horizontal_hint_label(&bindings), "J/L");
        assert_eq!(turbo_hint_label(&bindings), "T");

        let i_press = press(KeyCode::KeyI);
        assert_eq!(move_axes(&i_press, &bindings), (0, -1));
        assert!(move_up_just_pressed(&i_press, &bindings));

        let w_press = press(KeyCode::KeyW);
        assert!(confirm_just_pressed(&w_press, &bindings));
        assert!(confirm_pressed(&w_press, &bindings));
        assert_eq!(
            move_axes(&w_press, &bindings),
            (0, 0),
            "W claimed by Confirm must not also trigger MoveUp"
        );

        let q_press = press(KeyCode::KeyQ);
        assert!(cancel_pressed(&q_press, &bindings));
        assert!(!cancel_pressed(&press(KeyCode::KeyX), &bindings));

        assert!(turbo_just_pressed(&press(KeyCode::KeyT), &bindings));
        assert!(!turbo_just_pressed(&press(KeyCode::F4), &bindings));

        // F4 is no longer reserved and can be swapped back or assigned to another action.
        assign_binding(&mut bindings, RebindAction::Turbo, KeyCode::F4).unwrap();
        assert!(turbo_just_pressed(&press(KeyCode::F4), &bindings));
        assert!(assign_binding(&mut bindings, RebindAction::Turbo, KeyCode::F1).is_err());

        // Escape bound to Turbo disables Escape as a generic menu-dismiss key.
        assign_binding(&mut bindings, RebindAction::Turbo, KeyCode::Escape).unwrap();
        assert!(!escape_dismiss_available(&bindings));

        // Legacy file binding Confirm=ArrowUp deserializes move_up to unclaimed KeyW so ArrowUp
        // triggers Confirm only (never MoveUp).
        let legacy: InputBindings = serde_json::from_str(r#"{"confirm":"ArrowUp"}"#).unwrap();
        assert_eq!(legacy.confirm, "ArrowUp");
        assert_eq!(legacy.move_up, "KeyW");
        let up_press = press(KeyCode::ArrowUp);
        assert!(confirm_just_pressed(&up_press, &legacy));
        assert!(!move_up_pressed(&up_press, &legacy));
        assert!(move_up_pressed(&press(KeyCode::KeyW), &legacy));
    }
}
