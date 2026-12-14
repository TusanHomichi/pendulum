//! Zero-ROM regression controls for compact eager `maps` and single-pass
//! `kit_pack::load_checked` through Pendulum's real consumer APIs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_diag::SourceMap;
use kit_pack::KitPackErrorKind;
use kit_pack::compose::DocWire;
use kit_pack::content::Load;
use kit_pack::discovery::open_pack;
use kit_pack::error::PatchErrorKind;
use kit_pack::loader::{LoadOptions, Reloaded, load_checked};
use kit_pack::manifest::{MANIFEST_FILE, PackKind};
use kit_pack::source::{PackSource, RelPath, SourceError, SourceErrorKind};
use pendulum_core::sim::SUBPIXELS_PER_PIXEL;
use pendulum_core::{
    ContentError, ContentStack, PackSet, WorldSim, validate_and_mount, validate_packs,
};
use pendulum_schema::spec::content_spec;
use pendulum_schema::{
    BlendMode, MapDef, MapExit, MapKind, MapLayer, MapSpawn, ModFile, PendulumExt, SpawnAnchor,
    TileCell, WindHazardConfig,
};
use serde_json::{Value, json};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pendulum-compact-maps-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_file(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

fn synth_map(id: &str, name: &str, width: u16, height: u16, seed: u16) -> MapDef {
    let cells = usize::from(width) * usize::from(height);
    let tiles: Vec<TileCell> = (0..cells)
        .map(|i| TileCell {
            tile: (seed + (i as u16 % 64)) + 1,
            palette: (i % 8) as u8,
            flip_x: (i & 1) != 0,
            flip_y: (i & 2) != 0,
            high_priority: (i & 4) != 0,
        })
        .collect();
    MapDef {
        id: id.to_owned(),
        name: name.to_owned(),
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
        music: Some("theme_base".to_owned()),
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![MapLayer {
            name: "bg1".to_owned(),
            z_order: 0,
            tileset: None,
            blend: BlendMode::Normal,
            opacity: 0.75,
            parallax_x: 1.0,
            parallax_y: 0.5,
            tiles,
        }],
        collision: vec![false; cells],
        spawns: vec![MapSpawn {
            id: "start".to_owned(),
            tile_x: 1,
            tile_y: 1,
            facing: "down".to_owned(),
            anchor: SpawnAnchor::Center,
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

fn write_synth_base_pack(dir: &Path, map_count: usize) -> Vec<MapDef> {
    let manifest =
        ModFile::new("synth_base", "Synth Base", "0.1.0", PackKind::Base).with_game(PendulumExt {
            entry_map: Some("room_00".to_owned()),
            entry_spawn: Some("start".to_owned()),
        });
    write_file(
        &dir.join(MANIFEST_FILE),
        &serde_json::to_string_pretty(&manifest).expect("manifest json"),
    );
    write_file(
        &dir.join("data/characters.json"),
        &json!({
            "hero.lead": {
                "name": "Lead",
                "sprite": "sprites/lead",
                "base_stats": {
                    "hp": 40, "mp": 8, "power": 5, "speed": 6,
                    "magic": 4, "defense": 5, "magic_defense": 4
                }
            }
        })
        .to_string(),
    );
    write_file(
        &dir.join("data/items.json"),
        &json!({
            "item.herb": {
                "name": "Herb",
                "kind": "consumable",
                "price": 10,
                "power": 20,
                "description": "Synthetic herb."
            }
        })
        .to_string(),
    );

    let mut maps = Vec::with_capacity(map_count);
    for i in 0..map_count {
        let id = format!("room_{i:02}");
        let mut map = synth_map(&id, &format!("Room {i}"), 8, 8, (i as u16) * 10);
        if i + 1 < map_count {
            map.exits.push(MapExit {
                id: format!("to_{:02}", i + 1),
                tile_x: 7,
                tile_y: 1,
                width: 1,
                height: 1,
                target_map: format!("room_{:02}", i + 1),
                target_spawn: "start".to_owned(),
            });
        }
        write_file(
            &dir.join(format!("maps/{id}.json")),
            &serde_json::to_string_pretty(&map).expect("map json"),
        );
        maps.push(map);
    }
    maps
}

fn write_overlay(dir: &Path, id: &str, extra_manifest: Value, files: &[(&str, &str)]) {
    let mut doc = json!({
        "schema_version": 1,
        "id": id,
        "name": id,
        "version": "0.1.0",
        "kind": "overlay",
        "requires": { "synth_base": "*" }
    });
    for (k, v) in extra_manifest.as_object().expect("manifest object") {
        doc[k] = v.clone();
    }
    write_file(&dir.join(MANIFEST_FILE), &doc.to_string());
    for (rel, body) in files {
        write_file(&dir.join(rel), body);
    }
}

fn assert_all_files_parsed_once(sources: &SourceMap) {
    assert!(
        !sources.parse_counts().is_empty(),
        "expected parsed files in SourceMap"
    );
    for ((label, path), &count) in sources.parse_counts() {
        assert_eq!(
            count, 1,
            "expected single parse for {label}/{path}, got {count}"
        );
    }
}

/// In-memory `PackSource` that tracks exact `read()` counts per path and
/// allows silent mutation/deletion after mount.
#[derive(Debug)]
struct CountingMutableSource {
    label: String,
    files: RwLock<BTreeMap<RelPath, Vec<u8>>>,
    reads: RwLock<BTreeMap<String, usize>>,
}

impl CountingMutableSource {
    fn new(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            files: RwLock::new(BTreeMap::new()),
            reads: RwLock::new(BTreeMap::new()),
        }
    }

    fn set(&self, path: &str, body: impl Into<Vec<u8>>) {
        let rel = RelPath::parse(path).expect("valid rel path");
        self.files.write().expect("lock").insert(rel, body.into());
    }

    fn remove(&self, path: &str) {
        let rel = RelPath::parse(path).expect("valid rel path");
        self.files.write().expect("lock").remove(&rel);
    }

    fn read_count(&self, path: &str) -> usize {
        self.reads
            .read()
            .expect("lock")
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

impl PackSource for CountingMutableSource {
    fn label(&self) -> &str {
        &self.label
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        Ok(self.files.read().expect("lock").keys().cloned().collect())
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        *self
            .reads
            .write()
            .expect("lock")
            .entry(path.as_str().to_owned())
            .or_default() += 1;
        self.files
            .read()
            .expect("lock")
            .get(path)
            .cloned()
            .ok_or_else(|| SourceError {
                source_label: self.label.clone(),
                path: Some(path.to_string()),
                kind: SourceErrorKind::NotFound,
            })
    }
}

#[test]
fn compact_maps_preserve_authored_patches_exact_mount_bytes_and_single_parse() {
    let spec = content_spec();
    assert_eq!(spec.docs()["maps"].load, Load::Eager);
    assert!(spec.is_compact("maps"));

    let base = TempDir::new("base");
    let expected_maps = write_synth_base_pack(base.path(), 6);

    let added_map = synth_map("room_added", "Added Room", 4, 4, 200);
    let added_json = serde_json::to_string_pretty(&added_map).expect("added json");
    let overlay = TempDir::new("overlay");
    write_overlay(
        overlay.path(),
        "map_tweaks",
        json!({}),
        &[
            (
                "patches/maps/room_01.json",
                r#"{"name": "Patched Room 1", "music": "theme_patched"}"#,
            ),
            ("patches/maps/room_added.json", &added_json),
        ],
    );

    // 1. Single-pass `validate_and_mount` (via `PackSet::check` -> `load_checked`).
    let (report, stack) = validate_and_mount([base.path(), overlay.path()]);
    assert!(
        report.is_ok(),
        "expected clean validation: {}",
        report.format_human()
    );
    let stack = stack.expect("validated stack");
    assert_all_files_parsed_once(stack.sources());

    // 2. Silently corrupt one map and remove another on disk BEFORE `load_database`:
    // the mounted stack must still decode the exact bytes from the same mount.
    write_file(&base.path().join("maps/room_00.json"), "{corrupted on disk");
    fs::remove_file(base.path().join("maps/room_02.json")).expect("remove room_02");

    let db = stack.load_database().expect("load from validated stack");
    assert_all_files_parsed_once(stack.sources());
    assert_eq!(db.maps.len(), 7);
    assert_eq!(db.maps["room_00"], expected_maps[0]);
    assert_eq!(db.maps["room_02"], expected_maps[2]);
    assert_eq!(db.maps["room_01"].name, "Patched Room 1");
    assert_eq!(db.maps["room_01"].music.as_deref(), Some("theme_patched"));
    assert_eq!(db.maps["room_01"].layers, expected_maps[1].layers);
    assert_eq!(db.maps["room_added"], added_map);

    // Repeating `load_database` on the same stack remains exact and never re-parses.
    let db_again = stack.load_database().expect("second load_database");
    assert_eq!(db_again.maps, db.maps);
    assert_all_files_parsed_once(stack.sources());
}

#[test]
fn compact_maps_preserve_strict_eager_diagnostics_schema_and_cross_doc_locations() {
    // 1. Eager syntax error in root map fails mount + validate with file:line:col.
    {
        let base = TempDir::new("bad-syntax");
        write_synth_base_pack(base.path(), 2);
        let bad_path = base.path().join("maps/room_01.json");
        write_file(&bad_path, "{\n  \"id\": \"room_01\",\n  \"width\": [\n}\n");

        match ContentStack::mount([base.path()]) {
            Err(ContentError::Pack { findings, rendered }) => {
                assert_eq!(findings.len(), 1, "{rendered}");
                assert!(
                    matches!(*findings[0].error.kind, KitPackErrorKind::Syntax(_)),
                    "{rendered}"
                );
                assert_eq!(findings[0].file.as_deref(), Some(bad_path.as_path()));
                assert!(findings[0].line.is_some() && findings[0].column.is_some());
            }
            other => panic!("expected eager syntax error, got {other:?}"),
        }
        let report = validate_packs([base.path()]);
        assert!(
            report.diagnostics.iter().any(|d| {
                d.code == "vfs.json"
                    && d.file.as_deref() == Some(bad_path.as_path())
                    && d.line.is_some()
            }),
            "{}",
            report.format_human()
        );
    }

    // 2. Eager schema violation (unknown field) in root map fails mount + validate.
    {
        let base = TempDir::new("bad-schema");
        write_synth_base_pack(base.path(), 2);
        let bad_path = base.path().join("maps/room_01.json");
        let mut raw: Value =
            serde_json::from_str(&fs::read_to_string(&bad_path).expect("read")).expect("json");
        raw["bogus_field"] = json!(123);
        write_file(
            &bad_path,
            &serde_json::to_string_pretty(&raw).expect("pretty"),
        );

        match ContentStack::mount([base.path()]) {
            Err(ContentError::Pack { findings, rendered }) => {
                assert!(
                    findings.iter().any(|f| {
                        matches!(
                            *f.error.kind,
                            KitPackErrorKind::Patch(PatchErrorKind::UnknownField(ref name))
                                if name == "bogus_field"
                        ) && f.file.as_deref() == Some(bad_path.as_path())
                            && f.line.is_some()
                    }),
                    "{rendered}"
                );
            }
            other => panic!("expected eager UnknownField error, got {other:?}"),
        }
        let report = validate_packs([base.path()]);
        assert!(
            report.diagnostics.iter().any(|d| {
                d.code == "vfs.schema"
                    && d.file.as_deref() == Some(bad_path.as_path())
                    && d.line.is_some()
            }),
            "{}",
            report.format_human()
        );
    }

    // 3. Invalid TileCell inside opaque `layers[0].tiles` fails decode + validate.
    {
        let base = TempDir::new("bad-opaque-tile");
        write_synth_base_pack(base.path(), 1);
        let bad_path = base.path().join("maps/room_00.json");
        let mut raw: Value =
            serde_json::from_str(&fs::read_to_string(&bad_path).expect("read")).expect("json");
        raw["layers"][0]["tiles"][0]["tile"] = json!("not_a_u16");
        write_file(
            &bad_path,
            &serde_json::to_string_pretty(&raw).expect("pretty"),
        );

        let stack = ContentStack::mount([base.path()]).expect("opaque field passes kit shape");
        match stack.load_database() {
            Err(ContentError::Decode { doc, .. }) => assert_eq!(doc, "maps/room_00.json"),
            other => panic!("expected Decode error for opaque tile, got {other:?}"),
        }
        let report = validate_packs([base.path()]);
        assert!(
            report.diagnostics.iter().any(|d| d.code == "vfs.schema"),
            "{}",
            report.format_human()
        );
    }

    // 4. Cross-doc Pendulum map rules (missing exit, wind hazard target, duplicate id)
    // still resolve exact file/line/column/source_line via lazy SourcedRecord text.
    {
        let base = TempDir::new("cross-doc");
        write_synth_base_pack(base.path(), 2);

        let mut broken = synth_map("room_00", "Room 0", 4, 4, 1);
        broken.exits.push(MapExit {
            id: "to_nowhere".to_owned(),
            tile_x: 3,
            tile_y: 1,
            width: 1,
            height: 1,
            target_map: "missing_room".to_owned(),
            target_spawn: "start".to_owned(),
        });
        broken.wind_hazard = Some(WindHazardConfig {
            calm_ticks: 30,
            warning_ticks: 15,
            gust_ticks: 30,
            push_x_subpx: 4,
            push_y_subpx: 0,
            calm_flag: None,
            shelter_zones: Vec::new(),
            slip_zones: Vec::new(),
            slip_reset_map: Some("missing_reset".to_owned()),
            slip_reset_spawn: Some("start".to_owned()),
        });
        let room0_path = base.path().join("maps/room_00.json");
        write_file(
            &room0_path,
            &serde_json::to_string_pretty(&broken).expect("broken json"),
        );

        let dup_path = base.path().join("maps/room_dup.json");
        let dup_map = synth_map("room_01", "Duplicate Room 1", 4, 4, 2);
        write_file(
            &dup_path,
            &serde_json::to_string_pretty(&dup_map).expect("dup json"),
        );

        let report = validate_packs([base.path()]);
        for (code, expected_file, expected_needle) in [
            ("vfs.missing_map", room0_path.as_path(), "missing_room"),
            (
                "vfs.invalid_map_config",
                room0_path.as_path(),
                "wind_hazard",
            ),
            ("vfs.duplicate_id", dup_path.as_path(), "\"id\""),
        ] {
            let found = report
                .diagnostics
                .iter()
                .find(|d| d.code == code && d.file.as_deref() == Some(expected_file))
                .unwrap_or_else(|| {
                    panic!(
                        "missing {code} at {}:\n{}",
                        expected_file.display(),
                        report.format_human()
                    )
                });
            assert!(found.line.is_some() && found.column.is_some(), "{found:?}");
            assert!(
                found
                    .source_line
                    .as_deref()
                    .is_some_and(|line| line.contains(expected_needle)),
                "expected source line containing {expected_needle}, got {found:?}"
            );
        }
    }

    // 5. Unordered conflicting overlay map patches fail eagerly at mount + validate.
    {
        let base = TempDir::new("conflict-base");
        write_synth_base_pack(base.path(), 2);
        let mod_a = TempDir::new("conflict-a");
        let mod_b = TempDir::new("conflict-b");
        write_overlay(
            mod_a.path(),
            "mod_a",
            json!({}),
            &[("patches/maps/room_00.json", r#"{"name": "Alpha"}"#)],
        );
        write_overlay(
            mod_b.path(),
            "mod_b",
            json!({}),
            &[("patches/maps/room_00.json", r#"{"name": "Beta"}"#)],
        );
        match ContentStack::mount([base.path(), mod_a.path(), mod_b.path()]) {
            Err(ContentError::Pack { findings, rendered }) => {
                assert!(
                    findings
                        .iter()
                        .any(|f| matches!(*f.error.kind, KitPackErrorKind::Conflict { .. })),
                    "{rendered}"
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
        let report = validate_packs([base.path(), mod_a.path(), mod_b.path()]);
        assert!(
            report.diagnostics.iter().any(|d| d.code == "vfs.conflict"),
            "{}",
            report.format_human()
        );
    }
}

#[test]
fn compact_maps_hot_reload_preserves_state_and_rejects_broken_reload() {
    let base = TempDir::new("hot-reload");
    let orig_maps = write_synth_base_pack(base.path(), 3);

    let (report, stack) = validate_and_mount([base.path()]);
    assert!(report.is_ok(), "{}", report.format_human());
    let stack = stack.expect("initial stack");
    assert_all_files_parsed_once(stack.sources());
    let mut sim = WorldSim::new(stack.load_database().expect("db")).expect("sim");

    let mut save = sim.to_save_data();
    save.gold = 555;
    save.flags.insert("flag.reloaded".to_owned(), true);
    save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    save.player_y_subpx = (3 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    sim.restore_save(&save).expect("restore save");

    // 1. Valid edit on disk reloads via `validate_and_mount`, parses once,
    // updates the map, and preserves live sim state.
    let mut edited = orig_maps[0].clone();
    edited.name = "Room 0 Reloaded".to_owned();
    edited.layers[0].tiles[0].tile = 999;
    write_file(
        &base.path().join("maps/room_00.json"),
        &serde_json::to_string_pretty(&edited).expect("edited json"),
    );

    let (reload_report, reloaded_stack) = validate_and_mount([base.path()]);
    assert!(reload_report.is_ok(), "{}", reload_report.format_human());
    let reloaded_stack = reloaded_stack.expect("reloaded stack");
    assert_all_files_parsed_once(reloaded_stack.sources());
    let new_sim =
        WorldSim::new(reloaded_stack.load_database().expect("reloaded db")).expect("reloaded sim");
    let (sim, outcome) = new_sim
        .restore_hot_reload_snapshot(sim.hot_reload_snapshot())
        .expect("restore snapshot");
    assert!(outcome.state_preserved);
    assert_eq!(sim.gold(), 555);
    assert!(sim.flag("flag.reloaded"));
    assert_eq!(sim.current_map().name, "Room 0 Reloaded");
    assert_eq!(sim.current_map().layers[0].tiles[0].tile, 999);

    // 2. Broken edit on disk is rejected by `validate_and_mount` while the
    // already-mounted `reloaded_stack` still decodes its exact prior mount bytes.
    write_file(&base.path().join("maps/room_00.json"), "{broken reload");
    let (bad_report, bad_stack) = validate_and_mount([base.path()]);
    assert!(!bad_report.is_ok());
    assert!(bad_stack.is_none());
    let still_prior = reloaded_stack
        .load_database()
        .expect("prior mounted stack stays intact");
    assert_eq!(still_prior.maps["room_00"].name, "Room 0 Reloaded");
    assert_eq!(still_prior.maps["room_00"].layers[0].tiles[0].tile, 999);
}

#[test]
fn one_read_identity_and_incremental_reload_with_pendulum_content_spec() {
    let spec = content_spec();
    let root_src = Arc::new(CountingMutableSource::new("synth_root"));
    let manifest =
        ModFile::new("synth_base", "Synth Base", "0.1.0", PackKind::Base).with_game(PendulumExt {
            entry_map: Some("room_00".to_owned()),
            entry_spawn: Some("start".to_owned()),
        });
    root_src.set(
        MANIFEST_FILE,
        serde_json::to_vec(&manifest).expect("manifest"),
    );
    let room0 = synth_map("room_00", "Room 0", 6, 6, 10);
    let room1 = synth_map("room_01", "Room 1", 6, 6, 40);
    root_src.set(
        "maps/room_00.json",
        serde_json::to_string_pretty(&room0).expect("room0"),
    );
    root_src.set(
        "maps/room_01.json",
        serde_json::to_string_pretty(&room1).expect("room1"),
    );

    let mod_src = Arc::new(CountingMutableSource::new("synth_mod"));
    mod_src.set(
        MANIFEST_FILE,
        json!({
            "schema_version": 1,
            "id": "synth_mod",
            "name": "Synth Mod",
            "version": "0.1.0",
            "kind": "overlay",
            "requires": { "synth_base": "*" }
        })
        .to_string(),
    );

    let mut sources = SourceMap::new();
    let root_pack = open_pack::<PendulumExt>(root_src.clone(), &mut sources).expect("open root");
    let mod_pack = open_pack::<PendulumExt>(mod_src.clone(), &mut sources).expect("open mod");
    let mut content = load_checked(
        &spec,
        &[&root_pack, &mod_pack],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("load_checked");

    assert_eq!(root_src.read_count("maps/room_00.json"), 1);
    assert_eq!(root_src.read_count("maps/room_01.json"), 1);
    assert_all_files_parsed_once(&sources);

    // Silent mutation and deletion must not cause rereads or alter decoded maps.
    root_src.set("maps/room_00.json", "{corrupted");
    root_src.remove("maps/room_01.json");
    for (path, expected) in [("maps/room_00.json", &room0), ("maps/room_01.json", &room1)] {
        let Some(DocWire::File(val)) = content.value(path) else {
            panic!("missing {path}");
        };
        let decoded: MapDef = serde_json::from_value(val).expect("decode map");
        assert_eq!(&decoded, expected);
    }
    assert_eq!(root_src.read_count("maps/room_00.json"), 1);
    assert_eq!(root_src.read_count("maps/room_01.json"), 1);

    // Hot-reloading an overlay patch onto an unpatched compact map uses the
    // compact base snapshot with zero reread of the root file.
    mod_src.set("patches/maps/room_00.json", r#"{"name": "Overlay Room 0"}"#);
    let patch_path = RelPath::parse("patches/maps/room_00.json").expect("rel");
    let reloaded = content
        .reload(&mod_pack.manifest.id, &patch_path, &mut sources)
        .expect("reload overlay patch");
    assert_eq!(reloaded, Reloaded::Recomposed("maps/room_00.json".into()));
    assert_eq!(root_src.read_count("maps/room_00.json"), 1);
    let Some(DocWire::File(val)) = content.value("maps/room_00.json") else {
        panic!("patched room_00");
    };
    let patched: MapDef = serde_json::from_value(val).expect("decode patched");
    assert_eq!(patched.name, "Overlay Room 0");
    assert_eq!(patched.layers, room0.layers);

    // Reloading the broken root file is rejected and preserves prior state.
    let room0_path = RelPath::parse("maps/room_00.json").expect("rel");
    let err = content
        .reload(&root_pack.manifest.id, &room0_path, &mut sources)
        .expect_err("corrupted root map rejected");
    assert!(
        err.errors
            .iter()
            .any(|e| matches!(*e.kind, KitPackErrorKind::Syntax(_))),
        "{}",
        err.render(&sources)
    );
    assert_eq!(root_src.read_count("maps/room_00.json"), 2);
    let Some(DocWire::File(still)) = content.value("maps/room_00.json") else {
        panic!("still prior");
    };
    let still_map: MapDef = serde_json::from_value(still).expect("decode still");
    assert_eq!(still_map.name, "Overlay Room 0");

    // Valid root map reload updates the base while keeping the overlay patch
    // and never rereading untouched sibling `room_01`.
    let mut room0_v2 = room0;
    room0_v2.music = Some("theme_v2".to_owned());
    root_src.set(
        "maps/room_00.json",
        serde_json::to_string_pretty(&room0_v2).expect("v2"),
    );
    content
        .reload(&root_pack.manifest.id, &room0_path, &mut sources)
        .expect("valid root reload");
    assert_eq!(root_src.read_count("maps/room_00.json"), 3);
    assert_eq!(root_src.read_count("maps/room_01.json"), 1);
    let Some(DocWire::File(updated)) = content.value("maps/room_00.json") else {
        panic!("updated");
    };
    let updated_map: MapDef = serde_json::from_value(updated).expect("decode updated");
    assert_eq!(updated_map.name, "Overlay Room 0");
    assert_eq!(updated_map.music.as_deref(), Some("theme_v2"));
}

#[test]
fn pack_set_check_parses_each_file_once() {
    let base = TempDir::new("packset-check");
    write_synth_base_pack(base.path(), 4);
    let set = PackSet::open_dirs([base.path()]).expect("open");
    let plan = set.plan_in_order();
    let stack = set.check(&plan).expect("check");
    assert_all_files_parsed_once(stack.sources());
    let db = stack.load_database().expect("load_database");
    assert_eq!(db.maps.len(), 4);
    assert_all_files_parsed_once(stack.sources());
}

#[path = "compact_maps/attribution.rs"]
mod attribution;
