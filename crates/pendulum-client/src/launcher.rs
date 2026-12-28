use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::*;
use pendulum_core::{ContentStack, PackSet, WorldSim};
use pendulum_importer::{ExportOptions, RomImage, export_base_pack};

use crate::fonts::TrustedOverlayText;
use crate::input_map::GamepadInputState;
use crate::menu_state::FieldMenuState;
use crate::mod_manager::ModManagerState;
use crate::session_ui::SessionState;
use crate::settings_store::SettingsState;
use crate::world::{SimResource, mount_sim};

/// Discovered 4 MiB SNES HiROM candidate displayed in the first-launch launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomCandidate {
    pub path: PathBuf,
    pub label: String,
    pub verified_us_v1: bool,
}

/// Interactive row action inside [`LauncherState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherAction {
    LaunchBase,
    ImportRom(usize),
    RescanRoms,
    OpenModManager,
    LaunchSandbox,
}

/// Outcome returned when a launcher action requests playing a root pack or opening the mod manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherOutcome {
    /// Play this base or sandbox folder unmodded.
    LaunchRoot(PathBuf),
    OpenModManager,
}

/// First-launch ROM importer and pack-selection overlay state.
#[derive(Resource, Debug, Clone)]
pub struct LauncherState {
    pub open: bool,
    pub selected_row: usize,
    pub base_dir: PathBuf,
    pub sandbox_dir: PathBuf,
    pub rom_dir: PathBuf,
    pub base_ready: bool,
    pub candidates: Vec<RomCandidate>,
    pub status_message: String,
}

/// Ordering set separating HUD/world input capture from launcher overlay input.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LauncherInputSet;

#[derive(Component)]
struct LauncherOverlay;

#[derive(Component)]
struct LauncherListText;

#[derive(Component)]
struct LauncherStatusText;

/// Returns `true` when `pack_dir` opens as a pack (a valid `mod.json`) and
/// holds its entry map (or, naming none, any map).
pub fn has_bootable_manifest(pack_dir: &Path) -> bool {
    let Ok(set) = PackSet::open_dirs([pack_dir]) else {
        return false;
    };
    let Some(found) = set.found().first() else {
        return false;
    };
    let maps_dir = pack_dir.join("maps");
    if let Some(entry_map) = &found.pack.manifest.game.entry_map {
        return maps_dir.join(format!("{entry_map}.json")).is_file();
    }
    fs::read_dir(maps_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
    })
}

/// Whether `pack_dir` holds a base pack extracted before `mod.json`
/// (its `pack.json` is refused; importing the ROM again replaces it).
pub fn has_legacy_manifest(pack_dir: &Path) -> bool {
    PackSet::open_dirs([pack_dir]).is_err_and(|err| err.is_legacy_manifest())
}

/// Resolves initial content pack directories and whether the first-launch overlay opens on boot.
pub fn select_startup_packs(
    explicit_packs: &[PathBuf],
    base_dir: &Path,
    sandbox_dir: &Path,
) -> (Vec<PathBuf>, bool) {
    if !explicit_packs.is_empty() {
        return (explicit_packs.to_vec(), false);
    }
    if has_bootable_manifest(base_dir) {
        return (vec![base_dir.to_path_buf()], false);
    }
    (vec![sandbox_dir.to_path_buf()], true)
}

/// Mounts the startup packs and falls back to `sandbox_dir` with recovery UI if `base_dir` fails.
pub fn boot_startup_sim(
    explicit_packs: &[PathBuf],
    base_dir: &Path,
    sandbox_dir: &Path,
) -> Result<(ContentStack, WorldSim, bool, Option<String>), String> {
    let (pack_dirs, open_launcher) = select_startup_packs(explicit_packs, base_dir, sandbox_dir);
    if !explicit_packs.is_empty() || open_launcher {
        let (stack, sim) = mount_sim(&pack_dirs)?;
        return Ok((stack, sim, open_launcher, None));
    }

    match mount_sim(&pack_dirs) {
        Ok((stack, sim)) => Ok((stack, sim, false, None)),
        Err(base_err) => {
            let (stack, sim) = mount_sim(&[sandbox_dir.to_path_buf()])?;
            let notice = format!(
                "Base pack at '{}' could not be loaded ({base_err}); opened launcher for recovery.",
                base_dir.display()
            );
            Ok((stack, sim, true, Some(notice)))
        }
    }
}

/// Scans `dirs` non-recursively for valid 4 MiB `.sfc`/`.smc` HiROM images.
pub fn scan_rom_candidates(dirs: &[PathBuf]) -> Vec<RomCandidate> {
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !has_rom_extension(&path) {
                continue;
            }
            let dedup_key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen.insert(dedup_key) {
                continue;
            }
            let Ok(image) = RomImage::from_file(&path) else {
                continue;
            };
            let verified_us_v1 = image.info().is_known_us_v1;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("rom.sfc");
            let tag = if verified_us_v1 {
                "Verified US v1.0"
            } else {
                "Unverified"
            };
            let label = format!("{name} [{tag}]");
            found.push(RomCandidate {
                path,
                label,
                verified_us_v1,
            });
        }
    }

    found.sort_by(|a, b| {
        (!a.verified_us_v1)
            .cmp(&(!b.verified_us_v1))
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

fn has_rom_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sfc") || ext.eq_ignore_ascii_case("smc"))
}

impl LauncherState {
    /// Initializes launcher state and scans default ROM directories.
    pub fn new(open: bool, base_dir: PathBuf, sandbox_dir: PathBuf, rom_dir: PathBuf) -> Self {
        let mut state = Self::unscanned(base_dir, sandbox_dir, rom_dir);
        state.open = open;
        state.rescan();
        state
    }

    /// Offscreen sessions mount explicit packs and never search the working directory.
    pub(crate) fn unscanned(base_dir: PathBuf, sandbox_dir: PathBuf, rom_dir: PathBuf) -> Self {
        Self {
            open: false,
            selected_row: 0,
            base_dir,
            sandbox_dir,
            rom_dir,
            base_ready: false,
            candidates: Vec::new(),
            status_message: String::new(),
        }
    }

    /// Re-scans the ROM folder and refreshes whether `base_dir` holds a bootable pack.
    pub fn rescan(&mut self) {
        self.base_ready = has_bootable_manifest(&self.base_dir);
        self.candidates = scan_rom_candidates(&[self.rom_dir.clone(), PathBuf::from(".")]);
        let row_count = self.rows().len();
        if row_count > 0 && self.selected_row >= row_count {
            self.selected_row = row_count - 1;
        }
        let verified_count = self.candidates.iter().filter(|c| c.verified_us_v1).count();
        let unverified_count = self.candidates.len() - verified_count;
        let roms = if self.base_ready {
            format!(
                "Extracted base pack ready at '{}'. Choose an option or press [Esc] to play.",
                self.base_dir.display()
            )
        } else if verified_count > 0 && unverified_count > 0 {
            format!(
                "Found {verified_count} verified US v1.0 ROM(s) ({unverified_count} unverified skipped). Press [Enter] to import into '{}' or launch Sandbox.",
                self.base_dir.display()
            )
        } else if verified_count > 0 {
            format!(
                "Found {verified_count} verified US v1.0 ROM(s). Press [Enter] to import into '{}' or launch Sandbox.",
                self.base_dir.display()
            )
        } else if unverified_count > 0 {
            format!(
                "Found {unverified_count} unverified 4 MiB ROM(s) (hidden: launcher requires a verified US v1.0 image; use `pendulum import --allow-unverified` or launch Sandbox)."
            )
        } else {
            format!(
                "No 4 MiB .sfc/.smc ROM found in '{}'. Copy a ROM there and press [R], or launch Sandbox.",
                self.rom_dir.display()
            )
        };
        self.status_message = if has_legacy_manifest(&self.base_dir) {
            format!(
                "The base pack at '{}' was extracted by an older version (pack.json); import the ROM again to update it.\n{roms}",
                self.base_dir.display()
            )
        } else {
            roms
        };
    }

    /// Marks the base pack invalid and displays a startup recovery notice in the launcher.
    pub fn apply_recovery_notice(&mut self, notice: String) {
        self.base_ready = false;
        let row_count = self.rows().len();
        if row_count > 0 && self.selected_row >= row_count {
            self.selected_row = row_count - 1;
        }
        self.status_message = notice;
    }

    /// Returns ordered launcher menu rows and their associated actions.
    pub fn rows(&self) -> Vec<(String, LauncherAction)> {
        let mut items = Vec::new();
        if self.base_ready {
            items.push((
                "Launch Extracted Base Pack".to_string(),
                LauncherAction::LaunchBase,
            ));
        }
        for (idx, candidate) in self.candidates.iter().enumerate() {
            if candidate.verified_us_v1 {
                items.push((
                    format!("Import ROM: {}", candidate.label),
                    LauncherAction::ImportRom(idx),
                ));
            }
        }
        items.push(("Rescan ROM Folder".to_string(), LauncherAction::RescanRoms));
        items.push((
            "Manage Mods & Load Order [F3]".to_string(),
            LauncherAction::OpenModManager,
        ));
        items.push((
            "Launch Sandbox Demo Pack (No ROM Required)".to_string(),
            LauncherAction::LaunchSandbox,
        ));
        items
    }

    /// Moves the active selection cursor by `delta`, wrapping around [`Self::rows`].
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.selected_row = 0;
            return;
        }
        let next = (self.selected_row as isize + delta).rem_euclid(len as isize);
        self.selected_row = next as usize;
    }

    /// Executes the currently selected launcher action.
    pub fn activate_selected(&mut self) -> Option<LauncherOutcome> {
        let rows = self.rows();
        let (_, action) = rows.get(self.selected_row)?;
        match *action {
            LauncherAction::LaunchBase => {
                self.open = false;
                self.status_message = "Switched to extracted base pack.".to_string();
                Some(LauncherOutcome::LaunchRoot(self.base_dir.clone()))
            }
            LauncherAction::ImportRom(idx) => {
                let Some(candidate) = self.candidates.get(idx).cloned() else {
                    self.status_message = "Selected ROM entry is no longer available.".to_string();
                    return None;
                };
                match RomImage::from_file(&candidate.path)
                    .map_err(|err| err.to_string())
                    .and_then(|rom| {
                        export_base_pack(&rom, &self.base_dir, ExportOptions::default())
                            .map_err(|err| err.to_string())
                    }) {
                    Ok(summary) => {
                        self.base_ready = true;
                        self.open = false;
                        self.status_message = format!(
                            "Imported {} maps, {} sprites, and {} music tracks.",
                            summary.maps, summary.sprites, summary.music_tracks
                        );
                        Some(LauncherOutcome::LaunchRoot(self.base_dir.clone()))
                    }
                    Err(err) => {
                        self.open = true;
                        self.status_message = format!("Import failed: {err}");
                        None
                    }
                }
            }
            LauncherAction::RescanRoms => {
                self.rescan();
                None
            }
            LauncherAction::OpenModManager => {
                self.open = false;
                Some(LauncherOutcome::OpenModManager)
            }
            LauncherAction::LaunchSandbox => {
                self.open = false;
                self.status_message = "Launched MIT Sandbox demo pack.".to_string();
                Some(LauncherOutcome::LaunchRoot(self.sandbox_dir.clone()))
            }
        }
    }
}

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_launcher_ui).add_systems(
        Update,
        (
            handle_launcher_input.in_set(LauncherInputSet),
            sync_launcher_overlay.after(LauncherInputSet),
        ),
    );
}

fn setup_launcher_ui(
    mut commands: Commands,
    palette: Option<Res<kit_bevy_shell::presentation::ThemePalette>>,
) {
    let trusted_fallback = kit_bevy_shell::presentation::ThemePalette::new(
        crate::presentation::trusted_overlay_theme(),
        pendulum_core::pendulum_default_moddable_theme(),
    );
    let palette = palette.as_deref().unwrap_or(&trusted_fallback);
    let bg = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.backdrop",
        Color::srgba(0.05, 0.07, 0.13, 0.97),
    );
    let border = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.border",
        Color::srgb(0.84, 0.72, 0.42),
    );
    let header = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.header",
        Color::srgb(0.96, 0.82, 0.45),
    );
    let body = palette.color(
        kit_ui::UiTrustZone::TrustedOverlay,
        "overlay.text",
        Color::srgb(0.93, 0.94, 0.97),
    );
    commands
        .spawn((
            LauncherOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(14.0),
                right: Val::Percent(14.0),
                top: Val::Percent(12.0),
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(12.0),
                padding: UiRect::all(Val::Px(20.0)),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BackgroundColor(bg),
            BorderColor::all(border),
            Visibility::Hidden,
            GlobalZIndex(40),
        ))
        .with_children(|panel| {
            panel.spawn((
                TrustedOverlayText,
                Text::new("PENDULUM — CAMPAIGN LAUNCHER & ROM IMPORTER"),
                TextFont::from_font_size(19.0),
                TextColor(header),
            ));
            panel.spawn((
                LauncherListText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(16.0),
                TextColor(body),
            ));
            panel.spawn((
                LauncherStatusText,
                TrustedOverlayText,
                Text::new(""),
                TextFont::from_font_size(13.0),
                TextColor(Color::srgb(0.74, 0.80, 0.88)),
            ));
        });
}

#[allow(clippy::too_many_arguments)]
fn handle_launcher_input(
    keys: Res<ButtonInput<KeyCode>>,
    gamepad: Option<Res<GamepadInputState>>,
    mut settings: ResMut<SettingsState>,
    mut session: Option<ResMut<SessionState>>,
    mut mod_manager: ResMut<ModManagerState>,
    mut launcher: ResMut<LauncherState>,
    mut sim_res: ResMut<SimResource>,
    mut menu: ResMut<FieldMenuState>,
) {
    if mod_manager.blocks_other_input() || (!launcher.open && settings.menu_open) {
        return;
    }

    let gp = gamepad.as_deref();
    if keys.just_pressed(KeyCode::F2) || gp.is_some_and(|g| g.launcher) {
        launcher.open = !launcher.open;
        if launcher.open {
            launcher.rescan();
        }
        return;
    }

    if !launcher.open {
        return;
    }

    if keys.just_pressed(KeyCode::Escape) || gp.is_some_and(|g| g.cancel) {
        launcher.open = false;
        return;
    }

    if keys.just_pressed(KeyCode::ArrowUp)
        || keys.just_pressed(KeyCode::KeyW)
        || gp.is_some_and(|g| g.nav_up)
    {
        launcher.move_selection(-1);
    } else if keys.just_pressed(KeyCode::ArrowDown)
        || keys.just_pressed(KeyCode::KeyS)
        || gp.is_some_and(|g| g.nav_down)
    {
        launcher.move_selection(1);
    } else if keys.just_pressed(KeyCode::KeyR) || gp.is_some_and(|g| g.rescan) {
        launcher.rescan();
    } else if keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::Space)
        || gp.is_some_and(|g| g.confirm)
    {
        match launcher.activate_selected() {
            Some(LauncherOutcome::LaunchRoot(dir)) => {
                match mod_manager.launch_root(&dir, &mut sim_res, &mut settings, &mut menu) {
                    Ok(None) => {
                        if let Some(session_state) = session.as_deref_mut() {
                            session_state.front_door.return_to_title();
                        }
                    }
                    Ok(Some(err)) => {
                        if let Some(session_state) = session.as_deref_mut() {
                            session_state.front_door.return_to_title();
                        }
                        launcher.status_message =
                            format!("Switched pack (session-only: settings not saved: {err}).");
                    }
                    Err(err) => {
                        launcher.open = true;
                        launcher.status_message = format!("Failed to mount pack: {err}");
                    }
                }
            }
            Some(LauncherOutcome::OpenModManager) => {
                mod_manager.open = true;
                mod_manager.reset_draft();
            }
            None => {}
        }
    }
}

type LauncherListQuery<'w, 's> =
    Query<'w, 's, &'static mut Text, (With<LauncherListText>, Without<LauncherStatusText>)>;
type LauncherStatusQuery<'w, 's> =
    Query<'w, 's, &'static mut Text, (With<LauncherStatusText>, Without<LauncherListText>)>;

fn sync_launcher_overlay(
    launcher: Res<LauncherState>,
    mut overlay_q: Query<&mut Visibility, With<LauncherOverlay>>,
    mut list_q: LauncherListQuery,
    mut status_q: LauncherStatusQuery,
) {
    let Ok(mut vis) = overlay_q.single_mut() else {
        return;
    };
    if !launcher.open {
        *vis = Visibility::Hidden;
        return;
    }
    *vis = Visibility::Visible;

    if let Ok(mut list) = list_q.single_mut() {
        let mut lines = Vec::new();
        for (idx, (label, _action)) in launcher.rows().into_iter().enumerate() {
            let marker = if idx == launcher.selected_row {
                ">"
            } else {
                " "
            };
            lines.push(format!("{marker} {label}"));
        }
        list.0 = lines.join("\n");
    }

    if let Ok(mut status) = status_q.single_mut() {
        status.0 = format!(
            "{}\n\n[Up/Down] Select   [Enter/Space] Activate   [R] Rescan ROMs   [F2/Esc] Close",
            launcher.status_message
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use kit_pack::manifest::{MANIFEST_FILE, PackKind};
    use pendulum_importer::HIROM_4MB_SIZE;
    use pendulum_schema::{MapDef, MapKind, MapSpawn, PackManifest, PendulumExt, SpawnAnchor};

    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-launcher-{tag}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn write_minimal_pack(dir: &Path, id: &str) {
        fs::create_dir_all(dir.join("maps")).unwrap();
        let kind = if id == "sandbox" {
            PackKind::Sandbox
        } else {
            PackKind::Base
        };
        let manifest = PackManifest::try_new(id, format!("Test {id}"), "0.1.0", kind)
            .unwrap()
            .with_game(PendulumExt {
                entry_map: Some("room".to_string()),
                entry_spawn: Some("default".to_string()),
            });
        let map = MapDef {
            id: "room".to_string(),
            name: "Room".to_string(),
            width: 1,
            height: 1,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision: vec![false],
            spawns: vec![MapSpawn {
                id: "default".to_string(),
                tile_x: 0,
                tile_y: 0,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("maps/room.json"),
            serde_json::to_string_pretty(&map).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn selects_startup_packs_by_explicit_base_or_sandbox_fallback() {
        let root = temp_test_dir("startup");
        let base = root.join("base");
        let sandbox = root.join("sandbox");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&sandbox).unwrap();

        let explicit = vec![root.join("custom_mod")];
        assert_eq!(
            select_startup_packs(&explicit, &base, &sandbox),
            (explicit, false)
        );

        assert_eq!(
            select_startup_packs(&[], &base, &sandbox),
            (vec![sandbox.clone()], true)
        );

        // A base extracted before mod.json still has pack.json: it is refused
        // (not read as a pack), so startup falls back to the recovery launcher.
        fs::write(
            base.join("pack.json"),
            r#"{"id":"base","name":"Base","version":"0.1.0","author":"Test","entry_map":"room"}"#,
        )
        .unwrap();
        assert!(has_legacy_manifest(&base));
        assert_eq!(
            select_startup_packs(&[], &base, &sandbox),
            (vec![sandbox.clone()], true)
        );
        fs::remove_file(base.join("pack.json")).unwrap();

        // A valid mod.json whose entry map is missing is not bootable either.
        fs::write(
            base.join(MANIFEST_FILE),
            r#"{"schema_version":1,"id":"base","name":"Base","version":"0.1.0","kind":"base","game":{"pendulum":{"entry_map":"room"}}}"#,
        )
        .unwrap();
        assert!(!has_legacy_manifest(&base));
        assert_eq!(
            select_startup_packs(&[], &base, &sandbox),
            (vec![sandbox.clone()], true)
        );

        write_minimal_pack(&base, "base");
        assert_eq!(
            select_startup_packs(&[], &base, &sandbox),
            (vec![base], false)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_valid_rom_candidates_and_skips_invalid_files() {
        let root = temp_test_dir("scan");
        let valid_sfc = root.join("test_a.sfc");
        let valid_smc = root.join("test_b.SMC");
        let wrong_size = root.join("too_small.sfc");
        let non_rom = root.join("notes.txt");

        fs::write(&valid_sfc, vec![0u8; HIROM_4MB_SIZE]).unwrap();
        fs::write(&valid_smc, vec![0u8; HIROM_4MB_SIZE + 512]).unwrap();
        fs::write(&wrong_size, vec![0u8; 1024]).unwrap();
        fs::write(&non_rom, b"not a rom").unwrap();

        let candidates = scan_rom_candidates(&[root.clone(), root.clone()]);
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|c| !c.verified_us_v1));
        assert!(candidates.iter().any(|c| c.label.contains("test_a.sfc")));
        assert!(candidates.iter().any(|c| c.label.contains("test_b.SMC")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hides_unverified_rom_import_rows_and_switches_on_launch_actions() {
        let root = temp_test_dir("actions");
        let base = root.join("base");
        let sandbox = root.join("sandbox");
        let roms = root.join("roms");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&sandbox).unwrap();
        fs::create_dir_all(&roms).unwrap();
        fs::write(roms.join("unverified.sfc"), vec![0u8; HIROM_4MB_SIZE]).unwrap();

        let mut state = LauncherState::new(true, base.clone(), sandbox.clone(), roms);
        assert!(!state.base_ready);
        assert_eq!(state.candidates.len(), 1);
        assert!(!state.candidates[0].verified_us_v1);
        assert!(
            state
                .rows()
                .iter()
                .all(|(_, action)| !matches!(action, LauncherAction::ImportRom(_)))
        );
        assert!(matches!(state.rows()[0].1, LauncherAction::RescanRoms));
        assert!(state.status_message.contains("unverified"));
        assert!(state.status_message.contains("--allow-unverified"));

        // Defensive backstop if an unverified file is activated via ImportRom.
        state.candidates[0].verified_us_v1 = true;
        assert!(matches!(state.rows()[0].1, LauncherAction::ImportRom(0)));
        assert_eq!(state.activate_selected(), None);
        assert!(state.open);
        assert!(state.status_message.starts_with("Import failed:"));

        // OpenModManager row closes the launcher and hands off to ModManager.
        let mod_row = state
            .rows()
            .iter()
            .position(|(_, action)| matches!(action, LauncherAction::OpenModManager))
            .expect("OpenModManager row");
        state.selected_row = mod_row;
        assert_eq!(
            state.activate_selected(),
            Some(LauncherOutcome::OpenModManager)
        );
        assert!(!state.open);
        state.open = true;

        // LaunchSandbox row returns LaunchRoot(sandbox) and closes the launcher.
        state.selected_row = state.rows().len() - 1;
        assert_eq!(
            state.activate_selected(),
            Some(LauncherOutcome::LaunchRoot(sandbox.clone()))
        );
        assert!(!state.open);

        // Once base pack exists, rescan exposes LaunchBase as the first action.
        write_minimal_pack(&base, "base");
        state.open = true;
        state.selected_row = 0;
        state.rescan();
        assert!(state.base_ready);
        assert_eq!(state.rows()[0].1, LauncherAction::LaunchBase);
        assert_eq!(
            state.activate_selected(),
            Some(LauncherOutcome::LaunchRoot(base))
        );
        assert!(!state.open);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn boot_startup_sim_recovers_to_sandbox_when_base_pack_is_corrupt() {
        let root = temp_test_dir("recovery");
        let base = root.join("base");
        let sandbox = root.join("sandbox");
        let roms = root.join("roms");
        fs::create_dir_all(&roms).unwrap();
        write_minimal_pack(&sandbox, "sandbox");
        write_minimal_pack(&base, "base");

        // Valid base pack boots without opening the recovery launcher.
        let (stack, _sim, open, notice) =
            boot_startup_sim(&[], &base, &sandbox).expect("boot valid base");
        assert_eq!(stack.packs()[0].manifest.id.as_str(), "base");
        assert!(!open);
        assert!(notice.is_none());

        // Corrupt data table triggers automatic Sandbox fallback with launcher open.
        fs::create_dir_all(base.join("data")).unwrap();
        fs::write(base.join("data/items.json"), "{not-valid-json").unwrap();
        let (stack, _sim, open, notice) =
            boot_startup_sim(&[], &base, &sandbox).expect("recover via sandbox");
        assert_eq!(stack.packs()[0].manifest.id.as_str(), "sandbox");
        assert!(open);
        let msg = notice.expect("recovery notice");
        assert!(msg.contains("recovery"));

        let mut launcher_state = LauncherState::new(open, base, sandbox, roms);
        launcher_state.apply_recovery_notice(msg.clone());
        assert!(!launcher_state.base_ready);
        assert_eq!(launcher_state.status_message, msg);

        let _ = fs::remove_dir_all(&root);
    }
}
