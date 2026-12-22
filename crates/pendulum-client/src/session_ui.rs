//! Front-door Bevy UI overlay for Title, Character Naming, Continue/New Game+ Slot Picker,
//! and Game Over screens, backed by [`pendulum_core::SessionFrontDoor`].

use bevy::prelude::*;
use pendulum_core::{
    GameOverOption, GameOverState, LoadSlotReturn, NamingTarget, SaveSlotSummary,
    SessionActionOutcome, SessionFrontDoor, SessionPhase, TitleOption,
};
use pendulum_schema::{FontStyle, InputBindings};

use crate::ending_ui::EndingInputSet;
use crate::input_map::{
    GamepadInputState, cancel_just_pressed, cancel_or_escape_hint_label, confirm_hint_label,
    confirm_just_pressed, escape_dismiss_just_pressed,
};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::menu_ui::MenuInputSet;
use crate::mod_manager::ModManagerState;
use crate::settings_store::SettingsState;
use crate::ui::SettingsInputSet;
use crate::world::SimResource;

/// Ordering set ensuring front-door overlays process input before ending, menus, settings, and world.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionInputSet;

/// Bevy resource wrapping the pure-Rust [`SessionFrontDoor`].
#[derive(Resource, Debug, Clone)]
pub struct SessionState {
    pub front_door: SessionFrontDoor,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::playing()
    }
}

impl SessionState {
    pub fn at_title() -> Self {
        Self {
            front_door: SessionFrontDoor::at_title(),
        }
    }

    pub fn playing() -> Self {
        Self {
            front_door: SessionFrontDoor::playing(),
        }
    }

    pub fn blocks_world(&self) -> bool {
        self.front_door.blocks_world()
    }
}

#[derive(Component)]
struct SessionOverlay;

#[derive(Component)]
struct SessionHeaderText;

#[derive(Component)]
struct SessionBodyText;

#[derive(Component)]
struct SessionFooterText;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_session_ui).add_systems(
        Update,
        (
            handle_session_input
                .in_set(SessionInputSet)
                .before(EndingInputSet)
                .before(MenuInputSet)
                .before(SettingsInputSet)
                .before(LauncherInputSet),
            sync_session_overlay.after(SessionInputSet),
        ),
    );
}

fn setup_session_ui(mut commands: Commands) {
    commands
        .spawn((
            SessionOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(12.0),
                right: Val::Percent(12.0),
                top: Val::Percent(12.0),
                bottom: Val::Percent(12.0),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::SpaceBetween,
                row_gap: Val::Px(14.0),
                padding: UiRect::all(Val::Px(24.0)),
                border: UiRect::all(Val::Px(3.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.04, 0.06, 0.16, 0.96)),
            BorderColor::all(Color::srgb(0.86, 0.80, 0.56)),
            Visibility::Hidden,
            GlobalZIndex(28),
        ))
        .with_children(|panel| {
            panel.spawn((
                SessionHeaderText,
                Text::new(""),
                TextFont::from_font_size(22.0),
                TextColor(Color::srgb(0.98, 0.86, 0.46)),
            ));
            panel.spawn((
                SessionBodyText,
                Text::new(""),
                TextFont::from_font_size(16.0),
                TextColor(Color::srgb(0.95, 0.96, 0.99)),
            ));
            panel.spawn((
                SessionFooterText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.76, 0.82, 0.90)),
            ));
        });
}

/// Formats `(header, body, footer)` text for the active front-door screen.
pub(crate) fn format_session_overlay(
    front: &SessionFrontDoor,
    pack_title: &str,
    slots: &[SaveSlotSummary],
    game_over: Option<&GameOverState>,
    bindings: &InputBindings,
) -> (String, String, String) {
    let confirm_hint = confirm_hint_label(bindings);
    let cancel_or_esc = cancel_or_escape_hint_label(bindings);
    let status = front
        .status_message
        .as_deref()
        .map(|msg| format!("\n\nNotice: {msg}"))
        .unwrap_or_default();

    match &front.phase {
        SessionPhase::Title { selected } => {
            let options = front.title_options(slots);
            let sel = selected % options.len().max(1);
            let mut lines = Vec::with_capacity(options.len());
            for (idx, opt) in options.iter().enumerate() {
                let marker = if idx == sel { ">" } else { " " };
                let label = match opt {
                    TitleOption::NewGame => "New Game",
                    TitleOption::Continue => "Continue",
                    TitleOption::NewGamePlus => "New Game+",
                    TitleOption::OpenLauncher => "ROM Launcher & Packs",
                };
                lines.push(format!("{marker} {label}"));
            }
            let header = format!("{pack_title}\nTitle Screen");
            let body = format!("{}{status}", lines.join("\n"));
            let footer = format!("[Up/Down] Select  [{confirm_hint}] Confirm  [F1] Settings");
            (header, body, footer)
        }
        SessionPhase::Naming(naming) => {
            let (title, prompt, confirm_label) = match naming.target {
                NamingTarget::NewGameLeader => ("Name Your Hero", "Hero Name", "Start"),
                NamingTarget::InGameCharacter => ("Rename Character", "Character Name", "Confirm"),
                NamingTarget::InGameVehicle => ("Name Your Vehicle", "Vehicle Name", "Confirm"),
            };
            let header = format!("{pack_title}\n{title}");
            let shown = if naming.buffer.is_empty() {
                format!("_  (Enter uses default: {})", naming.default_name)
            } else {
                format!("{}_", naming.buffer)
            };
            let body = format!(
                "{prompt} ({}/{}):\n\n  {shown}{status}",
                naming.buffer.len(),
                naming.max_len
            );
            let footer = format!(
                "[Type A-Z/0-9] Edit  [Backspace] Delete  [Up/Down] Cycle  [Enter] {confirm_label}  [Esc] Back"
            );
            (header, body, footer)
        }
        SessionPhase::LoadSlot {
            selected_slot,
            new_game_plus,
            return_to,
        } => {
            let mode_label = if *new_game_plus {
                "Select Cleared Save for New Game+"
            } else {
                "Select Save Slot"
            };
            let header = format!("{pack_title}\n{mode_label}");
            let mut lines = Vec::new();
            for (idx, summary) in slots.iter().enumerate() {
                let marker = if idx == *selected_slot { ">" } else { " " };
                if summary.occupied {
                    let clear_tag = if summary.clear_count > 0 {
                        format!("  [CLEARED x{}]", summary.clear_count)
                    } else {
                        String::new()
                    };
                    lines.push(format!(
                        "{marker} Slot {}: {} Lv.{} — {}  |  {} GP  |  {}s{clear_tag}",
                        summary.slot,
                        summary.leader_name,
                        summary.leader_level,
                        summary.map_name,
                        summary.gold,
                        summary.play_seconds,
                    ));
                } else {
                    lines.push(format!("{marker} Slot {}: (Empty)", summary.slot));
                }
            }
            let back_label = match return_to {
                LoadSlotReturn::Title => "Title",
                LoadSlotReturn::GameOver => "Game Over",
            };
            let body = format!("{}{status}", lines.join("\n"));
            let footer = format!(
                "[Up/Down] Choose Slot  [{confirm_hint}] Load  [{cancel_or_esc}] Back to {back_label}"
            );
            (header, body, footer)
        }
        SessionPhase::GameOver { selected } => {
            let options = front.game_over_options(slots);
            let sel = selected % options.len().max(1);
            let mut lines = Vec::new();
            if let Some(go) = game_over {
                lines.push(format!("Defeated in {} ({} GP)", go.map_name, go.gold));
                lines.push(String::new());
            }
            for (idx, opt) in options.iter().enumerate() {
                let marker = if idx == sel { ">" } else { " " };
                let label = match opt {
                    GameOverOption::LoadSave => "Load Saved Game",
                    GameOverOption::RetryArea => "Retry Current Area (50% HP/MP)",
                    GameOverOption::ReturnToTitle => "Return to Title Screen",
                };
                lines.push(format!("{marker} {label}"));
            }
            let header = "GAME OVER".to_string();
            let body = format!("{}{status}", lines.join("\n"));
            let footer = format!("[Up/Down] Select  [{confirm_hint}] Confirm");
            (header, body, footer)
        }
        SessionPhase::Playing => (String::new(), String::new(), String::new()),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_session_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    mut launcher: ResMut<LauncherState>,
    settings: Res<SettingsState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut menu: ResMut<FieldMenuState>,
    mut session: ResMut<SessionState>,
    mut sim_res: ResMut<SimResource>,
) {
    session.front_door.sync_with_sim(&sim_res.sim);

    if launcher.open
        || settings.menu_open
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
    {
        return;
    }

    if !session.blocks_world() {
        return;
    }

    menu.open = false;
    menu.mark_world_input_locked();

    let gp = gamepad.as_deref();
    let slots = menu.save_store.list_slots(sim_res.sim.db());

    if matches!(session.front_door.phase, SessionPhase::Naming(_)) {
        if keys.just_pressed(KeyCode::Escape) || gp.is_some_and(|g| g.cancel) {
            session.front_door.cancel_with_sim(&mut sim_res.sim);
            if keys.just_pressed(KeyCode::Escape) {
                menu.mark_escape_locked();
            }
            return;
        }
        if keys.just_pressed(KeyCode::Enter)
            || keys.just_pressed(KeyCode::NumpadEnter)
            || gp.is_some_and(|g| g.confirm)
        {
            if let Ok(SessionActionOutcome::EnteredPlaying) =
                session
                    .front_door
                    .confirm(&mut sim_res.sim, &menu.save_store, &slots)
            {
                sim_res.rendered_map_id.clear();
                sim_res.queued_confirm = false;
                sim_res.queued_cancel = false;
            }
            return;
        }
        if keys.just_pressed(KeyCode::Backspace) {
            session.front_door.pop_name_char();
            return;
        }
        if keys.just_pressed(KeyCode::ArrowUp) || gp.is_some_and(|g| g.nav_up) {
            session.front_door.cycle_name_char(1);
            return;
        }
        if keys.just_pressed(KeyCode::ArrowDown) || gp.is_some_and(|g| g.nav_down) {
            session.front_door.cycle_name_char(-1);
            return;
        }
        let shifted = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
        for key in keys.get_just_pressed().copied() {
            if let Some(ch) = keycode_to_name_char(key, shifted) {
                session.front_door.push_name_char(ch);
            }
        }
        return;
    }

    let confirm =
        confirm_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.confirm);
    let cancel = cancel_just_pressed(&keys, &settings.settings.input)
        || escape_dismiss_just_pressed(&keys, &settings.settings.input)
        || gp.is_some_and(|g| g.cancel);

    if cancel {
        session.front_door.cancel();
        if keys.just_pressed(KeyCode::Escape) {
            menu.mark_escape_locked();
        }
        return;
    }

    if keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up)
    {
        session.front_door.move_selection(-1, &slots);
        return;
    }
    if keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down)
    {
        session.front_door.move_selection(1, &slots);
        return;
    }

    if confirm {
        match session
            .front_door
            .confirm(&mut sim_res.sim, &menu.save_store, &slots)
        {
            Ok(SessionActionOutcome::EnteredPlaying) => {
                sim_res.rendered_map_id.clear();
                sim_res.queued_confirm = false;
                sim_res.queued_cancel = false;
            }
            Ok(SessionActionOutcome::RequestedLauncher) => {
                launcher.rescan();
                launcher.open = true;
            }
            Ok(SessionActionOutcome::None) => {}
            Err(err) => {
                session.front_door.status_message = Some(err.to_string());
            }
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn sync_session_overlay(
    session: Res<SessionState>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    mod_manager: Option<Res<ModManagerState>>,
    menu: Res<FieldMenuState>,
    sim_res: Res<SimResource>,
    mut overlay: Query<&mut Visibility, With<SessionOverlay>>,
    mut header_q: Query<
        (&mut Text, &mut TextFont),
        (
            With<SessionHeaderText>,
            Without<SessionBodyText>,
            Without<SessionFooterText>,
        ),
    >,
    mut body_q: Query<
        (&mut Text, &mut TextFont),
        (
            With<SessionBodyText>,
            Without<SessionHeaderText>,
            Without<SessionFooterText>,
        ),
    >,
    mut footer_q: Query<
        (&mut Text, &mut TextFont),
        (
            With<SessionFooterText>,
            Without<SessionHeaderText>,
            Without<SessionBodyText>,
        ),
    >,
) {
    let show = session.blocks_world()
        && !launcher.open
        && !settings.menu_open
        && !mod_manager.as_ref().is_some_and(|m| m.blocks_other_input());
    for mut vis in &mut overlay {
        *vis = if show {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    if !show {
        return;
    }

    let pack_title = sim_res
        .stack
        .packs()
        .first()
        .map(|p| p.manifest.name.as_str())
        .unwrap_or("Pendulum");
    let slots = menu.save_store.list_slots(sim_res.sim.db());
    let (header, body, footer) = format_session_overlay(
        &session.front_door,
        pack_title,
        &slots,
        sim_res.sim.active_game_over(),
        &settings.settings.input,
    );
    let scale = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => 0.92,
        FontStyle::ModernHd => 1.0,
    };

    for (mut text, mut font) in &mut header_q {
        text.0 = header.clone();
        font.font_size = FontSize::Px(22.0 * scale);
    }
    for (mut text, mut font) in &mut body_q {
        text.0 = body.clone();
        font.font_size = FontSize::Px(16.0 * scale);
    }
    for (mut text, mut font) in &mut footer_q {
        text.0 = footer.clone();
        font.font_size = FontSize::Px(13.0 * scale);
    }
}

fn keycode_to_name_char(key: KeyCode, shifted: bool) -> Option<char> {
    let letter = match key {
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        KeyCode::Digit0 | KeyCode::Numpad0 => return Some('0'),
        KeyCode::Digit1 | KeyCode::Numpad1 => return Some('1'),
        KeyCode::Digit2 | KeyCode::Numpad2 => return Some('2'),
        KeyCode::Digit3 | KeyCode::Numpad3 => return Some('3'),
        KeyCode::Digit4 | KeyCode::Numpad4 => return Some('4'),
        KeyCode::Digit5 | KeyCode::Numpad5 => return Some('5'),
        KeyCode::Digit6 | KeyCode::Numpad6 => return Some('6'),
        KeyCode::Digit7 | KeyCode::Numpad7 => return Some('7'),
        KeyCode::Digit8 | KeyCode::Numpad8 => return Some('8'),
        KeyCode::Digit9 | KeyCode::Numpad9 => return Some('9'),
        KeyCode::Space => return Some(' '),
        KeyCode::Minus => return Some('-'),
        KeyCode::Quote => return Some('\''),
        _ => return None,
    };
    Some(if shifted {
        letter.to_ascii_uppercase()
    } else {
        letter
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_title_naming_and_game_over_screens() {
        let bindings = InputBindings::default();
        let slots = vec![
            SaveSlotSummary {
                slot: 1,
                occupied: true,
                compatible: true,
                map_id: "loc_001".to_string(),
                map_name: "Opening Room".to_string(),
                leader_name: "Hero".to_string(),
                leader_level: 3,
                gold: 250,
                play_seconds: 10,
                pack_ids: vec!["base".to_string()],
                clear_count: 1,
                unlocked_endings_count: 1,
            },
            SaveSlotSummary {
                slot: 2,
                occupied: false,
                compatible: false,
                map_id: String::new(),
                map_name: String::new(),
                leader_name: String::new(),
                leader_level: 0,
                gold: 0,
                play_seconds: 0,
                pack_ids: Vec::new(),
                clear_count: 0,
                unlocked_endings_count: 0,
            },
        ];

        let title = SessionFrontDoor::at_title();
        let (h, b, _) = format_session_overlay(&title, "Pendulum", &slots, None, &bindings);
        assert!(h.contains("Title Screen"));
        assert!(b.contains("> New Game"));
        assert!(b.contains("Continue"));
        assert!(b.contains("New Game+"));

        let mut go = SessionFrontDoor::at_title();
        go.phase = SessionPhase::GameOver { selected: 0 };
        let go_state = GameOverState {
            map_id: "loc_002".to_string(),
            map_name: "Guardia Forest".to_string(),
            party_names: vec!["Hero".to_string()],
            gold: 250,
            tick: 900,
        };
        let (gh, gb, _) =
            format_session_overlay(&go, "Pendulum", &slots, Some(&go_state), &bindings);
        assert_eq!(gh, "GAME OVER");
        assert!(gb.contains("Guardia Forest"));
        assert!(gb.contains("> Load Saved Game"));
        assert!(gb.contains("Retry Current Area"));
        assert!(gb.contains("Return to Title Screen"));
    }
}
