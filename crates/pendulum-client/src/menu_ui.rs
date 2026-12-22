use bevy::prelude::*;
use pendulum_core::SpecialScreen;
use pendulum_schema::{FontStyle, InputBindings};

use crate::input_map::{
    GamepadInputState, cancel_just_pressed, confirm_just_pressed, escape_dismiss_just_pressed,
    menu_just_pressed, settings_just_pressed,
};
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_render::{render_field_menu, render_shop_overlay};
use crate::menu_state::{FieldMenuState, MenuTab, ShopTab, ShopUiState};
use crate::mod_manager::ModManagerState;
use crate::session_ui::SessionState;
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
                sync_menu_and_shop_overlays
                    .after(MenuInputSet)
                    .after(SettingsInputSet),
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

#[allow(clippy::too_many_arguments)]
fn handle_menu_and_shop_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    session: Option<Res<SessionState>>,
    mod_manager: Option<Res<ModManagerState>>,
    mut menu: ResMut<FieldMenuState>,
    mut shop_ui: ResMut<ShopUiState>,
    mut sim_res: ResMut<SimResource>,
) {
    if launcher.open
        || session.as_ref().is_some_and(|s| s.blocks_world())
        || mod_manager.as_ref().is_some_and(|m| m.blocks_other_input())
        || settings.menu_open
        || sim_res.sim.active_ending().is_some()
        || sim_res.sim.is_mode7_active()
        || sim_res.sim.is_minigame_active()
    {
        menu.open = false;
        return;
    }

    let gp = gamepad.as_deref();
    shop_ui.sync_with_sim(&sim_res.sim);
    if sim_res.sim.active_shop().is_some() {
        menu.mark_world_input_locked();
        handle_shop_keys(
            &keys,
            gp,
            &settings.settings.input,
            &mut menu,
            &mut shop_ui,
            &mut sim_res,
        );
        return;
    }

    match sim_res.sim.active_special_screen() {
        Some(SpecialScreen::PartySwitch) => {
            if !menu.open {
                menu.open_special_tab(
                    MenuTab::Party,
                    "Switch party members, then press Close/Esc to return.",
                );
                menu.mark_world_input_locked();
                return;
            }
        }
        Some(SpecialScreen::SaveMenu) => {
            if !menu.open {
                menu.open_special_tab(
                    MenuTab::SaveLoad,
                    "Choose a save slot, then press Close/Esc to return.",
                );
                menu.mark_world_input_locked();
                return;
            }
        }
        Some(SpecialScreen::RenameCharacter(_) | SpecialScreen::RenameVehicle) => {
            menu.open = false;
            menu.script_special_screen = false;
            return;
        }
        None => {
            if menu.script_special_screen {
                menu.close(false);
            }
        }
    }

    let is_special_menu = matches!(
        sim_res.sim.active_special_screen(),
        Some(SpecialScreen::PartySwitch | SpecialScreen::SaveMenu)
    );

    if (menu_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.menu))
        && (is_special_menu || !sim_res.sim.is_script_busy())
        && !sim_res.sim.is_mode7_active()
    {
        menu.mark_world_input_locked();
        if menu.open {
            menu.close(false);
            if is_special_menu {
                sim_res.sim.close_special_screen();
            }
        } else {
            menu.open_default();
        }
        return;
    }

    if !menu.open {
        return;
    }

    menu.mark_world_input_locked();
    if escape_dismiss_just_pressed(&keys, &settings.settings.input) {
        menu.close(true);
        if is_special_menu {
            sim_res.sim.close_special_screen();
        }
        return;
    }

    if confirm_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.confirm) {
        if menu.confirm(&mut sim_res.sim) {
            sim_res.rendered_map_id.clear();
        }
        return;
    }
    if cancel_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.cancel) {
        menu.cancel();
        if !menu.open && is_special_menu {
            sim_res.sim.close_special_screen();
        }
        return;
    }
    if settings_just_pressed(&keys, &settings.settings.input) || gp.is_some_and(|g| g.settings) {
        return;
    }
    if keys.just_pressed(KeyCode::KeyQ)
        || keys.just_pressed(KeyCode::BracketLeft)
        || gp.is_some_and(|g| g.tab_prev)
    {
        menu.switch_tab(-1);
    } else if keys.just_pressed(KeyCode::KeyE)
        || keys.just_pressed(KeyCode::BracketRight)
        || gp.is_some_and(|g| g.tab_next)
    {
        menu.switch_tab(1);
    } else if keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up)
    {
        menu.move_vertical(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down)
    {
        menu.move_vertical(1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowLeft)
        || keys.just_pressed(KeyCode::KeyA)
        || gp.is_some_and(|g| g.nav_left)
    {
        menu.move_horizontal(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowRight)
        || keys.just_pressed(KeyCode::KeyD)
        || gp.is_some_and(|g| g.nav_right)
    {
        menu.move_horizontal(1, &sim_res.sim);
    }
}

fn handle_shop_keys(
    keys: &ButtonInput<KeyCode>,
    gp: Option<&GamepadInputState>,
    bindings: &InputBindings,
    menu: &mut FieldMenuState,
    shop_ui: &mut ShopUiState,
    sim_res: &mut SimResource,
) {
    if escape_dismiss_just_pressed(keys, bindings) {
        sim_res.sim.close_shop();
        menu.mark_escape_locked();
        return;
    }

    if confirm_just_pressed(keys, bindings) || gp.is_some_and(|g| g.confirm) {
        shop_ui.confirm(&mut sim_res.sim);
        return;
    }
    if cancel_just_pressed(keys, bindings) || gp.is_some_and(|g| g.cancel) {
        sim_res.sim.close_shop();
        return;
    }
    if settings_just_pressed(keys, bindings) || gp.is_some_and(|g| g.settings) {
        return;
    }
    if keys.just_pressed(KeyCode::ArrowLeft)
        || keys.just_pressed(KeyCode::KeyA)
        || gp.is_some_and(|g| g.nav_left || g.tab_prev)
    {
        shop_ui.switch_tab(ShopTab::Buy);
    } else if keys.just_pressed(KeyCode::ArrowRight)
        || keys.just_pressed(KeyCode::KeyD)
        || gp.is_some_and(|g| g.nav_right || g.tab_next)
    {
        shop_ui.switch_tab(ShopTab::Sell);
    } else if keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up)
    {
        shop_ui.move_selection(-1, &sim_res.sim);
    } else if keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down)
    {
        shop_ui.move_selection(1, &sim_res.sim);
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
            let (hdr, body, ftr) = render_field_menu(&menu, &sim_res.sim, &settings.settings.input);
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
            let (hdr, body, ftr) =
                render_shop_overlay(&shop_ui, &sim_res.sim, &settings.settings.input);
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

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use bevy::time::{TimePlugin, TimeUpdateStrategy};
    use pendulum_core::{SAVE_SLOT_COUNT, SaveData, SaveStore};

    use crate::input_map::{RebindAction, assign_binding};
    use crate::menu_state::{MenuFocus, MenuTab};

    use super::*;

    fn fresh_menu_app(prefix: &str) -> (App, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let temp_root =
            std::env::temp_dir().join(format!("pendulum-{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&temp_root).expect("create temp dir");

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let (stack, sim) =
            crate::world::mount_sim(std::slice::from_ref(&sandbox_dir)).expect("boot sandbox");

        let settings = SettingsState::open(
            temp_root.join("settings.json"),
            &kit_settings::MigrationContext::default(),
            None,
        );
        let mut menu = FieldMenuState::new(temp_root.join("saves"));
        menu.follow_packs(&stack);

        let mut app = App::new();
        app.insert_resource(ButtonInput::<KeyCode>::default())
            .insert_resource(LauncherState::new(
                false,
                temp_root.join("base"),
                sandbox_dir,
                temp_root.join("roms"),
            ))
            .insert_resource(settings)
            .insert_resource(menu)
            .insert_resource(ShopUiState::default())
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: "clockwork_square".to_string(),
                queued_confirm: false,
                queued_cancel: false,
            });
        (app, temp_root)
    }

    fn setup_menu_test_app(prefix: &str) -> (App, std::path::PathBuf) {
        let (mut app, temp_root) = fresh_menu_app(prefix);
        {
            let mut world = app.world_mut().resource_mut::<SimResource>();
            let mut save = world.sim.to_save_data();
            save.gold = 100;
            world.sim.restore_save(&save).unwrap();
        }
        app.add_systems(
            Update,
            (handle_menu_and_shop_input, crate::ui::handle_settings_input).chain(),
        );
        (app, temp_root)
    }

    #[test]
    fn overworld_save_requires_two_confirm_edges_and_writes_only_the_selected_slot() {
        fn world(app: &App) -> &SimResource {
            app.world().resource()
        }
        fn menu(app: &App) -> &FieldMenuState {
            app.world().resource()
        }

        let (mut app, temp_root) = fresh_menu_app("overworld-save");
        app.add_plugins((TimePlugin, super::plugin, crate::world::plugin))
            .add_systems(
                Update,
                crate::ui::handle_settings_input.in_set(SettingsInputSet),
            );
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        app.update(); // Initialize the clock before the first fixed step.

        // Keep held keys across frames. Bevy clears only the edges each frame.
        let frame = |app: &mut App, held: Option<KeyCode>| {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.clear();
            if let Some(key) = held {
                keys.press(key);
            } else {
                keys.release_all();
            }
            app.update();
            // Inspect after Update, before the next fixed step can consume a leak.
            assert!(!world(app).queued_confirm);
        };
        let tap = |app: &mut App, key| {
            frame(app, Some(key));
            frame(app, None);
        };

        // Walk from the default spawn through the square's south gate.
        assert_eq!(world(&app).sim.current_map().id, "clockwork_square");
        for _ in 0..70 {
            frame(&mut app, Some(KeyCode::ArrowDown));
        }
        frame(&mut app, None);
        assert_eq!(world(&app).sim.current_map().id, "clockwork_overworld");
        let store = SaveStore::new(world(&app).stack.save_dir(&temp_root.join("saves")));
        let assert_slots = |occupied: Option<u8>| {
            for slot in 1..=SAVE_SLOT_COUNT {
                let path = store.slot_path(slot).unwrap();
                assert_eq!(
                    path.try_exists().unwrap(),
                    occupied == Some(slot),
                    "{path:?}"
                );
            }
        };

        tap(&mut app, KeyCode::KeyC);
        assert!(menu(&app).open);
        let checkpoint = world(&app).sim.portable_save_data();
        tap(&mut app, KeyCode::KeyQ);
        assert_eq!(menu(&app).tab, MenuTab::SaveLoad);
        tap(&mut app, KeyCode::ArrowDown);
        let selected = MenuFocus::SavePickSlot { slot_idx: 1 };
        assert_eq!(menu(&app).focus, selected);
        assert_slots(None);

        for _ in 0..3 {
            frame(&mut app, Some(KeyCode::KeyZ));
            assert_slots(None);
            assert_eq!(
                menu(&app).focus,
                MenuFocus::SavePickAction {
                    slot_idx: 1,
                    action_idx: 0
                }
            );
        }
        frame(&mut app, None);
        assert_slots(None);

        frame(&mut app, Some(KeyCode::KeyZ));
        assert_slots(Some(2));
        let bytes = std::fs::read(store.slot_path(2).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<SaveData>(&bytes).unwrap(),
            checkpoint
        );
        frame(&mut app, None);
        assert!(menu(&app).open);
        assert_eq!(menu(&app).focus, selected);
        assert_eq!(world(&app).sim.tick_count(), checkpoint.tick);

        tap(&mut app, KeyCode::KeyC);
        assert!(!menu(&app).open);
        assert_eq!(world(&app).sim.tick_count(), checkpoint.tick + 1);

        // A fresh Confirm outside the menu must reach the same input queue.
        press_key(&mut app, KeyCode::KeyZ);
        assert!(world(&app).queued_confirm);
        frame(&mut app, None);
        std::fs::remove_dir_all(temp_root).unwrap();
    }

    fn press_key(app: &mut App, key: KeyCode) {
        let mut keys = ButtonInput::<KeyCode>::default();
        keys.press(key);
        app.insert_resource(keys);
        app.update();
    }

    #[test]
    fn escape_bound_confirm_confirms_instead_of_closing_menu_and_shop() {
        let (mut app, temp_root) = setup_menu_test_app("menu-escape-test");
        {
            let mut settings = app.world_mut().resource_mut::<SettingsState>();
            assign_binding(
                &mut settings.settings.input,
                RebindAction::Confirm,
                KeyCode::Escape,
            )
            .expect("rebind Confirm to Escape");
        }
        {
            let mut menu = app.world_mut().resource_mut::<FieldMenuState>();
            menu.open_default();
            menu.switch_tab(1); // Equip tab -> at_tab_root() == true
        }

        // 1. Inside field menu, Escape confirms into Equip slot selection rather than closing menu or opening Settings.
        press_key(&mut app, KeyCode::Escape);
        {
            let menu = app.world().resource::<FieldMenuState>();
            let settings = app.world().resource::<SettingsState>();
            assert!(menu.open);
            assert!(
                !menu.at_tab_root(),
                "Escape bound to Confirm must drill into Equip slot instead of closing menu"
            );
            assert!(!settings.menu_open);
        }

        // Swapped Settings binding (KeyZ) and F1 still open Settings from the field menu.
        press_key(&mut app, KeyCode::KeyZ);
        assert!(app.world().resource::<SettingsState>().menu_open);
        press_key(&mut app, KeyCode::F1);
        assert!(!app.world().resource::<SettingsState>().menu_open);

        // 2. Inside active shop, Escape buys item.tonic rather than closing shop or opening Settings.
        {
            let mut menu = app.world_mut().resource_mut::<FieldMenuState>();
            menu.close(false);
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .open_shop("shop.clockwork_armory")
                .expect("open sandbox armory");
        }
        press_key(&mut app, KeyCode::Escape);
        {
            let sim_res = app.world().resource::<SimResource>();
            let settings = app.world().resource::<SettingsState>();
            assert!(sim_res.sim.active_shop().is_some());
            assert_eq!(sim_res.sim.gold(), 90);
            assert_eq!(sim_res.sim.item_count("item.tonic"), 1);
            assert!(!settings.menu_open);
        }

        // F1 and swapped KeyZ also open Settings from Shop.
        press_key(&mut app, KeyCode::F1);
        assert!(app.world().resource::<SettingsState>().menu_open);

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn gamepad_drives_menu_shop_and_settings_without_leaking_cancel() {
        let (mut app, temp_root) = setup_menu_test_app("menu-gamepad-test");
        app.insert_resource(GamepadInputState::default())
            .add_systems(
                Update,
                crate::world::capture_discrete_input
                    .after(handle_menu_and_shop_input)
                    .after(crate::ui::handle_settings_input),
            );

        let step_gamepad = |app: &mut App, apply: fn(&mut GamepadInputState)| {
            let mut gp = GamepadInputState::default();
            apply(&mut gp);
            app.insert_resource(gp);
            app.update();
            app.insert_resource(GamepadInputState::default());
        };

        // 1. Open Field Menu with gamepad menu (North), switch tabs with RightTrigger, drill into Equip.
        step_gamepad(&mut app, |g| g.menu = true);
        assert!(app.world().resource::<FieldMenuState>().open);

        step_gamepad(&mut app, |g| g.tab_next = true);
        assert_eq!(app.world().resource::<FieldMenuState>().tab, MenuTab::Equip);

        step_gamepad(&mut app, |g| g.confirm = true);
        assert!(!app.world().resource::<FieldMenuState>().at_tab_root());

        // 2. Open Settings via Start (settings), navigate right to adjust Aspect Ratio, close with cancel.
        step_gamepad(&mut app, |g| g.settings = true);
        assert!(app.world().resource::<SettingsState>().menu_open);

        let aspect_before = app
            .world()
            .resource::<SettingsState>()
            .settings
            .graphics
            .aspect_mode;
        step_gamepad(&mut app, |g| g.nav_right = true);
        let aspect_after = app
            .world()
            .resource::<SettingsState>()
            .settings
            .graphics
            .aspect_mode;
        assert_ne!(aspect_before, aspect_after);

        step_gamepad(&mut app, |g| g.cancel = true);
        {
            let settings = app.world().resource::<SettingsState>();
            let sim_res = app.world().resource::<SimResource>();
            assert!(!settings.menu_open);
            assert!(
                !sim_res.queued_cancel,
                "closing Settings with gamepad cancel must not leak cancel to world input"
            );
        }

        // 3. In Shop, confirm buys an item and cancel leaves without leaking cancel.
        app.world_mut()
            .resource_mut::<FieldMenuState>()
            .close(false);
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .open_shop("shop.clockwork_armory")
            .expect("open shop");
        step_gamepad(&mut app, |g| g.confirm = true);
        {
            let sim_res = app.world().resource::<SimResource>();
            assert_eq!(sim_res.sim.gold(), 90);
            assert_eq!(sim_res.sim.item_count("item.tonic"), 1);
        }
        step_gamepad(&mut app, |g| g.cancel = true);
        {
            let sim_res = app.world().resource::<SimResource>();
            assert!(sim_res.sim.active_shop().is_none());
            assert!(!sim_res.queued_cancel);
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn f1_and_rebound_settings_open_settings_from_menu_and_shop_while_escape_dismisses() {
        let (mut app, temp_root) = setup_menu_test_app("menu-settings-access-test");

        // 1a. Default bindings in Field Menu: F1 opens Settings; Escape closes menu without opening Settings.
        app.world_mut()
            .resource_mut::<FieldMenuState>()
            .open_default();
        press_key(&mut app, KeyCode::F1);
        assert!(app.world().resource::<SettingsState>().menu_open);
        press_key(&mut app, KeyCode::F1);
        assert!(!app.world().resource::<SettingsState>().menu_open);

        app.world_mut()
            .resource_mut::<FieldMenuState>()
            .open_default();
        press_key(&mut app, KeyCode::Escape);
        assert!(!app.world().resource::<FieldMenuState>().open);
        assert!(!app.world().resource::<SettingsState>().menu_open);

        // 1b. Default bindings in Shop: F1 opens Settings (keeping shop intact); Escape closes shop without opening Settings.
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .open_shop("shop.clockwork_armory")
            .expect("open shop");
        press_key(&mut app, KeyCode::F1);
        assert!(app.world().resource::<SettingsState>().menu_open);
        assert!(
            app.world()
                .resource::<SimResource>()
                .sim
                .active_shop()
                .is_some()
        );
        press_key(&mut app, KeyCode::F1);
        assert!(!app.world().resource::<SettingsState>().menu_open);

        press_key(&mut app, KeyCode::Escape);
        assert!(
            app.world()
                .resource::<SimResource>()
                .sim
                .active_shop()
                .is_none()
        );
        assert!(!app.world().resource::<SettingsState>().menu_open);

        // 2a. Non-Escape Settings = KeyQ in Field Menu opens Settings without switching tabs.
        {
            let mut settings = app.world_mut().resource_mut::<SettingsState>();
            assign_binding(
                &mut settings.settings.input,
                RebindAction::Settings,
                KeyCode::KeyQ,
            )
            .expect("rebind Settings to KeyQ");
        }
        app.world_mut()
            .resource_mut::<FieldMenuState>()
            .open_default();
        press_key(&mut app, KeyCode::KeyQ);
        {
            let menu = app.world().resource::<FieldMenuState>();
            let settings = app.world().resource::<SettingsState>();
            assert!(settings.menu_open);
            assert_eq!(menu.tab, MenuTab::Items);
        }

        // 2b. Non-Escape Settings = KeyO in Shop opens Settings while keeping shop open underneath.
        press_key(&mut app, KeyCode::F1);
        assert!(!app.world().resource::<SettingsState>().menu_open);
        {
            let mut settings = app.world_mut().resource_mut::<SettingsState>();
            assign_binding(
                &mut settings.settings.input,
                RebindAction::Settings,
                KeyCode::KeyO,
            )
            .expect("rebind Settings to KeyO");
        }
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .open_shop("shop.clockwork_armory")
            .expect("reopen shop");
        press_key(&mut app, KeyCode::KeyO);
        {
            let sim_res = app.world().resource::<SimResource>();
            let settings = app.world().resource::<SettingsState>();
            assert!(settings.menu_open);
            assert!(sim_res.sim.active_shop().is_some());
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
