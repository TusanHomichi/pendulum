use bevy::input::InputSystems;
use bevy::prelude::*;
use pendulum_schema::{ControllerGlyphs, GamepadBindings, InputBindings};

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
    pub confirm_held: bool,
    pub cancel: bool,
    pub cancel_held: bool,
    pub menu: bool,
    pub settings: bool,
    pub turbo: bool,
    pub tab_prev: bool,
    pub tab_next: bool,
    pub launcher: bool,
    pub rescan: bool,
    pub apply: bool,
    /// Bindable gamepad buttons newly pressed this frame (excluding D-pad), in canonical order.
    pub just_pressed_buttons: Vec<GamepadButton>,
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
        bindings: &InputBindings,
    ) {
        self.connected = !gamepads.is_empty();
        self.just_pressed_buttons.clear();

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
        let mut confirm_held = false;
        let mut cancel = false;
        let mut cancel_held = false;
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
            let effective_glyphs = resolve_effective_glyphs(bindings.glyphs, Some(pad_glyphs));
            let resolved = resolve_all_gamepad_buttons(&bindings.gamepad, effective_glyphs);
            let confirm_btn = resolved[GamepadRebindAction::Confirm.index()];
            let cancel_btn = resolved[GamepadRebindAction::Cancel.index()];
            let menu_btn = resolved[GamepadRebindAction::Menu.index()];
            let settings_btn = resolved[GamepadRebindAction::Settings.index()];
            let turbo_btn = resolved[GamepadRebindAction::Turbo.index()];
            let tab_prev_btn = resolved[GamepadRebindAction::TabPrev.index()];
            let tab_next_btn = resolved[GamepadRebindAction::TabNext.index()];
            let launcher_btn = resolved[GamepadRebindAction::Launcher.index()];
            let west_unclaimed = !resolved.contains(&GamepadButton::West);

            for &(btn, _) in GAMEPAD_BUTTON_TABLE {
                if gp.just_pressed(btn) && !self.just_pressed_buttons.contains(&btn) {
                    self.just_pressed_buttons.push(btn);
                }
            }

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
            confirm_held |= gp.pressed(confirm_btn);
            cancel |= gp.just_pressed(cancel_btn);
            cancel_held |= gp.pressed(cancel_btn);
            menu |= gp.just_pressed(menu_btn);
            settings |= gp.just_pressed(settings_btn);
            launcher |= gp.just_pressed(launcher_btn);
            turbo |= gp.just_pressed(turbo_btn);
            tab_prev |= gp.just_pressed(tab_prev_btn);
            tab_next |= gp.just_pressed(tab_next_btn);
            rescan |= west_unclaimed && gp.just_pressed(GamepadButton::West);
            apply |= gp.just_pressed(menu_btn);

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
        self.confirm_held = confirm_held;
        self.cancel = cancel;
        self.cancel_held = cancel_held;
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
    let default_bindings = InputBindings::default();
    let bindings = settings
        .as_ref()
        .map_or(&default_bindings, |s| &s.settings.input);
    let collected: Vec<(&Gamepad, Option<&str>)> = gamepads
        .iter()
        .map(|(gp, name)| (gp, name.map(Name::as_str)))
        .collect();
    state.update_from_gamepads(&collected, bindings);
}

/// Player gamepad actions that can be customized via Settings -> Gamepad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadRebindAction {
    Confirm,
    Cancel,
    Menu,
    Settings,
    Turbo,
    TabPrev,
    TabNext,
    Launcher,
}

impl GamepadRebindAction {
    pub const ALL: [Self; 8] = [
        Self::Confirm,
        Self::Cancel,
        Self::Menu,
        Self::Settings,
        Self::Turbo,
        Self::TabPrev,
        Self::TabNext,
        Self::Launcher,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirm => "Confirm",
            Self::Cancel => "Cancel",
            Self::Menu => "Menu",
            Self::Settings => "Settings",
            Self::Turbo => "Turbo",
            Self::TabPrev => "Prev Tab",
            Self::TabNext => "Next Tab",
            Self::Launcher => "Launcher",
        }
    }

    pub const fn supports_auto(self) -> bool {
        matches!(self, Self::Confirm | Self::Cancel)
    }

    const fn index(self) -> usize {
        match self {
            Self::Confirm => 0,
            Self::Cancel => 1,
            Self::Menu => 2,
            Self::Settings => 3,
            Self::Turbo => 4,
            Self::TabPrev => 5,
            Self::TabNext => 6,
            Self::Launcher => 7,
        }
    }
}

const GAMEPAD_BUTTON_TABLE: &[(GamepadButton, &str)] = &[
    (GamepadButton::South, "South"),
    (GamepadButton::East, "East"),
    (GamepadButton::West, "West"),
    (GamepadButton::North, "North"),
    (GamepadButton::LeftTrigger, "LeftTrigger"),
    (GamepadButton::RightTrigger, "RightTrigger"),
    (GamepadButton::LeftTrigger2, "LeftTrigger2"),
    (GamepadButton::RightTrigger2, "RightTrigger2"),
    (GamepadButton::Select, "Select"),
    (GamepadButton::Start, "Start"),
    (GamepadButton::LeftThumb, "LeftThumb"),
    (GamepadButton::RightThumb, "RightThumb"),
];

pub fn parse_gamepad_button(name: &str) -> Option<GamepadButton> {
    let trimmed = name.trim();
    GAMEPAD_BUTTON_TABLE
        .iter()
        .find(|(_, canonical)| canonical.eq_ignore_ascii_case(trimmed))
        .map(|(btn, _)| *btn)
}

pub fn gamepad_button_name(button: GamepadButton) -> Option<&'static str> {
    GAMEPAD_BUTTON_TABLE
        .iter()
        .find(|(btn, _)| *btn == button)
        .map(|(_, canonical)| *canonical)
}

fn default_gamepad_button(
    action: GamepadRebindAction,
    effective_glyphs: ControllerGlyphs,
) -> GamepadButton {
    match action {
        GamepadRebindAction::Confirm => {
            if effective_glyphs == ControllerGlyphs::Nintendo {
                GamepadButton::East
            } else {
                GamepadButton::South
            }
        }
        GamepadRebindAction::Cancel => {
            if effective_glyphs == ControllerGlyphs::Nintendo {
                GamepadButton::South
            } else {
                GamepadButton::East
            }
        }
        GamepadRebindAction::Menu => GamepadButton::North,
        GamepadRebindAction::Settings => GamepadButton::Start,
        GamepadRebindAction::Turbo => GamepadButton::RightTrigger2,
        GamepadRebindAction::TabPrev => GamepadButton::LeftTrigger,
        GamepadRebindAction::TabNext => GamepadButton::RightTrigger,
        GamepadRebindAction::Launcher => GamepadButton::Select,
    }
}

fn gamepad_slot(bindings: &GamepadBindings, action: GamepadRebindAction) -> &str {
    match action {
        GamepadRebindAction::Confirm => &bindings.confirm,
        GamepadRebindAction::Cancel => &bindings.cancel,
        GamepadRebindAction::Menu => &bindings.menu,
        GamepadRebindAction::Settings => &bindings.settings,
        GamepadRebindAction::Turbo => &bindings.turbo,
        GamepadRebindAction::TabPrev => &bindings.tab_prev,
        GamepadRebindAction::TabNext => &bindings.tab_next,
        GamepadRebindAction::Launcher => &bindings.launcher,
    }
}

fn gamepad_slot_mut(bindings: &mut GamepadBindings, action: GamepadRebindAction) -> &mut String {
    match action {
        GamepadRebindAction::Confirm => &mut bindings.confirm,
        GamepadRebindAction::Cancel => &mut bindings.cancel,
        GamepadRebindAction::Menu => &mut bindings.menu,
        GamepadRebindAction::Settings => &mut bindings.settings,
        GamepadRebindAction::Turbo => &mut bindings.turbo,
        GamepadRebindAction::TabPrev => &mut bindings.tab_prev,
        GamepadRebindAction::TabNext => &mut bindings.tab_next,
        GamepadRebindAction::Launcher => &mut bindings.launcher,
    }
}

/// Resolves all 8 gamepad actions together so explicit claims never collide with
/// `"Auto"` layout defaults (even after switching between Xbox/PlayStation and
/// Nintendo controller layouts) or hand-edited duplicate entries.
fn resolve_all_gamepad_buttons(
    bindings: &GamepadBindings,
    effective_glyphs: ControllerGlyphs,
) -> [GamepadButton; 8] {
    let mut resolved: [Option<GamepadButton>; 8] = [None; 8];
    let mut claimed: Vec<GamepadButton> = Vec::with_capacity(8);

    // Pass 1: honor explicit (non-Auto) valid button assignments first.
    for action in GamepadRebindAction::ALL {
        let raw = gamepad_slot(bindings, action).trim();
        if action.supports_auto() && raw.eq_ignore_ascii_case("Auto") {
            continue;
        }
        if let Some(btn) = parse_gamepad_button(raw)
            && !claimed.contains(&btn)
        {
            resolved[action.index()] = Some(btn);
            claimed.push(btn);
        }
    }

    // Pass 2: assign layout defaults to remaining (Auto or invalid) slots if unclaimed.
    for action in GamepadRebindAction::ALL {
        if resolved[action.index()].is_some() {
            continue;
        }
        let preferred = default_gamepad_button(action, effective_glyphs);
        if !claimed.contains(&preferred) {
            resolved[action.index()] = Some(preferred);
            claimed.push(preferred);
        }
    }

    // Pass 3: fill any colliding slot with the first unclaimed bindable button.
    for action in GamepadRebindAction::ALL {
        if resolved[action.index()].is_some() {
            continue;
        }
        let fallback = GAMEPAD_BUTTON_TABLE
            .iter()
            .map(|&(btn, _)| btn)
            .find(|btn| !claimed.contains(btn))
            .unwrap_or_else(|| default_gamepad_button(action, effective_glyphs));
        resolved[action.index()] = Some(fallback);
        claimed.push(fallback);
    }

    resolved.map(|opt| opt.unwrap_or(GamepadButton::South))
}

pub fn resolve_gamepad_button(
    bindings: &GamepadBindings,
    action: GamepadRebindAction,
    effective_glyphs: ControllerGlyphs,
) -> GamepadButton {
    resolve_all_gamepad_buttons(bindings, effective_glyphs)[action.index()]
}

pub fn gamepad_button_glyph_label(button: GamepadButton, glyphs: ControllerGlyphs) -> &'static str {
    match (glyphs, button) {
        (ControllerGlyphs::PlayStation, GamepadButton::South) => "Cross",
        (ControllerGlyphs::PlayStation, GamepadButton::East) => "Circle",
        (ControllerGlyphs::PlayStation, GamepadButton::West) => "Square",
        (ControllerGlyphs::PlayStation, GamepadButton::North) => "Triangle",
        (ControllerGlyphs::PlayStation, GamepadButton::LeftTrigger) => "L1",
        (ControllerGlyphs::PlayStation, GamepadButton::RightTrigger) => "R1",
        (ControllerGlyphs::PlayStation, GamepadButton::LeftTrigger2) => "L2",
        (ControllerGlyphs::PlayStation, GamepadButton::RightTrigger2) => "R2",
        (ControllerGlyphs::PlayStation, GamepadButton::Select) => "Share",
        (ControllerGlyphs::PlayStation, GamepadButton::Start) => "Options",

        (ControllerGlyphs::Nintendo, GamepadButton::South) => "B",
        (ControllerGlyphs::Nintendo, GamepadButton::East) => "A",
        (ControllerGlyphs::Nintendo, GamepadButton::West) => "Y",
        (ControllerGlyphs::Nintendo, GamepadButton::North) => "X",
        (ControllerGlyphs::Nintendo, GamepadButton::LeftTrigger) => "L",
        (ControllerGlyphs::Nintendo, GamepadButton::RightTrigger) => "R",
        (ControllerGlyphs::Nintendo, GamepadButton::LeftTrigger2) => "ZL",
        (ControllerGlyphs::Nintendo, GamepadButton::RightTrigger2) => "ZR",
        (ControllerGlyphs::Nintendo, GamepadButton::Select) => "-",
        (ControllerGlyphs::Nintendo, GamepadButton::Start) => "+",

        (_, GamepadButton::South) => "A",
        (_, GamepadButton::East) => "B",
        (_, GamepadButton::West) => "X",
        (_, GamepadButton::North) => "Y",
        (_, GamepadButton::LeftTrigger) => "LB",
        (_, GamepadButton::RightTrigger) => "RB",
        (_, GamepadButton::LeftTrigger2) => "LT",
        (_, GamepadButton::RightTrigger2) => "RT",
        (_, GamepadButton::Select) => "View",
        (_, GamepadButton::Start) => "Menu",
        (_, GamepadButton::LeftThumb) => "L3",
        (_, GamepadButton::RightThumb) => "R3",
        _ => "Btn",
    }
}

pub fn gamepad_binding_display_label(
    bindings: &GamepadBindings,
    action: GamepadRebindAction,
    effective_glyphs: ControllerGlyphs,
) -> String {
    let raw = gamepad_slot(bindings, action).trim();
    let resolved = resolve_gamepad_button(bindings, action, effective_glyphs);
    let glyph = gamepad_button_glyph_label(resolved, effective_glyphs);
    if action.supports_auto() && raw.eq_ignore_ascii_case("Auto") {
        format!("Auto ({glyph})")
    } else {
        glyph.to_string()
    }
}

/// Assigns `button` to gamepad `action`, swapping cleanly if another action resolves to `button`.
pub fn assign_gamepad_binding(
    bindings: &mut GamepadBindings,
    action: GamepadRebindAction,
    button: GamepadButton,
    effective_glyphs: ControllerGlyphs,
) -> Result<String, String> {
    let Some(new_name) = gamepad_button_name(button) else {
        return Err("Unsupported gamepad button for binding.".to_string());
    };
    let before = resolve_all_gamepad_buttons(bindings, effective_glyphs);
    let old_resolved = before[action.index()];
    if old_resolved == button {
        let label = gamepad_binding_display_label(bindings, action, effective_glyphs);
        return Ok(format!("{} kept as {label}.", action.label()));
    }

    let old_resolved_name = gamepad_button_name(old_resolved)
        .unwrap_or("South")
        .to_string();
    let mut swapped_with: Option<GamepadRebindAction> = None;
    for other in GamepadRebindAction::ALL {
        if other != action && before[other.index()] == button {
            *gamepad_slot_mut(bindings, other) = old_resolved_name;
            swapped_with = Some(other);
            break;
        }
    }
    *gamepad_slot_mut(bindings, action) = new_name.to_string();
    let glyph = gamepad_button_glyph_label(button, effective_glyphs);

    Ok(match swapped_with {
        Some(other) => format!(
            "Bound {} to {glyph} (swapped with {}).",
            action.label(),
            other.label()
        ),
        None => format!("Bound {} to {glyph}.", action.label()),
    })
}

/// Steps gamepad `action` to the next unclaimed button (or `"Auto"` for Confirm/Cancel)
/// without scrambling other actions' bindings.
pub fn cycle_gamepad_binding(
    bindings: &mut GamepadBindings,
    action: GamepadRebindAction,
    delta: i8,
    effective_glyphs: ControllerGlyphs,
) -> String {
    let mut candidates: Vec<Option<GamepadButton>> =
        Vec::with_capacity(GAMEPAD_BUTTON_TABLE.len() + 1);
    if action.supports_auto() {
        candidates.push(None);
    }
    for &(btn, _) in GAMEPAD_BUTTON_TABLE {
        candidates.push(Some(btn));
    }

    let raw = gamepad_slot(bindings, action).trim();
    let current = if action.supports_auto() && raw.eq_ignore_ascii_case("Auto") {
        None
    } else {
        Some(resolve_gamepad_button(bindings, action, effective_glyphs))
    };
    let cur_idx = candidates.iter().position(|c| *c == current).unwrap_or(0);
    let step: isize = if delta < 0 { -1 } else { 1 };
    let len = candidates.len() as isize;

    for offset in 1..=candidates.len() {
        let next_idx = (cur_idx as isize + step * offset as isize).rem_euclid(len) as usize;
        let candidate = candidates[next_idx];
        let candidate_btn =
            candidate.unwrap_or_else(|| default_gamepad_button(action, effective_glyphs));
        let claimed_by_other = GamepadRebindAction::ALL.iter().any(|&other| {
            other != action
                && resolve_gamepad_button(bindings, other, effective_glyphs) == candidate_btn
        });
        if claimed_by_other {
            continue;
        }
        *gamepad_slot_mut(bindings, action) = match candidate {
            None => "Auto".to_string(),
            Some(btn) => gamepad_button_name(btn).unwrap_or("South").to_string(),
        };
        break;
    }

    let label = gamepad_binding_display_label(bindings, action, effective_glyphs);
    format!("Bound {} to {label}.", action.label())
}

/// Restores default gamepad bindings while keeping keyboard bindings and glyph style intact.
pub fn reset_default_gamepad_bindings(bindings: &mut InputBindings) {
    bindings.gamepad = GamepadBindings::default();
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let defaults = InputBindings::default();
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

        state.update_from_gamepads(&[(&gp, Some("Xbox One Controller"))], &defaults);
        assert!(state.connected);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));
        assert!(state.confirm);
        assert!(state.confirm_held);
        assert!(!state.cancel);
        assert!(!state.cancel_held);
        assert!(state.menu);
        assert!(state.settings);
        assert!(state.launcher);
        assert!(state.rescan);
        assert!(state.apply);
        assert!(state.tab_prev);
        assert!(state.tab_next);
        assert!(state.turbo);
        assert!(state.just_pressed_buttons.contains(&GamepadButton::South));
        assert!(
            !state
                .just_pressed_buttons
                .contains(&GamepadButton::DPadLeft)
        );
        assert_eq!(state.move_x, -1);
        assert_eq!(state.move_y, -1);
        assert!(state.nav_left);
        assert!(state.nav_up);

        // Next frame: stick stays at 0.45 (within hysteresis band >= 0.35) -> must NOT retrigger nav_up.
        gp.digital_mut().clear();
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.45);
        state.update_from_gamepads(&[(&gp, Some("Xbox One Controller"))], &defaults);
        assert!(!state.nav_up);
        assert_eq!(state.move_y, -1);

        // Release stick below hysteresis band -> clears stick latch without firing nav_up.
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.10);
        state.update_from_gamepads(&[(&gp, Some("Xbox One Controller"))], &defaults);
        assert!(!state.nav_up);
        assert_eq!(state.move_y, 0);

        // Push up past 0.55 again -> retriggers nav_up cleanly.
        gp.analog_mut().set(GamepadAxis::LeftStickY, 0.65);
        state.update_from_gamepads(&[(&gp, Some("Xbox One Controller"))], &defaults);
        assert!(state.nav_up);
        assert_eq!(state.move_y, -1);

        // Nintendo swaps Confirm (East) and Cancel (South).
        let mut nintendo = Gamepad::default();
        nintendo.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(
            &[(&nintendo, Some("Nintendo Switch Pro Controller"))],
            &defaults,
        );
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Nintendo));
        assert!(state.confirm);
        assert!(state.confirm_held);
        assert!(!state.cancel);

        nintendo.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(
            &[(&nintendo, Some("Nintendo Switch Pro Controller"))],
            &defaults,
        );
        assert!(state.cancel);
        assert!(state.cancel_held);
        assert!(!state.confirm);
    }

    #[test]
    fn mixed_controllers_resolve_face_buttons_per_pad() {
        let defaults = InputBindings::default();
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
        state.update_from_gamepads(&pads(&nintendo, &xbox), &defaults);
        assert!(state.confirm);
        assert!(!state.cancel);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));

        // Next idle frame retains the last active controller's glyph layout.
        xbox.digital_mut().clear();
        state.update_from_gamepads(&pads(&nintendo, &xbox), &defaults);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Xbox));

        // Xbox East must Cancel, not Confirm.
        xbox.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(&pads(&nintendo, &xbox), &defaults);
        assert!(state.cancel);
        assert!(!state.confirm);

        // Nintendo (first in slice) East confirms and switches detected_glyphs back to Nintendo.
        xbox.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(&pads(&nintendo, &xbox), &defaults);
        assert!(state.confirm);
        assert!(!state.cancel);
        assert_eq!(state.detected_glyphs, Some(ControllerGlyphs::Nintendo));

        // Nintendo South cancels.
        nintendo.digital_mut().clear();
        nintendo.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(&pads(&nintendo, &xbox), &defaults);
        assert!(state.cancel);
        assert!(!state.confirm);
    }

    #[test]
    fn gamepad_rebind_swaps_collisions_cycles_unclaimed_and_honors_custom_layout() {
        let mut bindings = InputBindings::default();
        assert_eq!(
            gamepad_binding_display_label(
                &bindings.gamepad,
                GamepadRebindAction::Confirm,
                ControllerGlyphs::Xbox
            ),
            "Auto (A)"
        );
        assert_eq!(
            gamepad_binding_display_label(
                &bindings.gamepad,
                GamepadRebindAction::Confirm,
                ControllerGlyphs::Nintendo
            ),
            "Auto (A)"
        );
        assert_eq!(
            gamepad_binding_display_label(
                &bindings.gamepad,
                GamepadRebindAction::Confirm,
                ControllerGlyphs::PlayStation
            ),
            "Auto (Cross)"
        );

        // Live capture: binding Confirm to East on Xbox swaps Auto Cancel (East) -> South cleanly.
        let swap_msg = assign_gamepad_binding(
            &mut bindings.gamepad,
            GamepadRebindAction::Confirm,
            GamepadButton::East,
            ControllerGlyphs::Xbox,
        )
        .unwrap();
        assert!(swap_msg.contains("swapped with Cancel"), "{swap_msg}");
        assert_eq!(bindings.gamepad.confirm, "East");
        assert_eq!(bindings.gamepad.cancel, "South");

        // Binding Turbo to LeftTrigger2 (unclaimed) does not disturb other actions.
        let msg = assign_gamepad_binding(
            &mut bindings.gamepad,
            GamepadRebindAction::Turbo,
            GamepadButton::LeftTrigger2,
            ControllerGlyphs::Xbox,
        )
        .unwrap();
        assert!(!msg.contains("swapped"), "{msg}");

        // Left/Right cycling skips claimed buttons without mutating Confirm/Cancel/Menu/etc.
        let before_confirm = bindings.gamepad.confirm.clone();
        let before_menu = bindings.gamepad.menu.clone();
        let _ = cycle_gamepad_binding(
            &mut bindings.gamepad,
            GamepadRebindAction::Turbo,
            1,
            ControllerGlyphs::Xbox,
        );
        assert_eq!(bindings.gamepad.confirm, before_confirm);
        assert_eq!(bindings.gamepad.menu, before_menu);
        assert_ne!(bindings.gamepad.turbo, "LeftTrigger2");

        // Verify GamepadInputState honors custom bindings live.
        let mut state = GamepadInputState::default();
        let mut gp = Gamepad::default();
        gp.digital_mut().press(GamepadButton::East);
        state.update_from_gamepads(&[(&gp, Some("Xbox Series X Controller"))], &bindings);
        assert!(state.confirm);
        assert!(state.confirm_held);
        assert!(!state.cancel);

        reset_default_gamepad_bindings(&mut bindings);
        assert_eq!(bindings.gamepad.confirm, "Auto");
        assert_eq!(bindings.gamepad.cancel, "Auto");
        assert_eq!(bindings.gamepad.turbo, "RightTrigger2");
    }

    #[test]
    fn explicit_binding_never_collides_with_auto_after_layout_switch_and_west_rescan_is_unclaimed_only()
     {
        // S1: Cycle Confirm from Auto -> South on Xbox while Cancel remains Auto, then switch to
        // Nintendo layout. Explicit Confirm=South must win and Auto Cancel must avoid South.
        let mut bindings = InputBindings::default();
        let _ = cycle_gamepad_binding(
            &mut bindings.gamepad,
            GamepadRebindAction::Confirm,
            1,
            ControllerGlyphs::Xbox,
        );
        assert_eq!(bindings.gamepad.confirm, "South");
        assert_eq!(bindings.gamepad.cancel, "Auto");

        assert_eq!(
            resolve_gamepad_button(
                &bindings.gamepad,
                GamepadRebindAction::Confirm,
                ControllerGlyphs::Nintendo
            ),
            GamepadButton::South
        );
        assert_eq!(
            resolve_gamepad_button(
                &bindings.gamepad,
                GamepadRebindAction::Cancel,
                ControllerGlyphs::Nintendo
            ),
            GamepadButton::East
        );

        let mut state = GamepadInputState::default();
        let mut nintendo = Gamepad::default();
        nintendo.digital_mut().press(GamepadButton::South);
        state.update_from_gamepads(
            &[(&nintendo, Some("Nintendo Switch Pro Controller"))],
            &bindings,
        );
        assert!(
            state.confirm,
            "explicit South must trigger Confirm on Nintendo"
        );
        assert!(
            !state.cancel,
            "Auto Cancel must not collide with explicit Confirm=South on Nintendo"
        );

        // S2: Binding Confirm or Menu to West disables the West rescan fallback.
        let mut west_confirm = InputBindings::default();
        assign_gamepad_binding(
            &mut west_confirm.gamepad,
            GamepadRebindAction::Confirm,
            GamepadButton::West,
            ControllerGlyphs::Xbox,
        )
        .unwrap();
        let mut xbox = Gamepad::default();
        xbox.digital_mut().press(GamepadButton::West);
        state.update_from_gamepads(&[(&xbox, Some("Xbox Series X Controller"))], &west_confirm);
        assert!(state.confirm);
        assert!(
            !state.rescan,
            "West claimed by Confirm must not fire Rescan"
        );

        let mut west_menu = InputBindings::default();
        assign_gamepad_binding(
            &mut west_menu.gamepad,
            GamepadRebindAction::Menu,
            GamepadButton::West,
            ControllerGlyphs::Xbox,
        )
        .unwrap();
        state.update_from_gamepads(&[(&xbox, Some("Xbox Series X Controller"))], &west_menu);
        assert!(state.menu);
        assert!(state.apply);
        assert!(!state.rescan, "West claimed by Menu must not fire Rescan");

        // S6: Snapshot resolved owners before mutating so Auto actions do not cascade-swap.
        let mut cascade = InputBindings::default();
        cascade.gamepad.confirm = "Auto".to_string();
        cascade.gamepad.cancel = "Auto".to_string();
        cascade.gamepad.menu = "South".to_string();
        cascade.gamepad.settings = "East".to_string();
        cascade.gamepad.turbo = "RightTrigger2".to_string();
        let before = resolve_all_gamepad_buttons(&cascade.gamepad, ControllerGlyphs::Xbox);
        assert_eq!(
            before[GamepadRebindAction::Confirm.index()],
            GamepadButton::West
        );
        assert_eq!(
            before[GamepadRebindAction::Cancel.index()],
            GamepadButton::North
        );

        let msg = assign_gamepad_binding(
            &mut cascade.gamepad,
            GamepadRebindAction::Turbo,
            GamepadButton::West,
            ControllerGlyphs::Xbox,
        )
        .unwrap();
        assert!(msg.contains("swapped with Confirm"), "{msg}");
        assert_eq!(cascade.gamepad.turbo, "West");
        assert_eq!(cascade.gamepad.confirm, "RightTrigger2");
        assert_eq!(
            cascade.gamepad.cancel, "Auto",
            "non-owner Auto Cancel must not also be overwritten with RightTrigger2"
        );
        let after = resolve_all_gamepad_buttons(&cascade.gamepad, ControllerGlyphs::Xbox);
        let unique: std::collections::BTreeSet<_> = after.iter().copied().collect();
        assert_eq!(
            unique.len(),
            after.len(),
            "all 8 resolved buttons must stay unique"
        );
    }
}
