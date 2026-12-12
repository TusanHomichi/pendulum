use bevy::prelude::*;
use pendulum_core::{ActiveEnding, CREDITS_TICKS_PER_LINE, EndingPhase};
use pendulum_schema::{FontStyle, InputBindings};

use crate::input_map::{
    GamepadInputState, cancel_just_pressed, cancel_or_escape_hint_label, confirm_full_hint_label,
    confirm_hint_label, confirm_just_pressed, escape_dismiss_just_pressed, settings_just_pressed,
};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::menu_ui::MenuInputSet;
use crate::mod_manager::ModManagerState;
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
    bindings: &InputBindings,
) -> (String, String, String) {
    let header = if ending.subtitle.is_empty() {
        ending.title.clone()
    } else {
        format!("{}\n{}", ending.title, ending.subtitle)
    };
    let confirm_full = confirm_full_hint_label(bindings);
    let confirm_hint = confirm_hint_label(bindings);
    let cancel_or_esc = cancel_or_escape_hint_label(bindings);

    match &ending.phase {
        EndingPhase::Epilogue { line_index } => {
            let shown_end = (*line_index + 1).min(ending.epilogue_lines.len());
            let body = ending.epilogue_lines[..shown_end].join("\n\n");
            let footer = format!(
                "Epilogue ({shown_end}/{})  |  [{confirm_full}] Continue",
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
            let footer = format!("Credits  |  [{confirm_full}] Skip to Finale Summary");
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
            let footer =
                format!("[Up/Down] Choose  [{confirm_hint}] Confirm  [{cancel_or_esc}] Return");
            (header, body, footer)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_ending_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut menu: ResMut<FieldMenuState>,
    mut ending_ui: ResMut<EndingUiState>,
    mut sim_res: ResMut<SimResource>,
) {
    if launcher.open
        || settings.menu_open
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
    {
        return;
    }
    let Some(ending) = sim_res.sim.active_ending().cloned() else {
        ending_ui.selected_action = 0;
        return;
    };
    menu.mark_world_input_locked();

    let gp = gamepad.as_deref();
    let confirm =
        confirm_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.confirm);
    let cancel = cancel_just_pressed(&keys, &settings.settings.input)
        || escape_dismiss_just_pressed(&keys, &settings.settings.input)
        || gp.is_some_and(|g| g.cancel);

    match ending.phase {
        EndingPhase::Epilogue { .. } | EndingPhase::Credits { .. } => {
            ending_ui.selected_action = 0;
            if confirm {
                sim_res.queued_confirm = true;
            }
        }
        EndingPhase::Complete => {
            let action_count = if ending.unlocks_new_game_plus { 2 } else { 1 };
            if confirm {
                if ending.unlocks_new_game_plus
                    && ending_ui.selected_action.is_multiple_of(action_count)
                {
                    if sim_res.sim.start_new_game_plus().is_ok() {
                        sim_res.rendered_map_id.clear();
                        sim_res.queued_confirm = false;
                        sim_res.queued_cancel = false;
                        ending_ui.selected_action = 0;
                    }
                } else {
                    sim_res.sim.dismiss_ending();
                    sim_res.queued_confirm = false;
                    sim_res.queued_cancel = false;
                    ending_ui.selected_action = 0;
                }
                return;
            }
            if cancel {
                sim_res.sim.dismiss_ending();
                sim_res.queued_confirm = false;
                sim_res.queued_cancel = false;
                if keys.just_pressed(KeyCode::Escape) {
                    menu.mark_escape_locked();
                }
                ending_ui.selected_action = 0;
                return;
            }
            if settings_just_pressed(&keys, &settings.settings.input)
                || gp.is_some_and(|g| g.settings)
            {
                return;
            }
            if keys.just_pressed(KeyCode::ArrowUp)
                || keys.just_pressed(KeyCode::KeyW)
                || keys.just_pressed(KeyCode::ArrowLeft)
                || keys.just_pressed(KeyCode::KeyA)
                || gp.is_some_and(|g| g.nav_up || g.nav_left)
            {
                ending_ui.selected_action =
                    (ending_ui.selected_action + action_count - 1) % action_count;
            } else if keys.just_pressed(KeyCode::ArrowDown)
                || keys.just_pressed(KeyCode::KeyS)
                || keys.just_pressed(KeyCode::ArrowRight)
                || keys.just_pressed(KeyCode::KeyD)
                || gp.is_some_and(|g| g.nav_down || g.nav_right)
            {
                ending_ui.selected_action = (ending_ui.selected_action + 1) % action_count;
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
        &settings.settings.input,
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

        let defaults = InputBindings::default();
        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Confirm,
            KeyCode::KeyJ,
        )
        .unwrap();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Cancel,
            KeyCode::KeyQ,
        )
        .unwrap();

        let (h1, b1, f1) = format_ending_overlay(&ending, 4, 1, 0, &defaults);
        assert!(h1.contains("Dawn of the Synchronized Pendulum"));
        assert!(b1.contains("First epilogue stanza."));
        assert!(!b1.contains("Second epilogue stanza."));
        assert!(f1.contains("1/2"));
        assert!(f1.contains("[Z / Enter / Space] Continue"), "{f1}");
        let (_, _, rf1) = format_ending_overlay(&ending, 4, 1, 0, &rebound);
        assert!(rf1.contains("[J / Enter / Space] Continue"), "{rf1}");

        ending.phase = EndingPhase::Credits {
            scroll_ticks: CREDITS_TICKS_PER_LINE,
        };
        let (_, b2, f2) = format_ending_overlay(&ending, 4, 1, 0, &defaults);
        assert!(b2.contains("PENDULUM") && b2.contains("Design & Code: Community"));
        assert!(f2.contains("Credits"));
        let (_, _, rf2) = format_ending_overlay(&ending, 4, 1, 0, &rebound);
        assert!(
            rf2.contains("[J / Enter / Space] Skip to Finale Summary"),
            "{rf2}"
        );

        ending.phase = EndingPhase::Complete;
        let (_, b3, f3) = format_ending_overlay(&ending, 4, 2, 0, &defaults);
        assert!(b3.contains("Endings Unlocked: 2/4  |  Clears: 1"));
        assert!(b3.contains("> Start New Game+"));
        assert!(
            f3.contains("[Up/Down] Choose  [Z/Enter] Confirm  [X/Esc] Return"),
            "{f3}"
        );

        let mut esc_confirm = InputBindings::default();
        crate::input_map::assign_binding(
            &mut esc_confirm,
            crate::input_map::RebindAction::Confirm,
            KeyCode::Escape,
        )
        .unwrap();
        let (_, _, f_esc) = format_ending_overlay(&ending, 4, 2, 0, &esc_confirm);
        assert!(f_esc.contains("[Esc/Enter] Confirm  [X] Return"), "{f_esc}");

        ending.unlocks_new_game_plus = false;
        let (_, b4, _) = format_ending_overlay(&ending, 4, 2, 0, &defaults);
        assert!(!b4.contains("Start New Game+"));
        assert!(b4.contains("> Return to World"));
    }

    #[test]
    fn dismissing_ending_consumes_confirm_and_escape_before_world_and_settings_input() {
        use std::path::Path;
        use std::time::{SystemTime, UNIX_EPOCH};

        use pendulum_core::{ContentStack, InputFrame, WorldSim};

        use crate::menu_state::FieldMenuState;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!(
            "pendulum-ending-ui-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_root).expect("create temp dir");

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox");
        let sim = WorldSim::new(db).expect("boot sandbox sim");

        let mut app = App::new();
        app.insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(LauncherState {
                open: false,
                selected_row: 0,
                base_dir: temp_root.join("base"),
                sandbox_dir,
                rom_dir: temp_root.join("roms"),
                base_ready: false,
                candidates: Vec::new(),
                status_message: String::new(),
            })
            .insert_resource(SettingsState::open(
                temp_root.join("settings.json"),
                &kit_settings::MigrationContext::default(),
                None,
            ))
            .insert_resource(FieldMenuState::new(temp_root.join("saves")))
            .insert_resource(EndingUiState::default())
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: "clockwork_square".to_string(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_systems(
                Update,
                (
                    handle_ending_input,
                    crate::ui::handle_settings_input,
                    crate::world::capture_discrete_input,
                )
                    .chain(),
            );

        let advance_to_complete = |app: &mut App, ending_id: &str| {
            let world = app.world_mut();
            let mut sim_res = world.resource_mut::<SimResource>();
            assert!(sim_res.sim.start_ending(Some(ending_id)));
            for _ in 0..8 {
                if matches!(
                    sim_res.sim.active_ending().map(|e| &e.phase),
                    Some(EndingPhase::Complete)
                ) {
                    break;
                }
                sim_res.sim.tick(InputFrame {
                    confirm_pressed: true,
                    ..InputFrame::default()
                });
            }
            assert!(matches!(
                sim_res.sim.active_ending().map(|e| &e.phase),
                Some(EndingPhase::Complete)
            ));
            sim_res.queued_confirm = false;
            sim_res.queued_cancel = false;
        };

        let press_key = |app: &mut App, key: KeyCode| {
            let mut keys = ButtonInput::<KeyCode>::default();
            keys.press(key);
            app.insert_resource(keys);
            app.update();
        };

        // Case 1: Epilogue confirm still queues confirm so the sim advances the ending stanza.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            assert!(sim_res.sim.start_ending(Some("ending.quiet_clockwork")));
            sim_res.queued_confirm = false;
            sim_res.queued_cancel = false;
        }
        press_key(&mut app, KeyCode::KeyZ);
        {
            let sim_res = app.world().resource::<SimResource>();
            assert!(sim_res.sim.active_ending().is_some());
            assert!(sim_res.queued_confirm);
        }
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .dismiss_ending();

        // Case 2: Confirm "Return to World" with KeyZ must not queue world confirm.
        advance_to_complete(&mut app, "ending.quiet_clockwork");
        app.world_mut()
            .resource_mut::<EndingUiState>()
            .selected_action = 1;
        press_key(&mut app, KeyCode::KeyZ);
        {
            let sim_res = app.world().resource::<SimResource>();
            assert!(sim_res.sim.active_ending().is_none());
            assert!(
                !sim_res.queued_confirm,
                "dismissing ending via Return to World must not leak confirm to world input"
            );
        }

        // Case 3: Confirm "Start New Game+" with Enter must not queue world confirm.
        advance_to_complete(&mut app, "ending.quiet_clockwork");
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res.rendered_map_id = "clockwork_square".to_string();
        }
        app.world_mut()
            .resource_mut::<EndingUiState>()
            .selected_action = 0;
        press_key(&mut app, KeyCode::Enter);
        {
            let sim_res = app.world().resource::<SimResource>();
            assert!(sim_res.sim.active_ending().is_none());
            assert!(sim_res.rendered_map_id.is_empty());
            assert!(
                !sim_res.queued_confirm,
                "starting New Game+ from ending overlay must not leak confirm to world input"
            );
        }

        // Case 4: Dismiss with Escape must not open Settings or queue cancel.
        advance_to_complete(&mut app, "ending.quiet_clockwork");
        press_key(&mut app, KeyCode::Escape);
        {
            let sim_res = app.world().resource::<SimResource>();
            let settings = app.world().resource::<SettingsState>();
            assert!(sim_res.sim.active_ending().is_none());
            assert!(!sim_res.queued_cancel);
            assert!(
                !settings.menu_open,
                "dismissing ending with Escape must not open Settings on the same frame"
            );
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
