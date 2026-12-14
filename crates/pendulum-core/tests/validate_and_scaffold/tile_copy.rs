use super::*;

#[test]
fn validates_map_tile_copy_config_and_script_copy_tiles_bounds() {
    let dir = temp_dir("tile-copy-validate");
    scaffold_pack(
        &dir,
        &ScaffoldOptions {
            id: "tile_copy_pack".to_string(),
            name: "Tile Copy Pack".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold baseline pack");

    // 1. Without tile_copy, bounds check uses visible map dimensions (16x12).
    fs::write(
        dir.join("scripts/opening_clearing.script"),
        concat!(
            "handler init(\"opening_clearing\") {\n",
            "  copy_tiles(0, 0, 2, 2, 15, 0, 9)\n",
            "}\n",
        ),
    )
    .unwrap();
    let oob_report = validate_packs([&dir]);
    assert!(!oob_report.is_ok());
    assert!(
        oob_report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error && d.code == "script.out_of_bounds"),
        "expected script.out_of_bounds, got:\n{}",
        oob_report.format_human()
    );
    let boot_err = ContentStack::mount([&dir])
        .expect("mount pack")
        .load_database()
        .expect_err("boot must reject out-of-bounds copy_tiles");
    assert!(
        matches!(
            boot_err,
            pendulum_core::ContentError::InvalidScriptTileCopy { .. }
        ),
        "unexpected boot error: {boot_err}"
    );

    // 2. Adding a valid 24x20 tile_copy backing canvas makes (15, 0) + 2x2 valid!
    let map_path = dir.join("maps/opening_clearing.json");
    let mut map: MapDef =
        serde_json::from_str(&fs::read_to_string(&map_path).unwrap()).expect("parse map");
    map.tile_copy = Some(pendulum_schema::TileCopyConfig {
        cell_tiles: 1,
        canvas_width: 24,
        canvas_height: 20,
        crop_origin_x: 4,
        crop_origin_y: 4,
        patches: vec![pendulum_schema::TileCopyPatch {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            layers: vec![pendulum_schema::TileCopyLayerPatch {
                name: "bg1".to_string(),
                tiles: vec![pendulum_schema::TileCell::default(); 4],
            }],
            collision: vec![false; 4],
        }],
    });
    fs::write(&map_path, serde_json::to_string_pretty(&map).unwrap()).unwrap();
    let ok_report = validate_packs([&dir]);
    assert!(
        ok_report.is_ok(),
        "expected valid tile_copy pack:\n{}",
        ok_report.format_human()
    );
    let db = ContentStack::mount([&dir])
        .expect("mount valid tile_copy pack")
        .load_database()
        .expect("load valid tile_copy db");
    assert!(db.maps["opening_clearing"].tile_copy.is_some());

    // 3. Invalid patch length reports vfs.invalid_map_config and fails boot.
    map.tile_copy.as_mut().unwrap().patches[0].layers[0]
        .tiles
        .pop();
    fs::write(&map_path, serde_json::to_string_pretty(&map).unwrap()).unwrap();
    let bad_cfg_report = validate_packs([&dir]);
    assert!(
        bad_cfg_report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error && d.code == "vfs.invalid_map_config"),
        "expected vfs.invalid_map_config, got:\n{}",
        bad_cfg_report.format_human()
    );
    let cfg_err = ContentStack::mount([&dir])
        .expect("mount bad cfg pack")
        .load_database()
        .expect_err("boot must reject bad tile_copy patch");
    assert!(
        matches!(cfg_err, pendulum_core::ContentError::InvalidTileCopy { .. }),
        "unexpected boot error: {cfg_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_packs_and_load_database_agree_on_oversized_map_and_shared_script_copy_tiles() {
    // 1. Oversized map without `tile_copy` (> MAX_TILE_COPY_CANVAS_TILES): `validate_packs`
    //    must report an error instead of silently skipping while `load_database` rejects boot.
    let dir_big = temp_dir("tile-copy-oversized");
    scaffold_pack(
        &dir_big,
        &ScaffoldOptions {
            id: "tile_copy_big".to_string(),
            name: "Tile Copy Big".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold oversized pack");
    let big_map_path = dir_big.join("maps/opening_clearing.json");
    let mut big_map: MapDef =
        serde_json::from_str(&fs::read_to_string(&big_map_path).unwrap()).expect("parse map");
    big_map.width = 513;
    big_map.height = 512;
    big_map.tile_copy = None;
    big_map.layers.clear();
    big_map.collision = vec![false; 513 * 512];
    fs::write(&big_map_path, serde_json::to_string(&big_map).unwrap()).unwrap();
    fs::write(
        dir_big.join("scripts/opening_clearing.script"),
        concat!(
            "handler init(\"opening_clearing\") {\n",
            "  copy_tiles(0, 0, 1, 1, 1, 0, 1)\n",
            "}\n",
        ),
    )
    .unwrap();
    let big_report = validate_packs([&dir_big]);
    assert!(
        !big_report.is_ok(),
        "validate_packs must reject copy_tiles on oversized map matching load_database"
    );
    assert!(matches!(
        ContentStack::mount([&dir_big])
            .expect("mount big pack")
            .load_database(),
        Err(pendulum_core::ContentError::InvalidScriptTileCopy { .. })
    ));
    let _ = fs::remove_dir_all(&dir_big);

    // 2. Shared script bound to differently-sized maps: `handler init("opening_clearing")`
    //    must be validated against `opening_clearing` (16x12), not sibling `alcove` (4x4).
    let dir_shared = temp_dir("tile-copy-shared");
    scaffold_pack(
        &dir_shared,
        &ScaffoldOptions {
            id: "tile_copy_shared".to_string(),
            name: "Tile Copy Shared".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold shared pack");
    let base_map_path = dir_shared.join("maps/opening_clearing.json");
    let base_map: MapDef =
        serde_json::from_str(&fs::read_to_string(&base_map_path).unwrap()).expect("parse map");
    let mut alcove = base_map;
    alcove.id = "alcove".to_string();
    alcove.name = "Alcove".to_string();
    alcove.width = 4;
    alcove.height = 4;
    alcove.layers.clear();
    alcove.collision = vec![false; 16];
    alcove.actors.clear();
    alcove.spawns[0].tile_x = 0;
    alcove.spawns[0].tile_y = 0;
    fs::write(
        dir_shared.join("maps/alcove.json"),
        serde_json::to_string_pretty(&alcove).unwrap(),
    )
    .unwrap();
    fs::write(
        dir_shared.join("scripts/opening_clearing.script"),
        concat!(
            "handler init(\"opening_clearing\") {\n",
            "  copy_tiles(0, 0, 1, 1, 10, 0, 1)\n",
            "}\n",
        ),
    )
    .unwrap();
    let shared_report = validate_packs([&dir_shared]);
    assert!(
        shared_report.is_ok(),
        "handler-scoped copy_tiles on opening_clearing should not fail against alcove:\n{}",
        shared_report.format_human()
    );
    ContentStack::mount([&dir_shared])
        .expect("mount shared pack")
        .load_database()
        .expect("load shared pack db");
    let _ = fs::remove_dir_all(&dir_shared);
}
