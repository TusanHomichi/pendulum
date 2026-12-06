use bevy::prelude::*;
use pendulum_core::{ActiveEnding, CREDITS_TICKS_PER_LINE, EndingPhase};
use pendulum_schema::FontStyle;

use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_ui::MenuInputSet;
use crate::settings_store::SettingsState;
use crate::ui::SettingsInputSet;
use crate::world::SimResource;

/// Ordering set separating Ending/Credits overlay input from menu, settings, and world input.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EndingInputSet;

/// Interactive selection state for the campaign ending & New Game+ prompt overlay.
#[derive(Resource, Debug, Default, Clone)]
pub struct EndingUiState {
    pub selected_action: usize,
}

#[derive(Component)]
struct EndingOverlay;

#[derive(Component)]
struct EndingHeaderText;

#[derive(Component)]
struct EndingBodyText;

#[derive(Component)]
struct EndingFooterText;

pub fn plugin(app: &mut App) {
    app.init_resource::<EndingUiState>()
        .add_systems(Startup, setup_ending_ui)
        .add_systems(
            Update,
            (
                handle_ending_input
                    .in_set(EndingInputSet)
                    .before(MenuInputSet)
                    .before(SettingsInputSet)
                    .before(LauncherInputSet),
                sync_ending_overlay.after(EndingInputSet),
            ),
        );
}

fn setup_ending_ui(mut commands: Commands) {
    commands
        .spawn((
            EndingOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(10.0),
                right: Val::Percent(10.0),
                top: Val::Percent(10.0),
                bottom: Val::Percent(10.0),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::SpaceBetween,
                row_gap: Val::Px(14.0),
                padding: UiRect::all(Val::Px(24.0)),
                border: UiRect::all(Val::Px(3.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.03, 0.04, 0.12, 0.96)),
            BorderColor::all(Color::srgb(0.92, 0.84, 0.56)),
            Visibility::Hidden,
            GlobalZIndex(30),
        ))
        .with_children(|panel| {
            panel.spawn((
                EndingHeaderText,
                Text::new(""),
                TextFont::from_font_size(20.0),
                TextColor(Color::srgb(0.98, 0.86, 0.45)),
            ));
            panel.spawn((
                EndingBodyText,
                Text::new(""),
                TextFont::from_font_size(16.0),
                TextColor(Color::srgb(0.95, 0.96, 0.99)),
            ));
            panel.spawn((
                EndingFooterText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.76, 0.82, 0.90)),
            ));
        });
}

/// Formats `(header, body, footer)` text for the active ending, credits scroll, and NG+ choice.
pub(crate) fn format_ending_overlay(
    ending: &ActiveEnding,
    total_endings: usize,
    unlocked_count: usize,
    selected_action: usize,
) -> (String, String, String) {
    let header = if ending.subtitle.is_empty() {
        ending.title.clone()
    } else {
        format!("{}\n{}", ending.title, ending.subtitle)
    };

    match &ending.phase {
        EndingPhase::Epilogue { line_index } => {
            let shown_end = (*line_index + 1).min(ending.epilogue_lines.len());
            let body = ending.epilogue_lines[..shown_end].join("\n\n");
            let footer = format!(
                "Epilogue ({shown_end}/{})  |  [Z / Enter / Space] Continue",
                ending.epilogue_lines.len()
            );
            (header, body, footer)
        }
        EndingPhase::Credits { scroll_ticks } => {
            let lines_shown = if ending.credits.is_empty() {
                0
            } else {
                ((*scroll_ticks / CREDITS_TICKS_PER_LINE) as usize + 1).min(ending.credits.len())
            };
            let body = if lines_shown == 0 {
                "FIN".to_string()
            } else {
                let start = lines_shown.saturating_sub(8);
                ending.credits[start..lines_shown].join("\n")
            };
            let footer = "Credits  |  [Z / Enter / Space] Skip to Finale Summary".to_string();
            (header, body, footer)
        }
        EndingPhase::Complete => {
            let collection = if total_endings > 0 {
                format!(
                    "Endings Unlocked: {unlocked_count}/{total_endings}  |  Clears: {}",
                    ending.clear_count_after
                )
            } else {
                format!("Campaign Cleared (x{})", ending.clear_count_after)
            };
            let action_count = if ending.unlocks_new_game_plus { 2 } else { 1 };
            let sel = selected_action % action_count;
            let choices = if ending.unlocks_new_game_plus {
                let m0 = if sel == 0 { ">" } else { " " };
                let m1 = if sel == 1 { ">" } else { " " };
                format!("{m0} Start New Game+ (Carry Lv, TP, Gold & Gear)\n{m1} Return to World")
            } else {
                "> Return to World".to_string()
            };
            let body = format!("{collection}\n\nFIN\n\n{choices}");
            let footer = "[Up/Down] Choose  [Z / Enter] Confirm  [X / Esc] Return".to_string();
            (header, body, footer)
        }
    }
}

fn handle_ending_input(
    keys: Res<ButtonInput<KeyCode>>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    mut ending_ui: ResMut<EndingUiState>,
    mut sim_res: ResMut<SimResource>,
) {
    if launcher.open || settings.menu_open {
        return;
    }
    let Some(ending) = sim_res.sim.active_ending().cloned() else {
        ending_ui.selected_action = 0;
        return;
    };

    let confirm = keys.just_pressed(KeyCode::KeyZ)
        || keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space);
    let cancel = keys.just_pressed(KeyCode::KeyX)
        || keys.just_pressed(KeyCode::Backspace)
        || keys.just_pressed(KeyCode::Escape);

    match ending.phase {
        EndingPhase::Epilogue { .. } | EndingPhase::Credits { .. } => {
            ending_ui.selected_action = 0;
            if confirm {
                sim_res.queued_confirm = true;
            }
        }
        EndingPhase::Complete => {
            let action_count = if ending.unlocks_new_game_plus { 2 } else { 1 };
            if keys.just_pressed(KeyCode::ArrowUp)
                || keys.just_pressed(KeyCode::KeyW)
                || keys.just_pressed(KeyCode::ArrowLeft)
                || keys.just_pressed(KeyCode::KeyA)
            {
                ending_ui.selected_action =
                    (ending_ui.selected_action + action_count - 1) % action_count;
            } else if keys.just_pressed(KeyCode::ArrowDown)
                || keys.just_pressed(KeyCode::KeyS)
                || keys.just_pressed(KeyCode::ArrowRight)
                || keys.just_pressed(KeyCode::KeyD)
            {
                ending_ui.selected_action = (ending_ui.selected_action + 1) % action_count;
            } else if confirm {
                if ending.unlocks_new_game_plus
                    && ending_ui.selected_action.is_multiple_of(action_count)
                {
                    if sim_res.sim.start_new_game_plus().is_ok() {
                        sim_res.rendered_map_id.clear();
                        ending_ui.selected_action = 0;
                    }
                } else {
                    sim_res.sim.dismiss_ending();
                    ending_ui.selected_action = 0;
                }
            } else if cancel {
                sim_res.sim.dismiss_ending();
                ending_ui.selected_action = 0;
            }
        }
    }
}

type EndingPanelQuery<'w, 's> = Query<'w, 's, &'static mut Visibility, With<EndingOverlay>>;
type EndingTextQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Text,
        &'static mut TextFont,
        Has<EndingHeaderText>,
        Has<EndingBodyText>,
        Has<EndingFooterText>,
    ),
>;

fn sync_ending_overlay(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    ending_ui: Res<EndingUiState>,
    mut panel_q: EndingPanelQuery,
    mut text_q: EndingTextQuery,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let Some(ending) = sim_res.sim.active_ending() else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Inherited;

    let (header, body, footer) = format_ending_overlay(
        ending,
        sim_res.sim.db().endings.len(),
        sim_res.sim.unlocked_endings().len(),
        ending_ui.selected_action,
    );
    let (h_size, b_size, f_size) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (19.0, 15.0, 12.0),
        FontStyle::ModernHd => (21.0, 17.0, 14.0),
    };

    for (mut text, mut font, is_h, is_b, is_f) in &mut text_q {
        if is_h {
            text.0 = header.clone();
            font.font_size = FontSize::Px(h_size);
        } else if is_b {
            text.0 = body.clone();
            font.font_size = FontSize::Px(b_size);
        } else if is_f {
            text.0 = footer.clone();
            font.font_size = FontSize::Px(f_size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_overlay_formats_epilogue_credits_and_new_game_plus_choice() {
        let mut ending = ActiveEnding {
            ending_id: "ending.true_resonance".to_string(),
            title: "Dawn of the Synchronized Pendulum".to_string(),
            subtitle: "Ending 1 — True Resonance".to_string(),
            epilogue_lines: vec![
                "First epilogue stanza.".to_string(),
                "Second epilogue stanza.".to_string(),
            ],
            credits: vec![
                "PENDULUM".to_string(),
                "Design & Code: Community".to_string(),
            ],
            unlocks_new_game_plus: true,
            clear_count_after: 1,
            phase: EndingPhase::Epilogue { line_index: 0 },
        };

        let (h1, b1, f1) = format_ending_overlay(&ending, 4, 1, 0);
        assert!(h1.contains("Dawn of the Synchronized Pendulum"));
        assert!(b1.contains("First epilogue stanza."));
        assert!(!b1.contains("Second epilogue stanza."));
        assert!(f1.contains("1/2"));

        ending.phase = EndingPhase::Credits {
            scroll_ticks: CREDITS_TICKS_PER_LINE,
        };
        let (_, b2, f2) = format_ending_overlay(&ending, 4, 1, 0);
        assert!(b2.contains("PENDULUM") && b2.contains("Design & Code: Community"));
        assert!(f2.contains("Credits"));

        ending.phase = EndingPhase::Complete;
        let (_, b3, _) = format_ending_overlay(&ending, 4, 2, 0);
        assert!(b3.contains("Endings Unlocked: 2/4  |  Clears: 1"));
        assert!(b3.contains("> Start New Game+"));

        ending.unlocks_new_game_plus = false;
        let (_, b4, _) = format_ending_overlay(&ending, 4, 2, 0);
        assert!(!b4.contains("Start New Game+"));
        assert!(b4.contains("> Return to World"));
    }
}
