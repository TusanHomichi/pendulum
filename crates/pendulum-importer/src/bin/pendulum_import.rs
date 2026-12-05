use std::path::PathBuf;

use clap::{Parser, Subcommand};
use pendulum_importer::RomImage;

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
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Command::Verify { rom } => {
            let image = RomImage::from_file(&rom)?;
            let info = image.info();
            println!("Title:      {}", info.internal_title);
            println!("SMC header: {}", info.had_smc_header);
            println!(
                "Checksum:   0x{:04X} (complement 0x{:04X})",
                info.rom_checksum, info.rom_complement
            );
            println!("SHA-256:    {}", info.sha256);
        }
    }
    Ok(())
}
