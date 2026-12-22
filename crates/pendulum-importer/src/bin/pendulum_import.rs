use std::path::PathBuf;

use clap::{Parser, Subcommand};
use pendulum_importer::{ExportOptions, RomImage, audit_location_events, export_base_pack};

#[derive(Debug, Parser)]
#[command(
    name = "pendulum-import",
    about = "Verify and import a user-supplied SNES ROM into a Pendulum base pack"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect and verify a 4 MiB SNES HiROM file without modifying it.
    Verify { rom: PathBuf },
    /// Extract RPG tables, dialogue, and palettes from a 4 MiB SNES HiROM into a base pack.
    Import {
        rom: PathBuf,
        #[arg(long, default_value = "packs/base")]
        out: PathBuf,
        #[arg(long)]
        allow_unverified: bool,
    },
    /// Report strictly numeric event-bytecode coverage and jump-alignment statistics for a ROM.
    AuditEvents {
        rom: PathBuf,
        #[arg(long)]
        verbose: bool,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Command::Verify { rom } => {
            let image = RomImage::from_file(&rom)?;
            println!("{}", image.info().format_report());
        }
        Command::Import {
            rom,
            out,
            allow_unverified,
        } => {
            let image = RomImage::from_file(&rom)?;
            let summary = export_base_pack(&image, &out, ExportOptions { allow_unverified })?;
            println!("{}", summary.format_report(&out));
        }
        Command::AuditEvents { rom, verbose } => {
            let image = RomImage::from_file(&rom)?;
            let summary = audit_location_events(&image)?;
            println!("{}", summary.format_report_with_options(verbose));
        }
    }
    Ok(())
}
