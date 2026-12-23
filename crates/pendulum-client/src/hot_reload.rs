use std::path::PathBuf;
use std::time::Instant;

use bevy::prelude::*;
use kit_watch_notify::{
    DEFAULT_DEBOUNCE_WINDOW, HotReloadAction, HotReloadController, WatchFilter,
};
use pendulum_core::{WorldSim, validate_and_mount};

use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::mod_manager::{ModManagerState, summarize_report_failure};
use crate::mod_manager_ui::ModManagerInputSet;
use crate::settings_store::SettingsState;
use crate::world::SimResource;

/// Outcome of a validated live pack reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadOutcome {
    pub warnings: usize,
    pub state_preserved: bool,
    pub note: Option<String>,
}

/// Event-driven live filesystem reload controller for `--dev` mode.
#[derive(Resource)]
pub struct DevHotReloadState {
    controller: HotReloadController,
    pub last_status: String,
    pub last_error: Option<String>,
    watched_generation: Option<u64>,
    requested_dirs: Vec<PathBuf>,
}

#[derive(Component)]
struct DevToastOverlay;

#[derive(Component)]
struct DevToastText;

impl DevHotReloadState {
    pub fn new(enabled: bool) -> Self {
        let last_status = if enabled {
            "Watching mounted pack directories (event-driven).".to_string()
        } else {
            String::new()
        };
        Self {
            controller: HotReloadController::new(enabled, DEFAULT_DEBOUNCE_WINDOW),
            last_status,
            last_error: None,
            watched_generation: None,
            requested_dirs: Vec::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.controller.is_enabled()
    }

    pub fn is_auto_reload(&self) -> bool {
        self.controller.is_auto_reload()
    }

    #[cfg(test)]
    pub fn reload_count(&self) -> u64 {
        self.controller.reload_count()
    }

    /// Ensures the OS filesystem watcher tracks the currently mounted `pack_dirs`.
    pub fn sync_watch_roots(&mut self, pack_dirs: &[PathBuf], pack_generation: u64) {
        if !self.controller.is_enabled() {
            return;
        }
        if self.watched_generation == Some(pack_generation)
            && self.requested_dirs == pack_dirs
            && !self.controller.watched_roots().is_empty()
        {
            return;
        }

        // Any pack generation change (including relaunching the same pack roots
        // from the launcher) invalidates stale deferred reload readiness.
        if self.watched_generation != Some(pack_generation) {
            self.controller.acknowledge();
        }

        match self.controller.sync_roots(pack_dirs) {
            Ok(()) => {
                self.requested_dirs = pack_dirs.to_vec();
                self.watched_generation = Some(pack_generation);
                self.last_error = None;
            }
            Err(errors) => {
                if !self.controller.watched_roots().is_empty() {
                    self.requested_dirs = pack_dirs.to_vec();
                    self.watched_generation = Some(pack_generation);
                }
                self.last_error = Some(format!("Watch error(s): {}", errors.join("; ")));
            }
        }
    }

    /// Drains OS events and returns `true` once a coalesced burst has settled
    /// past [`DEFAULT_DEBOUNCE_WINDOW`] and reloads are not blocked by an active overlay.
    #[cfg(test)]
    pub fn poll_debounced_reload(&mut self, now: Instant, overlay_blocking: bool) -> bool {
        let action =
            self.controller
                .poll_step(now, overlay_blocking, false, false, &WatchFilter::DEFAULT);
        let errors = self.controller.take_errors();
        if !errors.is_empty() {
            self.last_error = Some(format!("Watcher notification error: {}", errors.join("; ")));
        }
        matches!(action, HotReloadAction::Reload { .. })
    }

    /// Validates, remounts, and hot-swaps the active packs while keeping gameplay crash-proof.
    pub fn trigger_reload(
        &mut self,
        sim_res: &mut SimResource,
        menu: &mut FieldMenuState,
        reason: &str,
    ) {
        let pack_dirs = sim_res.mounted_pack_dirs();
        match reload_sim_preserving_state(&pack_dirs, sim_res, menu) {
            Ok(outcome) => {
                let count = self.controller.record_reload_success();
                self.last_error = None;
                self.sync_watch_roots(&sim_res.mounted_pack_dirs(), sim_res.pack_generation);
                let preserve_label = if outcome.state_preserved {
                    "state preserved"
                } else {
                    "reset to entry map"
                };
                let mut parts = vec![format!("{reason} -> reloaded #{count} ({preserve_label})")];
                if outcome.warnings > 0 {
                    parts.push(format!("{} warning(s)", outcome.warnings));
                }
                if let Some(note) = outcome.note {
                    parts.push(note);
                }
                self.last_status = parts.join(" — ");
            }
            Err(err) => {
                self.last_error = Some(err);
                self.last_status = format!("{reason} rejected (active game kept intact).");
            }
        }
    }
}

/// Validates and remounts `pack_dirs`, restoring player position/flags onto `sim_res` safely.
pub fn reload_sim_preserving_state(
    pack_dirs: &[PathBuf],
    sim_res: &mut SimResource,
    menu: &mut FieldMenuState,
) -> Result<ReloadOutcome, String> {
    let (report, mounted) = validate_and_mount(pack_dirs);
    if !report.is_ok() {
        return Err(summarize_report_failure(&report));
    }

    let (stack, db) = mounted
        .ok_or_else(|| "packs did not mount".to_string())?
        .into_parts()
        .map_err(|err| err.to_string())?;
    let new_sim = WorldSim::new(db).map_err(|err| err.to_string())?;
    let snapshot = sim_res.sim.hot_reload_snapshot();
    let (new_sim, restored) = new_sim
        .restore_hot_reload_snapshot(snapshot)
        .map_err(|err| err.to_string())?;

    sim_res.apply_pack_swap(stack, new_sim, menu);
    Ok(ReloadOutcome {
        warnings: report.warning_count(),
        state_preserved: restored.state_preserved,
        note: restored.note,
    })
}

pub fn plugin(app: &mut App) {
    app.add_systems(Startup, setup_dev_toast_ui).add_systems(
        Update,
        (
            handle_dev_hot_reload
                .after(ModManagerInputSet)
                .after(LauncherInputSet),
            sync_dev_toast_overlay.after(handle_dev_hot_reload),
        ),
    );
}

fn setup_dev_toast_ui(mut commands: Commands) {
    commands
        .spawn((
            DevToastOverlay,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(14.0),
                bottom: Val::Px(14.0),
                max_width: Val::Percent(72.0),
                padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
                border: UiRect::all(Val::Px(1.5)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.05, 0.08, 0.12, 0.90)),
            BorderColor::all(Color::srgb(0.35, 0.80, 0.62)),
            Visibility::Hidden,
            GlobalZIndex(38),
        ))
        .with_children(|panel| {
            panel.spawn((
                DevToastText,
                Text::new(""),
                TextFont::from_font_size(12.0),
                TextColor(Color::WHITE),
            ));
        });
}

fn handle_dev_hot_reload(
    keys: Res<ButtonInput<KeyCode>>,
    mod_manager: Res<ModManagerState>,
    launcher: Res<LauncherState>,
    settings: Res<SettingsState>,
    mut hot_reload: ResMut<DevHotReloadState>,
    mut sim_res: ResMut<SimResource>,
    mut menu: ResMut<FieldMenuState>,
) {
    if !hot_reload.is_enabled() {
        return;
    }

    hot_reload.sync_watch_roots(&sim_res.mounted_pack_dirs(), sim_res.pack_generation);

    let overlay_blocking = mod_manager.blocks_other_input() || launcher.open || settings.menu_open;
    let action = hot_reload.controller.poll_step(
        Instant::now(),
        overlay_blocking,
        keys.pressed(KeyCode::F5),
        keys.pressed(KeyCode::F6),
        &WatchFilter::DEFAULT,
    );
    let errors = hot_reload.controller.take_errors();
    if !errors.is_empty() {
        hot_reload.last_error = Some(format!("Watcher notification error: {}", errors.join("; ")));
    }

    match action {
        HotReloadAction::ToggleAutoReload { enabled } => {
            hot_reload.last_status = format!(
                "Auto hot-reload {}.",
                if enabled {
                    "enabled"
                } else {
                    "paused (press F5 to reload manually)"
                }
            );
        }
        HotReloadAction::Reload { reason } => {
            let label = match reason {
                "F5" => "Manual [F5]",
                _ => "File change",
            };
            hot_reload.trigger_reload(&mut sim_res, &mut menu, label);
        }
        HotReloadAction::None => {}
    }
}

fn sync_dev_toast_overlay(
    hot_reload: Res<DevHotReloadState>,
    mut overlay_q: Query<(&mut Visibility, &mut BorderColor), With<DevToastOverlay>>,
    mut text_q: Query<&mut Text, With<DevToastText>>,
) {
    let Ok((mut vis, mut border)) = overlay_q.single_mut() else {
        return;
    };
    if !hot_reload.is_enabled() {
        *vis = Visibility::Hidden;
        return;
    }
    *vis = Visibility::Visible;

    let mode = if hot_reload.is_auto_reload() {
        "ON"
    } else {
        "OFF"
    };
    if let Some(err) = &hot_reload.last_error {
        *border = BorderColor::all(Color::srgb(0.92, 0.36, 0.34));
        if let Ok(mut text) = text_q.single_mut() {
            text.0 = format!(
                "DEV [Auto:{mode}]  Reload Error (kept active state):\n{err}\n[F5] Retry  [F6] Toggle Auto"
            );
        }
    } else {
        *border = BorderColor::all(Color::srgb(0.35, 0.80, 0.62));
        if let Ok(mut text) = text_q.single_mut() {
            text.0 = format!(
                "DEV [Auto:{mode}]  {}  |  [F5] Reload  [F6] Toggle Auto",
                hot_reload.last_status
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use kit_pack::manifest::{MANIFEST_FILE, PackKind};
    use kit_watch_notify::{Event, EventKind, is_relevant_event};
    use notify::event::{AccessKind, AccessMode, CreateKind, DataChange, MetadataKind, ModifyKind};
    use pendulum_core::sim::SUBPIXELS_PER_PIXEL;
    use pendulum_schema::{
        DialogueEntry, MapDef, MapKind, MapSpawn, PackManifest, PendulumExt, SpawnAnchor,
    };

    use crate::world::mount_sim;

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-hotreload-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_pack(dir: &Path, width: u16, height: u16, dialogue_line: &str) {
        fs::create_dir_all(dir.join("maps")).unwrap();
        fs::create_dir_all(dir.join("data/dialogue")).unwrap();
        let manifest = PackManifest::try_new("hot_test", "Hot Test", "0.1.0", PackKind::Base)
            .unwrap()
            .with_game(PendulumExt {
                entry_map: Some("room".to_string()),
                entry_spawn: Some("start".to_string()),
            });
        fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let map = MapDef {
            id: "room".to_string(),
            name: "Test Room".to_string(),
            width,
            height,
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
            collision: vec![false; usize::from(width) * usize::from(height)],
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
        fs::write(
            dir.join("maps/room.json"),
            serde_json::to_string_pretty(&map).unwrap(),
        )
        .unwrap();

        let mut dlg = BTreeMap::new();
        dlg.insert(
            "dlg.greet".to_string(),
            DialogueEntry {
                speaker: Some("Guide".to_string()),
                lines: vec![dialogue_line.to_string()],
                portrait: None,
            },
        );
        fs::write(
            dir.join("data/dialogue/intro.json"),
            serde_json::to_string_pretty(&dlg).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn filters_access_metadata_and_editor_swap_events() {
        let mut ev = Event::new(EventKind::Access(AccessKind::Open(AccessMode::Read)));
        ev.paths.push(PathBuf::from("packs/sandbox/maps/room.json"));
        assert!(!is_relevant_event(&[], &WatchFilter::DEFAULT, &ev));

        let mut meta = Event::new(EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::AccessTime,
        )));
        meta.paths
            .push(PathBuf::from("packs/sandbox/maps/room.json"));
        assert!(!is_relevant_event(&[], &WatchFilter::DEFAULT, &meta));

        let mut swap = Event::new(EventKind::Create(CreateKind::File));
        swap.paths
            .push(PathBuf::from("packs/sandbox/room.json.swp"));
        assert!(!is_relevant_event(&[], &WatchFilter::DEFAULT, &swap));

        let mut vscode = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
        vscode
            .paths
            .push(PathBuf::from("packs/sandbox/.vscode/settings.json"));
        assert!(!is_relevant_event(&[], &WatchFilter::DEFAULT, &vscode));

        let mut real = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
        real.paths
            .push(PathBuf::from("packs/sandbox/maps/room.json"));
        assert!(is_relevant_event(&[], &WatchFilter::DEFAULT, &real));
    }

    #[test]
    fn hot_reload_preserves_state_and_rejects_invalid_edit_without_mutating_sim() {
        let root = temp_dir("state");
        write_test_pack(&root, 6, 6, "Initial line");
        let characters = root.join("data/characters.json");
        let hero = serde_json::json!({
            "name": "Test", "sprite": "test",
            "base_stats": { "hp": 8, "mp": 1, "power": 1, "speed": 1,
                "magic": 1, "defense": 1, "magic_defense": 1 }
        });
        fs::write(
            &characters,
            serde_json::json!({
                "a": hero, "unused": hero
            })
            .to_string(),
        )
        .unwrap();

        let (stack, mut sim) = mount_sim(std::slice::from_ref(&root)).unwrap();
        let before = sim.to_save_data();
        let mut modified_save = before.clone();
        modified_save.gold = 777;
        modified_save.flags.insert("flag.visited".to_string(), true);
        modified_save.player_x_subpx = (3 * 16 + 8) * SUBPIXELS_PER_PIXEL;
        modified_save.player_y_subpx = (4 * 16 + 8) * SUBPIXELS_PER_PIXEL;
        sim.restore_save(&modified_save).unwrap();

        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut hot_reload = DevHotReloadState::new(true);
        let mut menu = FieldMenuState::new(root.join("saves"));

        // 1. Removing an unused character must preserve the live game.
        assert!(sim_res.sim.party_vitals("unused").is_some());
        fs::write(&characters, serde_json::json!({"a": hero}).to_string()).unwrap();
        write_test_pack(&root, 6, 6, "Updated dialogue!");
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Test edit");
        assert!(hot_reload.last_error.is_none());
        assert_eq!(hot_reload.reload_count(), 1);
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(sim_res.sim.gold(), 777);
        assert!(sim_res.sim.party_vitals("unused").is_none());
        assert!(sim_res.sim.flag("flag.visited"));
        assert_eq!(
            sim_res.sim.to_save_data().player_x_subpx,
            (3 * 16 + 8) * SUBPIXELS_PER_PIXEL
        );
        assert_eq!(
            sim_res.sim.db().dialogue["dlg.greet"].lines,
            vec!["Updated dialogue!"]
        );

        // 2. Syntax error rejects reload and preserves active simulation completely.
        fs::write(root.join("data/dialogue/intro.json"), "{broken json").unwrap();
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Broken edit");
        assert!(hot_reload.last_error.is_some());
        assert_eq!(hot_reload.reload_count(), 1);
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(
            sim_res.sim.db().dialogue["dlg.greet"].lines,
            vec!["Updated dialogue!"]
        );

        // 3. Shrinking map so saved player tile (3, 4) goes out of bounds repositions to spawn (0, 0).
        write_test_pack(&root, 2, 2, "Smaller room");
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Shrink map");
        assert!(hot_reload.last_error.is_none());
        assert_eq!(hot_reload.reload_count(), 2);
        assert_eq!(sim_res.pack_generation, 2);
        assert_eq!(
            sim_res.sim.to_save_data().player_x_subpx,
            8 * SUBPIXELS_PER_PIXEL
        );
        assert_eq!(sim_res.sim.gold(), 777);

        // 4. Removing the current map gracefully resets to the entry map without error.
        fs::remove_file(root.join("maps/room.json")).unwrap();
        let alt_manifest = PackManifest::try_new("hot_test", "Hot Test", "0.1.0", PackKind::Base)
            .unwrap()
            .with_game(PendulumExt {
                entry_map: Some("hall".to_string()),
                entry_spawn: Some("start".to_string()),
            });
        fs::write(
            root.join(MANIFEST_FILE),
            serde_json::to_string_pretty(&alt_manifest).unwrap(),
        )
        .unwrap();
        let alt_map = MapDef {
            id: "hall".to_string(),
            name: "Hall".to_string(),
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
        fs::write(
            root.join("maps/hall.json"),
            serde_json::to_string_pretty(&alt_map).unwrap(),
        )
        .unwrap();

        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Removed room");
        assert!(hot_reload.last_error.is_none());
        assert_eq!(sim_res.sim.current_map().id, "hall");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn native_watcher_delivers_event_driven_notification_on_file_write() {
        let scratch = temp_dir("watcher");
        let root = scratch.join("target/pack");
        write_test_pack(&root, 2, 2, "Before save");

        let (stack, sim) = mount_sim(std::slice::from_ref(&root)).unwrap();
        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut hot_reload = DevHotReloadState::new(true);
        let mut menu = FieldMenuState::new(root.join("saves"));
        hot_reload.sync_watch_roots(std::slice::from_ref(&root), 0);
        assert!(hot_reload.last_error.is_none());

        // Write updated pack dialogue on disk and wait for DirWatcher to observe it.
        write_test_pack(&root, 2, 2, "Saved live via notify");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_relevant = false;
        while Instant::now() < deadline {
            if hot_reload.poll_debounced_reload(Instant::now(), false) {
                saw_relevant = true;
                break;
            }
            assert!(
                hot_reload.last_error.is_none(),
                "unexpected watch error: {:?}",
                hot_reload.last_error
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_relevant, "expected native filesystem event on write");

        hot_reload.trigger_reload(&mut sim_res, &mut menu, "File change");
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(
            sim_res.sim.db().dialogue["dlg.greet"].lines,
            vec!["Saved live via notify"]
        );

        assert_eq!(
            hot_reload.controller.watched_roots(),
            [root.canonicalize().unwrap()]
        );
        assert_eq!(hot_reload.watched_generation, Some(1));
        drop(hot_reload);
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn filter_uses_registered_roots_even_for_removed_files_and_renames() {
        let scratch = temp_dir("filters");
        let root = scratch.join("target/pack");
        fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        let requested = {
            let alias = scratch.join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            alias
        };
        #[cfg(not(unix))]
        let requested = root.clone();
        let mut dev = DevHotReloadState::new(true);
        dev.sync_watch_roots(&[requested, scratch.join("missing")], 1);
        let root = root.canonicalize().unwrap();
        let watched = dev.controller.watched_roots();
        assert_eq!(watched, std::slice::from_ref(&root));
        let removed = |name: &str| {
            Event::new(EventKind::Remove(notify::event::RemoveKind::File)).add_path(root.join(name))
        };
        for file in [
            "dialogue.bAk",
            "node_modules/data.json",
            "target/build.json",
            "#autosave#",
        ] {
            assert!(!is_relevant_event(
                watched,
                &WatchFilter::DEFAULT,
                &removed(file)
            ));
        }
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(root.join(".old"))
        .add_path(root.join("data/script.json"));
        assert!(!is_relevant_event(&[], &WatchFilter::DEFAULT, &rename));
        assert!(is_relevant_event(watched, &WatchFilter::DEFAULT, &rename));
        assert!(is_relevant_event(
            watched,
            &WatchFilter::DEFAULT,
            &removed("mod_profile.json")
        ));
        assert!(is_relevant_event(
            watched,
            &WatchFilter::DEFAULT,
            &Event::new(EventKind::Any)
        ));
        drop(dev);
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn hot_reload_recovery_prefers_walkable_spawn_and_resets_when_no_walkable_tile_exists() {
        let root = temp_dir("walkable-recovery");
        write_test_pack(&root, 2, 2, "Initial line");

        let (stack, mut sim) = mount_sim(std::slice::from_ref(&root)).unwrap();
        let mut save = sim.to_save_data();
        save.gold = 321;
        save.flags.insert("flag.safe".to_string(), true);
        // Stand on tile (1, 0) initially.
        save.player_x_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;
        save.player_y_subpx = 8 * SUBPIXELS_PER_PIXEL;
        sim.restore_save(&save).unwrap();

        let mut sim_res = SimResource {
            sim,
            stack,
            pack_generation: 0,
            rendered_map_id: "room".to_string(),
            queued_confirm: false,
            queued_cancel: false,
        };
        let mut menu = FieldMenuState::new(root.join("saves"));

        let write_room = |collision: Vec<bool>, spawns: Vec<MapSpawn>, entry: &str| {
            let manifest = PackManifest::try_new("hot_test", "Hot Test", "0.1.0", PackKind::Base)
                .unwrap()
                .with_game(PendulumExt {
                    entry_map: Some(entry.to_string()),
                    entry_spawn: Some("start".to_string()),
                });
            fs::write(
                root.join(MANIFEST_FILE),
                serde_json::to_string_pretty(&manifest).unwrap(),
            )
            .unwrap();
            let room = MapDef {
                id: "room".to_string(),
                name: "Test Room".to_string(),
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
                collision,
                spawns,
                exits: Vec::new(),
                actors: Vec::new(),
            };
            fs::write(
                root.join("maps/room.json"),
                serde_json::to_string_pretty(&room).unwrap(),
            )
            .unwrap();
        };

        // 1. Player tile (1, 0) and spawns[0] at (0, 0) become solid; spawns[1] at (0, 1) is open.
        write_room(
            vec![true, true, false, true],
            vec![
                MapSpawn {
                    id: "start".to_string(),
                    tile_x: 0,
                    tile_y: 0,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                },
                MapSpawn {
                    id: "alt".to_string(),
                    tile_x: 0,
                    tile_y: 1,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                },
            ],
            "room",
        );
        let outcome =
            reload_sim_preserving_state(std::slice::from_ref(&root), &mut sim_res, &mut menu)
                .expect("reload recovers to second walkable spawn");
        assert!(outcome.state_preserved);
        assert_eq!(sim_res.sim.gold(), 321);
        assert!(sim_res.sim.flag("flag.safe"));
        let recovered = sim_res.sim.to_save_data();
        assert_eq!(recovered.player_x_subpx, 8 * SUBPIXELS_PER_PIXEL);
        assert_eq!(recovered.player_y_subpx, (16 + 8) * SUBPIXELS_PER_PIXEL);

        // 2. All declared spawns become solid while tile (1, 1) remains walkable -> falls back to (1, 1).
        write_room(
            vec![true, true, true, false],
            vec![
                MapSpawn {
                    id: "start".to_string(),
                    tile_x: 0,
                    tile_y: 0,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                },
                MapSpawn {
                    id: "alt".to_string(),
                    tile_x: 0,
                    tile_y: 1,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                },
            ],
            "room",
        );
        let tile_outcome =
            reload_sim_preserving_state(std::slice::from_ref(&root), &mut sim_res, &mut menu)
                .expect("reload recovers to open tile (1, 1)");
        assert!(tile_outcome.state_preserved);
        assert_eq!(sim_res.sim.gold(), 321);
        let tile_save = sim_res.sim.to_save_data();
        assert_eq!(tile_save.player_x_subpx, (16 + 8) * SUBPIXELS_PER_PIXEL);
        assert_eq!(tile_save.player_y_subpx, (16 + 8) * SUBPIXELS_PER_PIXEL);

        // 3. Entire current map becomes solid while entry map `hall` is walkable -> skips restore_save and resets cleanly.
        let hall = MapDef {
            id: "hall".to_string(),
            name: "Hall".to_string(),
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
        fs::write(
            root.join("maps/hall.json"),
            serde_json::to_string_pretty(&hall).unwrap(),
        )
        .unwrap();
        write_room(
            vec![true; 4],
            vec![MapSpawn {
                id: "start".to_string(),
                tile_x: 0,
                tile_y: 0,
                facing: "down".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            "hall",
        );

        let reset_outcome =
            reload_sim_preserving_state(std::slice::from_ref(&root), &mut sim_res, &mut menu)
                .expect("all-solid current map triggers entry-map reset");
        assert!(!reset_outcome.state_preserved);
        assert!(
            reset_outcome
                .note
                .as_deref()
                .is_some_and(|n| n.contains("no walkable tile"))
        );
        assert_eq!(sim_res.sim.current_map().id, "hall");

        let _ = fs::remove_dir_all(&root);
    }
}
