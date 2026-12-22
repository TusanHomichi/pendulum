use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use pendulum_schema::{CharacterDef, CharacterStats, DialogueEntry, ItemDef, ItemKind};

use super::*;
use crate::save_store::SaveStore;
use crate::sim::SUBPIXELS_PER_PIXEL;

fn temp_save_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "pendulum-tile-copy-saves-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn make_character(name: &str) -> CharacterDef {
    CharacterDef {
        name: name.to_string(),
        sprite: name.to_lowercase(),
        portrait: None,
        level: 1,
        base_stats: CharacterStats {
            hp: 100,
            mp: 20,
            power: 10,
            speed: 10,
            magic: 10,
            defense: 10,
            magic_defense: 10,
        },
        hit: 0,
        evade: 0,
        starting_techs: Vec::new(),
        learnable_techs: Vec::new(),
        starting_equipment: Vec::new(),
        growth: None,
        exp_to_next: Vec::new(),
    }
}

#[test]
fn save_load_preserves_edits_without_double_applying_and_rejects_corrupt_saves_atomically() {
    let mut map = make_test_map(
        4,
        4,
        vec![make_layer("bg1", 10, (1u16..=16).map(cell).collect())],
        vec![false; 16],
        None,
        Some("room"),
    );
    map.actors.push(ActorSpawn {
        id: "lever".to_string(),
        name: "Lever".to_string(),
        sprite: "lever".to_string(),
        tile_x: 0,
        tile_y: 1,
        solid: true,
        tint: [255, 255, 255, 255],
    });
    let script = r#"
        handler init("room") {
            # Self-overlapping upward shift: double-applying would shift row 2 into row 0.
            copy_tiles(0, 1, 2, 2, 0, 0, 1)
        }
        handler activate("lever") {
            copy_tiles(2, 2, 2, 2, 2, 0, 1)
        }
    "#;

    let db = make_db(map, Some(script));
    let mut sim = WorldSim::new(db.clone()).expect("boot sim");
    // After init once: row 0 = [5,6,3,4], row 1 = [9,10,7,8], row 2 = [9,10,11,12].
    let after_init = tile_ids(sim.current_map(), "bg1");
    assert_eq!(after_init[0..4], [5, 6, 3, 4]);
    assert_eq!(after_init[4..8], [9, 10, 7, 8]);

    // 1. Save & restore right after init must NOT double-apply self-overlapping init copy!
    let init_save = sim.to_save_data();
    assert_eq!(init_save.map_tile_copies.len(), 1);
    let mut reloaded_init = WorldSim::new(db.clone()).expect("boot second sim");
    reloaded_init
        .restore_save(&init_save)
        .expect("restore init save");
    assert_eq!(tile_ids(reloaded_init.current_map(), "bg1"), after_init);

    // 2. Legacy save (without map_tile_copies field in JSON) replays init cleanly once.
    let mut legacy_json = serde_json::to_value(&init_save).expect("to json");
    legacy_json
        .as_object_mut()
        .unwrap()
        .remove("map_tile_copies");
    let legacy_save: SaveData =
        serde_json::from_value(legacy_json).expect("deserialize legacy save");
    assert!(legacy_save.map_tile_copies.is_empty());
    let mut reloaded_legacy = WorldSim::new(db.clone()).expect("boot third sim");
    reloaded_legacy
        .restore_save(&legacy_save)
        .expect("restore legacy save");
    assert_eq!(tile_ids(reloaded_legacy.current_map(), "bg1"), after_init);

    // 3. Interactive lever copy persists across save/load without double-applying init.
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    let after_lever = tile_ids(sim.current_map(), "bg1");
    assert_eq!(after_lever[0..4], [5, 6, 11, 12]);
    assert_eq!(after_lever[4..8], [9, 10, 15, 16]);
    let lever_save = sim.to_save_data();
    assert_eq!(lever_save.map_tile_copies.len(), 2);

    let mut reloaded_lever = WorldSim::new(db.clone()).expect("boot fourth sim");
    reloaded_lever
        .restore_save(&lever_save)
        .expect("restore lever save");
    assert_eq!(tile_ids(reloaded_lever.current_map(), "bg1"), after_lever);

    // 4. Corrupt save (valid op #0, OOB op #1) fails atomically without mutating live sim.
    let mut corrupt = lever_save.clone();
    corrupt.map_tile_copies.push(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 1,
        height: 1,
        dst_x: 4,
        dst_y: 0,
        mask: 1,
    });
    assert!(matches!(
        reloaded_lever.restore_save(&corrupt),
        Err(SimError::InvalidTileCopy { .. })
    ));
    assert_eq!(tile_ids(reloaded_lever.current_map(), "bg1"), after_lever);

    // 5. Oversized replay log in save is rejected cleanly.
    let mut huge = lever_save;
    huge.map_tile_copies = vec![
        AppliedTileCopy {
            src_x: 0,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 1,
            dst_y: 0,
            mask: 1,
        };
        MAX_SAVED_TILE_COPIES + 1
    ];
    assert!(matches!(
        reloaded_lever.restore_save(&huge),
        Err(SimError::InvalidTileCopy { .. })
    ));
}

#[test]
fn hot_reload_re_evaluates_init_preserves_interactive_and_keeps_player_on_opened_bridge() {
    // Tile (2, 1) is solid in static map, but `init` opens it by copying walkable (0, 0).
    let make_bridge_db = |init_tile_src_x: u16, map_w: u16| {
        let cells = usize::from(map_w) * 2;
        let mut bg1 = vec![cell(1); cells];
        bg1[0] = cell(10);
        bg1[1] = cell(20);
        let mut collision = vec![false; cells];
        if map_w >= 3 {
            // Tile (2, 1) is statically solid!
            collision[usize::from(map_w) + 2] = true;
        }
        let mut map = make_test_map(
            map_w,
            2,
            vec![make_layer("bg1", 10, bg1)],
            collision,
            None,
            Some("room"),
        );
        map.actors.push(ActorSpawn {
            id: "switch".to_string(),
            name: "Switch".to_string(),
            sprite: "switch".to_string(),
            tile_x: 0,
            tile_y: 1,
            solid: true,
            tint: [255, 255, 255, 255],
        });
        let script = if map_w >= 3 {
            format!(
                r#"
                handler init("room") {{
                    copy_tiles({init_tile_src_x}, 0, 1, 1, 2, 1, 9)
                }}
                handler activate("switch") {{
                    copy_tiles(1, 0, 1, 1, 2, 0, 1)
                }}
                "#
            )
        } else {
            r#"
            handler init("room") {
                copy_tiles(0, 0, 1, 1, 1, 1, 1)
            }
            "#
            .to_string()
        };
        make_db(map, Some(&script))
    };

    let mut sim = WorldSim::new(make_bridge_db(0, 4)).expect("boot bridge sim");
    // Verify bridge tile (2, 1) became walkable with tile 10.
    assert!(!sim.current_map().collision[4 + 2]);
    assert_eq!(tile_ids(sim.current_map(), "bg1")[4 + 2], 10);

    // Stand player directly on the CopyTiles-opened bridge tile (2, 1).
    let mut on_bridge = sim.to_save_data();
    on_bridge.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    on_bridge.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;
    sim.restore_save(&on_bridge)
        .expect("place player on bridge");

    // 1. Hot reload with edited `init` (now copies tile 20 from x=1 instead of 10 from x=0).
    //    `portable_save_data` keeps exact active edits for disk slots, while
    //    `hot_reload_snapshot` marks init-only copies as `ReevaluateInit` so the new `init`
    //    takes effect and a player standing on the CopyTiles-opened tile (2, 1) is NOT relocated.
    let portable_init = sim.portable_save_data();
    assert_eq!(portable_init.map_tile_copies.len(), 1);
    let reload_init = sim.hot_reload_snapshot();
    assert_eq!(
        reload_init.tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
    let reloaded = WorldSim::new(make_bridge_db(1, 4)).expect("mount edited pack");
    let (reloaded, outcome) = reloaded
        .restore_hot_reload_snapshot(reload_init)
        .expect("remount");
    assert!(outcome.state_preserved);
    assert!(
        outcome.note.is_none(),
        "player on opened bridge should not be relocated: {:?}",
        outcome.note
    );
    assert_eq!(
        reloaded.to_save_data().player_x_subpx,
        (2 * 16 + 8) * SUBPIXELS_PER_PIXEL
    );
    assert_eq!(tile_ids(reloaded.current_map(), "bg1")[4 + 2], 20);
    // A second consecutive hot reload still sees `ReevaluateInit` and picks up another init edit.
    let reload_init_again = reloaded.hot_reload_snapshot();
    assert_eq!(
        reload_init_again.tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
    let reloaded_again = WorldSim::new(make_bridge_db(0, 4)).expect("mount second edited pack");
    let (reloaded_again, outcome_again) = reloaded_again
        .restore_hot_reload_snapshot(reload_init_again)
        .expect("second remount");
    assert!(outcome_again.state_preserved);
    assert_eq!(tile_ids(reloaded_again.current_map(), "bg1")[4 + 2], 10);

    // 2. Interactive switch edit survives hot reload via `hot_reload_snapshot` (`PreserveActive`).
    let mut sim_interactive = WorldSim::new(make_bridge_db(0, 4)).expect("boot interactive");
    sim_interactive.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    assert_eq!(tile_ids(sim_interactive.current_map(), "bg1")[2], 20);
    let reload_interactive = sim_interactive.hot_reload_snapshot();
    assert_eq!(
        reload_interactive.tile_edits,
        HotReloadTileEditPolicy::PreserveActive
    );
    assert_eq!(reload_interactive.save.map_tile_copies.len(), 2);

    let reloaded_interactive =
        WorldSim::new(make_bridge_db(0, 4)).expect("mount reload for interactive");
    let (reloaded_interactive, outcome2) = reloaded_interactive
        .restore_hot_reload_snapshot(reload_interactive.clone())
        .expect("remount");
    assert!(outcome2.state_preserved);
    assert_eq!(tile_ids(reloaded_interactive.current_map(), "bg1")[2], 20);

    // 3. Shrinking the map invalidates prior interactive copy coordinates -> hot reload drops
    //    stale copies cleanly, re-runs new init, and still preserves state!
    let reloaded_shrunk = WorldSim::new(make_bridge_db(0, 2)).expect("mount shrunk map");
    let (reloaded_shrunk, outcome3) = reloaded_shrunk
        .restore_hot_reload_snapshot(reload_interactive)
        .expect("remount");
    assert!(outcome3.state_preserved);
    assert!(
        outcome3
            .note
            .as_deref()
            .is_some_and(|note| note.contains("edits"))
    );
    assert_eq!(tile_ids(reloaded_shrunk.current_map(), "bg1")[3], 10);
}

#[test]
fn reload_uses_the_movement_footprint_and_vertex_spawns_without_cloning_the_pack() {
    // At (1, 1) the floor tile itself is free but the top-left corner is solid.
    // The safe declared spawn is a vertex as well, so snapping to the tile
    // center at (2, 1) would move the actor eight extra pixels on each axis.
    let mut map = make_test_map(
        3,
        2,
        vec![make_layer("bg1", 0, (0..6).map(cell).collect())],
        vec![true, false, false, false, false, false],
        None,
        None,
    );
    let spawn = &mut map.spawns[0];
    spawn.tile_x = 2;
    spawn.tile_y = 1;
    spawn.anchor = SpawnAnchor::Origin;
    let sim = WorldSim::new(make_db(map, None)).expect("boot");
    let source = sim.db.maps["room"].layers[0].tiles.as_ptr();
    let tile = 16 * SUBPIXELS_PER_PIXEL;
    let mut snapshot = sim.hot_reload_snapshot();
    snapshot.save.player_x_subpx = tile;
    snapshot.save.player_y_subpx = tile;
    let (sim, outcome) = sim.restore_hot_reload_snapshot(snapshot).expect("reload");
    assert!(outcome.state_preserved);
    assert!(outcome.note.is_some());
    assert_eq!((sim.player_x_subpx, sim.player_y_subpx), (2 * tile, tile));
    assert_eq!(
        (sim.prev_player_x_subpx, sim.prev_player_y_subpx),
        (2 * tile, tile)
    );
    assert!(!sim.is_map_blocked(sim.player_x_subpx, sim.player_y_subpx));
    assert_eq!(sim.db.maps["room"].layers[0].tiles.as_ptr(), source);
    let mut out_of_range = sim.hot_reload_snapshot();
    out_of_range.save.player_x_subpx = i32::MAX;
    out_of_range.save.player_y_subpx = i32::MIN;
    let (sim, res) = sim
        .restore_hot_reload_snapshot(out_of_range)
        .expect("recover from invalid saved position");
    assert!(res.state_preserved);
    assert_eq!((sim.player_x_subpx, sim.player_y_subpx), (2 * tile, tile));
}

#[test]
fn portable_save_preserves_new_game_and_oneshot_init_tile_copies() {
    let dir = temp_save_dir("new-game-oneshot");
    let store = SaveStore::new(&dir);

    // 1. copy_tiles inside `new_game` must survive portable save/load, disk SaveStore,
    //    and hot reload (since `new_game` does not re-run on map re-entry).
    let map_ng = make_test_map(
        2,
        1,
        vec![make_layer("bg1", 10, vec![cell(7), cell(1)])],
        vec![false; 2],
        None,
        Some("room"),
    );
    let ng_script = r#"
        handler new_game("room") {
            copy_tiles(0, 0, 1, 1, 1, 0, 1)
        }
    "#;
    let db_ng = make_db(map_ng, Some(ng_script));
    let sim_ng = WorldSim::new(db_ng.clone()).expect("boot new_game sim");
    assert_eq!(tile_ids(sim_ng.current_map(), "bg1"), vec![7, 7]);
    let portable_ng = sim_ng.portable_save_data();
    assert_eq!(portable_ng.map_tile_copies.len(), 1);
    let mut loaded_ng = WorldSim::new(db_ng.clone()).expect("boot fresh sim");
    loaded_ng
        .restore_save(&portable_ng)
        .expect("restore portable save");
    assert_eq!(tile_ids(loaded_ng.current_map(), "bg1"), vec![7, 7]);

    store.save_slot(1, &sim_ng).expect("save new_game slot 1");
    let mut disk_ng = WorldSim::new(db_ng.clone()).expect("boot disk new_game sim");
    store
        .load_slot(1, &mut disk_ng)
        .expect("load new_game slot 1");
    assert_eq!(tile_ids(disk_ng.current_map(), "bg1"), vec![7, 7]);

    let reload_ng = sim_ng.hot_reload_snapshot();
    assert_eq!(
        reload_ng.tile_edits,
        HotReloadTileEditPolicy::PreserveActive
    );
    let (reloaded_ng, ng_outcome) = WorldSim::new(db_ng)
        .expect("mount reload new_game sim")
        .restore_hot_reload_snapshot(reload_ng)
        .expect("hot reload new_game");
    assert!(ng_outcome.state_preserved);
    assert_eq!(tile_ids(reloaded_ng.current_map(), "bg1"), vec![7, 7]);

    // 1b. `new_game` copy_tiles combined with self-overlapping `init` copy_tiles survives
    //     SaveStore round-trip without dropping `new_game` or double-applying `init`.
    let map_combo = make_test_map(
        4,
        1,
        vec![make_layer(
            "bg1",
            10,
            vec![cell(11), cell(22), cell(33), cell(44)],
        )],
        vec![false; 4],
        None,
        Some("room"),
    );
    let combo_script = r#"
        handler new_game("room") {
            copy_tiles(0, 0, 1, 1, 3, 0, 1)
        }
        handler init("room") {
            copy_tiles(1, 0, 2, 1, 0, 0, 1)
        }
    "#;
    let db_combo = make_db(map_combo, Some(combo_script));
    let sim_combo = WorldSim::new(db_combo.clone()).expect("boot combo sim");
    // new_game: [11, 22, 33, 11]; then init shifts [1..3]->[0..2]: [22, 33, 33, 11].
    assert_eq!(
        tile_ids(sim_combo.current_map(), "bg1"),
        vec![22, 33, 33, 11]
    );
    assert_eq!(
        sim_combo.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::PreserveActive
    );
    store.save_slot(1, &sim_combo).expect("save combo slot 1");
    let mut disk_combo = WorldSim::new(db_combo).expect("boot disk combo sim");
    store
        .load_slot(1, &mut disk_combo)
        .expect("load combo slot 1");
    assert_eq!(
        tile_ids(disk_combo.current_map(), "bg1"),
        vec![22, 33, 33, 11]
    );

    // 2. One-shot flag-guarded `init` copy_tiles must survive `portable_save_data()`
    //    and `SaveStore::save_slot` / `load_slot`.
    let map_once = make_test_map(
        2,
        1,
        vec![make_layer("bg1", 10, vec![cell(9), cell(1)])],
        vec![false; 2],
        None,
        Some("room"),
    );
    let once_script = r#"
        handler init("room") {
            if not flag("once") {
                set_flag("once", true)
                copy_tiles(0, 0, 1, 1, 1, 0, 1)
            }
        }
    "#;
    let db_once = make_db(map_once, Some(once_script));
    let sim_once = WorldSim::new(db_once.clone()).expect("boot oneshot sim");
    assert_eq!(tile_ids(sim_once.current_map(), "bg1"), vec![9, 9]);
    let portable_once = sim_once.portable_save_data();
    assert_eq!(portable_once.map_tile_copies.len(), 1);
    let mut loaded_once = WorldSim::new(db_once.clone()).expect("boot fresh oneshot sim");
    loaded_once
        .restore_save(&portable_once)
        .expect("restore oneshot portable save");
    assert_eq!(tile_ids(loaded_once.current_map(), "bg1"), vec![9, 9]);

    store.save_slot(2, &sim_once).expect("save oneshot slot 2");
    let mut disk_once = WorldSim::new(db_once).expect("boot disk oneshot sim");
    store
        .load_slot(2, &mut disk_once)
        .expect("load oneshot slot 2");
    assert_eq!(tile_ids(disk_once.current_map(), "bg1"), vec![9, 9]);
    assert!(disk_once.flag("once"));

    // 3. Post-init flag drift (an NPC flips the flag `init` checked without touching tiles):
    //    disk save slot still preserves the exact active tiles from before the flag flip.
    let mut map_drift = make_test_map(
        2,
        2,
        vec![make_layer(
            "bg1",
            10,
            vec![cell(8), cell(1), cell(2), cell(3)],
        )],
        vec![false; 4],
        None,
        Some("room"),
    );
    map_drift.actors.push(ActorSpawn {
        id: "npc".to_string(),
        name: "NPC".to_string(),
        sprite: "npc".to_string(),
        tile_x: 0,
        tile_y: 1,
        solid: true,
        tint: [255, 255, 255, 255],
    });
    let drift_script = r#"
        handler init("room") {
            if not flag("drifted") {
                copy_tiles(0, 0, 1, 1, 1, 0, 1)
            }
        }
        handler activate("npc") {
            set_flag("drifted", true)
        }
    "#;
    let db_drift = make_db(map_drift, Some(drift_script));
    let mut sim_drift = WorldSim::new(db_drift.clone()).expect("boot drift sim");
    assert_eq!(tile_ids(sim_drift.current_map(), "bg1")[1], 8);
    sim_drift.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    assert!(sim_drift.flag("drifted"));
    assert_eq!(tile_ids(sim_drift.current_map(), "bg1")[1], 8);
    store.save_slot(3, &sim_drift).expect("save drift slot 3");
    let mut disk_drift = WorldSim::new(db_drift).expect("boot disk drift sim");
    store
        .load_slot(3, &mut disk_drift)
        .expect("load drift slot 3");
    assert!(disk_drift.flag("drifted"));
    assert_eq!(tile_ids(disk_drift.current_map(), "bg1")[1], 8);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_save_and_hot_reload_evaluate_init_with_saved_gold() {
    let mut bg1 = vec![cell(1); 8];
    bg1[0] = cell(10);
    let mut collision = vec![false; 8];
    collision[4 + 2] = true; // tile (2, 1) is statically solid
    let map = make_test_map(
        4,
        2,
        vec![make_layer("bg1", 10, bg1)],
        collision,
        None,
        Some("room"),
    );
    let script = r#"
        handler init("room") {
            if has_gold(100) {
                copy_tiles(0, 0, 1, 1, 2, 1, 9)
            }
        }
    "#;
    let db = make_db(map, Some(script));
    let mut sim = WorldSim::new(db.clone()).expect("boot sim");
    let mut rich = sim.to_save_data();
    rich.gold = 100;
    sim.restore_save(&rich).expect("set gold");
    // Even without re-entering manually, `restore_save` evaluated `init` with saved gold.
    assert!(!sim.current_map().collision[4 + 2]);
    assert_eq!(tile_ids(sim.current_map(), "bg1")[4 + 2], 10);

    let mut reload_snapshot = sim.hot_reload_snapshot();
    assert_eq!(
        reload_snapshot.tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
    reload_snapshot.save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    reload_snapshot.save.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;

    // Fresh sim (gold=0) restoring via hot reload must evaluate `init` with saved gold
    // so the bridge stays open and the player is not falsely relocated.
    let reloaded = WorldSim::new(db).expect("boot fresh reload sim");
    let (reloaded, outcome) = reloaded
        .restore_hot_reload_snapshot(reload_snapshot)
        .expect("hot reload with saved gold");
    assert!(outcome.state_preserved);
    assert!(
        outcome.note.is_none(),
        "player on gold-gated opened bridge should not be relocated: {:?}",
        outcome.note
    );
    assert!(!reloaded.current_map().collision[4 + 2]);
    assert_eq!(tile_ids(reloaded.current_map(), "bg1")[4 + 2], 10);
    assert_eq!(
        reloaded.to_save_data().player_x_subpx,
        (2 * 16 + 8) * SUBPIXELS_PER_PIXEL
    );
}

#[test]
fn restore_save_and_hot_reload_evaluate_conditional_init_for_gold_inventory_party_and_flags() {
    let build_db = |tile_src_x: u16| {
        // 5x2 map: row 0 holds source tiles [10, 20, 30, 40, 50], row 1 has solid bridges
        // at x = 1 (gold), x = 2 (inventory), x = 3 (party), x = 4 (flag).
        let mut bg1 = vec![cell(1); 10];
        bg1[0] = cell(10);
        bg1[1] = cell(20);
        bg1[2] = cell(30);
        bg1[3] = cell(40);
        bg1[4] = cell(50);
        let mut collision = vec![false; 10];
        for col in 1..=4 {
            collision[5 + col] = true;
        }
        let map = make_test_map(
            5,
            2,
            vec![make_layer("bg1", 10, bg1)],
            collision,
            None,
            Some("room"),
        );
        let script = format!(
            r#"
            handler init("room") {{
                add_var("init_runs", 1)
                if has_gold(100) {{
                    copy_tiles({tile_src_x}, 0, 1, 1, 1, 1, 9)
                }}
                if has_item("item.bridge_key", 1) {{
                    copy_tiles({tile_src_x}, 0, 1, 1, 2, 1, 9)
                }}
                if in_party("pc_1") {{
                    copy_tiles({tile_src_x}, 0, 1, 1, 3, 1, 9)
                }}
                if flag("bridge_unlocked") {{
                    copy_tiles({tile_src_x}, 0, 1, 1, 4, 1, 9)
                }}
            }}
            "#
        );
        let mut db = make_db(map, Some(&script));
        db.characters
            .insert("pc_0".to_string(), make_character("Hero"));
        db.characters
            .insert("pc_1".to_string(), make_character("Ally"));
        db.items.insert(
            "item.bridge_key".to_string(),
            ItemDef {
                name: "Bridge Key".to_string(),
                kind: ItemKind::KeyItem,
                price: 0,
                power: 0,
                description: "Opens the bridge.".to_string(),
                ..ItemDef::default()
            },
        );
        db
    };

    let db_v1 = build_db(0);
    let sim = WorldSim::new(db_v1.clone()).expect("boot baseline sim");
    // Baseline has gold=0, empty inventory, party=[pc_0], flag=false -> all 4 bridges solid.
    for col in 1..=4 {
        assert!(sim.current_map().collision[5 + col]);
    }

    // Legacy/empty-copies save with gold, item, party member, and flag all set.
    let mut rich_save = sim.to_save_data();
    rich_save.gold = 100;
    rich_save.inventory.insert("item.bridge_key".to_string(), 1);
    rich_save.party = vec!["pc_0".to_string(), "pc_1".to_string()];
    rich_save.roster = vec!["pc_0".to_string(), "pc_1".to_string()];
    rich_save.flags.insert("bridge_unlocked".to_string(), true);
    rich_save.vars.insert("init_runs".to_string(), 7);
    rich_save.player_x_subpx = (3 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    rich_save.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;
    rich_save.map_tile_copies.clear();

    // 1. `restore_save` evaluates all four conditions against saved state without leaking
    //    `init`'s `add_var("init_runs", 1)` side effect.
    let mut restored = WorldSim::new(db_v1.clone()).expect("boot restore sim");
    restored
        .restore_save(&rich_save)
        .expect("restore conditional save");
    for col in 1..=4 {
        assert!(!restored.current_map().collision[5 + col]);
        assert_eq!(tile_ids(restored.current_map(), "bg1")[5 + col], 10);
    }
    assert_eq!(restored.gold(), 100);
    assert_eq!(restored.item_count("item.bridge_key"), 1);
    assert_eq!(restored.party(), &["pc_0", "pc_1"]);
    assert!(restored.flag("bridge_unlocked"));
    assert_eq!(restored.var("init_runs"), 7);

    // 2. Saving to a disk slot and reloading into a fresh sim preserves all four bridges
    //    AND retains `ReevaluateInit` provenance (since `init` reproduced them).
    let dir = temp_save_dir("conditional-init");
    let store = SaveStore::new(&dir);
    store.save_slot(1, &restored).expect("save slot 1");
    let mut disk_loaded = WorldSim::new(db_v1).expect("boot disk sim");
    store.load_slot(1, &mut disk_loaded).expect("load slot 1");
    for col in 1..=4 {
        assert!(!disk_loaded.current_map().collision[5 + col]);
        assert_eq!(tile_ids(disk_loaded.current_map(), "bg1")[5 + col], 10);
    }
    let reload_snapshot = disk_loaded.hot_reload_snapshot();
    assert_eq!(
        reload_snapshot.tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // 3. Hot reload onto a modified pack (`tile_src_x = 1`, tile 20) into a fresh sim
    //    re-evaluates `init` with restored gold/inventory/party/flags, updates all 4 tiles
    //    to 20, and keeps the player standing on the party-gated bridge at (3, 1).
    let (reloaded, outcome) = WorldSim::new(build_db(1))
        .expect("mount updated pack")
        .restore_hot_reload_snapshot(reload_snapshot)
        .expect("hot reload conditional init");
    assert!(outcome.state_preserved);
    assert!(
        outcome.note.is_none(),
        "player on party-gated bridge should not be relocated: {:?}",
        outcome.note
    );
    for col in 1..=4 {
        assert!(!reloaded.current_map().collision[5 + col]);
        assert_eq!(tile_ids(reloaded.current_map(), "bg1")[5 + col], 20);
    }
    assert_eq!(
        reloaded.to_save_data().player_x_subpx,
        (3 * 16 + 8) * SUBPIXELS_PER_PIXEL
    );
    assert_eq!(reloaded.var("init_runs"), 7);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn new_game_yield_and_warp_drain_boundaries_preserve_init_semantics() {
    // 1. Yielding `new_game` (say before finish) still queues `init` to run after dialogue.
    let map_yield = make_test_map(
        3,
        1,
        vec![make_layer("bg1", 10, vec![cell(5), cell(1), cell(2)])],
        vec![false; 3],
        None,
        Some("room"),
    );
    let yield_script = r#"
        handler new_game("room") {
            copy_tiles(0, 0, 1, 1, 1, 0, 1)
            say("intro")
        }
        handler init("room") {
            copy_tiles(0, 0, 1, 1, 2, 0, 1)
        }
    "#;
    let mut db_yield = make_db(map_yield, Some(yield_script));
    db_yield.dialogue.insert(
        "intro".to_string(),
        DialogueEntry {
            speaker: None,
            portrait: None,
            lines: vec!["Hello".to_string()],
        },
    );
    let mut sim_yield = WorldSim::new(db_yield).expect("boot yielding new_game");
    // `new_game` copied tile (1, 0) and yielded on dialogue; `init` has not run yet.
    assert_eq!(tile_ids(sim_yield.current_map(), "bg1"), vec![5, 5, 2]);
    assert_eq!(
        sim_yield.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::PreserveActive
    );
    // Dismiss dialogue -> queued `init` runs and copies tile (2, 0).
    sim_yield.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    assert_eq!(tile_ids(sim_yield.current_map(), "bg1"), vec![5, 5, 5]);

    // 2. Warping `new_game` transfers cleanly to the destination map without running
    //    the entry map's `init` afterwards.
    let map_entry = make_test_map(
        2,
        1,
        vec![make_layer("bg1", 10, vec![cell(3), cell(4)])],
        vec![false; 2],
        None,
        Some("room"),
    );
    let mut map_dest = make_test_map(
        2,
        1,
        vec![make_layer("bg1", 10, vec![cell(9), cell(1)])],
        vec![false; 2],
        None,
        Some("dest_script"),
    );
    map_dest.id = "dest".to_string();
    let mut db_warp = make_db(
        map_entry,
        Some(
            r#"
            handler new_game("room") {
                warp("dest", "start")
            }
            handler init("room") {
                set_flag("entry_init_ran", true)
            }
            "#,
        ),
    );
    db_warp.maps.insert("dest".to_string(), map_dest);
    db_warp.scripts.insert(
        "dest_script".to_string(),
        ScriptProgram::parse(
            r#"
            handler init("dest") {
                copy_tiles(0, 0, 1, 1, 1, 0, 1)
            }
            "#,
        )
        .expect("parse dest script"),
    );
    let sim_warp = WorldSim::new(db_warp).expect("boot warping new_game");
    assert_eq!(sim_warp.current_map().id, "dest");
    assert!(!sim_warp.flag("entry_init_ran"));
    assert_eq!(tile_ids(sim_warp.current_map(), "bg1"), vec![9, 9]);
    assert_eq!(
        sim_warp.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
}
