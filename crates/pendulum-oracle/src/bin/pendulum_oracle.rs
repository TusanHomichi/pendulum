use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use pendulum_importer::RomImage;
use pendulum_oracle::{
    DEFAULT_BOOT_MAX_STEPS, DEFAULT_FRAME_MAX_STEPS, SnesOracle, run_builtin_self_test,
    run_campaign_parity_self_test,
};

#[derive(Debug, Parser)]
#[command(
    name = "pendulum-oracle",
    about = "Dev-only headless SNES 65C816 parity verification CLI (never shipped in client builds)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run built-in clean-room synthetic 65C816 ROM world and battle-math parity checks.
    SelfTest,
    /// Step a local user-supplied HiROM image headlessly and summarize registers and $7F story flags.
    Inspect {
        /// Path to a local user-supplied 4 MiB SNES HiROM image (.sfc/.smc).
        #[arg(long)]
        rom: PathBuf,
        /// Number of 60Hz frames to step after boot.
        #[arg(long, default_value_t = 60)]
        frames: usize,
        /// Allow an unverified ROM SHA-256 (for synthetic or custom dev ROMs).
        #[arg(long)]
        allow_unverified: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(ok) => {
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<bool, Box<dyn std::error::Error>> {
    match cli.command {
        Command::SelfTest => {
            let (world, battle) = run_builtin_self_test()?;
            let campaign = run_campaign_parity_self_test()?;
            println!("world parity:           {}", world.format_summary());
            println!("battle parity:          {}", battle.format_summary());
            println!(
                "extended battle parity: {}",
                campaign.extended_battle_report.format_summary()
            );
            println!(
                "boss phase parity:      {}",
                campaign.boss_phase_report.format_summary()
            );
            println!(
                "ending resolution parity: {}",
                campaign.ending_resolution_report.format_summary()
            );
            println!(
                "enemy ai parity:        {}",
                campaign.enemy_ai_report.format_summary()
            );
            println!(
                "overworld/hazard parity: {}",
                campaign.overworld_hazard_report.format_summary()
            );
            Ok(world.is_clean() && battle.is_clean() && campaign.is_clean())
        }
        Command::Inspect {
            rom,
            frames,
            allow_unverified,
        } => {
            let image = RomImage::from_file(&rom)?;
            if !allow_unverified && !image.info().is_known_us_v1 {
                return Err(format!(
                    "unverified ROM SHA-256 {}; pass --allow-unverified to inspect locally",
                    image.info().sha256
                )
                .into());
            }
            let mut oracle = SnesOracle::from_rom(&image);
            oracle.boot(DEFAULT_BOOT_MAX_STEPS)?;
            for _ in 0..frames {
                oracle.step_frame(0, DEFAULT_FRAME_MAX_STEPS)?;
            }
            let flags = oracle.bus().dump_nonzero_story_flags(0x0200);
            println!(
                "Stepped {frames} frame(s); PC={:02X}:{:04X}, cycles={}, master_clocks={}, active $7F flags={}",
                oracle.cpu().pbr,
                oracle.cpu().pc,
                oracle.cpu().cycles,
                oracle.cpu().master_clocks,
                flags.len()
            );
            for (name, val) in flags {
                println!("  {name} = {val}");
            }
            Ok(true)
        }
    }
}
