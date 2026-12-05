use std::path::PathBuf;

use clap::{Parser, Subcommand};
use pendulum_importer::{ExportOptions, RomImage, export_base_pack};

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
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Command::Verify { rom } => {
            let image = RomImage::from_file(&rom)?;
            let info = image.info();
            println!("Title:          {}", info.internal_title);
            println!("SMC header:     {}", info.had_smc_header);
            println!("Map mode:       0x{:02X}", info.map_mode);
            println!(
                "Checksum:       0x{:04X} (complement 0x{:04X}, computed 0x{:04X})",
                info.rom_checksum, info.rom_complement, info.computed_checksum
            );
            println!("Checksum valid: {}", info.checksum_valid);
            println!("SHA-256:        {}", info.sha256);
            println!(
                "Profile:        {}",
                if info.is_known_us_v1 {
                    "US v1.0 (verified)"
                } else {
                    "Unknown (unverified)"
                }
            );
        }
        Command::Import {
            rom,
            out,
            allow_unverified,
        } => {
            let image = RomImage::from_file(&rom)?;
            let summary = export_base_pack(&image, &out, ExportOptions { allow_unverified })?;
            println!("Exported base pack to {}", out.display());
            println!("  characters:        {}", summary.characters);
            println!("  enemies:           {}", summary.enemies);
            println!("  techs:             {}", summary.techs);
            println!("  items:             {}", summary.items);
            println!("  shops:             {}", summary.shops);
            println!(
                "  dialogue:          {} tables ({} entries)",
                summary.dialogue_tables, summary.dialogue_entries
            );
            println!("  location palettes: {}", summary.location_palettes);
            println!("  sprite palettes:   {}", summary.sprite_palettes);
            println!("  tilesets:          {}", summary.tilesets);
            println!("  fonts:             {}", summary.fonts);
            println!("  sprites:           {}", summary.sprites);
            println!("  sprite anims:      {}", summary.sprite_anims);
            println!("  maps:              {}", summary.maps);
            println!("  exits:             {}", summary.exits);
        }
    }
    Ok(())
}
