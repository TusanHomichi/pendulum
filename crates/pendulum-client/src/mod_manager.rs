//! The in-game Load-Order Manager and startup mounting.
//!
//! The player's mod list lives in `settings.json` (`mods`: an optional root
//! choice and ordered entries, reborn-kit's shared shape). reborn-kit's
//! resolver alone turns it into a load order; this module only scans pack
//! folders, shows the plan, edits the list and mounts what the resolver
//! accepts.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::Resource;
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::{ModEntry, PlanStatus, ResolvedPlan, move_entry, set_enabled};
use kit_settings::{KnownPack, MigrationContext, ModSettings};
use pendulum_core::{
    ContentStack, DiagnosticSeverity, PackSet, ValidationReport, WorldSim, describe_adjustments,
    describe_plan, has_unreadable_packs, validate_plan,
};

use crate::launcher;
use crate::menu_state::FieldMenuState;
use crate::settings_store::{SettingsState, save_problem};
use crate::world::{SimResource, mount_sim};

fn canonical_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Where packs are found: the packs folder, the base and sandbox folders,
/// and folders elsewhere the player mounted (`--pack`, kept in settings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackDirs {
    pub packs_dir: PathBuf,
    pub base_dir: PathBuf,
    pub sandbox_dir: PathBuf,
    pub extra: Vec<PathBuf>,
}

impl PackDirs {
    /// Opens every pack folder these places hold.
    pub fn scan(&self) -> PackSet {
        let mut extra = vec![self.base_dir.clone(), self.sandbox_dir.clone()];
        extra.extend(self.extra.iter().cloned());
        PackSet::scan(&self.packs_dir, &extra)
    }

    /// Opens the player's settings at `path` against a scan of these places
    /// (startup's only way in). Both a version 1 upgrade and the first mod
    /// list need every pack. If [`PackSet::incomplete`] reports a gap,
    /// those settings stay in memory until a launch can read every place.
    pub fn open_settings(&self, path: &Path) -> SettingsState {
        let mut set = self.scan();
        let mut settings = SettingsState::open(path, &migration_context(&set), set.incomplete());
        if !settings.upgrading() {
            return settings;
        }

        // A v1 file can be the only source of an external root or overlay
        // directory. The first typed migration discovers those paths. Run
        // the same migration with their manifests before committing to a
        // root or order. Neither pass writes a migrated file.
        if !settings.settings.extra_pack_dirs.is_empty() {
            let folders = self.clone().with_settings_extra(&settings);
            let earlier_gap = set.incomplete();
            set = folders.scan();
            let gap = earlier_gap.or_else(|| set.incomplete());
            settings = SettingsState::open(path, &migration_context(&set), gap);
        }
        self.retain_legacy_folders(&set, &mut settings);
        settings
    }

    /// A resolved path has become an id. Keep its search location across
    /// the first save, even when --pack already supplied it. Recheck at
    /// mount before normalizing the list in case a drive disconnected.
    fn retain_legacy_folders(&self, set: &PackSet, settings: &mut SettingsState) {
        if !settings.upgrading() {
            return;
        }
        let listed = settings
            .mods
            .root
            .iter()
            .chain(
                settings
                    .mods
                    .entries
                    .iter()
                    .filter(|e| e.enabled)
                    .map(|e| &e.id),
            )
            .collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        let mut selected = Vec::new();
        let mut duplicate = None;
        for pack in set.found() {
            let id = &pack.pack.manifest.id;
            if listed.contains(id) {
                if !seen.insert(id) {
                    duplicate = Some(id);
                }
                selected.push(&pack.dir);
            }
        }
        let folders = self.external_folders(selected.into_iter());
        // A missing path has no position in the migrated list. An id
        // shared by two folders cannot preserve the player's choice.
        // Leave both copies visible to the resolver in that case.
        if let Some(id) = duplicate {
            settings.keep_legacy_file(format!("more than one pack has id {id}"));
        } else if let Some(raw) = settings
            .settings
            .extra_pack_dirs
            .iter()
            .find(|raw| !folders.contains(raw))
        {
            settings.keep_legacy_file(format!("could not resolve legacy pack folder {raw}"));
        }
        for folder in folders {
            if !settings.settings.extra_pack_dirs.contains(&folder) {
                settings.settings.extra_pack_dirs.push(folder);
            }
        }
    }

    fn external_folders<'a>(&self, dirs: impl Iterator<Item = &'a PathBuf>) -> Vec<String> {
        dirs.filter(|dir| !self.is_standard(dir))
            .filter_map(|dir| canonical_or_owned(dir).to_str().map(str::to_string))
            .collect()
    }

    /// Adds `settings`' extra folders.
    pub fn with_settings_extra(mut self, settings: &SettingsState) -> Self {
        for dir in &settings.settings.extra_pack_dirs {
            let dir = PathBuf::from(dir);
            if !self.extra.contains(&dir) {
                self.extra.push(dir);
            }
        }
        self
    }

    /// Whether `dir` is one of the standard places (so it need not be kept
    /// as an extra folder in settings).
    fn is_standard(&self, dir: &Path) -> bool {
        let dir = canonical_or_owned(dir);
        dir == canonical_or_owned(&self.base_dir)
            || dir == canonical_or_owned(&self.sandbox_dir)
            || dir.parent() == Some(canonical_or_owned(&self.packs_dir).as_path())
    }
}

/// The packs a settings upgrade may name.
fn migration_context(set: &PackSet) -> MigrationContext {
    MigrationContext {
        packs: set
            .found()
            .iter()
            .map(|f| KnownPack {
                id: f.pack.manifest.id.clone(),
                kind: f.pack.manifest.kind,
                path: f.dir.clone(),
                enabled_by_default: true,
            })
            .collect(),
    }
}

/// Startup mount outcome paired with launcher-visibility and recovery flags.
pub struct StartupBoot {
    pub stack: ContentStack,
    pub sim: WorldSim,
    /// The mod list this session runs: the saved one, or the folders given
    /// on the command line (with the saved entries after them, disabled).
    pub mods: ModSettings,
    pub open_launcher: bool,
    pub notice: Option<String>,
    pub base_corrupt: bool,
}

/// The mod list of packs mounted straight from folders: the root (a base or
/// sandbox first) chosen, the other packs enabled in their mounted order,
/// then `saved`'s other entries, disabled.
fn mounted_mods(stack: &ContentStack, saved: &ModSettings) -> ModSettings {
    let mut root = None;
    let mut entries: Vec<ModEntry> = Vec::new();
    for (index, pack) in stack.packs().iter().enumerate() {
        let manifest = &pack.manifest;
        if index == 0 && matches!(manifest.kind, PackKind::Base | PackKind::Sandbox) {
            root = Some(manifest.id.clone());
        } else {
            entries.push(ModEntry {
                id: manifest.id.clone(),
                enabled: true,
            });
        }
    }
    for entry in &saved.entries {
        if !entries.iter().any(|e| e.id == entry.id) {
            entries.push(ModEntry {
                id: entry.id.clone(),
                enabled: false,
            });
        }
    }
    ModSettings { root, entries }
}

fn boot_plan(set: PackSet, plan: &ResolvedPlan) -> Result<(ContentStack, WorldSim), String> {
    let stack = set.mount(plan).map_err(|err| err.to_string())?;
    let db = stack.load_database().map_err(|err| err.to_string())?;
    let sim = WorldSim::new(db).map_err(|err| err.to_string())?;
    Ok((stack, sim))
}

/// Boots explicit CLI packs, else the player's mod list, else the default
/// base or sandbox pack with a recovery notice.
///
/// The resolver's normalized list (stale entries dropped, new packs added)
/// is kept in `settings.mods` for the next save.
pub fn boot_with_settings_or_fallback(
    explicit_packs: &[PathBuf],
    dirs: &PackDirs,
    settings: &mut SettingsState,
) -> Result<StartupBoot, String> {
    if !explicit_packs.is_empty() {
        let (stack, sim, open_launcher, notice) =
            launcher::boot_startup_sim(explicit_packs, &dirs.base_dir, &dirs.sandbox_dir)?;
        let base_corrupt = notice.is_some();
        return Ok(StartupBoot {
            mods: mounted_mods(&stack, &settings.mods),
            stack,
            sim,
            open_launcher,
            notice,
            base_corrupt,
        });
    }

    let set = dirs.scan();
    dirs.retain_legacy_folders(&set, settings);
    settings.finish_initial_mods(&migration_context(&set), set.incomplete());
    let plan = set.plan(settings.mods.root.as_ref(), &settings.mods.entries);
    let notice = describe_adjustments(&plan);
    let attempt = if plan.status == PlanStatus::Ready {
        boot_plan(set, &plan)
    } else {
        Err(describe_plan(&plan))
    };
    match attempt {
        Ok((stack, sim)) => {
            settings.mods.entries = plan.entries;
            let open_launcher = stack.packs().len() == 1
                && canonical_or_owned(&stack.packs()[0].root)
                    == canonical_or_owned(&dirs.sandbox_dir)
                && !launcher::has_bootable_manifest(&dirs.base_dir);
            Ok(StartupBoot {
                stack,
                sim,
                mods: settings.mods.clone(),
                open_launcher,
                notice,
                base_corrupt: false,
            })
        }
        Err(saved_err) => {
            let (stack, sim, _open_launcher, fallback_notice) =
                launcher::boot_startup_sim(&[], &dirs.base_dir, &dirs.sandbox_dir)?;
            let base_corrupt = fallback_notice.is_some();
            let prefix = format!(
                "The mod list could not be loaded ({saved_err}); started the default pack instead."
            );
            let notice = match fallback_notice {
                Some(extra_notice) => format!("{prefix} {extra_notice}"),
                None => prefix,
            };
            Ok(StartupBoot {
                stack,
                sim,
                mods: settings.mods.clone(),
                open_launcher: true,
                notice: Some(notice),
                base_corrupt,
            })
        }
    }
}

/// Summarizes the first validation error briefly for in-game overlays without panicking.
pub fn summarize_report_failure(report: &ValidationReport) -> String {
    let errors = report.error_count();
    let headline = report
        .diagnostics
        .iter()
        .find(|d| d.severity == DiagnosticSeverity::Error)
        .map(|diag| {
            let loc = diag
                .file
                .as_ref()
                .map(|path| match diag.line {
                    Some(line) => format!(" ({}:{line})", path.display()),
                    None => format!(" ({})", path.display()),
                })
                .unwrap_or_default();
            format!("[{}] {}{}", diag.code, diag.message, loc)
        })
        .unwrap_or_else(|| "unknown validation error".to_string());
    format!("Validation failed ({errors} error(s)): {headline}")
}

fn kind_label(kind: PackKind) -> &'static str {
    match kind {
        PackKind::Base => "base",
        PackKind::Sandbox => "sandbox",
        PackKind::TotalConversion => "total conversion",
        PackKind::Overlay => "overlay",
    }
}

/// One row of the list: an entry of the draft with what the plan makes of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModRow {
    pub id: PackId,
    pub enabled: bool,
    pub name: String,
    pub version: String,
    pub kind: &'static str,
    pub requires: Vec<String>,
}

/// Runtime state for the Load-Order Manager: the player's draft mod list
/// and the resolver's plan for it.
#[derive(Resource, Debug)]
pub struct ModManagerState {
    pub open: bool,
    pub dirs: PackDirs,
    /// The list the running game was mounted from.
    pub active: ModSettings,
    /// The list being edited (root choice and entries in order).
    pub draft: ModSettings,
    /// The resolver's verdict on `draft`.
    pub plan: ResolvedPlan,
    /// Pack details for the draft's entries.
    pub rows: Vec<ModRow>,
    /// The root the plan loads, if any.
    pub root_label: String,
    pub selected_row: usize,
    pub dirty: bool,
    pub status_message: String,
    pub last_error: Option<String>,
    suppress_other_inputs_this_frame: bool,
}

impl ModManagerState {
    /// The manager for a game mounted from `active`.
    pub fn new(dirs: PackDirs, active: &ModSettings) -> Self {
        let set = dirs.scan();
        let plan = set.plan(active.root.as_ref(), &active.entries);
        let mut state = Self {
            open: false,
            dirs,
            active: active.clone(),
            draft: active.clone(),
            plan,
            rows: Vec::new(),
            root_label: String::new(),
            selected_row: 0,
            dirty: false,
            status_message: String::new(),
            last_error: None,
            suppress_other_inputs_this_frame: false,
        };
        state.replan(&set);
        state
    }

    pub fn blocks_other_input(&self) -> bool {
        self.open || self.suppress_other_inputs_this_frame
    }

    pub fn begin_input_frame(&mut self) {
        self.suppress_other_inputs_this_frame = false;
    }

    pub fn mark_input_suppressed(&mut self) {
        self.suppress_other_inputs_this_frame = true;
    }

    /// Resolves the draft over `set`, adopting the resolver's normalized
    /// entries (keeping unverified entries when any pack folder or manifest
    /// could not be read, otherwise dropping stale ones and listing newly
    /// found packs).
    fn replan(&mut self, set: &PackSet) {
        self.plan = set.plan(self.draft.root.as_ref(), &self.draft.entries);
        self.draft.entries.clone_from(&self.plan.entries);
        self.rows = self
            .draft
            .entries
            .iter()
            .map(|entry| {
                let pack = set.get(&entry.id).map(|f| &f.pack.manifest);
                ModRow {
                    id: entry.id.clone(),
                    enabled: entry.enabled,
                    name: pack.map(|m| m.name.clone()).unwrap_or_default(),
                    version: pack.map(|m| m.version.to_string()).unwrap_or_default(),
                    kind: pack.map_or("", |m| kind_label(m.kind)),
                    requires: pack
                        .map(|m| {
                            m.relations
                                .requires
                                .keys()
                                .map(ToString::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            })
            .collect();
        self.root_label = self
            .plan
            .root
            .as_ref()
            .map_or_else(|| "none".to_string(), ToString::to_string);
        self.clamp_selection();
    }

    fn rescan(&mut self) {
        let set = self.dirs.scan();
        self.replan(&set);
    }

    /// Restarts the draft from the running game's list (clearing unsaved edits).
    pub fn reset_draft(&mut self) {
        self.draft = self.active.clone();
        self.rescan();
        self.dirty = false;
        self.last_error = None;
        self.status_message = format!(
            "Loaded {} enabled pack(s); {} listed under '{}'.",
            self.enabled_count(),
            self.rows.len(),
            self.dirs.packs_dir.display()
        );
    }

    /// Re-scans disk while keeping unsaved toggle/reorder edits.
    pub fn rescan_preserving_draft(&mut self) {
        self.rescan();
        self.last_error = None;
        self.status_message = format!(
            "Rescanned '{}': {} pack(s) listed ({} enabled).",
            self.dirs.packs_dir.display(),
            self.rows.len(),
            self.enabled_count()
        );
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.rows.len();
        if len == 0 {
            self.selected_row = 0;
            return;
        }
        self.selected_row = (self.selected_row as isize + delta).rem_euclid(len as isize) as usize;
    }

    pub fn toggle_selected(&mut self) {
        let Some((id, next_enabled)) = self
            .draft
            .entries
            .get(self.selected_row)
            .map(|e| (e.id.clone(), !e.enabled))
        else {
            return;
        };
        set_enabled(&mut self.draft.entries, &id, next_enabled);
        let state_label = if next_enabled { "Enabled" } else { "Disabled" };
        self.rescan();
        self.dirty = true;
        self.last_error = None;
        self.status_message = format!("{state_label} '{id}'. Press [A] to validate & apply.");
    }

    pub fn move_selected_order(&mut self, delta: isize) {
        let len = self.draft.entries.len();
        if len < 2 || self.selected_row >= len {
            return;
        }
        let target = self.selected_row as isize + delta;
        if target < 0 || target >= len as isize {
            return;
        }
        let target = target as usize;
        let id = self.draft.entries[self.selected_row].id.clone();
        move_entry(&mut self.draft.entries, &id, target);
        self.selected_row = target;
        self.rescan();
        self.dirty = true;
        self.last_error = None;
        self.status_message = format!(
            "Moved '{}' to slot {}. Press [A] to validate & apply.",
            self.draft.entries[self.selected_row].id,
            self.selected_row + 1
        );
    }

    #[cfg(test)]
    fn enabled_ids(&self) -> Vec<String> {
        self.draft
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.id.to_string())
            .collect()
    }

    pub fn enabled_count(&self) -> usize {
        self.draft
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .count()
    }

    /// The plan's problems and changes, for the status panel.
    pub fn preview_notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.plan.status != PlanStatus::Ready {
            notes.push(describe_plan(&self.plan));
        }
        notes.extend(describe_adjustments(&self.plan));
        notes
    }

    /// Validates and mounts the draft; on any failure the running game and
    /// the saved list stay as they were.
    pub fn apply_to_sim(
        &mut self,
        sim_res: &mut SimResource,
        settings: &mut SettingsState,
        menu: &mut FieldMenuState,
    ) -> Result<(), String> {
        let set = self.dirs.scan();
        let plan = set.plan(self.draft.root.as_ref(), &self.draft.entries);
        if has_unreadable_packs(&plan) {
            let msg =
                "Some packs could not be read; saved mod list was kept unchanged.".to_string();
            self.last_error = Some(msg.clone());
            self.status_message = format!("{msg} Active game was kept unchanged.");
            return Err(msg);
        }
        if plan.status != PlanStatus::Ready {
            let msg = describe_plan(&plan);
            self.last_error = Some(msg.clone());
            self.status_message = format!("{msg} Active game was kept unchanged.");
            return Err(msg);
        }
        let mounted_dirs: Vec<PathBuf> = plan
            .load_order
            .iter()
            .filter_map(|id| set.get(id).map(|f| f.dir.clone()))
            .collect();

        let fail = |state: &mut Self, msg: String| -> String {
            state.last_error = Some(msg.clone());
            state.status_message = format!("{msg} Active game was kept unchanged.");
            msg
        };

        let effective: Vec<PathBuf> = mounted_dirs.iter().map(|d| canonical_or_owned(d)).collect();
        let current: Vec<PathBuf> = sim_res
            .mounted_pack_dirs()
            .iter()
            .map(|dir| canonical_or_owned(dir))
            .collect();
        let unchanged = effective == current;

        let (report, mounted) = validate_plan(set, &plan);
        if !report.is_ok() {
            return Err(fail(self, summarize_report_failure(&report)));
        }
        if !unchanged {
            let (stack, db) = mounted
                .ok_or_else(|| fail(self, "packs did not mount".to_string()))?
                .into_parts()
                .map_err(|err| fail(self, format!("Failed to mount load order: {err}")))?;
            let sim = WorldSim::new(db)
                .map_err(|err| fail(self, format!("Failed to mount load order: {err}")))?;
            sim_res.apply_pack_swap(stack, sim, menu);
        }

        let mods = ModSettings {
            root: self.draft.root.clone(),
            entries: plan.entries.clone(),
        };
        let extra = self.dirs.external_folders(mounted_dirs.iter());
        let mut saved_note = String::new();
        if settings.mods != mods || settings.settings.extra_pack_dirs != extra {
            settings.mods = mods.clone();
            settings.settings.extra_pack_dirs = extra;
            settings.dirty = true;
            if let Some(err) = save_problem(&settings.save_if_dirty()) {
                saved_note = format!(" (session-only: settings not saved: {err})");
            }
        }

        let ids = sim_res.mounted_pack_ids();
        self.active = mods;
        self.reset_draft();
        self.open = false;
        let warnings = report.warning_count();
        self.status_message = if unchanged {
            format!(
                "Load order unchanged [{}]; kept active session.{saved_note}",
                ids.join(" -> ")
            )
        } else if warnings > 0 {
            format!(
                "Applied {} pack(s) [{}] with {warnings} warning(s).{saved_note}",
                ids.len(),
                ids.join(" -> ")
            )
        } else {
            format!(
                "Applied {} pack(s) [{}].{saved_note}",
                ids.len(),
                ids.join(" -> ")
            )
        };
        Ok(())
    }

    /// Plays `dir` (a base or sandbox folder) unmodded, as the launcher's
    /// launch rows do: that root alone is mounted and chosen, and every entry
    /// of the saved list is kept but disabled. Returns why the list was not
    /// saved, if it was not.
    pub fn launch_root(
        &mut self,
        dir: &Path,
        sim_res: &mut SimResource,
        settings: &mut SettingsState,
        menu: &mut FieldMenuState,
    ) -> Result<Option<String>, String> {
        let (stack, sim) = mount_sim(&[dir.to_path_buf()])?;
        let root = stack.packs()[0].manifest.id.clone();
        sim_res.apply_pack_swap(stack, sim, menu);
        settings.mods.root = Some(root);
        for entry in &mut settings.mods.entries {
            entry.enabled = false;
        }
        settings.dirty = true;
        let problem = save_problem(&settings.save_if_dirty());
        self.active = settings.mods.clone();
        self.reset_draft();
        Ok(problem)
    }

    fn clamp_selection(&mut self) {
        if self.rows.is_empty() {
            self.selected_row = 0;
        } else if self.selected_row >= self.rows.len() {
            self.selected_row = self.rows.len() - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use kit_pack::manifest::MANIFEST_FILE;
    use kit_settings::SaveOutcome;
    use pendulum_schema::{MapDef, MapKind, MapSpawn, PackManifest, PendulumExt, SpawnAnchor};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-modmgr-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A pack folder: roots get a one-room map; overlays a patch renaming it
    /// (content, so their saves are isolated).
    fn write_pack(dir: &Path, id: &str, kind: PackKind, requires: &[&str]) {
        let mut manifest = PackManifest::try_new(id, format!("Pack {id}"), "0.1.0", kind).unwrap();
        for dep in requires {
            manifest = manifest.with_requires(PackId::new(dep).unwrap(), Default::default());
        }
        if kind != PackKind::Overlay {
            manifest = manifest.with_game(PendulumExt {
                entry_map: Some("room".to_string()),
                entry_spawn: Some("start".to_string()),
            });
        }
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(MANIFEST_FILE),
            manifest.to_json_pretty_compact_game().unwrap(),
        )
        .unwrap();
        if kind == PackKind::Overlay {
            fs::create_dir_all(dir.join("patches/maps")).unwrap();
            fs::write(
                dir.join("patches/maps/room.json"),
                format!(r#"{{"name": "Room patched by {id}"}}"#),
            )
            .unwrap();
            return;
        }
        let map = MapDef {
            id: "room".to_string(),
            name: format!("Room {id}"),
            width: 2,
            height: 2,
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
            collision: vec![false; 4],
            spawns: vec![MapSpawn {
                id: "start".to_string(),
                tile_x: 0,
                tile_y: 0,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        fs::create_dir_all(dir.join("maps")).unwrap();
        fs::write(
            dir.join("maps/room.json"),
            serde_json::to_string_pretty(&map).unwrap(),
        )
        .unwrap();
    }

    /// A game folder: `base/` (base_sim), `packs/sandbox`, and `packs/`.
    struct Game {
        root: PathBuf,
        dirs: PackDirs,
        settings_path: PathBuf,
    }

    impl Game {
        fn new(tag: &str) -> Self {
            let root = temp_dir(tag);
            let dirs = PackDirs {
                packs_dir: root.join("packs"),
                base_dir: root.join("base"),
                sandbox_dir: root.join("packs/sandbox"),
                extra: Vec::new(),
            };
            write_pack(&dirs.base_dir, "base_sim", PackKind::Base, &[]);
            write_pack(&dirs.sandbox_dir, "sandbox", PackKind::Sandbox, &[]);
            Self {
                settings_path: root.join("settings.json"),
                root,
                dirs,
            }
        }

        /// The shipped layout with nothing in it yet: `packs/` holding the
        /// sandbox and (once extracted) the base.
        fn shipped(tag: &str) -> Self {
            let root = temp_dir(tag);
            Self {
                settings_path: root.join("settings.json"),
                dirs: PackDirs {
                    packs_dir: root.join("packs"),
                    base_dir: root.join("packs/base"),
                    sandbox_dir: root.join("packs/sandbox"),
                    extra: Vec::new(),
                },
                root,
            }
        }

        /// Copies the repository's `packs/<name>` into this game's packs folder.
        fn copy_repo_pack(&self, name: &str) {
            let from = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packs")
                .join(name);
            copy_tree(&from, &self.dirs.packs_dir.join(name));
        }

        fn pack(&self, id: &str, kind: PackKind, requires: &[&str]) -> PathBuf {
            let dir = self.dirs.packs_dir.join(id);
            write_pack(&dir, id, kind, requires);
            dir
        }

        /// Opens the settings as `main` does.
        fn settings(&self) -> SettingsState {
            self.dirs.open_settings(&self.settings_path)
        }

        /// Boots as `main` does, returning the game and its manager.
        fn boot(
            &self,
            cli: &[PathBuf],
            settings: &mut SettingsState,
        ) -> (StartupBoot, SimResource, ModManagerState, FieldMenuState) {
            let mut dirs = self.dirs.clone();
            dirs.extra.extend(cli.iter().cloned());
            let dirs = dirs.with_settings_extra(settings);
            let boot = boot_with_settings_or_fallback(cli, &dirs, settings).expect("boot");
            let (stack, sim) = mount_sim(
                &boot
                    .stack
                    .packs()
                    .iter()
                    .map(|p| p.root.clone())
                    .collect::<Vec<_>>(),
            )
            .expect("remount boot packs");
            let mut menu = FieldMenuState::new(self.root.join("saves"));
            menu.follow_packs(&stack);
            let sim_res = SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: "room".to_string(),
                queued_confirm: false,
                queued_cancel: false,
            };
            let manager = ModManagerState::new(dirs, &boot.mods);
            (boot, sim_res, manager, menu)
        }
    }

    impl Drop for Game {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    fn select(manager: &mut ModManagerState, id: &str) {
        manager.selected_row = manager
            .rows
            .iter()
            .position(|row| row.id.as_str() == id)
            .unwrap_or_else(|| panic!("row {id}"));
    }

    /// Undoes a change to the game folder when dropped.
    #[cfg(unix)]
    struct Undo(Option<Box<dyn FnOnce()>>);

    #[cfg(unix)]
    impl Drop for Undo {
        fn drop(&mut self) {
            if let Some(undo) = self.0.take() {
                undo();
            }
        }
    }

    /// Sets `path`'s mode to 0o000 until the guard drops.
    #[cfg(unix)]
    fn chmod_000(path: &Path) -> Undo {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(path).unwrap().permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        let path = path.to_path_buf();
        Undo(Some(Box::new(move || {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
        })))
    }

    fn ids(stack: &ContentStack) -> Vec<String> {
        stack
            .packs()
            .iter()
            .map(|p| p.manifest.id.to_string())
            .collect()
    }

    #[test]
    fn a_fresh_install_boots_the_base_with_every_mod_listed_disabled() {
        let game = Game::new("fresh");
        game.pack("tc_pack", PackKind::TotalConversion, &[]);
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);

        let mut settings = game.settings();
        assert!(!settings.loaded_from_file());
        let (boot, _sim, manager, menu) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), vec!["base_sim"]);
        assert!(!boot.open_launcher);
        assert!(boot.notice.is_none(), "{:?}", boot.notice);
        assert!(manager.enabled_ids().is_empty());
        assert_eq!(manager.root_label, "base_sim");
        let listed: Vec<&str> = manager.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(listed, vec!["addon_a", "tc_pack"]);
        // The base alone keeps the vanilla save folder.
        assert_eq!(menu.save_store.dir(), game.root.join("saves"));
    }

    #[test]
    fn a_fresh_clone_boots_the_sandbox_with_the_template_disabled() {
        let game = Game::shipped("fresh-clone");
        game.copy_repo_pack("sandbox");
        game.copy_repo_pack("template");

        let mut settings = game.settings();
        let (boot, _sim, manager, menu) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), vec!["sandbox"]);
        assert!(
            boot.open_launcher,
            "no base yet: the launcher offers the import"
        );
        assert!(boot.notice.is_none(), "{:?}", boot.notice);
        assert_eq!(manager.root_label, "sandbox");
        assert_eq!(
            settings.mods.entries,
            vec![ModEntry {
                id: PackId::new("template").unwrap(),
                enabled: false,
            }]
        );
        assert_eq!(menu.save_store.dir(), game.root.join("saves/mods/sandbox"));
    }

    #[test]
    fn a_base_extracted_before_mod_json_boots_the_sandbox_and_says_to_reimport() {
        let game = Game::shipped("legacy-base");
        game.copy_repo_pack("sandbox");
        game.copy_repo_pack("template");
        fs::create_dir_all(&game.dirs.base_dir).unwrap();
        fs::write(
            game.dirs.base_dir.join("pack.json"),
            r#"{"id": "base", "name": "Base", "version": "0.1.0", "author": "ROM"}"#,
        )
        .unwrap();

        let mut settings = game.settings();
        let (boot, _sim, _manager, _menu) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), vec!["sandbox"]);
        assert!(boot.open_launcher);
        let notice = boot.notice.expect("re-import notice");
        assert!(
            notice.contains("pack.json") && notice.contains("re-import"),
            "{notice}"
        );
        assert!(launcher::has_legacy_manifest(&game.dirs.base_dir));
    }

    #[test]
    fn a_base_inside_the_packs_folder_is_found_once() {
        let game = Game::shipped("base-in-packs");
        write_pack(&game.dirs.base_dir, "base", PackKind::Base, &[]);
        write_pack(&game.dirs.sandbox_dir, "sandbox", PackKind::Sandbox, &[]);

        let set = game.dirs.scan();
        assert_eq!(set.found().len(), 2);
        assert!(set.invalid().is_empty());
        let mut settings = game.settings();
        let (boot, _sim, manager, menu) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), vec!["base"]);
        assert!(!boot.open_launcher);
        assert!(boot.notice.is_none(), "{:?}", boot.notice);
        assert!(manager.rows.is_empty());
        assert_eq!(menu.save_store.dir(), game.root.join("saves"));
    }

    #[test]
    fn apply_refuses_a_missing_requirement_or_bad_order_and_keeps_the_game() {
        let game = Game::new("refuse");
        game.pack("addon_a", PackKind::Overlay, &["missing_dep"]);
        game.pack("addon_b", PackKind::Overlay, &["base_sim"]);
        game.pack("addon_c", PackKind::Overlay, &["addon_b"]);
        let mut settings = game.settings();
        let (_boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut settings);

        select(&mut manager, "addon_a");
        manager.toggle_selected();
        assert!(
            manager
                .preview_notes()
                .iter()
                .any(|n| n.contains("missing_dep"))
        );
        let err = manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .unwrap_err();
        assert!(err.contains("missing_dep"), "{err}");
        assert_eq!(sim_res.pack_generation, 0);
        assert_eq!(sim_res.mounted_pack_ids(), vec!["base_sim"]);
        assert!(!game.settings_path.exists());
        manager.toggle_selected();

        // addon_c needs addon_b first: listing it earlier is refused with the fix.
        select(&mut manager, "addon_b");
        manager.toggle_selected();
        select(&mut manager, "addon_c");
        manager.toggle_selected();
        manager.move_selected_order(-1);
        assert_eq!(manager.enabled_ids(), vec!["addon_c", "addon_b"]);
        assert_eq!(manager.plan.status, PlanStatus::NeedsReorder);
        assert!(
            manager
                .preview_notes()
                .iter()
                .any(|n| n.contains("suggested order: addon_b, addon_c")),
            "{:?}",
            manager.preview_notes()
        );
        let err = manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .unwrap_err();
        assert!(err.contains("suggested order"), "{err}");
        assert_eq!(sim_res.pack_generation, 0);
        assert!(!game.settings_path.exists());
    }

    #[test]
    fn a_valid_apply_mounts_isolates_saves_persists_and_reboots() {
        let game = Game::new("apply");
        let addon_dir = game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        let mut settings = game.settings();
        let (_boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut settings);

        select(&mut manager, "addon_a");
        manager.toggle_selected();
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("valid list applies");
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(sim_res.mounted_pack_ids(), vec!["base_sim", "addon_a"]);
        assert_eq!(sim_res.sim.current_map().name, "Room patched by addon_a");
        // A content mod's saves go to its own profile, never the vanilla folder.
        assert_eq!(menu.save_store.dir(), game.root.join("saves/mods/addon_a"));
        assert!(game.settings_path.is_file());
        assert_eq!(manager.enabled_ids(), vec!["addon_a"]);

        // A fresh process restores the list.
        let mut reloaded = game.settings();
        assert!(reloaded.loaded_from_file());
        let (boot, _sim, _manager, menu) = game.boot(&[], &mut reloaded);
        assert_eq!(ids(&boot.stack), vec!["base_sim", "addon_a"]);
        assert!(boot.notice.is_none(), "{:?}", boot.notice);
        assert_eq!(menu.save_store.dir(), game.root.join("saves/mods/addon_a"));

        // A mod gone from disk is dropped from the list with a notice.
        fs::remove_dir_all(&addon_dir).unwrap();
        let mut reloaded = game.settings();
        let (boot, _sim, _manager, menu) = game.boot(&[], &mut reloaded);
        assert_eq!(ids(&boot.stack), vec!["base_sim"]);
        assert!(!boot.open_launcher);
        let notice = boot.notice.expect("dropped-entry notice");
        assert!(notice.contains("addon_a"), "{notice}");
        assert!(reloaded.mods.entries.is_empty());
        assert_eq!(menu.save_store.dir(), game.root.join("saves"));
    }

    #[test]
    fn an_unchanged_apply_keeps_the_live_session() {
        let game = Game::new("unchanged");
        game.pack("tc_pack", PackKind::TotalConversion, &[]);
        let mut settings = game.settings();
        let (_boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut settings);

        // Enabling the total conversion replaces the root.
        select(&mut manager, "tc_pack");
        manager.toggle_selected();
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("total conversion applies");
        assert_eq!(sim_res.mounted_pack_ids(), vec!["tc_pack"]);
        assert_eq!(sim_res.pack_generation, 1);

        let mut save = sim_res.sim.to_save_data();
        save.gold = 555;
        sim_res.sim.restore_save(&save).unwrap();
        manager.open = true;
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("unchanged apply succeeds");
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(sim_res.sim.gold(), 555);
        assert!(!manager.open);
        assert!(manager.status_message.contains("unchanged"));
    }

    #[test]
    fn legacy_external_folders_resolve_in_order_and_survive_the_first_save() {
        let game = Game::new("legacy-external");
        let external = game.root.join("other pack/game");
        let addon = game.root.join("other pack/overlay");
        write_pack(&external, "custom_root", PackKind::Sandbox, &[]);
        write_pack(&addon, "skin", PackKind::Overlay, &["custom_root"]);
        game.pack("unlisted", PackKind::Overlay, &["custom_root"]);
        let legacy = serde_json::json!({
            "version": 1,
            "pack_order": [external, addon],
            "audio": {"master_volume": 30}
        })
        .to_string();
        fs::write(&game.settings_path, &legacy).unwrap();

        for launch in 0..2 {
            let mut state = game.settings();
            assert_eq!(state.settings.audio.master_volume, 30);
            assert_eq!(
                state.mods.root.as_ref().map(|id| id.as_str()),
                Some("custom_root")
            );
            assert_eq!(
                state
                    .mods
                    .entries
                    .iter()
                    .map(|e| (e.id.as_str(), e.enabled))
                    .collect::<Vec<_>>(),
                [("skin", true), ("unlisted", false)]
            );
            let (boot, ..) = game.boot(&[], &mut state);
            assert!(boot.notice.is_none(), "{:?}", boot.notice);
            assert_eq!(ids(&boot.stack), ["custom_root", "skin"]);
            if launch == 0 {
                assert_eq!(fs::read_to_string(&game.settings_path).unwrap(), legacy);
                state.dirty = true;
                assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
                assert_eq!(
                    fs::read_to_string(game.root.join("settings.json.v1.bak")).unwrap(),
                    legacy
                );
            }
        }
    }

    #[test]
    fn legacy_external_root_waits_for_the_original_folder_to_return() {
        let game = Game::new("legacy-missing-root");
        let external = game.root.join("offline/game");
        let legacy = serde_json::json!({
            "pack_order": [external], "audio": {"master_volume": 30}
        })
        .to_string();
        fs::write(&game.settings_path, &legacy).unwrap();
        let mut state = game.settings();
        let _ = game.boot(&[], &mut state);
        assert_eq!(state.settings.audio.master_volume, 30);
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Locked(_)));
        assert_eq!(fs::read_to_string(&game.settings_path).unwrap(), legacy);
        assert!(!game.root.join("settings.json.v1.bak").exists());
        write_pack(&external, "custom_game", PackKind::Sandbox, &[]);
        let mut state = game.settings();
        let (boot, ..) = game.boot(&[], &mut state);
        assert_eq!(ids(&boot.stack), ["custom_game"]);
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
    }

    #[test]
    fn legacy_external_folders_keep_their_location_even_when_already_scanned() {
        let mut game = Game::new("legacy-mounted");
        let external = game.root.join("mounted elsewhere");
        write_pack(&external, "mounted", PackKind::Overlay, &["sandbox"]);
        game.dirs.extra.push(external.clone());
        fs::write(
            &game.settings_path,
            serde_json::json!({
                "version": 1, "pack_order": ["sandbox", external, external]
            })
            .to_string(),
        )
        .unwrap();

        let mut state = game.settings();
        assert_eq!(
            state.settings.extra_pack_dirs,
            [canonical_or_owned(&external).to_str().unwrap()]
        );
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
        game.dirs.extra.clear();
        let mut state = game.settings();
        let (boot, ..) = game.boot(&[], &mut state);
        assert_eq!(ids(&boot.stack), ["sandbox", "mounted"]);

        // The current file holds both the search location and the id.
        // Losing the location no longer makes an upgrade ambiguous.
        fs::rename(&external, game.root.join("unmounted")).unwrap();
        let mut state = game.settings();
        state.settings.audio.master_volume = 51;
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
        let state = game.settings();
        assert_eq!(state.settings.audio.master_volume, 51);
        assert_eq!(state.settings.extra_pack_dirs.len(), 1);
    }

    #[test]
    fn legacy_external_overlay_disconnected_before_mount_keeps_its_order() {
        let game = Game::new("legacy-disconnect");
        let external = game.root.join("mounted elsewhere");
        write_pack(&external, "mounted", PackKind::Overlay, &["sandbox"]);
        let legacy = serde_json::json!({
            "version": 1, "pack_order": ["sandbox", external]
        })
        .to_string();
        fs::write(&game.settings_path, &legacy).unwrap();
        let mut state = game.settings();
        fs::rename(&external, game.root.join("unmounted")).unwrap();
        let _ = game.boot(&[], &mut state);
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Locked(_)));
        assert_eq!(fs::read_to_string(&game.settings_path).unwrap(), legacy);
    }

    #[test]
    fn legacy_external_overlay_does_not_silently_switch_to_a_different_copy() {
        let game = Game::new("legacy-ambiguous");
        let other = game.pack("overlay", PackKind::Overlay, &["sandbox"]);
        let external = game.root.join("elsewhere/addon");
        let old = serde_json::json!({
            "version": 1, "pack_order": ["sandbox", external]
        })
        .to_string();
        fs::write(&game.settings_path, &old).unwrap();
        for present in [false, true] {
            if present {
                write_pack(&external, "overlay", PackKind::Overlay, &["sandbox"]);
            }
            let mut state = game.settings();
            let (boot, ..) = game.boot(&[], &mut state);
            assert!(
                !ids(&boot.stack).iter().any(|id| id == "overlay"),
                "loaded the wrong copy"
            );
            state.dirty = true;
            assert!(matches!(state.save_if_dirty(), SaveOutcome::Locked(_)));
            assert_eq!(fs::read_to_string(&game.settings_path).unwrap(), old);
        }
        fs::rename(other, game.root.join("removed")).unwrap();
        let mut state = game.settings();
        let (boot, ..) = game.boot(&[], &mut state);
        assert_eq!(ids(&boot.stack), ["sandbox", "overlay"]);
        state.dirty = true;
        assert!(matches!(state.save_if_dirty(), SaveOutcome::Saved));
    }

    #[test]
    fn a_pack_mounted_from_the_command_line_is_kept_and_rebooted() {
        let game = Game::new("external");
        let external = game.root.join("external/cli_addon");
        write_pack(&external, "cli_addon", PackKind::Overlay, &["sandbox"]);
        let mut settings = game.settings();
        let cli = vec![game.dirs.sandbox_dir.clone(), external.clone()];
        let (boot, mut sim_res, mut manager, mut menu) = game.boot(&cli, &mut settings);
        assert_eq!(ids(&boot.stack), vec!["sandbox", "cli_addon"]);
        // The manager shows the running list; applying it keeps the session.
        assert_eq!(manager.root_label, "sandbox");
        assert_eq!(manager.enabled_ids(), vec!["cli_addon"]);
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("apply the command-line list");
        assert_eq!(sim_res.pack_generation, 0);
        let expected = canonical_or_owned(&external).to_str().unwrap().to_string();
        assert_eq!(settings.settings.extra_pack_dirs, vec![expected]);

        let mut reloaded = game.settings();
        let (boot, _sim, _manager, _menu) = game.boot(&[], &mut reloaded);
        assert!(boot.notice.is_none(), "{:?}", boot.notice);
        assert_eq!(ids(&boot.stack), vec!["sandbox", "cli_addon"]);
        assert_eq!(
            canonical_or_owned(&boot.stack.packs()[1].root),
            canonical_or_owned(&external)
        );
    }

    #[test]
    fn launching_a_root_plays_it_unmodded_and_keeps_the_list() {
        let game = Game::new("launch");
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        let mut settings = game.settings();
        let (_boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut settings);
        select(&mut manager, "addon_a");
        manager.toggle_selected();
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("apply addon");

        let note = manager
            .launch_root(
                &game.dirs.sandbox_dir,
                &mut sim_res,
                &mut settings,
                &mut menu,
            )
            .expect("launch sandbox");
        assert!(note.is_none());
        assert_eq!(sim_res.mounted_pack_ids(), vec!["sandbox"]);
        assert_eq!(
            settings.mods.root.as_ref().map(PackId::as_str),
            Some("sandbox")
        );
        assert_eq!(settings.mods.entries.len(), 1);
        assert!(!settings.mods.entries[0].enabled);
        assert_eq!(manager.root_label, "sandbox");
        // The sandbox is not the base: its saves are kept apart.
        assert_eq!(menu.save_store.dir(), game.root.join("saves/mods/sandbox"));

        let mut reloaded = game.settings();
        let (boot, _sim, _manager, _menu) = game.boot(&[], &mut reloaded);
        assert_eq!(ids(&boot.stack), vec!["sandbox"]);
    }

    #[test]
    fn apply_reports_session_only_when_settings_save_is_locked() {
        let game = Game::new("locked");
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        // A file from a newer version is never overwritten.
        fs::write(
            &game.settings_path,
            r#"{"format_version": 99, "mods": {"entries": [{"id": "addon_a", "enabled": false}]}, "game": {}}"#,
        )
        .unwrap();
        let mut settings = game.settings();
        let (_boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut settings);
        select(&mut manager, "addon_a");
        manager.toggle_selected();
        manager
            .apply_to_sim(&mut sim_res, &mut settings, &mut menu)
            .expect("the swap succeeds in memory");
        assert_eq!(sim_res.mounted_pack_ids(), vec!["base_sim", "addon_a"]);
        assert!(
            manager
                .status_message
                .contains("session-only: settings not saved"),
            "{}",
            manager.status_message
        );
        assert!(settings.dirty);
        assert!(
            fs::read_to_string(&game.settings_path)
                .unwrap()
                .contains("\"format_version\": 99")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_packs_dir_keeps_saved_entries_across_saves_and_rescan() {
        let game = Game::new("unreadable-packs");
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        game.pack("addon_b", PackKind::Overlay, &["base_sim"]);

        let saved_entries = vec![
            ModEntry {
                id: PackId::new("addon_b").unwrap(),
                enabled: false,
            },
            ModEntry {
                id: PackId::new("addon_a").unwrap(),
                enabled: true,
            },
        ];
        let mut settings = game.settings();
        settings.mods.entries = saved_entries.clone();
        settings.dirty = true;
        assert_eq!(save_problem(&settings.save_if_dirty()), None);
        assert!(game.settings_path.is_file());

        // Sanity check: before permissions change, boot mounts base_sim + addon_a.
        let mut sanity = game.settings();
        let (boot_ok, _, _, _) = game.boot(&[], &mut sanity);
        assert_eq!(ids(&boot_ok.stack), vec!["base_sim", "addon_a"]);

        // Make `packs/` unreadable (0o000).
        let guard = chmod_000(&game.dirs.packs_dir);
        if fs::read_dir(&game.dirs.packs_dir).is_ok() {
            // Privileged user (e.g. uid 0) ignores mode 000.
            return;
        }

        // 1. Boot with unreadable `packs/` boots default root and preserves entries.
        let mut locked_settings = game.settings();
        let (boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut locked_settings);
        assert_eq!(ids(&boot.stack), vec!["base_sim"]);
        assert_eq!(locked_settings.mods.entries, saved_entries);
        let notice = boot.notice.as_deref().unwrap_or("");
        assert!(
            notice.contains("could not be read")
                && notice.contains("kept until unreadable packs can be read")
                && !notice.contains("dropped"),
            "{notice}"
        );

        // 2. Saving an unrelated setting must not wipe `mods.entries` on disk.
        locked_settings.settings.audio.master_volume = 55;
        locked_settings.dirty = true;
        assert_eq!(save_problem(&locked_settings.save_if_dirty()), None);
        let persisted = game.settings();
        assert_eq!(persisted.mods.entries, saved_entries);
        assert_eq!(persisted.settings.audio.master_volume, 55);

        // 3. Mod manager retains draft entries and refuses `apply_to_sim` while unreadable.
        assert_eq!(manager.draft.entries, saved_entries);
        manager.rescan_preserving_draft();
        assert_eq!(manager.draft.entries, saved_entries);
        assert!(
            manager
                .preview_notes()
                .iter()
                .all(|n| !n.contains("dropped")),
            "{:?}",
            manager.preview_notes()
        );
        let err = manager
            .apply_to_sim(&mut sim_res, &mut locked_settings, &mut menu)
            .expect_err("apply should refuse while packs dir cannot be read");
        assert!(err.contains("could not be read"), "{err}");
        assert_eq!(game.settings().mods.entries, saved_entries);

        // 4. Restore permissions: reboot mounts base_sim + addon_a with addon_b still disabled.
        drop(guard);
        let mut restored = game.settings();
        let (boot_restored, _, _, _) = game.boot(&[], &mut restored);
        assert_eq!(ids(&boot_restored.stack), vec!["base_sim", "addon_a"]);
        assert_eq!(restored.mods.entries, saved_entries);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_mod_manifest_keeps_disabled_overlay_entry() {
        let game = Game::new("unreadable-manifest");
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        let addon_b_dir = game.pack("addon_b", PackKind::Overlay, &["base_sim"]);
        let addon_b_manifest = addon_b_dir.join(MANIFEST_FILE);

        let saved_entries = vec![
            ModEntry {
                id: PackId::new("addon_b").unwrap(),
                enabled: false,
            },
            ModEntry {
                id: PackId::new("addon_a").unwrap(),
                enabled: true,
            },
        ];
        let mut settings = game.settings();
        settings.mods.entries = saved_entries.clone();
        settings.dirty = true;
        assert_eq!(save_problem(&settings.save_if_dirty()), None);

        // Sanity check: before permissions change, boot mounts base_sim + addon_a (no conflict).
        let mut sanity = game.settings();
        let (boot_ok, _, _, _) = game.boot(&[], &mut sanity);
        assert_eq!(ids(&boot_ok.stack), vec!["base_sim", "addon_a"]);
        assert!(boot_ok.notice.is_none(), "{:?}", boot_ok.notice);

        // Make the disabled overlay's `mod.json` unreadable (0o000).
        let guard = chmod_000(&addon_b_manifest);
        if fs::read(&addon_b_manifest).is_ok() {
            return;
        }

        // 1. Boot isolates `addon_b`, keeps disabled entry in `settings.mods.entries`, and emits no contradiction.
        let mut locked_settings = game.settings();
        let (boot, mut sim_res, mut manager, mut menu) = game.boot(&[], &mut locked_settings);
        assert_eq!(ids(&boot.stack), vec!["base_sim", "addon_a"]);
        assert_eq!(locked_settings.mods.entries, saved_entries);
        let notice = boot.notice.as_deref().unwrap_or("");
        assert!(
            notice.contains("could not be read and was skipped")
                && notice.contains("kept until unreadable packs can be read")
                && !notice.contains("dropped"),
            "{notice}"
        );

        // 2. Saving an unrelated setting must not wipe `addon_b` or its disabled flag on disk.
        locked_settings.settings.audio.master_volume = 60;
        locked_settings.dirty = true;
        assert_eq!(save_problem(&locked_settings.save_if_dirty()), None);
        let persisted = game.settings();
        assert_eq!(persisted.mods.entries, saved_entries);
        assert_eq!(persisted.settings.audio.master_volume, 60);

        // 3. Mod manager retains draft entries and refuses `apply_to_sim` while manifest is unreadable.
        assert_eq!(manager.draft.entries, saved_entries);
        manager.rescan_preserving_draft();
        assert_eq!(manager.draft.entries, saved_entries);
        assert!(
            manager
                .preview_notes()
                .iter()
                .all(|n| !n.contains("dropped")),
            "{:?}",
            manager.preview_notes()
        );
        let err = manager
            .apply_to_sim(&mut sim_res, &mut locked_settings, &mut menu)
            .expect_err("apply should refuse while a manifest cannot be read");
        assert!(err.contains("could not be read"), "{err}");
        assert_eq!(game.settings().mods.entries, saved_entries);

        // 4. Restore permissions: `addon_b` remains disabled (no auto-enable, no conflict on /name).
        drop(guard);
        let mut restored = game.settings();
        let (boot_restored, _, _, _) = game.boot(&[], &mut restored);
        assert_eq!(ids(&boot_restored.stack), vec!["base_sim", "addon_a"]);
        assert_eq!(restored.mods.entries, saved_entries);
        assert!(boot_restored.notice.is_none(), "{:?}", boot_restored.notice);
    }

    /// A version 1 file listing `base_sim` as root and `addon_a`, so the
    /// installed `addon_b` is disabled by omission.
    #[cfg(unix)]
    const V1_SETTINGS: &str =
        r#"{"version": 1, "audio": {"master_volume": 30}, "pack_order": ["base_sim", "addon_a"]}"#;

    /// A game holding [`V1_SETTINGS`] and both overlays (which patch the
    /// same field, so enabling `addon_b` beside `addon_a` fails the mount),
    /// with its base in `vault/` so a test can lock the folder above it.
    #[cfg(unix)]
    fn legacy_game(tag: &str) -> Game {
        let mut game = Game::new(tag);
        let base_dir = game.root.join("vault/base");
        fs::create_dir_all(game.root.join("vault")).unwrap();
        fs::rename(&game.dirs.base_dir, &base_dir).unwrap();
        game.dirs.base_dir = base_dir;
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        game.pack("addon_b", PackKind::Overlay, &["base_sim"]);
        fs::write(&game.settings_path, V1_SETTINGS).unwrap();
        game
    }

    /// The `settings*` files in the game folder.
    #[cfg(unix)]
    fn settings_files(game: &Game) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&game.root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("settings"))
            .collect();
        names.sort();
        names
    }

    /// Starts `game` as `main` does, changes an option unrelated to packs
    /// and saves: the mounted packs, the saved mod list, the file's bytes
    /// and the settings files left beside it.
    #[cfg(unix)]
    fn start_edit_and_save(game: &Game) -> (Vec<String>, Vec<ModEntry>, String, Vec<String>) {
        let mut settings = game.settings();
        let (boot, _, _, _) = game.boot(&[], &mut settings);
        settings.settings.audio.master_volume = 55;
        settings.dirty = true;
        assert_eq!(save_problem(&settings.save_if_dirty()), None);
        (
            ids(&boot.stack),
            game.settings().mods.entries,
            fs::read_to_string(&game.settings_path).unwrap(),
            settings_files(game),
        )
    }

    /// One way a startup scan misses a pack: what to lock, the place the
    /// scan reports, and what the session still mounts.
    #[cfg(unix)]
    struct Unreadable {
        name: &'static str,
        /// Locks the place; `None` when this user reads it anyway (uid 0).
        lock: fn(&Game) -> Option<Undo>,
        reported: fn(&Game) -> PathBuf,
        mounts: Option<&'static [&'static str]>,
    }

    #[cfg(unix)]
    fn unless_readable(undo: Undo, probe: &Path) -> Option<Undo> {
        fs::metadata(probe).is_err().then_some(undo)
    }

    /// Move the pack out of reach, then restore it at the link target.
    #[cfg(unix)]
    fn dangling_pack_link(game: &Game, link: &Path) -> Undo {
        let target = game.root.join("mounted-pack");
        let away = game.root.join("away");
        fs::rename(link, &away).unwrap();
        std::os::unix::fs::symlink(&target, link).unwrap();
        Undo(Some(Box::new(move || {
            fs::rename(away, target).unwrap();
        })))
    }

    #[test]
    fn a_fresh_install_keeps_packs_that_return_during_startup_disabled() {
        let game = Game::new("fresh-rescan");
        let mut settings = game.settings();
        // The resolver scans again after settings have supplied any extra paths.
        game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        let (boot, _, manager, _) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), ["base_sim"]);
        assert!(manager.enabled_ids().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_gap_first_seen_at_boot_keeps_the_initial_list_in_memory() {
        for damaged in [false, true] {
            let game = Game::new("fresh-gap-at-boot");
            if damaged {
                fs::write(&game.settings_path, b"broken").unwrap();
            }
            let mut settings = game.settings();
            let addon = game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
            let missing = dangling_pack_link(&game, &addon);
            let (boot, _, _, _) = game.boot(&[], &mut settings);
            assert_eq!(ids(&boot.stack), ["base_sim"]);
            settings.settings.audio.master_volume = 55;
            settings.dirty = true;
            assert!(matches!(settings.save_if_dirty(), SaveOutcome::Locked(_)));
            assert!(settings.dirty);
            assert!(!game.settings_path.exists());
            let notice = settings.load_notice().unwrap();
            assert!(notice.contains("could not read"), "{notice}");
            assert!(
                settings
                    .persistence_notice()
                    .unwrap()
                    .contains("will not be saved")
            );
            if damaged {
                assert!(notice.contains("damaged"), "{notice}");
                assert_eq!(
                    fs::read(game.root.join("settings.json.damaged")).unwrap(),
                    b"broken"
                );
            }
            drop(missing);
            let (mounted, entries, _, _) = start_edit_and_save(&game);
            assert_eq!(mounted, ["base_sim"]);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].id.as_str(), "addon_a");
            assert!(!entries[0].enabled);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_install_waits_for_a_complete_pack_scan() {
        let game = Game::new("fresh-incomplete");
        let addon = game.pack("addon_a", PackKind::Overlay, &["base_sim"]);
        game.pack("addon_b", PackKind::Overlay, &["base_sim"]);
        let missing = dangling_pack_link(&game, &addon);
        let mut settings = game.settings();
        let (boot, _, _, _) = game.boot(&[], &mut settings);
        assert_eq!(ids(&boot.stack), ["base_sim"]);
        settings.settings.audio.master_volume = 55;
        settings.dirty = true;
        let outcome = settings.save_if_dirty();
        let files = settings_files(&game);

        drop(missing);
        let (mounted, entries, _, saved) = start_edit_and_save(&game);
        assert_eq!(mounted, ["base_sim"]);
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.id.as_str(), e.enabled))
                .collect::<Vec<_>>(),
            [("addon_a", false), ("addon_b", false)]
        );
        assert_eq!(saved, ["settings.json"]);
        assert!(matches!(outcome, SaveOutcome::Locked(_)), "{outcome:?}");
        assert!(files.is_empty());
        assert!(settings.dirty);
        assert_eq!(settings.settings.audio.master_volume, 55);
        assert!(
            settings
                .persistence_notice()
                .unwrap()
                .contains("could not read")
        );

        // An overlay installed after that first complete save is genuinely new.
        game.pack("addon_c", PackKind::Overlay, &["base_sim"]);
        let (mounted, _, _, _) = start_edit_and_save(&game);
        assert_eq!(mounted, ["base_sim", "addon_c"]);
    }

    /// A version 1 file upgraded while a scan misses a pack keeps its bytes
    /// through an unrelated settings change, and once every place reads
    /// again it upgrades to exactly what an upgrade with every pack writes:
    /// `addon_b` stays listed and disabled instead of coming back as a new
    /// pack, enabled.
    #[cfg(unix)]
    #[test]
    fn a_version_1_file_waits_for_a_complete_pack_scan() {
        let cases = [
            Unreadable {
                name: "a 000 pack folder",
                lock: |game| {
                    let dir = game.dirs.packs_dir.join("addon_b");
                    unless_readable(chmod_000(&dir), &dir.join(MANIFEST_FILE))
                },
                reported: |game| game.dirs.packs_dir.join("addon_b"),
                mounts: Some(&["base_sim", "addon_a"]),
            },
            Unreadable {
                name: "a 000 mod.json",
                lock: |game| {
                    let manifest = game.dirs.packs_dir.join("addon_b").join(MANIFEST_FILE);
                    let undo = chmod_000(&manifest);
                    fs::read(&manifest).is_err().then_some(undo)
                },
                reported: |game| game.dirs.packs_dir.join("addon_b"),
                mounts: Some(&["base_sim", "addon_a"]),
            },
            Unreadable {
                // Its id is unknown, so the scan cannot be complete.
                name: "a pack symlink whose target is gone",
                lock: |game| {
                    Some(dangling_pack_link(
                        game,
                        &game.dirs.packs_dir.join("addon_b"),
                    ))
                },
                reported: |game| game.dirs.packs_dir.join("addon_b"),
                mounts: Some(&["base_sim", "addon_a"]),
            },
            Unreadable {
                name: "a named root symlink whose target is gone",
                lock: |game| Some(dangling_pack_link(game, &game.dirs.base_dir)),
                reported: |game| game.dirs.base_dir.clone(),
                mounts: None,
            },
            Unreadable {
                name: "a dangling packs folder link",
                lock: |game| Some(dangling_pack_link(game, &game.dirs.packs_dir)),
                reported: |game| game.dirs.packs_dir.clone(),
                mounts: Some(&["base_sim"]),
            },
            Unreadable {
                name: "a named root behind a dangling parent link",
                lock: |game| Some(dangling_pack_link(game, &game.root.join("vault"))),
                reported: |game| game.dirs.base_dir.clone(),
                mounts: None,
            },
            Unreadable {
                name: "a root behind a 000 folder",
                lock: |game| {
                    let vault = game.root.join("vault");
                    unless_readable(chmod_000(&vault), &game.dirs.base_dir)
                },
                reported: |game| game.dirs.base_dir.clone(),
                mounts: None,
            },
        ];

        let direct = legacy_game("legacy-direct");
        let expected = start_edit_and_save(&direct);
        assert_eq!(expected.0, ["base_sim", "addon_a"]);
        let disabled = expected.1.iter().map(|e| (e.id.as_str(), e.enabled));
        assert_eq!(
            disabled.collect::<Vec<_>>(),
            [("addon_a", true), ("addon_b", false)]
        );
        assert_eq!(expected.3, ["settings.json", "settings.json.v1.bak"]);

        let mut ran = 0;
        for case in &cases {
            let game = legacy_game("legacy-incomplete");
            let Some(undo) = (case.lock)(&game) else {
                continue;
            };
            ran += 1;
            let name = case.name;
            let mut settings = game.settings();
            let notice = settings.persistence_notice().unwrap_or_default();
            let scan = game.dirs.scan();
            let reported = (case.reported)(&game).display().to_string();
            assert!(
                scan.invalid().iter().any(|pack| pack.source == reported),
                "{name}: {reported}"
            );
            let reason = scan.incomplete().expect("unreadable pack");
            assert!(notice.contains(&reason), "{name}: {notice}");
            let (boot, _, _, _) = game.boot(&[], &mut settings);
            if let Some(mounts) = case.mounts {
                assert_eq!(ids(&boot.stack), mounts, "{name}");
            }
            settings.settings.audio.master_volume = 55;
            settings.dirty = true;
            let outcome = settings.save_if_dirty();
            assert!(
                matches!(outcome, SaveOutcome::Locked(_)),
                "{name}: {outcome:?}"
            );
            assert!(settings.dirty, "{name}: the change stays pending");
            assert_eq!(
                fs::read_to_string(&game.settings_path).unwrap(),
                V1_SETTINGS,
                "{name}"
            );
            assert_eq!(settings_files(&game), ["settings.json"], "{name}");

            drop(undo);
            assert_eq!(start_edit_and_save(&game), expected, "{name}");
        }
        assert!(ran >= 4, "all four symlink cases run as any user");
    }

    /// A missing root or packs folder, a malformed `mod.json` and a
    /// `mod.json` symlink leave nothing unread, so a version 1 file
    /// upgrades and saves as usual.
    #[cfg(unix)]
    #[test]
    fn a_version_1_file_upgrades_past_missing_roots_and_broken_packs() {
        type Change = fn(&Game);
        let cases: [(&str, Change); 4] = [
            ("no base yet", |game| {
                fs::remove_dir_all(&game.dirs.base_dir).unwrap()
            }),
            ("no packs folder", |game| {
                fs::remove_dir_all(&game.dirs.packs_dir).unwrap()
            }),
            ("a malformed mod.json", |game| {
                let dir = game.dirs.packs_dir.join("broken");
                fs::create_dir_all(&dir).unwrap();
                fs::write(dir.join(MANIFEST_FILE), "{broken json").unwrap();
            }),
            ("a dangling mod.json symlink", |game| {
                let dir = game.dirs.packs_dir.join("linked");
                fs::create_dir_all(&dir).unwrap();
                std::os::unix::fs::symlink(game.root.join("gone.json"), dir.join(MANIFEST_FILE))
                    .unwrap();
            }),
        ];
        for (name, change) in cases {
            let game = legacy_game("legacy-complete");
            change(&game);
            let mut settings = game.settings();
            let notice = settings.load_notice().unwrap_or_default();
            assert!(
                notice.contains("upgraded from version 1") && !notice.contains("could not read"),
                "{name}: {notice}"
            );
            settings.settings.audio.master_volume = 55;
            settings.dirty = true;
            assert_eq!(save_problem(&settings.save_if_dirty()), None, "{name}");
            let saved: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&game.settings_path).unwrap()).unwrap();
            assert_eq!(saved["format_version"], 2, "{name}");
            assert_eq!(saved["game"]["audio"]["master_volume"], 55, "{name}");
        }
    }
}
