use std::collections::BTreeMap;
use std::path::PathBuf;

use pendulum_core::{ContentStack, TileSheet, decode_tile_sheet_png, map_tileset_bpps};
use pendulum_schema::MapDef;

/// Pre-decodes every unique tileset referenced across `maps` in parallel using scoped threads.
///
/// Sharing the resulting map by immutable reference avoids per-map `TileSheet` cloning during
/// whole-campaign verification while preserving deterministic issue ordering.
pub(crate) fn preload_all_tilesets_parallel(
    stack: &ContentStack,
    maps: &BTreeMap<String, MapDef>,
    issues: &mut Vec<String>,
) -> BTreeMap<String, TileSheet> {
    let mut specs: BTreeMap<String, (PathBuf, u8)> = BTreeMap::new();
    for map in maps.values() {
        for (id, bpp) in map_tileset_bpps(map) {
            if specs.contains_key(&id) {
                continue;
            }
            if let Some(path) = stack
                .resolve_file(format!("tilesets/{id}.png"))
                .or_else(|| stack.resolve_file(&id))
            {
                specs.insert(id, (path, bpp));
            }
        }
    }
    let items: Vec<(String, PathBuf, u8)> = specs
        .into_iter()
        .map(|(id, (path, bpp))| (id, path, bpp))
        .collect();
    if items.is_empty() {
        return BTreeMap::new();
    }

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(items.len());
    let chunk_size = items.len().div_ceil(workers);
    let results: Vec<Vec<(String, Result<TileSheet, String>)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(id, path, bpp)| (id.clone(), decode_tile_sheet_png(path, *bpp)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("tileset decode worker panicked"))
            .collect()
    });

    let mut out = BTreeMap::new();
    for batch in results {
        for (id, res) in batch {
            match res {
                Ok(sheet) => {
                    out.insert(id, sheet);
                }
                Err(err) => issues.push(err),
            }
        }
    }
    out
}

/// Loads all tileset PNGs referenced by `map` into `cache`, returning the map's subset.
#[cfg(test)]
pub(crate) fn load_tilesets_cached(
    stack: &ContentStack,
    map: &MapDef,
    cache: &mut BTreeMap<String, TileSheet>,
    issues: &mut Vec<String>,
) -> BTreeMap<String, TileSheet> {
    let mut out = BTreeMap::new();
    for (id, bpp) in map_tileset_bpps(map) {
        if !cache.contains_key(&id) {
            let Some(path) = stack
                .resolve_file(format!("tilesets/{id}.png"))
                .or_else(|| stack.resolve_file(&id))
            else {
                continue;
            };
            match decode_tile_sheet_png(&path, bpp) {
                Ok(sheet) => {
                    cache.insert(id.clone(), sheet);
                }
                Err(err) => issues.push(err),
            }
        }
        if let Some(sheet) = cache.get(&id) {
            out.insert(id, sheet.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::{ContentStack, TileSheetData};
    use pendulum_schema::{BlendMode, MapDef, MapKind, MapLayer, TileCell};

    use super::load_tilesets_cached;

    #[test]
    fn load_tilesets_cached_handles_8bit_indexed_png_without_overflow() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let pack_dir = std::env::temp_dir().join(format!(
            "pendulum-oracle-tileset-8bit-{}-{nanos}",
            std::process::id()
        ));
        let tilesets_dir = pack_dir.join("tilesets");
        fs::create_dir_all(&tilesets_dir).expect("create tilesets dir");
        fs::write(
            pack_dir.join("mod.json"),
            r#"{"schema_version":1,"id":"test_tileset","name":"Test","version":"0.1.0","kind":"base","game":{"pendulum":{"entry_map":"m"}}}"#,
        )
        .expect("write mod.json");

        // Importer always emits 8-bit indexed PNG tilesets; previously `unpack_indexed`
        // panicked with shift overflow (`1u8 << 8`) on this format.
        let png_path = tilesets_dir.join("ts_8bit.png");
        let mut indices = vec![0u8; 64];
        indices[0] = 1;
        indices[63] = 2;
        let palette = [0u8, 0, 0, 200, 100, 50, 10, 120, 240];
        {
            let file = File::create(&png_path).expect("create png");
            let mut encoder = png::Encoder::new(file, 8, 8);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(&palette);
            let mut writer = encoder.write_header().expect("write header");
            writer.write_image_data(&indices).expect("write data");
        }

        let stack = ContentStack::mount([pack_dir.as_path()]).expect("mount pack");
        let map = MapDef {
            id: "m".to_string(),
            name: "M".to_string(),
            width: 1,
            height: 1,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("ts_8bit".to_string()),
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: Some("ts_8bit".to_string()),
                tileset_bpp: Some(4),
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![TileCell::default()],
            }],
            collision: vec![false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let mut cache = BTreeMap::new();
        let mut issues = Vec::new();
        let loaded = load_tilesets_cached(&stack, &map, &mut cache, &mut issues);
        let _ = fs::remove_dir_all(&pack_dir);

        assert!(issues.is_empty(), "unexpected decode issues: {issues:?}");
        let sheet = loaded.get("ts_8bit").expect("loaded ts_8bit");
        assert_eq!(sheet.width, 8);
        assert_eq!(sheet.height, 8);
        match &sheet.data {
            TileSheetData::Indexed { indices: got, .. } => {
                assert_eq!(got.len(), 64);
                assert_eq!(got[0], 1);
                assert_eq!(got[63], 2);
            }
            other => panic!("expected indexed tilesheet, got {other:?}"),
        }
    }
}
