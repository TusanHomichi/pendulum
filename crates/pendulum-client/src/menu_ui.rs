use bevy::prelude::*;
use pendulum_schema::FontStyle;

use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_render::{render_field_menu, render_shop_overlay};
use crate::menu_state::{FieldMenuState, ShopTab, ShopUiState};
use crate::mod_manager::ModManagerState;
use crate::settings_store::SettingsState;
use crate::ui::SettingsInputSet;
use crate::world::SimResource;

/// Input ordering set ensuring JRPG menus and shops process `Esc`/navigation before Settings/World.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MenuInputSet;

#[derive(Component)]
struct MenuOverlay;

#[derive(Component)]
struct MenuHeaderText;

#[derive(Component)]
struct MenuBodyText;

#[derive(Component)]
struct MenuFooterText;

#[derive(Component)]
struct ShopOverlay;

#[derive(Component)]
struct ShopHeaderText;

#[derive(Component)]
struct ShopBodyText;

#[derive(Component)]
struct ShopFooterText;

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_menu_and_shop_ui)
        .add_systems(
            Update,
            (
                handle_menu_and_shop_input
                    .in_set(MenuInputSet)
                    .before(SettingsInputSet)
                    .before(LauncherInputSet),
                sync_menu_and_shop_overlays.after(MenuInputSet),
            ),
        );
}

fn setup_menu_and_shop_ui(mut commands: Commands) {
    // Centered tabbed JRPG Field Menu overlay.
    commands
        .spawn((
            MenuOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(10.0),
                right: Val::Percent(10.0),
                top: Val::Percent(8.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(10.0),
                padding: UiRect::all(Val::Px(18.0)),
                border: UiRect::all(Val::Px(3.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.06, 0.09, 0.22, 0.96)),
            BorderColor::all(Color::srgb(0.84, 0.80, 0.62)),
            Visibility::Hidden,
            GlobalZIndex(25),
        ))
        .with_children(|panel| {
            panel.spawn((
                MenuHeaderText,
                Text::new(""),
                TextFont::from_font_size(17.0),
                TextColor(Color::srgb(0.98, 0.85, 0.46)),
            ));
            panel.spawn((
                MenuBodyText,
                Text::new(""),
                TextFont::from_font_size(15.0),
                TextColor(Color::srgb(0.95, 0.96, 0.99)),
            ));
            panel.spawn((
                MenuFooterText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.75, 0.80, 0.88)),
            ));
        });

    // Centered script-triggered Shop overlay.
    commands
        .spawn((
            ShopOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(12.0),
                right: Val::Percent(12.0),
                top: Val::Percent(12.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(10.0),
                padding: UiRect::all(Val::Px(18.0)),
                border: UiRect::all(Val::Px(3.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.08, 0.11, 0.20, 0.96)),
            BorderColor::all(Color::srgb(0.88, 0.72, 0.42)),
            Visibility::Hidden,
            GlobalZIndex(26),
        ))
        .with_children(|panel| {
            panel.spawn((
                ShopHeaderText,
                Text::new(""),
                TextFont::from_font_size(17.0),
                TextColor(Color::srgb(0.98, 0.85, 0.46)),
            ));
            panel.spawn((
                ShopBodyText,
                Text::new(""),
                TextFont::from_font_size(15.0),
                TextColor(Color::srgb(0.95, 0.96, 0.99)),
            ));
            panel.spawn((
                ShopFooterText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.75, 0.80, 0.88)),
            ));
        });
}

fn handle_menu_and_shop_input(
    keys: Res<ButtonInput<KeyCode>>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    mod_manager: Option<Res<ModManagerState>>,
    mut menu: ResMut<FieldMenuState>,
    mut shop_ui: ResMut<ShopUiState>,
    mut sim_res: ResMut<SimResource>,
) {
    if launcher.open
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
        || settings.menu_open
        || sim_res.sim.active_ending().is_some()
        || sim_res.sim.is_mode7_active()
        || sim_res.sim.is_minigame_active()
    {
        menu.open = false;
        return;
    }

    shop_ui.sync_with_sim(&sim_res.sim);
    if sim_res.sim.active_shop().is_some() {
        menu.mark_world_input_locked();
        handle_shop_keys(&keys, &mut menu, &mut shop_ui, &mut sim_res);
        return;
    }

    if (keys.just_pressed(KeyCode::Tab) || keys.just_pressed(KeyCode::KeyM))
        && !sim_res.sim.is_script_busy()
        && !sim_res.sim.is_mode7_active()
    {
        menu.mark_world_input_locked();
        if menu.open {
            menu.close(false);
        } else {
            menu.open_default();
        }
        return;
    }

    if !menu.open {
        return;
    }

    menu.mark_world_input_locked();
    if keys.just_pressed(KeyCode::Escape) {
        menu.close(true);
        return;
    }

    if keys.just_pressed(KeyCode::KeyQ) || keys.just_pressed(KeyCode::BracketLeft) {
        menu.switch_tab(-1);
    } else if keys.just_pressed(KeyCode::KeyE) || keys.just_pressed(KeyCode::BracketRight) {
        menu.switch_tab(1);
    } else if keys.just_pressed(KeyCode::ArrowUp) || keys.just_pressed(KeyCode::KeyW) {
        menu.move_vertical(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowDown) || keys.just_pressed(KeyCode::KeyS) {
        menu.move_vertical(1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowLeft) || keys.just_pressed(KeyCode::KeyA) {
        menu.move_horizontal(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowRight) || keys.just_pressed(KeyCode::KeyD) {
        menu.move_horizontal(1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::KeyZ)
        || keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
    {
        if menu.confirm(&mut sim_res.sim) {
            sim_res.rendered_map_id.clear();
        }
    } else if keys.just_pressed(KeyCode::KeyX) || keys.just_pressed(KeyCode::Backspace) {
        menu.cancel();
    }
}

fn handle_shop_keys(
    keys: &ButtonInput<KeyCode>,
    menu: &mut FieldMenuState,
    shop_ui: &mut ShopUiState,
    sim_res: &mut SimResource,
) {
    if keys.just_pressed(KeyCode::Escape) {
        sim_res.sim.close_shop();
        menu.mark_escape_locked();
        return;
    }
    if keys.just_pressed(KeyCode::KeyX) || keys.just_pressed(KeyCode::Backspace) {
        sim_res.sim.close_shop();
        return;
    }

    if keys.just_pressed(KeyCode::ArrowLeft) || keys.just_pressed(KeyCode::KeyA) {
        shop_ui.switch_tab(ShopTab::Buy);
    } else if keys.just_pressed(KeyCode::ArrowRight) || keys.just_pressed(KeyCode::KeyD) {
        shop_ui.switch_tab(ShopTab::Sell);
    } else if keys.just_pressed(KeyCode::ArrowUp) || keys.just_pressed(KeyCode::KeyW) {
        shop_ui.move_selection(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowDown) || keys.just_pressed(KeyCode::KeyS) {
        shop_ui.move_selection(1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::KeyZ)
        || keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
    {
        shop_ui.confirm(&mut sim_res.sim);
    }
}

type MenuTextQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Text,
        &'static mut TextFont,
        Has<MenuHeaderText>,
        Has<MenuFooterText>,
    ),
    (
        Or<(
            With<MenuHeaderText>,
            With<MenuBodyText>,
            With<MenuFooterText>,
        )>,
        Without<ShopHeaderText>,
        Without<ShopBodyText>,
        Without<ShopFooterText>,
    ),
>;

type ShopTextQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Text,
        &'static mut TextFont,
        Has<ShopHeaderText>,
        Has<ShopFooterText>,
    ),
    (
        Or<(
            With<ShopHeaderText>,
            With<ShopBodyText>,
            With<ShopFooterText>,
        )>,
        Without<MenuHeaderText>,
        Without<MenuBodyText>,
        Without<MenuFooterText>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_menu_and_shop_overlays(
    menu: Res<FieldMenuState>,
    shop_ui: Res<ShopUiState>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    mut menu_overlay_q: Query<&mut Visibility, (With<MenuOverlay>, Without<ShopOverlay>)>,
    mut shop_overlay_q: Query<&mut Visibility, (With<ShopOverlay>, Without<MenuOverlay>)>,
    mut menu_text_q: MenuTextQuery,
    mut shop_text_q: ShopTextQuery,
) {
    let (hdr_px, body_px, ftr_px) = match settings.settings.graphics.font_style {
        FontStyle::ClassicPixel => (15.0, 14.0, 12.0),
        FontStyle::ModernHd => (18.0, 16.0, 14.0),
    };

    let blocked = launcher.open || settings.menu_open;
    if let Ok(mut vis) = menu_overlay_q.single_mut() {
        *vis = if !blocked && menu.open && sim_res.sim.active_shop().is_none() {
            let (hdr, body, ftr) = render_field_menu(&menu, &sim_res.sim);
            for (mut text, mut font, is_hdr, is_ftr) in &mut menu_text_q {
                if is_hdr {
                    text.0 = hdr.clone();
                    font.font_size = FontSize::Px(hdr_px);
                } else if is_ftr {
                    text.0 = ftr.clone();
                    font.font_size = FontSize::Px(ftr_px);
                } else {
                    text.0 = body.clone();
                    font.font_size = FontSize::Px(body_px);
                }
            }
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }

    if let Ok(mut vis) = shop_overlay_q.single_mut() {
        *vis = if !blocked && sim_res.sim.active_shop().is_some() {
            let (hdr, body, ftr) = render_shop_overlay(&shop_ui, &sim_res.sim);
            for (mut text, mut font, is_hdr, is_ftr) in &mut shop_text_q {
                if is_hdr {
                    text.0 = hdr.clone();
                    font.font_size = FontSize::Px(hdr_px);
                } else if is_ftr {
                    text.0 = ftr.clone();
                    font.font_size = FontSize::Px(ftr_px);
                } else {
                    text.0 = body.clone();
                    font.font_size = FontSize::Px(body_px);
                }
            }
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}
