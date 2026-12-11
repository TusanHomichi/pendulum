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
mod pixel_font_ttf;
mod ppu_material;
mod ppu_png;
mod ppu_render;
mod settings_file;
mod settings_store;
mod smoke;
mod ui;
mod world;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bevy::prelude::*;
use bevy::window::{MonitorSelection, PresentMode, WindowMode};
use clap::{Parser, Subcommand};
use hot_reload::DevHotReloadState;
use launcher::LauncherState;
use menu_state::{FieldMenuState, ShopUiState};
use mod_manager::ModManagerState;
use pendulum_core::{
    BattleMode, ScaffoldOptions, export_map_file_to_tmj, export_maps_dir_to_tmj,
    import_tmj_dir_to_maps, import_tmj_file_to_map, scaffold_pack, validate_packs,
};
use pendulum_importer::{ExportOptions, RomImage, export_base_pack};
use settings_store::SettingsState;
use world::{SimResource, TurboState};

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

    /// Path to the persisted player settings file [default: settings.json].
    #[arg(long)]
    settings: Option<PathBuf>,

    /// Base pack directory used for ROM import and auto-detection [default: packs/base].
    #[arg(long)]
    base_dir: Option<PathBuf>,

    /// Fallback sandbox pack directory when no base pack is installed [default: packs/sandbox].
    #[arg(long)]
    sandbox_dir: Option<PathBuf>,

    /// Directory scanned for user-supplied ROM files in the launcher [default: roms].
    #[arg(long)]
    rom_dir: Option<PathBuf>,

    /// Directory scanned by the in-game Mod Manager (`F3`) for content packs [default: packs].
    #[arg(long)]
    packs_dir: Option<PathBuf>,

    /// Directory storing manual JRPG save slots [default: saves].
    #[arg(long)]
    save_dir: Option<PathBuf>,

    /// Enable event-driven live hot-reload (`F5` manual reload, `F6` toggle auto-reload).
    #[arg(long)]
    dev: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedRuntimePaths {
    settings: PathBuf,
    base_dir: PathBuf,
    sandbox_dir: PathBuf,
    rom_dir: PathBuf,
    packs_dir: PathBuf,
    save_dir: PathBuf,
}

fn detect_portable_data_root(cwd: &Path, exe_dir: Option<&Path>) -> Option<PathBuf> {
    if cwd.join("packs/sandbox").is_dir() || cwd.join("packs/base").is_dir() {
        return None;
    }
    exe_dir
        .filter(|exe| exe.join("packs/sandbox").is_dir() || exe.join("packs/base").is_dir())
        .map(Path::to_path_buf)
}

fn resolve_path(
    explicit: Option<PathBuf>,
    default_rel: &str,
    portable_root: Option<&Path>,
) -> PathBuf {
    match (explicit, portable_root) {
        (Some(path), _) => path,
        (None, Some(root)) => root.join(default_rel),
        (None, None) => PathBuf::from(default_rel),
    }
}

fn resolve_runtime_paths(cli: &Cli, cwd: &Path, exe_dir: Option<&Path>) -> ResolvedRuntimePaths {
    let portable_root = detect_portable_data_root(cwd, exe_dir);
    let root = portable_root.as_deref();
    ResolvedRuntimePaths {
        settings: resolve_path(cli.settings.clone(), "settings.json", root),
        base_dir: resolve_path(cli.base_dir.clone(), "packs/base", root),
        sandbox_dir: resolve_path(cli.sandbox_dir.clone(), "packs/sandbox", root),
        rom_dir: resolve_path(cli.rom_dir.clone(), "roms", root),
        packs_dir: resolve_path(cli.packs_dir.clone(), "packs", root),
        save_dir: resolve_path(cli.save_dir.clone(), "saves", root),
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect and verify a 4 MiB SNES HiROM file without modifying it.
    Verify { rom: PathBuf },
    /// Extract a user-supplied 4 MiB SNES HiROM into a Pendulum base pack.
    Import {
        rom: PathBuf,
        /// Destination base pack directory [default: packs/base].
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        allow_unverified: bool,
    },
    /// Convert Pendulum map JSON files to or from Tiled (.tmj) maps.
    Tmj {
        #[command(subcommand)]
        action: TmjCommand,
    },
    /// Validate one or more content packs and report all syntax and cross-reference diagnostics.
    Validate {
        /// Content pack directories in mount/load order (earliest = lowest priority).
        #[arg(required = true)]
        packs: Vec<PathBuf>,
        /// Treat warnings as validation failures.
        #[arg(long)]
        strict: bool,
    },
    /// Run a headless end-to-end smoke check (validate, WorldSim, PPU, Mode 7, battle AI, SPC700 audio).
    Smoke {
        /// Content pack directories in mount/load order (earliest = lowest priority).
        #[arg(required = true)]
        packs: Vec<PathBuf>,
        /// Treat validation warnings as failures.
        #[arg(long)]
        strict: bool,
    },
    /// Scaffold a new Pendulum content pack with starter data and VS Code JSON Schemas.
    NewPack {
        /// Destination directory for the new content pack.
        dir: PathBuf,
        /// Stable lowercase pack identifier (e.g. `my_story`).
        #[arg(long)]
        id: String,
        /// Human-readable pack title.
        #[arg(long)]
        name: String,
        /// Pack author name.
        #[arg(long, default_value = "Pendulum Creator")]
        author: String,
        /// Scaffold a standalone Total Conversion (`replaces_base: true`).
        #[arg(long)]
        total_conversion: bool,
        /// Base/parent dependency ID for addon packs (default: `base`).
        #[arg(long, conflicts_with = "total_conversion")]
        dependency: Option<String>,
        /// Override base path or URL to `schemas/*.schema.json` written into `.vscode/settings.json`.
        #[arg(long)]
        schemas_path: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum TmjCommand {
    /// Export a Pendulum map JSON file or directory of maps to Tiled .tmj files.
    Export {
        input: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Import a Tiled .tmj map or directory of .tmj files into Pendulum map JSON.
    Import {
        input: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
}

fn run_tmj_command(action: TmjCommand) -> Result<String, Box<dyn std::error::Error>> {
    match action {
        TmjCommand::Export { input, out } => {
            if input.is_dir() {
                let paths = export_maps_dir_to_tmj(&input, &out)?;
                Ok(format!(
                    "Exported {} Tiled map(s) to '{}'.",
                    paths.len(),
                    out.display()
                ))
            } else {
                let map_id = export_map_file_to_tmj(&input, &out)?;
                Ok(format!("Exported map '{map_id}' to '{}'.", out.display()))
            }
        }
        TmjCommand::Import {
            input,
            out,
            id,
            name,
        } => {
            if input.is_dir() {
                if id.is_some() || name.is_some() {
                    return Err("--id and --name cannot be used when importing a directory".into());
                }
                let paths = import_tmj_dir_to_maps(&input, &out)?;
                Ok(format!(
                    "Imported {} Pendulum map(s) to '{}'.",
                    paths.len(),
                    out.display()
                ))
            } else {
                let map = import_tmj_file_to_map(&input, &out, id.as_deref(), name.as_deref())?;
                Ok(format!("Imported map '{}' to '{}'.", map.id, out.display()))
            }
        }
    }
}

fn run_validate_command(packs: &[PathBuf], strict: bool) -> Result<String, String> {
    let report = validate_packs(packs);
    let output = report.format_human_strict(strict);
    if report.error_count() > 0 || (strict && report.warning_count() > 0) {
        Err(output)
    } else {
        Ok(output)
    }
}

fn run_new_pack_command(
    dir: PathBuf,
    id: String,
    name: String,
    author: String,
    total_conversion: bool,
    dependency: Option<String>,
    schemas_path: Option<String>,
) -> Result<String, Box<dyn std::error::Error>> {
    let outcome = scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: id.clone(),
            name,
            author,
            total_conversion,
            dependency,
            schemas_rel_path: schemas_path,
        },
    )?;
    let kind = if total_conversion {
        "total conversion"
    } else {
        "addon mod"
    };
    let root_arg = shell_quote_arg(&outcome.root.display().to_string());
    if outcome.dependencies.is_empty() {
        Ok(format!(
            "Created {kind} pack '{id}' in '{}' ({} files).\nNext steps:\n  pendulum validate {root_arg}\n  pendulum --pack {root_arg}",
            outcome.root.display(),
            outcome.files.len(),
        ))
    } else {
        let validate_deps = outcome
            .dependencies
            .iter()
            .map(|dep| shell_quote_arg(&format!("packs/{dep}")))
            .collect::<Vec<_>>()
            .join(" ");
        let pack_deps = outcome
            .dependencies
            .iter()
            .map(|dep| format!("--pack {}", shell_quote_arg(&format!("packs/{dep}"))))
            .collect::<Vec<_>>()
            .join(" ");
        Ok(format!(
            "Created {kind} pack '{id}' in '{}' ({} files).\nNext steps (mount dependencies first in load order):\n  pendulum validate {validate_deps} {root_arg}\n  pendulum {pack_deps} --pack {root_arg}",
            outcome.root.display(),
            outcome.files.len(),
        ))
    }
}

fn shell_quote_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-' | ':' | '@' | '+' | '=')
        })
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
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
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));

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
            let portable_root = detect_portable_data_root(&cwd, exe_dir.as_deref());
            let out = resolve_path(out, "packs/base", portable_root.as_deref());
            let image = RomImage::from_file(&rom)?;
            let summary = export_base_pack(&image, &out, ExportOptions { allow_unverified })?;
            println!("{}", summary.format_report(&out));
            return Ok(());
        }
        Some(Command::Tmj { action }) => {
            println!("{}", run_tmj_command(action)?);
            return Ok(());
        }
        Some(Command::Validate { packs, strict }) => match run_validate_command(&packs, strict) {
            Ok(report) => {
                println!("{report}");
                return Ok(());
            }
            Err(report) => {
                eprintln!("{report}");
                return Err("pack validation failed".into());
            }
        },
        Some(Command::Smoke { packs, strict }) => match smoke::run_pack_smoke(&packs, strict) {
            Ok(summary) => {
                println!("{}", summary.format_report());
                return Ok(());
            }
            Err(report) => {
                eprintln!("{report}");
                return Err("pack smoke check failed".into());
            }
        },
        Some(Command::NewPack {
            dir,
            id,
            name,
            author,
            total_conversion,
            dependency,
            schemas_path,
        }) => {
            println!(
                "{}",
                run_new_pack_command(
                    dir,
                    id,
                    name,
                    author,
                    total_conversion,
                    dependency,
                    schemas_path,
                )?
            );
            return Ok(());
        }
        None => {}
    }

    let paths = resolve_runtime_paths(&cli, &cwd, exe_dir.as_deref());
    let mut settings = SettingsState::load_or_default(&paths.settings);
    let has_saved_settings = settings.loaded_from_file;
    let mut boot = mod_manager::boot_with_settings_or_fallback(
        &cli.packs,
        &paths.packs_dir,
        &paths.base_dir,
        &paths.sandbox_dir,
        &settings.settings.pack_order,
        has_saved_settings,
    )?;
    boot.sim
        .set_battle_mode(if settings.settings.gameplay.wait_mode_atb {
            BattleMode::Wait
        } else {
            BattleMode::Active
        });
    if cli.packs.is_empty() && !has_saved_settings {
        settings.settings.pack_order = boot
            .stack
            .packs()
            .iter()
            .map(|p| p.manifest.id.clone())
            .collect();
    }

    let active_dirs: Vec<PathBuf> = boot.stack.packs().iter().map(|p| p.root.clone()).collect();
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
    if let Some(settings_notice) = &settings.load_notice {
        if launcher_state.status_message.is_empty() {
            launcher_state.status_message = settings_notice.clone();
        } else {
            launcher_state.status_message.push('\n');
            launcher_state.status_message.push_str(settings_notice);
        }
    }
    let mod_manager_state = ModManagerState::new(
        paths.packs_dir,
        paths.base_dir,
        paths.sandbox_dir,
        &active_dirs,
    );
    let hot_reload_state = DevHotReloadState::new(cli.dev);

    let present_mode = if settings.settings.graphics.vsync {
        PresentMode::AutoVsync
    } else {
        PresentMode::AutoNoVsync
    };
    let mode = if settings.settings.graphics.fullscreen {
        WindowMode::BorderlessFullscreen(MonitorSelection::Current)
    } else {
        WindowMode::Windowed
    };

    let mut app = App::new();
    app.add_plugins(bevy::log::LogPlugin::default());
    settings.log_load_notice();
    app.add_plugins(
        DefaultPlugins
            .build()
            .disable::<bevy::log::LogPlugin>()
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Pendulum".to_string(),
                    resolution: (1280, 720).into(),
                    present_mode,
                    mode,
                    ..default()
                }),
                ..default()
            }),
    );
    app.insert_resource(ClearColor(Color::BLACK))
        .insert_resource(settings)
        .insert_resource(launcher_state)
        .insert_resource(mod_manager_state)
        .insert_resource(hot_reload_state)
        .insert_resource(TurboState::default())
        .insert_resource(FieldMenuState::new(paths.save_dir))
        .insert_resource(ShopUiState::default())
        .insert_resource(SimResource {
            sim: boot.sim,
            stack: boot.stack,
            pack_generation: 0,
            rendered_map_id: String::new(),
            queued_confirm: false,
            queued_cancel: false,
        })
        .add_plugins((
            input_map::plugin,
            audio::plugin,
            world::plugin,
            ppu_render::plugin,
            mode7_render::plugin,
            hdma_render::plugin,
            minigame_ui::plugin,
            crt_overlay::plugin,
            ui::plugin,
            menu_ui::plugin,
            ending_ui::plugin,
            battle_ui::plugin,
            launcher::plugin,
            mod_manager_ui::plugin,
            hot_reload::plugin,
        ))
        .add_plugins(fonts::plugin);

    app.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn tmj_cli_subcommands_parse_validate_and_roundtrip_single_map() {
        let export_cli = Cli::try_parse_from([
            "pendulum",
            "tmj",
            "export",
            "packs/sandbox/maps/clockwork_square.json",
            "--out",
            "target/clockwork_square.tmj",
        ])
        .expect("parse tmj export");
        assert!(matches!(
            export_cli.command,
            Some(Command::Tmj {
                action: TmjCommand::Export { .. }
            })
        ));

        let import_cli = Cli::try_parse_from([
            "pendulum",
            "tmj",
            "import",
            "target/clockwork_square.tmj",
            "--out",
            "target/clockwork_square.json",
            "--id",
            "custom_square",
            "--name",
            "Custom Square",
        ])
        .expect("parse tmj import");
        assert!(matches!(
            import_cli.command,
            Some(Command::Tmj {
                action: TmjCommand::Import { .. }
            })
        ));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pendulum-cli-tmj-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();

        let err = run_tmj_command(TmjCommand::Import {
            input: root.clone(),
            out: root.join("out"),
            id: Some("bad_dir_override".to_string()),
            name: None,
        })
        .expect_err("--id must fail for directory import");
        assert!(err.to_string().contains("directory"));

        let src_map = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox/maps/clockwork_square.json");
        let tmj_out = root.join("clockwork_square.tmj");
        let json_out = root.join("reimported.json");

        let export_msg = run_tmj_command(TmjCommand::Export {
            input: src_map,
            out: tmj_out.clone(),
        })
        .expect("export clockwork_square");
        assert!(export_msg.contains("clockwork_square"));

        // Verify the materialized tileset atlas PNG decodes cleanly through the `png` crate
        // and carries the expected sandbox_courtyard palette color at tile ID 1 (slot 0).
        let tmj_val: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&tmj_out).unwrap()).unwrap();
        let atlas_rel = tmj_val["tilesets"][0]["image"].as_str().unwrap();
        let atlas_file = fs::File::open(root.join(atlas_rel)).expect("open exported atlas PNG");
        let decoder = png::Decoder::new(std::io::BufReader::new(atlas_file));
        let mut reader = decoder.read_info().expect("decode atlas PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).expect("decode atlas PNG frame");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(
            info.width,
            tmj_val["tilesets"][0]["imagewidth"].as_u64().unwrap() as u32
        );
        // Slot 0 represents GID 1 (`sandbox_courtyard` palette index 1 = [58, 116, 78, 255]).
        assert_eq!(&buf[..4], &[58, 116, 78, 255]);

        let import_msg = run_tmj_command(TmjCommand::Import {
            input: tmj_out,
            out: json_out.clone(),
            id: Some("custom_square".to_string()),
            name: Some("Custom Square".to_string()),
        })
        .expect("import clockwork_square.tmj");
        assert!(import_msg.contains("custom_square"));

        let reimported: pendulum_schema::MapDef =
            serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
        assert_eq!(reimported.id, "custom_square");
        assert_eq!(reimported.name, "Custom Square");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_and_new_pack_cli_subcommands_work_end_to_end() {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sandbox = workspace_root.join("packs/sandbox");
        let template = workspace_root.join("packs/template");

        let val_cli = Cli::try_parse_from([
            "pendulum",
            "validate",
            "packs/sandbox",
            "packs/template",
            "--strict",
        ])
        .expect("parse validate cli");
        assert!(matches!(
            val_cli.command,
            Some(Command::Validate { strict: true, .. })
        ));

        let smoke_cli = Cli::try_parse_from(["pendulum", "smoke", "packs/sandbox", "--strict"])
            .expect("parse smoke cli");
        assert!(matches!(
            smoke_cli.command,
            Some(Command::Smoke { strict: true, .. })
        ));

        let sandbox_ok = run_validate_command(std::slice::from_ref(&sandbox), true)
            .expect("sandbox validates under --strict");
        assert!(sandbox_ok.contains("validation passed"));

        let template_ok = run_validate_command(std::slice::from_ref(&template), true)
            .expect("template validates under --strict");
        assert!(template_ok.contains("validation passed"));

        let conflict = Cli::try_parse_from([
            "pendulum",
            "new-pack",
            "packs/bad",
            "--id",
            "bad",
            "--name",
            "Bad",
            "--total-conversion",
            "--dependency",
            "sandbox",
        ]);
        assert!(
            conflict.is_err(),
            "--total-conversion and --dependency must conflict"
        );

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pendulum-cli-pack-test-{}-{nanos}",
            std::process::id()
        ));
        let tc_dir = root.join("tc_story");
        let addon_dir = root.join("addon_mod");
        let default_addon_dir = root.join("default_addon");
        fs::create_dir_all(&root).unwrap();

        let tc_cli = Cli::try_parse_from([
            "pendulum",
            "new-pack",
            tc_dir.to_str().unwrap(),
            "--id",
            "star_story",
            "--name",
            "Star Story",
            "--author",
            "Creator",
            "--total-conversion",
        ])
        .expect("parse new-pack --total-conversion");
        let Some(Command::NewPack {
            dir,
            id,
            name,
            author,
            total_conversion,
            dependency,
            schemas_path,
        }) = tc_cli.command
        else {
            panic!("expected NewPack command");
        };
        let msg = run_new_pack_command(
            dir,
            id,
            name,
            author,
            total_conversion,
            dependency,
            schemas_path,
        )
        .expect("scaffold TC pack");
        assert!(msg.contains("total conversion pack 'star_story'"));
        assert!(msg.contains(&format!("  pendulum validate {}", tc_dir.display())));
        assert!(msg.contains(&format!("  pendulum --pack {}", tc_dir.display())));
        run_validate_command(std::slice::from_ref(&tc_dir), true)
            .expect("scaffolded TC validates cleanly under --strict");

        let addon_msg = run_new_pack_command(
            addon_dir.clone(),
            "star_addon".to_string(),
            "Star Addon".to_string(),
            "Creator".to_string(),
            false,
            Some("sandbox".to_string()),
            None,
        )
        .expect("scaffold addon pack");
        assert!(addon_msg.contains("addon mod pack 'star_addon'"));
        assert!(addon_msg.contains("dependencies first in load order"));
        assert!(addon_msg.contains(&format!(
            "  pendulum validate packs/sandbox {}",
            addon_dir.display()
        )));
        assert!(addon_msg.contains(&format!(
            "  pendulum --pack packs/sandbox --pack {}",
            addon_dir.display()
        )));
        run_validate_command(&[sandbox.clone(), addon_dir], true)
            .expect("scaffolded addon validates cleanly under --strict");

        let custom_schema_cli = Cli::try_parse_from([
            "pendulum",
            "new-pack",
            default_addon_dir.to_str().unwrap(),
            "--id",
            "base_addon",
            "--name",
            "Base Addon",
            "--schemas-path",
            "https://example.invalid/schemas",
        ])
        .expect("parse new-pack --schemas-path");
        let Some(Command::NewPack {
            dir: default_dir,
            id: default_id,
            name: default_name,
            author: default_author,
            total_conversion: default_tc,
            dependency: default_dep,
            schemas_path: default_schemas_path,
        }) = custom_schema_cli.command
        else {
            panic!("expected NewPack command");
        };
        assert_eq!(
            default_schemas_path.as_deref(),
            Some("https://example.invalid/schemas")
        );
        let default_addon_msg = run_new_pack_command(
            default_dir,
            default_id,
            default_name,
            default_author,
            default_tc,
            default_dep,
            default_schemas_path,
        )
        .expect("scaffold default-dependency addon pack");
        let custom_settings =
            fs::read_to_string(default_addon_dir.join(".vscode/settings.json")).unwrap();
        assert!(custom_settings.contains("https://example.invalid/schemas/pack.schema.json"));
        assert!(default_addon_msg.contains(&format!(
            "  pendulum validate packs/base {}",
            default_addon_dir.display()
        )));
        assert!(default_addon_msg.contains(&format!(
            "  pendulum --pack packs/base --pack {}",
            default_addon_dir.display()
        )));

        // Break a flag check (warning only) and confirm --strict rejects while non-strict passes.
        let warn_script = tc_dir.join("scripts/opening_clearing.script");
        let orig_script = fs::read_to_string(&warn_script).unwrap();
        fs::write(
            &warn_script,
            format!(
                "{orig_script}\nhandler touch(\"guide\") {{\n  if flag(\"met_guied\") {{\n    say(\"guide.again\")\n  }}\n}}\n"
            ),
        )
        .unwrap();
        let non_strict = run_validate_command(std::slice::from_ref(&tc_dir), false)
            .expect("warning-only pack passes without --strict");
        assert!(non_strict.contains("warning[script.unknown_flag]"));
        assert!(non_strict.contains("validation passed:"));
        let strict_err = run_validate_command(std::slice::from_ref(&tc_dir), true)
            .expect_err("warning-only pack fails with --strict");
        assert!(strict_err.contains("did you mean `met_guide`?"));
        assert!(strict_err.contains("validation failed (--strict):"));
        assert!(!strict_err.contains("validation passed"));

        // Break syntax and confirm error output + typo suggestion.
        fs::write(
            &warn_script,
            "handler activate(\"guide\") {\n  sayy(\"guide.greeting\")\n}\n",
        )
        .unwrap();
        let err_report =
            run_validate_command(&[tc_dir], false).expect_err("syntax typo must fail validate");
        assert!(err_report.contains("error[script.unknown_command]"));
        assert!(err_report.contains("did you mean `say`?"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn new_pack_shell_quotes_paths_with_spaces_and_quotes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pendulum-cli-quote-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();

        let tc_dir = root.join("my story's pack");
        let tc_msg = run_new_pack_command(
            tc_dir.clone(),
            "quoted_story".to_string(),
            "Quoted Story".to_string(),
            "Creator".to_string(),
            true,
            None,
            None,
        )
        .expect("scaffold quoted TC pack");
        let tc_quoted = format!("'{}'", tc_dir.display().to_string().replace('\'', "'\\''"));
        assert!(
            tc_msg.contains(&format!("  pendulum validate {tc_quoted}")),
            "{tc_msg}"
        );
        assert!(
            tc_msg.contains(&format!("  pendulum --pack {tc_quoted}")),
            "{tc_msg}"
        );

        let addon_dir = root.join("my addon's pack");
        let addon_msg = run_new_pack_command(
            addon_dir.clone(),
            "quoted_addon".to_string(),
            "Quoted Addon".to_string(),
            "Creator".to_string(),
            false,
            Some("sandbox".to_string()),
            None,
        )
        .expect("scaffold quoted addon pack");
        let addon_quoted = format!(
            "'{}'",
            addon_dir.display().to_string().replace('\'', "'\\''")
        );
        assert!(
            addon_msg.contains(&format!("  pendulum validate packs/sandbox {addon_quoted}")),
            "{addon_msg}"
        );
        assert!(
            addon_msg.contains(&format!(
                "  pendulum --pack packs/sandbox --pack {addon_quoted}"
            )),
            "{addon_msg}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dev_and_packs_dir_cli_flags_parse() {
        let default_cli = Cli::try_parse_from(["pendulum"]).expect("default cli");
        assert!(!default_cli.dev);
        assert_eq!(default_cli.packs_dir, None);

        let dev_cli = Cli::try_parse_from(["pendulum", "--dev", "--packs-dir", "custom_packs"])
            .expect("dev cli");
        assert!(dev_cli.dev);
        assert_eq!(dev_cli.packs_dir, Some(PathBuf::from("custom_packs")));
    }

    #[test]
    fn portable_paths_fall_back_to_executable_dir_when_cwd_has_no_packs() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pendulum-portable-paths-test-{}-{nanos}",
            std::process::id()
        ));
        let empty_cwd = root.join("empty_cwd");
        let populated_cwd = root.join("populated_cwd");
        let exe_dir = root.join("bundle");
        let base_only_exe = root.join("base_only_bundle");
        let empty_exe = root.join("empty_exe");
        fs::create_dir_all(&empty_cwd).unwrap();
        fs::create_dir_all(populated_cwd.join("packs/sandbox")).unwrap();
        fs::create_dir_all(exe_dir.join("packs/sandbox")).unwrap();
        fs::create_dir_all(base_only_exe.join("packs/base")).unwrap();
        fs::create_dir_all(&empty_exe).unwrap();

        let default_cli = Cli::try_parse_from(["pendulum"]).expect("default cli");
        let explicit_cli = Cli::try_parse_from([
            "pendulum",
            "--settings",
            "/tmp/custom.json",
            "--packs-dir",
            "/tmp/my_packs",
        ])
        .expect("explicit cli");

        // 1. Populated CWD keeps relative defaults even when exe_dir also has packs.
        let cwd_paths = resolve_runtime_paths(&default_cli, &populated_cwd, Some(&exe_dir));
        assert_eq!(cwd_paths.settings, PathBuf::from("settings.json"));
        assert_eq!(cwd_paths.base_dir, PathBuf::from("packs/base"));
        assert_eq!(cwd_paths.sandbox_dir, PathBuf::from("packs/sandbox"));
        assert_eq!(cwd_paths.rom_dir, PathBuf::from("roms"));
        assert_eq!(cwd_paths.packs_dir, PathBuf::from("packs"));
        assert_eq!(cwd_paths.save_dir, PathBuf::from("saves"));

        // 2. Empty CWD falls back to executable dir for defaults while honoring explicit CLI paths.
        let portable_paths = resolve_runtime_paths(&default_cli, &empty_cwd, Some(&exe_dir));
        assert_eq!(portable_paths.settings, exe_dir.join("settings.json"));
        assert_eq!(portable_paths.base_dir, exe_dir.join("packs/base"));
        assert_eq!(portable_paths.sandbox_dir, exe_dir.join("packs/sandbox"));
        assert_eq!(portable_paths.rom_dir, exe_dir.join("roms"));
        assert_eq!(portable_paths.packs_dir, exe_dir.join("packs"));
        assert_eq!(portable_paths.save_dir, exe_dir.join("saves"));

        let overridden = resolve_runtime_paths(&explicit_cli, &empty_cwd, Some(&exe_dir));
        assert_eq!(overridden.settings, PathBuf::from("/tmp/custom.json"));
        assert_eq!(overridden.packs_dir, PathBuf::from("/tmp/my_packs"));
        assert_eq!(overridden.sandbox_dir, exe_dir.join("packs/sandbox"));

        // 3. Executable dir with only packs/base also activates portable fallback.
        let base_paths = resolve_runtime_paths(&default_cli, &empty_cwd, Some(&base_only_exe));
        assert_eq!(base_paths.base_dir, base_only_exe.join("packs/base"));

        // 4. Empty CWD + empty exe_dir stays CWD-relative.
        let fallback_cwd = resolve_runtime_paths(&default_cli, &empty_cwd, Some(&empty_exe));
        assert_eq!(fallback_cwd.sandbox_dir, PathBuf::from("packs/sandbox"));

        let _ = fs::remove_dir_all(&root);
    }
}
