use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use pendulum_core::{ContentStack, SaveData, validate_and_mount};
use pendulum_importer::RomImage;
use pendulum_oracle::{
    CheckpointSnapshot, CheckpointTolerance, DEFAULT_BOOT_MAX_STEPS, DEFAULT_FRAME_MAX_STEPS,
    SnesOracle, checkpoint_from_save_data, checkpoint_from_world_sim, compare_checkpoints,
    parse_sram_slot_checkpoint, parse_wram_checkpoint, run_builtin_self_test,
    run_campaign_chapters, run_campaign_chapters_with_mounted, run_campaign_model_self_test,
    verify_campaign_playthrough, verify_campaign_playthrough_with_mounted,
};

#[derive(Debug, Parser)]
#[command(
    name = "pendulum-oracle",
    about = "Dev-only headless 65C816 model-check and cartridge recording verifier CLI (never shipped in client builds)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Record a private input tape, verify its artifacts and seal the manifest.
    Record {
        /// Trusted local executable. Set SNES_ROM in the environment.
        #[arg(long, value_name = "EXE")]
        driver: PathBuf,
        #[arg(long)]
        tape: PathBuf,
        /// New directory for this run.
        #[arg(long)]
        out: PathBuf,
    },
    /// Check a sealed recording against the original input tape, without an emulator.
    VerifyRecording {
        #[arg(long)]
        tape: PathBuf,
        #[arg(long)]
        dir: PathBuf,
    },
    /// Export full-frame RGB24 hashes from a verified recording to a new file.
    FrameReceipts {
        #[arg(long)]
        tape: PathBuf,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare full RGB24 frames of two sealed recordings of the same tape.
    CompareFrames {
        #[arg(long)]
        tape: PathBuf,
        #[arg(long)]
        dir: PathBuf,
        /// A separate sealed reference recording of the same tape.
        #[arg(long, required_unless_present = "client", conflicts_with = "client")]
        repeat: Option<PathBuf>,
        /// Native display frames on the selected input clock.
        #[arg(long, required_unless_present = "repeat")]
        client: Option<PathBuf>,
        /// The same independent route used to produce this client capture.
        #[arg(long, requires = "client", conflicts_with = "repeat")]
        route: Option<PathBuf>,
    },
    /// Compare projected fields of all sealed WRAM samples at zero tolerance.
    CompareRecording {
        #[arg(long)]
        tape: PathBuf,
        #[arg(long)]
        dir: PathBuf,
        /// Directory of native SaveData snapshots, one <name>.json per checkpoint.
        #[arg(
            long,
            required_unless_present_any = ["from_entry", "client"],
            conflicts_with_all = ["from_entry", "client"]
        )]
        states: Option<PathBuf>,
        /// The complete native display and live-state capture.
        #[arg(long, conflicts_with = "from_entry")]
        client: Option<PathBuf>,
        /// The same independent route used to produce this client capture.
        #[arg(long, requires = "client", conflicts_with_all = ["states", "from_entry"])]
        route: Option<PathBuf>,
        /// Diagnostic run aligning native tick zero with the first sample's frame.
        #[arg(long)]
        from_entry: bool,
        #[arg(required = true)]
        packs: Vec<PathBuf>,
    },
    /// Print the v1 JSON Schema for input tapes, capture manifests or frame receipts.
    CaptureSchema {
        #[arg(value_enum)]
        kind: pendulum_oracle::capture::Schema,
    },
    /// Run clean-room synthetic 65C816 model self-checks (compares against synthetic ROMs,
    /// not real cartridge dumps; use verify-recording / compare-recording / compare-frames for captures).
    SelfTest,
    /// Run pad-driven chapter playthroughs with SaveData round-trip & kit-oracle RGB24 lockstep.
    RunChapters {
        /// One or more pack directories mounted in load order (e.g. packs/sandbox or packs/base).
        #[arg(required = true)]
        packs: Vec<PathBuf>,
    },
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
    /// Run a headless pack/simulation self-check across all eras, maps, story milestones, battles, and SPC700 audio.
    VerifyCampaign {
        /// Treat pack validation warnings as failures.
        #[arg(long)]
        strict: bool,
        /// One or more pack directories mounted in load order (e.g. packs/base or packs/sandbox).
        #[arg(required = true)]
        packs: Vec<PathBuf>,
    },
    /// Mount a pack stack once and run validation, campaign sweep, and pad-driven chapters concurrently.
    VerifyAll {
        /// Treat pack validation warnings as failures.
        #[arg(long)]
        strict: bool,
        /// One or more pack directories mounted in load order (e.g. packs/base or packs/sandbox).
        #[arg(required = true)]
        packs: Vec<PathBuf>,
    },
    /// Dump a JSON CheckpointSnapshot from a raw 128 KiB SNES WRAM dump or 8 KiB .srm battery save slot.
    DumpCheckpoint {
        /// Label identifying this playthrough checkpoint (e.g. era_00_opening).
        #[arg(long, default_value = "og_checkpoint")]
        label: String,
        /// Path to a raw 128 KiB SNES WRAM dump ($7E:0000..$7F:FFFF).
        #[arg(long, conflicts_with = "sram")]
        wram: Option<PathBuf>,
        /// Path to an 8 KiB SNES .srm battery save file.
        #[arg(long, conflicts_with = "wram")]
        sram: Option<PathBuf>,
        /// Save slot index (0..3) when reading --sram.
        #[arg(long, default_value_t = 0)]
        slot: usize,
        /// Optional output JSON file path (writes to stdout if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Compare an OG cartridge checkpoint (JSON, 128 KiB WRAM, or 8 KiB .srm slot) against Pendulum state.
    VerifyCheckpoint {
        /// Path to a reference checkpoint JSON file.
        #[arg(long, conflicts_with_all = ["wram", "sram"])]
        reference: Option<PathBuf>,
        /// Path to a raw 128 KiB OG SNES WRAM dump.
        #[arg(long, conflicts_with_all = ["reference", "sram"])]
        wram: Option<PathBuf>,
        /// Path to an 8 KiB OG SNES .srm battery save file.
        #[arg(long, conflicts_with_all = ["reference", "wram"])]
        sram: Option<PathBuf>,
        /// Save slot index (0..3) when reading --sram.
        #[arg(long, default_value_t = 0)]
        slot: usize,
        /// Optional Pendulum SaveData JSON file (boots entry map in WorldSim if omitted).
        #[arg(long)]
        save: Option<PathBuf>,
        /// Allowed +/- stat tolerance when comparing character attributes.
        #[arg(long, default_value_t = 0)]
        max_stat_delta: u32,
        /// One or more pack directories mounted in load order.
        #[arg(required = true)]
        packs: Vec<PathBuf>,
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
        Command::Record { driver, tape, out } => {
            let count = pendulum_oracle::capture::record(&driver, &tape, &out)?;
            println!("Checkpoints recorded and verified: {count}");
            Ok(true)
        }
        Command::VerifyRecording { tape, dir } => {
            let count = pendulum_oracle::capture::verify(&tape, &dir)?;
            println!("Checkpoints verified: {count}");
            Ok(true)
        }
        Command::FrameReceipts { tape, dir, out } => {
            let count = pendulum_oracle::capture::frames::export(&tape, &dir, &out)?;
            println!("Frame receipts written: {count}");
            Ok(true)
        }
        Command::CompareFrames {
            tape,
            dir,
            repeat,
            client,
            route,
        } => {
            use pendulum_oracle::capture::{
                client,
                frames::{Comparison, compare},
            };
            let result = match (repeat, client) {
                (Some(other), None) => compare(&tape, &dir, &other)?,
                (None, Some(native)) => {
                    let result = client::compare(&tape, &dir, &native, route.as_deref())?;
                    if route.is_some() {
                        println!("Native route (caller-paired events, timing unverified)");
                    } else {
                        println!("From-entry diagnostic (native timing unverified)");
                    }
                    result
                }
                _ => return Err("select one frame source".into()),
            };
            match result {
                Comparison::Matched { count } => {
                    println!("RGB files matched at zero tolerance: {count}");
                    Ok(true)
                }
                Comparison::Dimensions { frame } => {
                    println!("FAIL: different dimensions at frame {frame}");
                    Ok(false)
                }
                Comparison::Pixel { frame, x, y } => {
                    println!("FAIL: first RGB difference at frame {frame}, x={x}, y={y}");
                    Ok(false)
                }
            }
        }
        Command::CompareRecording {
            tape,
            dir,
            states,
            client,
            route,
            from_entry,
            packs,
        } => {
            use pendulum_oracle::capture::comparison::{Source, compare};
            let source = match (states.as_deref(), client.as_deref(), from_entry) {
                (Some(dir), None, false) => Source::States(dir),
                (None, Some(dir), false) => Source::Client {
                    dir,
                    route: route.as_deref(),
                },
                (None, None, true) => Source::FromEntry,
                _ => return Err("select --states, --client or --from-entry".into()),
            };
            let report = compare(&tape, &dir, source, &packs)?;
            if route.is_some() {
                println!("Native route (caller-paired events, timing unverified)");
            }
            println!("{}", report.summary());
            Ok(report.is_clean())
        }
        Command::CaptureSchema { kind } => {
            println!("{}", serde_json::to_string_pretty(&kind.schema())?);
            Ok(true)
        }
        Command::SelfTest => {
            println!(
                "[synthetic 65C816 model check — verifies Pendulum formulas/VM against clean-room synthetic ROMs, not real cartridge dumps]"
            );
            let (world, battle) = run_builtin_self_test()?;
            let campaign = run_campaign_model_self_test()?;
            println!("synthetic world VM:          {}", world.format_summary());
            println!("synthetic battle math VM:    {}", battle.format_summary());
            println!(
                "synthetic extended battle:   {}",
                campaign.extended_battle_report.format_summary()
            );
            println!(
                "synthetic boss phase VM:     {}",
                campaign.boss_phase_report.format_summary()
            );
            println!(
                "synthetic ending lookup VM:  {}",
                campaign.ending_resolution_report.format_summary()
            );
            println!(
                "synthetic enemy ai VM:       {}",
                campaign.enemy_ai_report.format_summary()
            );
            println!(
                "synthetic overworld/hazard:  {}",
                campaign.overworld_hazard_report.format_summary()
            );
            Ok(world.is_clean() && battle.is_clean() && campaign.is_clean())
        }
        Command::RunChapters { packs } => {
            let report = run_campaign_chapters(&packs)?;
            println!("{}", report.format_summary());
            Ok(report.is_clean())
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
        Command::VerifyCampaign { strict, packs } => {
            let report = verify_campaign_playthrough(&packs, strict)?;
            println!("{}", report.format_summary());
            Ok(report.is_clean())
        }
        Command::VerifyAll { strict, packs } => {
            let (validation, mounted) = validate_and_mount(&packs);
            let validation_errors = validation.error_count();
            let validation_warnings = validation.warning_count();
            let (stack, db) = mounted
                .ok_or_else(|| validation.format_human())?
                .into_parts()?;
            let stack = Arc::new(stack);
            let db_for_chapters = db.clone();
            let (campaign_res, chapters_res) = std::thread::scope(|scope| {
                let stack_ref = Arc::clone(&stack);
                let ch_handle = scope
                    .spawn(move || run_campaign_chapters_with_mounted(stack_ref, db_for_chapters));
                let campaign_res = verify_campaign_playthrough_with_mounted(
                    &stack,
                    db,
                    validation_errors,
                    validation_warnings,
                    strict,
                );
                let chapters_res = ch_handle.join().expect("run-chapters worker panicked");
                (campaign_res, chapters_res)
            });
            let campaign = campaign_res?;
            let chapters = chapters_res?;
            println!("{}", campaign.format_summary());
            println!("{}", chapters.format_summary());
            Ok(campaign.is_clean() && chapters.is_clean())
        }
        Command::DumpCheckpoint {
            label,
            wram,
            sram,
            slot,
            out,
        } => {
            let snapshot = match (wram, sram) {
                (Some(path), None) => parse_wram_checkpoint(label, &fs::read(path)?)?,
                (None, Some(path)) => parse_sram_slot_checkpoint(label, &fs::read(path)?, slot)?,
                _ => return Err("pass either --wram <file> or --sram <file>".into()),
            };
            let json = serde_json::to_string_pretty(&snapshot)?;
            if let Some(out_path) = out {
                fs::write(&out_path, format!("{json}\n"))?;
                println!("wrote checkpoint to {}", out_path.display());
            } else {
                println!("{json}");
            }
            Ok(true)
        }
        Command::VerifyCheckpoint {
            reference,
            wram,
            sram,
            slot,
            save,
            max_stat_delta,
            packs,
        } => {
            let partial = reference.is_some();
            let ref_snapshot: CheckpointSnapshot = match (reference, wram, sram) {
                (Some(path), None, None) => serde_json::from_str(&fs::read_to_string(path)?)?,
                (None, Some(path), None) => parse_wram_checkpoint("og_wram", &fs::read(path)?)?,
                (None, None, Some(path)) => {
                    parse_sram_slot_checkpoint("og_sram", &fs::read(path)?, slot)?
                }
                _ => return Err("pass one of --reference, --wram, or --sram".into()),
            };
            let stack = ContentStack::mount(&packs)?;
            let db = stack.load_database()?;
            let actual = if let Some(save_path) = save {
                let save_data: SaveData = serde_json::from_str(&fs::read_to_string(save_path)?)?;
                checkpoint_from_save_data("pendulum_save", &save_data, &db)
            } else {
                let sim = stack.boot_world_sim(db)?;
                checkpoint_from_world_sim("pendulum_boot", &sim)
            };
            let tol = CheckpointTolerance {
                max_stat_delta,
                ..CheckpointTolerance::default()
            };
            let report = if partial {
                compare_checkpoints(&ref_snapshot, &actual, tol)
            } else {
                pendulum_oracle::checkpoint::compare_cartridge(ref_snapshot, &actual, tol)
            };
            println!("{}", report.format_summary());
            Ok(report.is_clean())
        }
    }
}
