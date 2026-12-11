use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::Resource;
use pendulum_core::{ContentStack, DiagnosticSeverity, ValidationReport, WorldSim, validate_packs};
use pendulum_schema::PackManifest;

use crate::launcher;
use crate::settings_store::SettingsState;
use crate::world::{SimResource, mount_sim};

/// Metadata for a content pack directory discovered from disk or active mounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPack {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub replaces_base: bool,
    pub dependencies: Vec<String>,
    pub dir: PathBuf,
}

/// Ordered mod entry managed by the in-game Load-Order Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    pub pack: DiscoveredPack,
    pub enabled: bool,
}

/// Runtime state for discovering, reordering, toggling, validating, and applying content packs.
#[derive(Resource, Debug, Clone)]
pub struct ModManagerState {
    pub open: bool,
    pub packs_dir: PathBuf,
    pub base_dir: PathBuf,
    pub sandbox_dir: PathBuf,
    pub entries: Vec<ModEntry>,
    pub selected_row: usize,
    pub dirty: bool,
    pub status_message: String,
    pub last_error: Option<String>,
    suppress_other_inputs_this_frame: bool,
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn inspect_pack_dir(dir: &Path) -> Option<DiscoveredPack> {
    let manifest_path = dir.join("pack.json");
    let text = fs::read_to_string(manifest_path).ok()?;
    let manifest = serde_json::from_str::<PackManifest>(&text).ok()?;
    Some(DiscoveredPack {
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        author: manifest.author,
        description: manifest.description,
        replaces_base: manifest.replaces_base,
        dependencies: manifest.dependencies,
        dir: dir.to_path_buf(),
    })
}

/// Scans `packs_dir` subdirectories and `extra_dirs` for valid `pack.json` manifests.
pub fn discover_packs(packs_dir: &Path, extra_dirs: &[PathBuf]) -> Vec<DiscoveredPack> {
    let mut candidate_dirs: Vec<PathBuf> = extra_dirs.to_vec();
    if let Ok(read_dir) = fs::read_dir(packs_dir) {
        let mut subdirs: Vec<PathBuf> = read_dir
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        subdirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()).then_with(|| a.cmp(b)));
        candidate_dirs.extend(subdirs);
    }

    let mut seen_paths = BTreeSet::new();
    let mut seen_ids = BTreeSet::new();
    let mut found = Vec::new();
    for dir in candidate_dirs {
        let canonical = canonical_or_owned(&dir);
        if !seen_paths.insert(canonical) {
            continue;
        }
        let Some(pack) = inspect_pack_dir(&dir) else {
            continue;
        };
        if !seen_ids.insert(pack.id.clone()) {
            continue;
        }
        found.push(pack);
    }
    found
}

/// Resolves persisted pack IDs or directory paths into ordered pack directories.
pub fn resolve_saved_pack_order(
    saved_entries: &[String],
    discovered: &[DiscoveredPack],
) -> Result<Vec<PathBuf>, String> {
    if saved_entries.is_empty() {
        return Err("Saved pack order is empty.".to_string());
    }
    let mut seen_entries = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    let mut resolved = Vec::with_capacity(saved_entries.len());
    for entry in saved_entries {
        if !seen_entries.insert(entry.as_str()) {
            return Err(format!("Saved pack order repeats pack '{entry}'."));
        }
        let path = if let Some(pack) = discovered.iter().find(|p| p.id == *entry) {
            pack.dir.clone()
        } else {
            let candidate = PathBuf::from(entry);
            if inspect_pack_dir(&candidate).is_some() {
                candidate
            } else {
                return Err(format!("Saved pack '{entry}' was not found on disk."));
            }
        };
        if !seen_paths.insert(canonical_or_owned(&path)) {
            return Err(format!(
                "Saved pack order repeats pack root '{}'.",
                path.display()
            ));
        }
        resolved.push(path);
    }
    Ok(resolved)
}

/// Startup mount outcome paired with launcher-visibility and recovery flags.
pub struct StartupBoot {
    pub stack: ContentStack,
    pub sim: WorldSim,
    pub open_launcher: bool,
    pub notice: Option<String>,
    pub base_corrupt: bool,
}

/// Boots either explicit CLI packs, saved `settings.pack_order`, or default base/sandbox fallback.
pub fn boot_with_settings_or_fallback(
    explicit_packs: &[PathBuf],
    packs_dir: &Path,
    base_dir: &Path,
    sandbox_dir: &Path,
    saved_pack_order: &[String],
    has_saved_settings: bool,
) -> Result<StartupBoot, String> {
    if !explicit_packs.is_empty() || !has_saved_settings {
        let (stack, sim, open_launcher, notice) =
            launcher::boot_startup_sim(explicit_packs, base_dir, sandbox_dir)?;
        let base_corrupt = notice.is_some();
        return Ok(StartupBoot {
            stack,
            sim,
            open_launcher,
            notice,
            base_corrupt,
        });
    }

    let extra = [base_dir.to_path_buf(), sandbox_dir.to_path_buf()];
    let discovered = discover_packs(packs_dir, &extra);
    let saved_attempt =
        resolve_saved_pack_order(saved_pack_order, &discovered).and_then(|dirs| mount_sim(&dirs));

    match saved_attempt {
        Ok((stack, sim)) => {
            let open_launcher = stack.packs().len() == 1
                && canonical_or_owned(&stack.packs()[0].root) == canonical_or_owned(sandbox_dir)
                && !launcher::has_bootable_manifest(base_dir);
            Ok(StartupBoot {
                stack,
                sim,
                open_launcher,
                notice: None,
                base_corrupt: false,
            })
        }
        Err(saved_err) => {
            let (stack, sim, _open_launcher, fallback_notice) =
                launcher::boot_startup_sim(&[], base_dir, sandbox_dir)?;
            let base_corrupt = fallback_notice.is_some();
            let prefix = format!(
                "Saved mod order ({}) failed to load ({saved_err}); restored fallback pack.",
                saved_pack_order.join(", ")
            );
            let notice = match fallback_notice {
                Some(extra_notice) => format!("{prefix} {extra_notice}"),
                None => prefix,
            };
            Ok(StartupBoot {
                stack,
                sim,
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

impl ModManagerState {
    pub fn new(
        packs_dir: PathBuf,
        base_dir: PathBuf,
        sandbox_dir: PathBuf,
        active_dirs: &[PathBuf],
    ) -> Self {
        let mut state = Self {
            open: false,
            packs_dir,
            base_dir,
            sandbox_dir,
            entries: Vec::new(),
            selected_row: 0,
            dirty: false,
            status_message: String::new(),
            last_error: None,
            suppress_other_inputs_this_frame: false,
        };
        state.sync_from_mounted(active_dirs);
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

    /// Rebuilds the list cleanly around the currently mounted pack order (clearing unsaved edits).
    pub fn sync_from_mounted(&mut self, active_dirs: &[PathBuf]) {
        let mut extras = active_dirs.to_vec();
        extras.push(self.base_dir.clone());
        extras.push(self.sandbox_dir.clone());
        let discovered = discover_packs(&self.packs_dir, &extras);

        let mut remaining = discovered;
        let mut entries = Vec::with_capacity(remaining.len());

        for dir in active_dirs {
            let target = canonical_or_owned(dir);
            if let Some(pos) = remaining
                .iter()
                .position(|pack| canonical_or_owned(&pack.dir) == target)
            {
                entries.push(ModEntry {
                    pack: remaining.remove(pos),
                    enabled: true,
                });
            }
        }
        for pack in remaining {
            entries.push(ModEntry {
                pack,
                enabled: false,
            });
        }

        self.entries = entries;
        self.clamp_selection();
        self.dirty = false;
        self.last_error = None;
        self.status_message = format!(
            "Loaded {} pack(s); {} discovered under '{}'.",
            self.enabled_count(),
            self.entries.len(),
            self.packs_dir.display()
        );
    }

    /// Re-scans disk while keeping unsaved toggle/reorder edits for packs still present.
    pub fn rescan_preserving_draft(&mut self, active_dirs: &[PathBuf]) {
        let mut extras = active_dirs.to_vec();
        extras.push(self.base_dir.clone());
        extras.push(self.sandbox_dir.clone());
        let discovered = discover_packs(&self.packs_dir, &extras);

        let mut remaining = discovered;
        let mut next_entries = Vec::with_capacity(remaining.len());

        for old in &self.entries {
            if let Some(pos) = remaining.iter().position(|pack| pack.id == old.pack.id) {
                next_entries.push(ModEntry {
                    pack: remaining.remove(pos),
                    enabled: old.enabled,
                });
            }
        }
        for pack in remaining {
            next_entries.push(ModEntry {
                pack,
                enabled: false,
            });
        }

        self.entries = next_entries;
        self.clamp_selection();
        self.last_error = None;
        self.status_message = format!(
            "Rescanned '{}': {} pack(s) available ({} enabled).",
            self.packs_dir.display(),
            self.entries.len(),
            self.enabled_count()
        );
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.entries.len();
        if len == 0 {
            self.selected_row = 0;
            return;
        }
        self.selected_row = (self.selected_row as isize + delta).rem_euclid(len as isize) as usize;
    }

    pub fn toggle_selected(&mut self) {
        let Some(entry) = self.entries.get_mut(self.selected_row) else {
            return;
        };
        entry.enabled = !entry.enabled;
        let state_label = if entry.enabled { "Enabled" } else { "Disabled" };
        let id = entry.pack.id.clone();
        self.dirty = true;
        self.last_error = None;
        self.status_message = format!("{state_label} '{id}'. Press [A] to validate & apply.");
    }

    pub fn move_selected_order(&mut self, delta: isize) {
        let len = self.entries.len();
        if len < 2 || self.selected_row >= len {
            return;
        }
        let target = self.selected_row as isize + delta;
        if target < 0 || target >= len as isize {
            return;
        }
        let target = target as usize;
        self.entries.swap(self.selected_row, target);
        self.selected_row = target;
        self.dirty = true;
        self.last_error = None;
        self.status_message = format!(
            "Moved '{}' to slot {}. Press [A] to validate & apply.",
            self.entries[self.selected_row].pack.id,
            self.selected_row + 1
        );
    }

    pub fn enabled_dirs(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.pack.dir.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn enabled_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.pack.id.clone())
            .collect()
    }

    pub fn enabled_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.enabled).count()
    }

    /// Computes live load-order advisories (`replaces_base` shadows, unmet dependencies) before applying.
    pub fn preview_notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let mut mounted_ids: Vec<&str> = Vec::new();
        for entry in self.entries.iter().filter(|e| e.enabled) {
            if entry.pack.replaces_base && !mounted_ids.is_empty() {
                notes.push(format!(
                    "Note: '{}' has replaces_base=true and clears earlier pack(s): {}.",
                    entry.pack.id,
                    mounted_ids.join(", ")
                ));
                mounted_ids.clear();
            }
            for dep in &entry.pack.dependencies {
                if !mounted_ids.contains(&dep.as_str()) {
                    notes.push(format!(
                        "Dependency order issue: '{}' requires '{}' earlier in load order.",
                        entry.pack.id, dep
                    ));
                }
            }
            mounted_ids.push(entry.pack.id.as_str());
        }
        if mounted_ids.is_empty() {
            notes.push("Warning: at least one pack must remain enabled.".to_string());
        }
        notes
    }

    fn persistable_pack_order(&self, stack: &ContentStack) -> Option<Vec<String>> {
        let standard = discover_packs(
            &self.packs_dir,
            &[self.base_dir.clone(), self.sandbox_dir.clone()],
        );
        let mut out = Vec::with_capacity(stack.packs().len());
        for pack in stack.packs() {
            let canon = canonical_or_owned(&pack.root);
            let matches_standard = standard
                .iter()
                .find(|p| p.id == pack.manifest.id)
                .is_some_and(|p| canonical_or_owned(&p.dir) == canon);
            if matches_standard {
                out.push(pack.manifest.id.clone());
            } else {
                let path_str = canon.to_str()?;
                out.push(path_str.to_string());
            }
        }
        Some(out)
    }

    /// Validates, mounts, and activates the enabled load order; rolls back cleanly on any failure.
    pub fn apply_to_sim(
        &mut self,
        sim_res: &mut SimResource,
        settings: &mut SettingsState,
    ) -> Result<(), String> {
        let pack_dirs = self.enabled_dirs();
        if pack_dirs.is_empty() {
            let msg = "Cannot apply empty load order: enable at least one pack.".to_string();
            self.last_error = Some(msg.clone());
            self.status_message = msg.clone();
            return Err(msg);
        }

        let report = validate_packs(&pack_dirs);
        if !report.is_ok() {
            let msg = summarize_report_failure(&report);
            self.last_error = Some(msg.clone());
            self.status_message = format!("{msg} Active game was kept unchanged.");
            return Err(msg);
        }

        let fail_mount = |state: &mut Self, err: String| -> String {
            let msg = format!("Failed to mount load order: {err}");
            state.last_error = Some(msg.clone());
            state.status_message = format!("{msg} Active game was kept unchanged.");
            msg
        };

        let stack =
            ContentStack::mount(&pack_dirs).map_err(|err| fail_mount(self, err.to_string()))?;

        let effective_dirs: Vec<PathBuf> = stack
            .packs()
            .iter()
            .map(|pack| canonical_or_owned(&pack.root))
            .collect();
        let current_dirs: Vec<PathBuf> = sim_res
            .mounted_pack_dirs()
            .iter()
            .map(|dir| canonical_or_owned(dir))
            .collect();

        if effective_dirs == current_dirs {
            let mounted_ids = sim_res.mounted_pack_ids();
            let mounted_dirs = sim_res.mounted_pack_dirs();
            let mut status = format!(
                "Load order unchanged [{}]; kept active session.",
                mounted_ids.join(" -> ")
            );
            if let Some(order) = self.persistable_pack_order(&sim_res.stack) {
                if settings.settings.pack_order != order {
                    settings.settings.pack_order = order;
                    settings.dirty = true;
                    if let Some(err) = settings.save_if_dirty().error() {
                        status.push_str(&format!(" (session-only: settings not saved: {err})"));
                    }
                }
            } else {
                status.push_str(" (session-only: non-UTF-8 pack path not saved)");
            }
            self.sync_from_mounted(&mounted_dirs);
            self.open = false;
            self.status_message = status;
            return Ok(());
        }

        let db = stack
            .load_database()
            .map_err(|err| fail_mount(self, err.to_string()))?;
        let sim = WorldSim::new(db).map_err(|err| fail_mount(self, err.to_string()))?;

        sim_res.apply_pack_swap(stack, sim);
        let mounted_ids = sim_res.mounted_pack_ids();
        let mounted_dirs = sim_res.mounted_pack_dirs();
        let saved_note = if let Some(order) = self.persistable_pack_order(&sim_res.stack) {
            settings.settings.pack_order = order;
            settings.dirty = true;
            match settings.save_if_dirty().error() {
                Some(err) => format!(" (session-only: settings not saved: {err})"),
                None => String::new(),
            }
        } else {
            " (session-only: non-UTF-8 pack path not saved)".to_string()
        };

        self.sync_from_mounted(&mounted_dirs);
        self.open = false;
        let warnings = report.warning_count();
        self.status_message = if warnings > 0 {
            format!(
                "Applied {} pack(s) [{}] with {warnings} warning(s).{saved_note}",
                mounted_ids.len(),
                mounted_ids.join(" -> ")
            )
        } else {
            format!(
                "Applied {} pack(s) [{}].{saved_note}",
                mounted_ids.len(),
                mounted_ids.join(" -> ")
            )
        };
        Ok(())
    }

    fn clamp_selection(&mut self) {
        if self.entries.is_empty() {
            self.selected_row = 0;
        } else if self.selected_row >= self.entries.len() {
            self.selected_row = self.entries.len() - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_schema::{MapDef, MapKind, MapSpawn};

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

    fn write_pack(dir: &Path, id: &str, replaces_base: bool, dependencies: Vec<&str>, entry: bool) {
        fs::create_dir_all(dir.join("maps")).unwrap();
        let manifest = PackManifest {
            id: id.to_string(),
            name: format!("Pack {id}"),
            version: "0.1.0".to_string(),
            author: "Tester".to_string(),
            description: String::new(),
            schema_version: 1,
            replaces_base,
            dependencies: dependencies.into_iter().map(str::to_string).collect(),
            entry_map: entry.then(|| "room".to_string()),
            entry_spawn: entry.then(|| "start".to_string()),
        };
        fs::write(
            dir.join("pack.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        if entry {
            let map = MapDef {
                id: "room".to_string(),
                name: format!("Room {id}"),
                width: 2,
                height: 2,
                tile_size: 16,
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
                layers: Vec::new(),
                collision: vec![false; 4],
                spawns: vec![MapSpawn {
                    id: "start".to_string(),
                    tile_x: 0,
                    tile_y: 0,
                    facing: "down".to_string(),
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            };
            fs::write(
                dir.join("maps/room.json"),
                serde_json::to_string_pretty(&map).unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn discovers_packs_deduplicates_paths_and_reorders_entries() {
        let root = temp_dir("discover");
        let packs_dir = root.join("packs");
        let base_dir = packs_dir.join("base_sim");
        let sandbox_dir = packs_dir.join("sandbox");
        let addon_dir = packs_dir.join("addon_a");
        write_pack(&base_dir, "base_sim", false, vec![], true);
        write_pack(&sandbox_dir, "sandbox", false, vec![], true);
        write_pack(&addon_dir, "addon_a", false, vec!["base_sim"], false);

        let discovered = discover_packs(&packs_dir, std::slice::from_ref(&base_dir));
        assert_eq!(discovered.len(), 3);
        assert_eq!(discovered[0].id, "base_sim");

        let mut mgr = ModManagerState::new(
            packs_dir.clone(),
            base_dir.clone(),
            sandbox_dir.clone(),
            std::slice::from_ref(&base_dir),
        );
        assert_eq!(mgr.enabled_ids(), vec!["base_sim"]);

        // Select addon_a and enable + move before base_sim, verify advisory triggers.
        let addon_idx = mgr
            .entries
            .iter()
            .position(|e| e.pack.id == "addon_a")
            .unwrap();
        mgr.selected_row = addon_idx;
        mgr.toggle_selected();
        assert_eq!(mgr.enabled_ids(), vec!["base_sim", "addon_a"]);
        assert!(mgr.preview_notes().is_empty());

        mgr.move_selected_order(-1);
        mgr.move_selected_order(-1);
        assert_eq!(mgr.selected_row, 0);
        assert_eq!(mgr.enabled_ids(), vec!["addon_a", "base_sim"]);
        assert!(
            mgr.preview_notes()
                .iter()
                .any(|note| note.contains("requires 'base_sim' earlier"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_rejects_broken_load_order_and_persists_valid_stack() {
        let root = temp_dir("apply");
        let packs_dir = root.join("packs");
        let base_dir = packs_dir.join("base_sim");
        let sandbox_dir = packs_dir.join("sandbox");
        let addon_dir = packs_dir.join("addon_a");
        let settings_path = root.join("settings.json");

        write_pack(&sandbox_dir, "sandbox", false, vec![], true);
        write_pack(&base_dir, "base_sim", false, vec![], true);
        write_pack(&addon_dir, "addon_a", false, vec!["missing_dep"], false);

        let (stack, sim) = mount_sim(std::slice::from_ref(&sandbox_dir)).unwrap();
        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut settings = SettingsState::load_or_default(&settings_path);

        let mut mgr = ModManagerState::new(
            packs_dir.clone(),
            base_dir.clone(),
            sandbox_dir.clone(),
            std::slice::from_ref(&sandbox_dir),
        );
        let addon_idx = mgr
            .entries
            .iter()
            .position(|e| e.pack.id == "addon_a")
            .unwrap();
        mgr.selected_row = addon_idx;
        mgr.toggle_selected();

        // Applying addon_a with missing dependency fails and preserves sim_res and settings.
        let err = mgr.apply_to_sim(&mut sim_res, &mut settings).unwrap_err();
        assert!(err.contains("missing_dep"));
        assert_eq!(sim_res.pack_generation, 0);
        assert_eq!(sim_res.mounted_pack_ids(), vec!["sandbox"]);
        assert!(!settings_path.exists());

        // Fix addon_a dependency to point to base_sim, enable base_sim, apply cleanly.
        write_pack(&addon_dir, "addon_a", false, vec!["base_sim"], false);
        mgr.rescan_preserving_draft(&sim_res.mounted_pack_dirs());
        for entry in &mut mgr.entries {
            entry.enabled = matches!(entry.pack.id.as_str(), "base_sim" | "addon_a");
        }
        // Order: base_sim first, addon_a second.
        mgr.entries.sort_by_key(|e| match e.pack.id.as_str() {
            "base_sim" => 0,
            "addon_a" => 1,
            _ => 2,
        });

        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("valid stack applies cleanly");
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(sim_res.mounted_pack_ids(), vec!["base_sim", "addon_a"]);
        assert_eq!(settings.settings.pack_order, vec!["base_sim", "addon_a"]);
        assert!(settings_path.is_file());

        // Rebooting with saved settings restores [base_sim, addon_a].
        let reloaded = SettingsState::load_or_default(&settings_path);
        let boot = boot_with_settings_or_fallback(
            &[],
            &packs_dir,
            &base_dir,
            &sandbox_dir,
            &reloaded.settings.pack_order,
            true,
        )
        .unwrap();
        assert!(!boot.open_launcher);
        assert!(boot.notice.is_none());
        assert!(!boot.base_corrupt);
        let ids: Vec<String> = boot
            .stack
            .packs()
            .iter()
            .map(|p| p.manifest.id.clone())
            .collect();
        assert_eq!(ids, vec!["base_sim", "addon_a"]);

        // If addon_a vanishes from disk, startup falls back cleanly with a recovery notice.
        fs::remove_dir_all(&addon_dir).unwrap();
        let fallback_boot = boot_with_settings_or_fallback(
            &[],
            &packs_dir,
            &base_dir,
            &sandbox_dir,
            &reloaded.settings.pack_order,
            true,
        )
        .unwrap();
        assert_eq!(fallback_boot.stack.packs()[0].manifest.id, "base_sim");
        assert!(fallback_boot.open_launcher);
        assert!(!fallback_boot.base_corrupt);
        assert!(
            fallback_boot
                .notice
                .expect("recovery notice")
                .contains("addon_a")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_skips_swap_when_effective_load_order_is_unchanged() {
        let root = temp_dir("unchanged");
        let packs_dir = root.join("packs");
        let base_dir = root.join("base");
        let sandbox_dir = packs_dir.join("sandbox");
        let tc_dir = packs_dir.join("tc_pack");
        let settings_path = root.join("settings.json");

        write_pack(&sandbox_dir, "sandbox", false, vec![], true);
        write_pack(&tc_dir, "tc_pack", true, vec![], true);

        let (stack, mut sim) = mount_sim(std::slice::from_ref(&tc_dir)).unwrap();
        let mut save = sim.to_save_data();
        save.gold = 555;
        save.flags.insert("flag.kept".to_string(), true);
        sim.restore_save(&save).unwrap();

        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut settings = SettingsState::load_or_default(&settings_path);
        settings.settings.pack_order = vec!["tc_pack".to_string()];

        let mut mgr = ModManagerState::new(
            packs_dir.clone(),
            base_dir,
            sandbox_dir,
            std::slice::from_ref(&tc_dir),
        );
        mgr.open = true;

        // Pressing Apply without changing the load order preserves the live session.
        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("unchanged apply succeeds");
        assert_eq!(sim_res.pack_generation, 0);
        assert_eq!(sim_res.sim.gold(), 555);
        assert!(sim_res.sim.flag("flag.kept"));
        assert!(!mgr.open);
        assert!(mgr.status_message.contains("unchanged"));
        assert!(!settings_path.exists());

        // Enabling a pack before a replaces_base pack resolves to the exact same stack and also skips swap.
        mgr.open = true;
        let sandbox_idx = mgr
            .entries
            .iter()
            .position(|e| e.pack.id == "sandbox")
            .unwrap();
        mgr.selected_row = sandbox_idx;
        mgr.toggle_selected();
        mgr.move_selected_order(-1);
        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("shadowed unchanged apply succeeds");
        assert_eq!(sim_res.pack_generation, 0);
        assert_eq!(sim_res.sim.gold(), 555);
        assert!(sim_res.sim.flag("flag.kept"));
        assert_eq!(mgr.enabled_ids(), vec!["tc_pack"]);
        assert!(mgr.status_message.contains("unchanged"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_and_reboots_external_cli_pack_outside_packs_dir() {
        let root = temp_dir("external-cli");
        let packs_dir = root.join("packs");
        let base_dir = root.join("base");
        let sandbox_dir = packs_dir.join("sandbox");
        let external_addon = root.join("external/cli_addon");
        let external_sandbox = root.join("external/sandbox_override");
        let settings_path = root.join("settings.json");

        write_pack(&sandbox_dir, "sandbox", false, vec![], true);
        write_pack(&external_addon, "cli_addon", false, vec!["sandbox"], false);
        write_pack(&external_sandbox, "sandbox", true, vec![], true);

        let (stack, sim) = mount_sim(std::slice::from_ref(&sandbox_dir)).unwrap();
        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut settings = SettingsState::load_or_default(&settings_path);

        let mounted_with_cli = vec![sandbox_dir.clone(), external_addon.clone()];
        let mut mgr = ModManagerState::new(
            packs_dir.clone(),
            base_dir.clone(),
            sandbox_dir.clone(),
            &mounted_with_cli,
        );
        // Apply swap from [sandbox] to [sandbox, external/cli_addon], then repeat unchanged.
        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("apply external addon cleanly");
        assert_eq!(sim_res.pack_generation, 1);
        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("unchanged re-apply preserves generation");
        assert_eq!(sim_res.pack_generation, 1);

        let expected_addon_path = canonical_or_owned(&external_addon)
            .to_str()
            .expect("utf-8 temp path")
            .to_string();
        assert_eq!(
            settings.settings.pack_order,
            vec!["sandbox".to_string(), expected_addon_path]
        );

        let reloaded = SettingsState::load_or_default(&settings_path);
        let boot = boot_with_settings_or_fallback(
            &[],
            &packs_dir,
            &base_dir,
            &sandbox_dir,
            &reloaded.settings.pack_order,
            true,
        )
        .expect("reboot resolves saved external pack path");
        assert!(boot.notice.is_none());
        assert!(!boot.open_launcher);
        let ids: Vec<String> = boot
            .stack
            .packs()
            .iter()
            .map(|p| p.manifest.id.clone())
            .collect();
        assert_eq!(ids, vec!["sandbox", "cli_addon"]);
        assert_eq!(
            canonical_or_owned(&boot.stack.packs()[1].root),
            canonical_or_owned(&external_addon)
        );

        // External pack shadowing the built-in sandbox ID persists its external root path.
        let (ext_stack, ext_sim) = mount_sim(std::slice::from_ref(&external_sandbox)).unwrap();
        let mut ext_sim_res = SimResource {
            sim: ext_sim,
            stack: ext_stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut ext_mgr = ModManagerState::new(
            packs_dir.clone(),
            base_dir.clone(),
            sandbox_dir.clone(),
            std::slice::from_ref(&external_sandbox),
        );
        ext_mgr
            .apply_to_sim(&mut ext_sim_res, &mut settings)
            .expect("persist shadowed external sandbox root");
        let expected_ext_sandbox = canonical_or_owned(&external_sandbox)
            .to_str()
            .expect("utf-8 temp path")
            .to_string();
        assert_eq!(settings.settings.pack_order, vec![expected_ext_sandbox]);

        let ext_reloaded = SettingsState::load_or_default(&settings_path);
        let ext_boot = boot_with_settings_or_fallback(
            &[],
            &packs_dir,
            &base_dir,
            &sandbox_dir,
            &ext_reloaded.settings.pack_order,
            true,
        )
        .expect("reboot resolves external sandbox override");
        assert!(ext_boot.notice.is_none());
        assert!(!ext_boot.open_launcher);
        assert_eq!(
            canonical_or_owned(&ext_boot.stack.packs()[0].root),
            canonical_or_owned(&external_sandbox)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_reports_session_only_when_settings_save_is_locked() {
        let root = temp_dir("locked-save");
        let packs_dir = root.join("packs");
        let base_dir = packs_dir.join("base_sim");
        let sandbox_dir = packs_dir.join("sandbox");
        let settings_path = root.join("settings.json");

        write_pack(&sandbox_dir, "sandbox", false, vec![], true);
        write_pack(&base_dir, "base_sim", false, vec![], true);
        fs::write(
            &settings_path,
            format!(
                "{{\"version\": {}}}",
                pendulum_schema::PLAYER_SETTINGS_VERSION + 1
            ),
        )
        .unwrap();

        let (stack, sim) = mount_sim(std::slice::from_ref(&sandbox_dir)).unwrap();
        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut settings = SettingsState::load_or_default(&settings_path);
        let mut mgr = ModManagerState::new(
            packs_dir,
            base_dir.clone(),
            sandbox_dir,
            std::slice::from_ref(&base_dir),
        );
        mgr.apply_to_sim(&mut sim_res, &mut settings)
            .expect("swap succeeds in memory even when settings save is locked");
        assert!(
            mgr.status_message
                .contains("session-only: settings not saved"),
            "{}",
            mgr.status_message
        );
        assert!(settings.dirty);

        let _ = fs::remove_dir_all(&root);
    }
}
