use std::path::PathBuf;
use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use kit_watch::WatchFilter;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, recommended_watcher};
use pendulum_core::sim::SUBPIXELS_PER_PIXEL;
use pendulum_core::validate_packs;
use pendulum_schema::MapDef;

use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::mod_manager::{ModManagerState, summarize_report_failure};
use crate::mod_manager_ui::ModManagerInputSet;
use crate::settings_store::SettingsState;
use crate::world::{SimResource, mount_sim};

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
    pub enabled: bool,
    pub auto_reload: bool,
    pub reload_count: u64,
    pub last_status: String,
    pub last_error: Option<String>,
    watched_generation: Option<u64>,
    requested_dirs: Vec<PathBuf>,
    registered_dirs: Vec<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    rx: Option<Mutex<mpsc::Receiver<notify::Result<Event>>>>,
}

#[derive(Component)]
struct DevToastOverlay;

#[derive(Component)]
struct DevToastText;

/// Filters filesystem notifications to real pack content mutations, avoiding metadata/access loops.
fn is_relevant_pack_event(roots: &[PathBuf], event: &Event) -> bool {
    let mutating_kind = matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Any
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    );
    mutating_kind && WatchFilter::DEFAULT.has_relevant_paths_under(roots, &event.paths)
}

impl DevHotReloadState {
    pub fn new(enabled: bool) -> Self {
        let last_status = if enabled {
            "Watching mounted pack directories (event-driven).".to_string()
        } else {
            String::new()
        };
        Self {
            enabled,
            auto_reload: true,
            reload_count: 0,
            last_status,
            last_error: None,
            watched_generation: None,
            requested_dirs: Vec::new(),
            registered_dirs: Vec::new(),
            watcher: None,
            rx: None,
        }
    }

    /// Ensures the OS filesystem watcher tracks the currently mounted `pack_dirs`.
    pub fn sync_watch_roots(&mut self, pack_dirs: &[PathBuf], pack_generation: u64) {
        if !self.enabled {
            return;
        }
        if self.watched_generation == Some(pack_generation)
            && self.requested_dirs == pack_dirs
            && self.watcher.is_some()
        {
            return;
        }

        let (tx, rx) = mpsc::channel();
        let mut watcher = match recommended_watcher(move |res| {
            let _ = tx.send(res);
        }) {
            Ok(w) => w,
            Err(err) => {
                self.last_error = Some(format!("Failed to initialize filesystem watcher: {err}"));
                return;
            }
        };

        let mut errors = Vec::new();
        // Resolve once per mount. Filter with the exact spelling passed to
        // notify, even if an event describes a path that has since disappeared.
        self.registered_dirs.clear();
        for dir in pack_dirs {
            let root = match dir.canonicalize() {
                Ok(root) => root,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    errors.push(format!("'{}': {err}", dir.display()));
                    continue;
                }
            };
            match watcher.watch(&root, RecursiveMode::Recursive) {
                Ok(()) => self.registered_dirs.push(root),
                Err(err) => errors.push(format!("'{}': {err}", dir.display())),
            }
        }

        self.watcher = Some(watcher);
        self.rx = Some(Mutex::new(rx));
        self.requested_dirs = pack_dirs.to_vec();
        self.watched_generation = Some(pack_generation);
        if errors.is_empty() {
            self.last_error = None;
        } else {
            self.last_error = Some(format!("Watch error(s): {}", errors.join("; ")));
        }
    }

    /// Drains all buffered OS events non-blockingly and returns whether any pack mutation occurred.
    pub fn drain_relevant_events(&mut self) -> bool {
        let Some(rx_mutex) = &self.rx else {
            return false;
        };
        let Ok(rx) = rx_mutex.lock() else {
            return false;
        };
        let mut triggered = false;
        while let Ok(item) = rx.try_recv() {
            match item {
                Ok(event) => {
                    if is_relevant_pack_event(&self.registered_dirs, &event) {
                        triggered = true;
                    }
                }
                Err(err) => {
                    self.last_error = Some(format!("Watcher notification error: {err}"));
                }
            }
        }
        triggered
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
                self.reload_count += 1;
                self.last_error = None;
                self.sync_watch_roots(&sim_res.mounted_pack_dirs(), sim_res.pack_generation);
                let preserve_label = if outcome.state_preserved {
                    "state preserved"
                } else {
                    "reset to entry map"
                };
                let mut parts = vec![format!(
                    "{reason} -> reloaded #{} ({preserve_label})",
                    self.reload_count
                )];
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

fn is_tile_collision_free(map: &MapDef, tx: u16, ty: u16) -> bool {
    if tx >= map.width || ty >= map.height {
        return false;
    }
    let idx = usize::from(ty)
        .saturating_mul(usize::from(map.width))
        .saturating_add(usize::from(tx));
    !map.collision.get(idx).copied().unwrap_or(false)
}

fn has_solid_actor_at(map: &MapDef, tx: u16, ty: u16) -> bool {
    map.actors
        .iter()
        .any(|actor| actor.solid && actor.tile_x == tx && actor.tile_y == ty)
}

fn find_safe_recovery_tile(map: &MapDef) -> Option<(u16, u16)> {
    if let Some(spawn) = map.spawns.iter().find(|s| {
        is_tile_collision_free(map, s.tile_x, s.tile_y)
            && !has_solid_actor_at(map, s.tile_x, s.tile_y)
    }) {
        return Some((spawn.tile_x, spawn.tile_y));
    }
    if let Some(spawn) = map
        .spawns
        .iter()
        .find(|s| is_tile_collision_free(map, s.tile_x, s.tile_y))
    {
        return Some((spawn.tile_x, spawn.tile_y));
    }
    for ty in 0..map.height {
        for tx in 0..map.width {
            if is_tile_collision_free(map, tx, ty) && !has_solid_actor_at(map, tx, ty) {
                return Some((tx, ty));
            }
        }
    }
    for ty in 0..map.height {
        for tx in 0..map.width {
            if is_tile_collision_free(map, tx, ty) {
                return Some((tx, ty));
            }
        }
    }
    None
}

/// Validates and remounts `pack_dirs`, restoring player position/flags onto `sim_res` safely.
pub fn reload_sim_preserving_state(
    pack_dirs: &[PathBuf],
    sim_res: &mut SimResource,
    menu: &mut FieldMenuState,
) -> Result<ReloadOutcome, String> {
    let report = validate_packs(pack_dirs);
    if !report.is_ok() {
        return Err(summarize_report_failure(&report));
    }

    let (stack, mut new_sim) = mount_sim(pack_dirs)?;
    let mut snapshot = sim_res.sim.portable_save_data();
    let mut note: Option<String> = None;

    let state_preserved = if let Some(map) = new_sim.db().maps.get(&snapshot.map_id).cloned() {
        let tile_px = i64::from(map.tile_size.max(1));
        let tile_subpx = tile_px * i64::from(SUBPIXELS_PER_PIXEL);
        let map_w_subpx = i64::from(map.width) * tile_subpx;
        let map_h_subpx = i64::from(map.height) * tile_subpx;
        let px = i64::from(snapshot.player_x_subpx);
        let py = i64::from(snapshot.player_y_subpx);

        let in_bounds = px >= 0 && px < map_w_subpx && py >= 0 && py < map_h_subpx;
        let on_blocked_tile = if in_bounds && tile_subpx > 0 {
            match (
                u16::try_from(px / tile_subpx),
                u16::try_from(py / tile_subpx),
            ) {
                (Ok(tx), Ok(ty)) => {
                    !is_tile_collision_free(&map, tx, ty) || has_solid_actor_at(&map, tx, ty)
                }
                _ => true,
            }
        } else {
            false
        };

        let can_restore = if !in_bounds || on_blocked_tile {
            if let Some((safe_x, safe_y)) = find_safe_recovery_tile(&map) {
                let center_x_px = i64::from(safe_x) * tile_px + tile_px / 2;
                let center_y_px = i64::from(safe_y) * tile_px + tile_px / 2;
                snapshot.player_x_subpx = (center_x_px * i64::from(SUBPIXELS_PER_PIXEL))
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32;
                snapshot.player_y_subpx = (center_y_px * i64::from(SUBPIXELS_PER_PIXEL))
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32;
                note = Some("player repositioned to walkable tile".to_string());
                true
            } else {
                note = Some(format!(
                    "no walkable tile on map '{}'; reset to entry map",
                    snapshot.map_id
                ));
                false
            }
        } else {
            true
        };

        if can_restore {
            match new_sim.restore_save(&snapshot) {
                Ok(()) => true,
                Err(err) => {
                    note = Some(format!("could not restore live save ({err})"));
                    false
                }
            }
        } else {
            false
        }
    } else {
        note = Some(format!("map '{}' removed in reload", snapshot.map_id));
        false
    };

    sim_res.apply_pack_swap(stack, new_sim, menu);
    Ok(ReloadOutcome {
        warnings: report.warning_count(),
        state_preserved,
        note,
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
    if !hot_reload.enabled {
        return;
    }

    hot_reload.sync_watch_roots(&sim_res.mounted_pack_dirs(), sim_res.pack_generation);

    let keys_active = !mod_manager.blocks_other_input() && !launcher.open && !settings.menu_open;
    if keys_active && keys.just_pressed(KeyCode::F6) {
        hot_reload.auto_reload = !hot_reload.auto_reload;
        hot_reload.last_status = format!(
            "Auto hot-reload {}.",
            if hot_reload.auto_reload {
                "enabled"
            } else {
                "paused (press F5 to reload manually)"
            }
        );
    }

    let manual_reload = keys_active && keys.just_pressed(KeyCode::F5);
    let file_changed = hot_reload.drain_relevant_events();

    if manual_reload {
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Manual [F5]");
    } else if file_changed && hot_reload.auto_reload {
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "File change");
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
    if !hot_reload.enabled {
        *vis = Visibility::Hidden;
        return;
    }
    *vis = Visibility::Visible;

    let mode = if hot_reload.auto_reload { "ON" } else { "OFF" };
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
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use kit_pack::manifest::{MANIFEST_FILE, PackKind};
    use notify::event::{AccessKind, AccessMode, CreateKind, DataChange, MetadataKind};
    use pendulum_schema::{
        DialogueEntry, MapDef, MapKind, MapSpawn, ModFile, PendulumExt, SpawnAnchor,
    };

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
        let manifest =
            ModFile::new("hot_test", "Hot Test", "0.1.0", PackKind::Base).with_game(PendulumExt {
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
        assert!(!is_relevant_pack_event(&[], &ev));

        let mut meta = Event::new(EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::AccessTime,
        )));
        meta.paths
            .push(PathBuf::from("packs/sandbox/maps/room.json"));
        assert!(!is_relevant_pack_event(&[], &meta));

        let mut swap = Event::new(EventKind::Create(CreateKind::File));
        swap.paths
            .push(PathBuf::from("packs/sandbox/room.json.swp"));
        assert!(!is_relevant_pack_event(&[], &swap));

        let mut vscode = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
        vscode
            .paths
            .push(PathBuf::from("packs/sandbox/.vscode/settings.json"));
        assert!(!is_relevant_pack_event(&[], &vscode));

        let mut real = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
        real.paths
            .push(PathBuf::from("packs/sandbox/maps/room.json"));
        assert!(is_relevant_pack_event(&[], &real));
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
        assert_eq!(hot_reload.reload_count, 1);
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
        assert_eq!(hot_reload.reload_count, 1);
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(
            sim_res.sim.db().dialogue["dlg.greet"].lines,
            vec!["Updated dialogue!"]
        );

        // 3. Shrinking map so saved player tile (3, 4) goes out of bounds repositions to spawn (0, 0).
        write_test_pack(&root, 2, 2, "Smaller room");
        hot_reload.trigger_reload(&mut sim_res, &mut menu, "Shrink map");
        assert!(hot_reload.last_error.is_none());
        assert_eq!(hot_reload.reload_count, 2);
        assert_eq!(sim_res.pack_generation, 2);
        assert_eq!(
            sim_res.sim.to_save_data().player_x_subpx,
            8 * SUBPIXELS_PER_PIXEL
        );
        assert_eq!(sim_res.sim.gold(), 777);

        // 4. Removing the current map gracefully resets to the entry map without error.
        fs::remove_file(root.join("maps/room.json")).unwrap();
        let alt_manifest =
            ModFile::new("hot_test", "Hot Test", "0.1.0", PackKind::Base).with_game(PendulumExt {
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

        // Write updated pack dialogue on disk and block reactively on the mpsc channel (no sleep).
        write_test_pack(&root, 2, 2, "Saved live via notify");

        let rx_mutex = hot_reload.rx.as_ref().expect("watcher rx");
        let saw_relevant = {
            let rx = rx_mutex.lock().expect("lock rx");
            let mut matched = false;
            for _ in 0..32 {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(Ok(event))
                        if is_relevant_pack_event(&hot_reload.registered_dirs, &event) =>
                    {
                        matched = true;
                        break;
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(err)) => panic!("watch error: {err}"),
                    Err(err) => panic!("timed out waiting for notify event: {err}"),
                }
            }
            matched
        };
        assert!(saw_relevant, "expected native filesystem event on write");

        hot_reload.trigger_reload(&mut sim_res, &mut menu, "File change");
        assert_eq!(sim_res.pack_generation, 1);
        assert_eq!(
            sim_res.sim.db().dialogue["dlg.greet"].lines,
            vec!["Saved live via notify"]
        );

        assert_eq!(hot_reload.registered_dirs, [root.canonicalize().unwrap()]);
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
        assert_eq!(dev.registered_dirs, std::slice::from_ref(&root));
        let (tx, rx) = mpsc::channel();
        dev.rx = Some(Mutex::new(rx));
        let removed = |name: &str| {
            Event::new(EventKind::Remove(notify::event::RemoveKind::File)).add_path(root.join(name))
        };
        for file in [
            "dialogue.bAk",
            "node_modules/data.json",
            "target/build.json",
            "#autosave#",
        ] {
            tx.send(Ok(removed(file))).unwrap();
        }
        assert!(!dev.drain_relevant_events());
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(root.join(".old"))
        .add_path(root.join("data/script.json"));
        assert!(!is_relevant_pack_event(&[], &rename));
        tx.send(Ok(rename)).unwrap();
        assert!(dev.drain_relevant_events());
        tx.send(Ok(removed("mod_profile.json"))).unwrap();
        assert!(dev.drain_relevant_events());
        tx.send(Ok(Event::new(EventKind::Any))).unwrap();
        assert!(dev.drain_relevant_events());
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
            let manifest = ModFile::new("hot_test", "Hot Test", "0.1.0", PackKind::Base).with_game(
                PendulumExt {
                    entry_map: Some(entry.to_string()),
                    entry_spawn: Some("start".to_string()),
                },
            );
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
