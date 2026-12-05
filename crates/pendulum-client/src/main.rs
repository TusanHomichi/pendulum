mod crt_overlay;
mod launcher;
mod settings_store;
mod ui;
mod world;

use std::path::PathBuf;
use std::process::ExitCode;

use bevy::prelude::*;
use bevy::window::PresentMode;
use clap::{Parser, Subcommand};
use launcher::{LauncherState, select_startup_packs};
use pendulum_core::{ContentStack, WorldSim};
use pendulum_importer::{ExportOptions, RomImage, export_base_pack};
use settings_store::SettingsState;
use world::SimResource;

#[derive(Debug, Parser)]
#[command(
    name = "pendulum",
    about = "Pendulum: MIT-licensed Rust + Bevy native 16-bit time-travel ATB RPG engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Content pack directories in load order (earliest = lowest priority).
    #[arg(long = "pack")]
    packs: Vec<PathBuf>,

    /// Path to the persisted player settings file.
    #[arg(long, default_value = "settings.json")]
    settings: PathBuf,

    /// Base pack directory used for ROM import and auto-detection.
    #[arg(long, default_value = "packs/base")]
    base_dir: PathBuf,

    /// Fallback sandbox pack directory when no base pack is installed.
    #[arg(long, default_value = "packs/sandbox")]
    sandbox_dir: PathBuf,

    /// Directory scanned for user-supplied ROM files in the launcher.
    #[arg(long, default_value = "roms")]
    rom_dir: PathBuf,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect and verify a 4 MiB SNES HiROM file without modifying it.
    Verify { rom: PathBuf },
    /// Extract a user-supplied 4 MiB SNES HiROM into a Pendulum base pack.
    Import {
        rom: PathBuf,
        #[arg(long, default_value = "packs/base")]
        out: PathBuf,
        #[arg(long)]
        allow_unverified: bool,
    },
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
    match cli.command {
        Some(Command::Verify { rom }) => {
            let image = RomImage::from_file(&rom)?;
            println!("{}", image.info().format_report());
            return Ok(());
        }
        Some(Command::Import {
            rom,
            out,
            allow_unverified,
        }) => {
            let image = RomImage::from_file(&rom)?;
            let summary = export_base_pack(&image, &out, ExportOptions { allow_unverified })?;
            println!("{}", summary.format_report(&out));
            return Ok(());
        }
        None => {}
    }

    let (pack_dirs, open_launcher) =
        select_startup_packs(&cli.packs, &cli.base_dir, &cli.sandbox_dir);

    let stack = ContentStack::mount(&pack_dirs)?;
    let db = stack.load_database()?;
    let sim = WorldSim::new(db)?;
    let settings = SettingsState::load_or_default(&cli.settings);
    let launcher_state =
        LauncherState::new(open_launcher, cli.base_dir, cli.sandbox_dir, cli.rom_dir);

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
    .insert_resource(launcher_state)
    .insert_resource(SimResource {
        sim,
        stack,
        rendered_map_id: String::new(),
        queued_confirm: false,
    })
    .add_plugins((
        world::plugin,
        crt_overlay::plugin,
        ui::plugin,
        launcher::plugin,
    ));

    app.run();
    Ok(())
}
