//! Synthetic map pack shared by loader and validation tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::manifest::{MANIFEST_FILE, PackKind};
use pendulum_schema::{
    BlendMode, MapDef, MapExit, MapKind, MapLayer, MapSpawn, PackManifest, PendulumExt,
    SpawnAnchor, TileCell,
};
use serde_json::{Value, json};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> Self {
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

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn write_file(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

pub(super) fn synth_map(id: &str, name: &str, width: u16, height: u16, seed: u16) -> MapDef {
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
        bottom_blank_rows: 0,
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
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 0.75,
            parallax_x: 1.0,
            parallax_y: 0.5,
            overlay: None,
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

pub(super) fn write_synth_base_pack(dir: &Path, map_count: usize) -> Vec<MapDef> {
    let manifest = PackManifest::try_new("synth_base", "Synth Base", "0.1.0", PackKind::Base)
        .expect("manifest")
        .with_game(PendulumExt {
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

pub(super) fn write_overlay(dir: &Path, id: &str, extra_manifest: Value, files: &[(&str, &str)]) {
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
