//! The client shell shared by the desktop and offscreen hosts.
mod audio;
mod battle_ui;
mod crt_overlay;
mod ending_ui;
mod fonts;
mod hdma_render;
mod hot_reload;
mod input_map;
mod launcher;
mod menu_render;
mod menu_state;
mod menu_ui;
mod minigame_ui;
mod mod_manager;
mod mod_manager_ui;
mod mode7_render;
pub mod mods_cli;
pub mod offscreen;
mod overlay_render;
mod pixel_font_ttf;
mod ppu_material;
mod ppu_render;
pub mod presentation;
mod session_ui;
mod settings_store;
mod smoke;
mod snes_chrome;
mod ui;
mod world;

use bevy::prelude::*;
use hot_reload::DevHotReloadState;
use launcher::LauncherState;
use menu_state::{FieldMenuState, ShopUiState};
use mod_manager::{ModManagerState, PackDirs};
use pendulum_core::{BattleMode, ContentStack, WorldSim};
use session_ui::SessionState;
use settings_store::SettingsState;
use std::path::PathBuf;
use world::{SimResource, TurboState};

pub use smoke::run_pack_smoke;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRuntimePaths {
    pub settings: PathBuf,
    pub base_dir: PathBuf,
    pub sandbox_dir: PathBuf,
    pub rom_dir: PathBuf,
    pub packs_dir: PathBuf,
    pub save_dir: PathBuf,
}

/// Runtime display options shared by the desktop and offscreen client hosts.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientDisplayOptions {
    /// Render the top-left desktop status banner overlay.
    pub show_status_banner: bool,
}

impl Default for ClientDisplayOptions {
    fn default() -> Self {
        Self {
            show_status_banner: true,
        }
    }
}

/// Start the interactive client with the launcher's ordinary discovery policy.
pub fn run_windowed(
    paths: ResolvedRuntimePaths,
    packs: &[PathBuf],
    dev: bool,
    display_options: ClientDisplayOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let dirs = PackDirs {
        packs_dir: paths.packs_dir.clone(),
        base_dir: paths.base_dir.clone(),
        sandbox_dir: paths.sandbox_dir.clone(),
        extra: packs.to_vec(),
    };
    let mut settings = dirs.open_settings(&paths.settings);
    let dirs = dirs.with_settings_extra(&settings);
    let boot = mod_manager::boot_with_settings_or_fallback(packs, &dirs, &mut settings)?;
    let mut launcher_state = LauncherState::new(
        boot.open_launcher,
        paths.base_dir.clone(),
        paths.sandbox_dir.clone(),
        paths.rom_dir,
    );
    if let Some(notice) = boot.notice {
        if boot.base_corrupt {
            launcher_state.apply_recovery_notice(notice);
        } else {
            launcher_state.status_message = notice;
        }
    }
    if let Some(settings_notice) = settings.load_notice() {
        if launcher_state.status_message.is_empty() {
            launcher_state.status_message = settings_notice;
        } else {
            launcher_state.status_message.push('\n');
            launcher_state.status_message.push_str(&settings_notice);
        }
    }
    let mod_manager_state = ModManagerState::new(dirs, &boot.mods);
    let mut field_menu = FieldMenuState::new(paths.save_dir);
    field_menu.follow_packs(&boot.stack);
    let hot_reload_state = DevHotReloadState::new(dev);

    let mut window_spec = kit_bevy_shell::window::WindowSpec::new("Pendulum", (1280, 720));
    window_spec.fullscreen = settings.settings.graphics.fullscreen;
    window_spec.vsync = settings.settings.graphics.vsync;

    let mut app = App::new();
    app.add_plugins(bevy::log::LogPlugin::default());
    settings.log_load_notice();
    app.add_plugins(
        DefaultPlugins
            .build()
            .disable::<bevy::log::LogPlugin>()
            .set(WindowPlugin {
                primary_window: Some(window_spec.to_bevy_window()),
                ..default()
            }),
    );
    Client {
        settings,
        session_state: SessionState::at_title(),
        launcher_state,
        mod_manager_state,
        hot_reload_state,
        display_options,
        field_menu,
        sim: boot.sim,
        stack: boot.stack,
    }
    .install(&mut app);
    app.run();
    Ok(())
}

struct Client {
    sim: WorldSim,
    stack: ContentStack,
    settings: SettingsState,
    session_state: SessionState,
    field_menu: FieldMenuState,
    launcher_state: LauncherState,
    mod_manager_state: ModManagerState,
    hot_reload_state: DevHotReloadState,
    display_options: ClientDisplayOptions,
}

impl Client {
    /// Both hosts install the same input, simulation, asset and presentation
    /// systems. Only a host with audio output can play the mix.
    fn install(self, app: &mut App) {
        let Self {
            mut sim,
            stack,
            settings,
            session_state,
            field_menu,
            launcher_state,
            mod_manager_state,
            hot_reload_state,
            display_options,
        } = self;
        sim.set_battle_mode(if settings.settings.gameplay.wait_mode_atb {
            BattleMode::Wait
        } else {
            BattleMode::Active
        });
        let theme_palette = presentation::build_theme_palette(&sim);
        let (shader_overrides, initial_shader_load_errors) =
            presentation::build_shader_overrides_with_diagnostics(&stack);
        app.insert_resource(ClearColor(Color::BLACK))
            .insert_resource(settings)
            .insert_resource(session_state)
            .insert_resource(launcher_state)
            .insert_resource(mod_manager_state)
            .insert_resource(hot_reload_state)
            .insert_resource(display_options)
            .insert_resource(TurboState::default())
            .insert_resource(field_menu)
            .insert_resource(ShopUiState::default())
            .insert_resource(theme_palette)
            .insert_resource(shader_overrides)
            .insert_resource(presentation::ShaderLoadDiagnostics {
                errors: initial_shader_load_errors,
            })
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: String::new(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_plugins(input_map::plugin);
        if app.is_plugin_added::<bevy::audio::AudioPlugin>() {
            app.add_plugins(audio::plugin);
        }
        app.add_plugins((
            world::plugin,
            ppu_render::plugin,
            mode7_render::plugin,
            hdma_render::plugin,
            minigame_ui::plugin,
            crt_overlay::plugin,
            overlay_render::plugin,
            ui::plugin,
            session_ui::plugin,
            menu_ui::plugin,
            ending_ui::plugin,
            battle_ui::plugin,
            launcher::plugin,
            mod_manager_ui::plugin,
            hot_reload::plugin,
        ))
        .add_plugins((presentation::plugin, fonts::plugin));
    }
}
