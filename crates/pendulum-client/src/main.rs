mod crt_overlay;
mod settings_store;
mod ui;
mod world;

use std::path::PathBuf;
use std::process::ExitCode;

use bevy::prelude::*;
use bevy::window::PresentMode;
use clap::Parser;
use pendulum_core::{ContentStack, WorldSim};
use settings_store::SettingsState;
use world::SimResource;

#[derive(Debug, Parser)]
#[command(
    name = "pendulum",
    about = "Pendulum: MIT-licensed Rust + Bevy native 16-bit time-travel ATB RPG engine"
)]
struct Cli {
    /// Content pack directories in load order (earliest = lowest priority).
    #[arg(long = "pack")]
    packs: Vec<PathBuf>,

    /// Path to the persisted player settings file.
    #[arg(long, default_value = "settings.json")]
    settings: PathBuf,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("pendulum: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let pack_dirs = if cli.packs.is_empty() {
        vec![PathBuf::from("packs/sandbox")]
    } else {
        cli.packs
    };

    let stack = ContentStack::mount(&pack_dirs)?;
    let db = stack.load_database()?;
    let sim = WorldSim::new(db)?;
    let settings = SettingsState::load_or_default(&cli.settings);

    let present_mode = if settings.settings.graphics.vsync {
        PresentMode::AutoVsync
    } else {
        PresentMode::AutoNoVsync
    };

    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: "Pendulum".to_string(),
            resolution: (1280, 720).into(),
            present_mode,
            ..default()
        }),
        ..default()
    }))
    .insert_resource(ClearColor(Color::BLACK))
    .insert_resource(settings)
    .insert_resource(SimResource {
        sim,
        stack,
        rendered_map_id: String::new(),
        queued_confirm: false,
    })
    .add_plugins((world::plugin, crt_overlay::plugin, ui::plugin));

    app.run();
    Ok(())
}
