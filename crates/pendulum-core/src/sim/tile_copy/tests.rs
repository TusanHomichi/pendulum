use std::collections::BTreeMap;

use pendulum_schema::{
    ActorSpawn, BlendMode, MapDef, MapKind, MapLayer, MapSpawn, SpawnAnchor, TileCell,
    TileCopyConfig, TileCopyLayerPatch, TileCopyPatch,
};

use crate::script::ScriptProgram;
use crate::sim::InputFrame;
use crate::vfs::GameDatabase;

use super::*;

fn cell(tile: u16) -> TileCell {
    TileCell {
        tile,
        ..TileCell::default()
    }
}

fn make_layer(name: &str, z_order: i16, tiles: Vec<TileCell>) -> MapLayer {
    MapLayer {
        name: name.to_string(),
        z_order,
        tileset: None,
        tileset_bpp: None,
        blend: BlendMode::Normal,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y: 1.0,
        overlay: None,
        tiles,
    }
}

fn make_test_map(
    width: u16,
    height: u16,
    layers: Vec<MapLayer>,
    collision: Vec<bool>,
    tile_copy: Option<TileCopyConfig>,
    script: Option<&str>,
) -> MapDef {
    MapDef {
        id: "room".to_string(),
        name: "Room".to_string(),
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
        script: script.map(str::to_string),
        tile_animations: Vec::new(),
        tile_copy,
        layers,
        collision,
        spawns: vec![MapSpawn {
            id: "start".to_string(),
            tile_x: 0,
            tile_y: 0,
            facing: "down".to_string(),
            anchor: SpawnAnchor::Center,
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

fn make_db(map: MapDef, script_src: Option<&str>) -> GameDatabase {
    let mut maps = BTreeMap::new();
    let entry_map = map.id.clone();
    maps.insert(map.id.clone(), map);
    let mut scripts = BTreeMap::new();
    if let Some(src) = script_src {
        scripts.insert(
            "room".to_string(),
            ScriptProgram::parse(src).expect("parse synthetic script"),
        );
    }
    GameDatabase {
        pack_ids: vec!["test".to_string()],
        entry_map,
        entry_spawn: Some("start".to_string()),
        characters: BTreeMap::new(),
        enemies: BTreeMap::new(),
        enemy_ai: BTreeMap::new(),
        techs: BTreeMap::new(),
        items: BTreeMap::new(),
        shops: BTreeMap::new(),
        eras: BTreeMap::new(),
        minigames: BTreeMap::new(),
        endings: BTreeMap::new(),
        flags: BTreeMap::new(),
        dialogue: BTreeMap::new(),
        maps,
        scripts,
        palettes: BTreeMap::new(),
        sprite_anims: BTreeMap::new(),
        rules: Default::default(),
        presentation: Default::default(),
    }
}

fn tile_ids(map: &MapDef, layer_name: &str) -> Vec<u16> {
    map.layers
        .iter()
        .find(|l| l.name == layer_name)
        .expect("layer exists")
        .tiles
        .iter()
        .map(|c| c.tile)
        .collect()
}

#[test]
fn overlap_all_four_directions_match_in_place_row_major_mvn_order() {
    // 4x4 single-tile map with distinct tile IDs 1..=16.
    let initial: Vec<TileCell> = (1u16..=16).map(cell).collect();

    // 1. Vertical downward overlap (dst_y > src_y): rows smear downward.
    let map_down = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, initial.clone())],
        vec![false; 16],
        None,
        Some("room"),
    );
    let sim_down = WorldSim::new(make_db(
        map_down,
        Some(
            r#"
            handler init("room") {
                copy_tiles(0, 0, 2, 3, 0, 1, 1)
            }
            "#,
        ),
    ))
    .expect("boot down overlap");
    // Row 0 = [1,2], copied into row 1 -> [1,2], then row 1 into row 2 -> [1,2], then row 2 into row 3 -> [1,2].
    assert_eq!(
        tile_ids(sim_down.current_map(), "bg1"),
        vec![
            1, 2, 3, 4, //
            1, 2, 7, 8, //
            1, 2, 11, 12, //
            1, 2, 15, 16,
        ]
    );

    // 2. Vertical upward overlap (dst_y < src_y): clean upward shift.
    let map_up = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, initial.clone())],
        vec![false; 16],
        None,
        Some("room"),
    );
    let sim_up = WorldSim::new(make_db(
        map_up,
        Some(
            r#"
            handler init("room") {
                copy_tiles(0, 1, 2, 3, 0, 0, 1)
            }
            "#,
        ),
    ))
    .expect("boot up overlap");
    assert_eq!(
        tile_ids(sim_up.current_map(), "bg1"),
        vec![
            5, 6, 3, 4, //
            9, 10, 7, 8, //
            13, 14, 11, 12, //
            13, 14, 15, 16,
        ]
    );

    // 3. Horizontal rightward overlap (dst_x > src_x): col 0 smears rightward.
    let map_right = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, initial.clone())],
        vec![false; 16],
        None,
        Some("room"),
    );
    let sim_right = WorldSim::new(make_db(
        map_right,
        Some(
            r#"
            handler init("room") {
                copy_tiles(0, 0, 3, 1, 1, 0, 1)
            }
            "#,
        ),
    ))
    .expect("boot right overlap");
    assert_eq!(tile_ids(sim_right.current_map(), "bg1")[0..4], [1, 1, 1, 1]);

    // 4. Horizontal leftward overlap (dst_x < src_x): clean leftward shift.
    let map_left = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, initial)],
        vec![false; 16],
        None,
        Some("room"),
    );
    let sim_left = WorldSim::new(make_db(
        map_left,
        Some(
            r#"
            handler init("room") {
                copy_tiles(1, 0, 3, 1, 0, 0, 1)
            }
            "#,
        ),
    ))
    .expect("boot left overlap");
    assert_eq!(tile_ids(sim_left.current_map(), "bg1")[0..4], [2, 3, 4, 4]);
}

#[test]
fn layer_masks_select_individual_planes_and_bump_revision_only_on_visual_changes() {
    let map = make_test_map(
        4,
        2,
        vec![
            make_layer(
                "bg1",
                10,
                vec![10, 11, 0, 0, 12, 13, 0, 0]
                    .into_iter()
                    .map(cell)
                    .collect(),
            ),
            make_layer(
                "bg2",
                0,
                vec![20, 21, 0, 0, 22, 23, 0, 0]
                    .into_iter()
                    .map(cell)
                    .collect(),
            ),
            make_layer(
                "bg3",
                20,
                vec![30, 31, 0, 0, 32, 33, 0, 0]
                    .into_iter()
                    .map(cell)
                    .collect(),
            ),
        ],
        vec![true, false, false, false, false, true, false, false],
        None,
        None,
    );
    let mut sim = WorldSim::new(make_db(map, None)).expect("boot sim");
    assert_eq!(sim.map_tile_revision(), 0);

    // Collision-only copy updates collision without bumping visual revision.
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 2,
        dst_y: 0,
        mask: TILE_COPY_MASK_COLLISION,
    }));
    assert_eq!(sim.map_tile_revision(), 0);
    assert_eq!(
        sim.current_map().collision,
        vec![true, false, true, false, false, true, false, true]
    );
    assert_eq!(tile_ids(sim.current_map(), "bg1")[2], 0);
    assert_eq!(tile_ids(sim.current_map(), "bg2")[2], 0);
    assert_eq!(tile_ids(sim.current_map(), "bg3")[2], 0);

    // BG2-only copy modifies bg2 only and bumps revision to 1.
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 2,
        dst_y: 0,
        mask: TILE_COPY_MASK_BG2,
    }));
    assert_eq!(sim.map_tile_revision(), 1);
    assert_eq!(tile_ids(sim.current_map(), "bg1")[2], 0);
    assert_eq!(
        tile_ids(sim.current_map(), "bg2"),
        vec![20, 21, 20, 21, 22, 23, 22, 23]
    );
    assert_eq!(tile_ids(sim.current_map(), "bg3")[2], 0);

    // Re-applying identical BG2 copy leaves visible tiles unchanged -> no revision bump.
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 2,
        dst_y: 0,
        mask: TILE_COPY_MASK_BG2,
    }));
    assert_eq!(sim.map_tile_revision(), 1);

    // BG1 + BG3 combined mask updates both and bumps revision to 2.
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 2,
        dst_y: 0,
        mask: TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG3,
    }));
    assert_eq!(sim.map_tile_revision(), 2);
    assert_eq!(
        tile_ids(sim.current_map(), "bg1"),
        vec![10, 11, 10, 11, 12, 13, 12, 13]
    );
    assert_eq!(
        tile_ids(sim.current_map(), "bg3"),
        vec![30, 31, 30, 31, 32, 33, 32, 33]
    );

    // Base map in db stays immutable.
    assert_eq!(tile_ids(&sim.db().maps["room"], "bg1")[2], 0);
}

#[test]
fn offscreen_coords_crop_origin_metatiles_partial_crop_and_writable_scratch() {
    // Backing canvas: 6x6 cells at cell_tiles=2 (12x12 tiles).
    // Visible crop: origin (2, 2), size 4x4 tiles (cells 2..4 x 2..4).
    // Off-screen patch at (0, 0) size 2x2 cells (tiles 0..4 x 0..4) holds source art + solid collision.
    // Patch overlapping crop at (1, 1) size 2x2 cells: live map tiles at (2, 2) must win over patch!
    let mut live_bg1 = vec![cell(50); 16];
    live_bg1[0] = cell(99);
    let patch_00_bg1: Vec<TileCell> = (100u16..116).map(cell).collect();
    let patch_overlap_bg1 = vec![cell(77); 16];

    let map = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, live_bg1)],
        vec![false; 16],
        Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 6,
            canvas_height: 6,
            crop_origin_x: 2,
            crop_origin_y: 2,
            patches: vec![
                TileCopyPatch {
                    x: 4,
                    y: 0,
                    width: 2,
                    height: 2,
                    layers: vec![TileCopyLayerPatch {
                        name: "bg1".to_string(),
                        tiles: patch_00_bg1,
                    }],
                    collision: vec![true; 16],
                },
                TileCopyPatch {
                    x: 1,
                    y: 1,
                    width: 2,
                    height: 2,
                    layers: vec![TileCopyLayerPatch {
                        name: "bg1".to_string(),
                        tiles: patch_overlap_bg1,
                    }],
                    collision: vec![true; 16],
                },
            ],
        }),
        None,
    );
    let mut sim = WorldSim::new(make_db(map, None)).expect("boot crop sim");

    // 1. Copy visible cell (2, 2) into writable off-screen scratch at (4, 4).
    //    Destination is completely off-screen -> revision stays 0, live map untouched.
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 2,
        src_y: 2,
        width: 1,
        height: 1,
        dst_x: 4,
        dst_y: 4,
        mask: TILE_COPY_MASK_BG1 | TILE_COPY_MASK_COLLISION,
    }));
    assert_eq!(sim.map_tile_revision(), 0);
    // Live cell (2, 2) had tile 99 at top-left (authoritative over overlapping patch's 77).
    assert_eq!(tile_ids(sim.current_map(), "bg1")[0], 99);

    // 2. Partial crop overlap: copy disjoint 2x2 cells from off-screen (4, 0) to (1, 1)
    //    (cells 1..3 x 1..3, starting < crop_origin). Only bottom-right cell (2, 2) intersects
    //    visible crop -> local tiles (0..2, 0..2).
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 4,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 1,
        dst_y: 1,
        mask: TILE_COPY_MASK_BG1 | TILE_COPY_MASK_COLLISION,
    }));
    assert_eq!(sim.map_tile_revision(), 1);
    let bg1 = tile_ids(sim.current_map(), "bg1");
    // Patch (4,0) bottom-right cell = patch tiles rows 2..4, cols 2..4 -> [110, 111] and [114, 115].
    assert_eq!(bg1[0], 110);
    assert_eq!(bg1[1], 111);
    assert_eq!(bg1[4], 114);
    assert_eq!(bg1[5], 115);
    // Untouched visible cell (3, 3) stays 50.
    assert_eq!(bg1[15], 50);
    // Collision copied into local (0..2, 0..2) only.
    assert!(sim.current_map().collision[0]);
    assert!(sim.current_map().collision[5]);
    assert!(!sim.current_map().collision[15]);

    // 3. Copy back from writable off-screen scratch (4, 4) into visible (2, 2):
    //    restores original tile 99 and walkable collision=false!
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 4,
        src_y: 4,
        width: 1,
        height: 1,
        dst_x: 2,
        dst_y: 2,
        mask: TILE_COPY_MASK_BG1 | TILE_COPY_MASK_COLLISION,
    }));
    assert_eq!(sim.map_tile_revision(), 2);
    assert_eq!(tile_ids(sim.current_map(), "bg1")[0], 99);
    assert!(!sim.current_map().collision[0]);

    // 4. Self-overlapping diagonal 2x2 metatile copy (1, 1) -> (2, 2):
    //    cell (1, 1) (containing [100, 101; 104, 105] from step 2) writes to (2, 2),
    //    then cell (2, 2) (freshly written!) smears into (3, 3) in-place!
    assert!(sim.apply_tile_copy(AppliedTileCopy {
        src_x: 1,
        src_y: 1,
        width: 2,
        height: 2,
        dst_x: 2,
        dst_y: 2,
        mask: TILE_COPY_MASK_BG1,
    }));
    let bg1_after_diag = tile_ids(sim.current_map(), "bg1");
    assert_eq!(bg1_after_diag[0], 100);
    assert_eq!(bg1_after_diag[1], 101);
    assert_eq!(bg1_after_diag[10], 100);
    assert_eq!(bg1_after_diag[11], 101);
    assert_eq!(bg1_after_diag[14], 104);
    assert_eq!(bg1_after_diag[15], 105);
}

#[test]
fn rejects_invalid_tile_copy_configs_ops_overflows_and_excessive_logs() {
    // 1. Zero cell_tiles / excessive canvas allocation / crop out of bounds / bad patch.
    let mut bad_canvas = make_test_map(
        2,
        2,
        vec![make_layer("bg1", 10, vec![cell(1); 4])],
        vec![false; 4],
        Some(TileCopyConfig {
            cell_tiles: 0,
            canvas_width: 4,
            canvas_height: 4,
            crop_origin_x: 0,
            crop_origin_y: 0,
            patches: Vec::new(),
        }),
        None,
    );
    assert!(validate_map_tile_copy(&bad_canvas).is_err());

    // Excessive allocation (> MAX_TILE_COPY_CANVAS_TILES).
    bad_canvas.tile_copy = Some(TileCopyConfig {
        cell_tiles: 2,
        canvas_width: 512,
        canvas_height: 512,
        crop_origin_x: 0,
        crop_origin_y: 0,
        patches: Vec::new(),
    });
    assert!(validate_map_tile_copy(&bad_canvas).is_err());
    assert!(WorldSim::new(make_db(bad_canvas.clone(), None)).is_err());

    // Crop exceeds canvas.
    bad_canvas.tile_copy = Some(TileCopyConfig {
        cell_tiles: 1,
        canvas_width: 3,
        canvas_height: 3,
        crop_origin_x: 2,
        crop_origin_y: 0,
        patches: Vec::new(),
    });
    assert!(validate_map_tile_copy(&bad_canvas).is_err());

    // Patch length mismatch, unknown layer, missing layer on map, and duplicate layer.
    bad_canvas.tile_copy = Some(TileCopyConfig {
        cell_tiles: 1,
        canvas_width: 4,
        canvas_height: 4,
        crop_origin_x: 0,
        crop_origin_y: 0,
        patches: vec![TileCopyPatch {
            x: 2,
            y: 2,
            width: 2,
            height: 2,
            layers: vec![
                TileCopyLayerPatch {
                    name: "bg1".to_string(),
                    tiles: vec![cell(1); 3],
                },
                TileCopyLayerPatch {
                    name: "bg1".to_string(),
                    tiles: vec![cell(1); 4],
                },
                TileCopyLayerPatch {
                    name: "bg3".to_string(),
                    tiles: vec![cell(1); 4],
                },
                TileCopyLayerPatch {
                    name: "fog".to_string(),
                    tiles: vec![cell(1); 4],
                },
            ],
            collision: vec![true; 2],
        }],
    });
    let errs = collect_map_tile_copy_errors(&bad_canvas);
    assert!(errs.len() >= 5, "expected all patch errors, got {errs:?}");

    // 2. Runtime op bounds & u16 overflow rejection (no partial state mutation).
    let valid_map = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, (1u16..=16).map(cell).collect())],
        vec![false; 16],
        None,
        None,
    );
    let mut sim = WorldSim::new(make_db(valid_map, None)).expect("boot valid sim");
    for bad_op in [
        AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 0,
            height: 1,
            dst_x: 0,
            dst_y: 0,
            mask: 1,
        },
        AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 0,
            dst_y: 0,
            mask: 0,
        },
        AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 0,
            dst_y: 0,
            mask: 16,
        },
        AppliedTileCopy {
            src_x: u16::MAX,
            src_y: 0,
            width: 2,
            height: 1,
            dst_x: 0,
            dst_y: 0,
            mask: 1,
        },
        AppliedTileCopy {
            src_x: 3,
            src_y: 0,
            width: 2,
            height: 1,
            dst_x: 0,
            dst_y: 0,
            mask: 1,
        },
        AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 2,
            height: 1,
            dst_x: 3,
            dst_y: 0,
            mask: 1,
        },
    ] {
        assert!(!sim.apply_tile_copy(bad_op));
    }
    assert_eq!(sim.map_tile_revision(), 0);
    assert!(sim.map_tile_copies().is_empty());

    // 3. Repeated toggling compacts dead writes instead of growing replay log unboundedly.
    for _ in 0..400 {
        assert!(sim.apply_tile_copy(AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 3,
            dst_y: 3,
            mask: TILE_COPY_MASK_BG1,
        }));
        assert!(sim.apply_tile_copy(AppliedTileCopy {
            src_x: 1,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 3,
            dst_y: 3,
            mask: TILE_COPY_MASK_BG1,
        }));
    }
    assert_eq!(sim.map_tile_copies().len(), 1);
    assert_eq!(tile_ids(sim.current_map(), "bg1")[15], 2);

    // 4. Truly non-redundant overlapping shifts cap cleanly at MAX_SAVED_TILE_COPIES without partial edits.
    sim.reset_active_map_tiles();
    let shift = AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 2,
        height: 2,
        dst_x: 0,
        dst_y: 1,
        mask: TILE_COPY_MASK_BG1,
    };
    for _ in 0..MAX_SAVED_TILE_COPIES {
        assert!(sim.apply_tile_copy(shift));
    }
    assert_eq!(sim.map_tile_copies().len(), MAX_SAVED_TILE_COPIES);
    let before_rev = sim.map_tile_revision();
    assert!(!sim.apply_tile_copy(shift));
    assert_eq!(sim.map_tile_copies().len(), MAX_SAVED_TILE_COPIES);
    assert_eq!(sim.map_tile_revision(), before_rev);
}

mod conditional_reload;
mod persistence;
mod replay;
