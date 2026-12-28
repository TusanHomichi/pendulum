use bevy::prelude::*;

use crate::ending_ui::EndingInputSet;
use crate::fonts::TrustedOverlayText;
use crate::input_map::GamepadInputState;
use crate::launcher::LauncherInputSet;
use crate::menu_state::FieldMenuState;
use crate::mod_manager::ModManagerState;
use crate::settings_store::SettingsState;
use crate::ui::SettingsInputSet;
use crate::world::SimResource;

/// Ordering set ensuring Mod Manager `[F3]` input runs before gameplay, launcher, and settings overlays.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModManagerInputSet;

#[derive(Component)]
struct ModManagerOverlay;

#[derive(Component)]
struct ModManagerListText;

#[derive(Component)]
struct ModManagerStatusText;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_mod_manager_ui).add_systems(
        Update,
        (
            handle_mod_manager_input
                .in_set(ModManagerInputSet)
                .before(EndingInputSet)
                .before(crate::menu_ui::MenuInputSet)
                .before(SettingsInputSet)
                .before(LauncherInputSet),
            sync_mod_manager_overlay.after(ModManagerInputSet),
        ),
    );
}

fn setup_mod_manager_ui(
    mut commands: Commands,
    palette: Option<Res<kit_bevy_shell::presentation::ThemePalette>>,
) {
    let trusted_fallback = kit_bevy_shell::presentation::ThemePalette::new(
        crate::presentation::trusted_overlay_theme(),
        pendulum_core::pendulum_default_moddable_theme(),
    );
    let palette = palette.as_deref().unwrap_or(&trusted_fallback);
    let bg = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.panel_bg",
        Color::srgba(0.04, 0.06, 0.12, 0.97),
    );
    let border = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.border",
        Color::srgb(0.45, 0.78, 0.92),
    );
    let header = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.header",
        Color::srgb(0.55, 0.88, 0.98),
    );
    let body = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.text",
        Color::WHITE,
    );
    commands
        .spawn((
            ModManagerOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(10.0),
                right: Val::Percent(10.0),
                top: Val::Percent(10.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(10.0),
                padding: UiRect::all(Val::Px(18.0)),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BackgroundColor(bg),
            BorderColor::all(border),
            Visibility::Hidden,
            GlobalZIndex(45),
        ))
        .with_children(|panel| {
            panel.spawn((
                TrustedOverlayText,
                Text::new("PENDULUM — MOD & LOAD-ORDER MANAGER"),
                TextFont::from_font_size(18.0),
                TextColor(header),
            ));
            panel.spawn((
                TrustedOverlayText,
                Text::new(
                    "Load order runs top-to-bottom (higher slots override earlier packs; dependencies go above dependents).",
                ),
                TextFont::from_font_size(12.0),
                TextColor(Color::srgb(0.75, 0.80, 0.88)),
            ));
            panel.spawn((
                ModManagerListText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(14.0),
                TextColor(body),
            ));
            panel.spawn((
                ModManagerStatusText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.92, 0.85, 0.56)),
            ));
        });
}

fn handle_mod_manager_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    mut mod_manager: ResMut<ModManagerState>,
    mut sim_res: ResMut<SimResource>,
    mut settings: ResMut<SettingsState>,
    mut menu: ResMut<FieldMenuState>,
) {
    mod_manager.begin_input_frame();
    let gp = gamepad.as_deref();

    if keys.just_pressed(KeyCode::F3) {
        mod_manager.open = !mod_manager.open;
        if mod_manager.open {
            mod_manager.reset_draft();
        }
        mod_manager.mark_input_suppressed();
        return;
    }

    if !mod_manager.open {
        return;
    }

    mod_manager.mark_input_suppressed();

    if keys.just_pressed(KeyCode::Escape) || gp.is_some_and(|g| g.cancel) {
        mod_manager.open = false;
        return;
    }

    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let up = keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up);
    let down = keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down);

    if (shift && up)
        || keys.just_pressed(KeyCode::BracketLeft)
        || keys.just_pressed(KeyCode::ArrowLeft)
        || gp.is_some_and(|g| g.nav_left || g.tab_prev)
    {
        mod_manager.move_selected_order(-1);
    } else if (shift && down)
        || keys.just_pressed(KeyCode::BracketRight)
        || keys.just_pressed(KeyCode::ArrowRight)
        || gp.is_some_and(|g| g.nav_right || g.tab_next)
    {
        mod_manager.move_selected_order(1);
    } else if up {
        mod_manager.move_selection(-1);
    } else if down {
        mod_manager.move_selection(1);
    } else if keys.just_pressed(KeyCode::Space)
        || keys.just_pressed(KeyCode::Enter)
        || gp.is_some_and(|g| g.confirm)
    {
        mod_manager.toggle_selected();
    } else if keys.just_pressed(KeyCode::KeyR) || gp.is_some_and(|g| g.rescan) {
        mod_manager.rescan_preserving_draft();
    } else if keys.just_pressed(KeyCode::KeyA) || gp.is_some_and(|g| g.apply) {
        let _ = mod_manager.apply_to_sim(&mut sim_res, &mut settings, &mut menu);
    }
}

type ModListQuery<'w, 's> =
    Query<'w, 's, &'static mut Text, (With<ModManagerListText>, Without<ModManagerStatusText>)>;
type ModStatusQuery<'w, 's> =
    Query<'w, 's, &'static mut Text, (With<ModManagerStatusText>, Without<ModManagerListText>)>;

fn sync_mod_manager_overlay(
    mod_manager: Res<ModManagerState>,
    mut overlay_q: Query<&mut Visibility, With<ModManagerOverlay>>,
    mut list_q: ModListQuery,
    mut status_q: ModStatusQuery,
) {
    let Ok(mut vis) = overlay_q.single_mut() else {
        return;
    };
    if !mod_manager.open {
        *vis = Visibility::Hidden;
        return;
    }
    *vis = Visibility::Visible;

    if let Ok(mut list) = list_q.single_mut() {
        let mut lines = vec![format!("  Root: {}", mod_manager.root_label)];
        if mod_manager.rows.is_empty() {
            lines.push(format!(
                "  No mods found in '{}'.",
                mod_manager.dirs.packs_dir.display()
            ));
        }
        for (idx, row) in mod_manager.rows.iter().enumerate() {
            let cursor = if idx == mod_manager.selected_row {
                ">"
            } else {
                " "
            };
            let toggle = if row.enabled { "[x]" } else { "[ ]" };
            let mut tags = vec![row.kind.to_string()];
            if !row.requires.is_empty() {
                tags.push(format!("requires: {}", row.requires.join(", ")));
            }
            lines.push(format!(
                "{cursor} {slot:>2}. {toggle} {} v{} — {} ({})",
                row.id,
                row.version,
                row.name,
                tags.join("; "),
                slot = idx + 1,
            ));
        }
        list.0 = lines.join("\n");
    }

    if let Ok(mut status) = status_q.single_mut() {
        let mut sections = Vec::new();
        let notes = mod_manager.preview_notes();
        if !notes.is_empty() {
            sections.push(notes.join("\n"));
        }
        let dirty_tag = if mod_manager.dirty {
            " [Unsaved changes]"
        } else {
            ""
        };
        sections.push(format!("{}{dirty_tag}", mod_manager.status_message));
        sections.push(
            "[Up/Down] Select   [Space/Enter] Toggle   [Shift+Up/Down or [/]] Reorder   [R] Rescan   [A] Validate & Apply   [F3/Esc] Close"
                .to_string(),
        );
        status.0 = sections.join("\n\n");
    }
}
