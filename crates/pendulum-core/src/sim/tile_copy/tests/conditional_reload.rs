use super::*;
use crate::sim::SUBPIXELS_PER_PIXEL;

#[test]
fn hot_reload_preserves_oneshot_init_bridge_and_ignores_noop_save_provenance() {
    let mut bg1 = vec![cell(1); 8];
    bg1[0] = cell(9);
    let mut collision = vec![false; 8];
    collision[4 + 2] = true; // tile (2, 1) statically solid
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
            if not flag("once") {
                set_flag("once", true)
                copy_tiles(0, 0, 1, 1, 2, 1, 9)
            }
        }
    "#;
    let db = make_db(map, Some(script));
    let sim = WorldSim::new(db.clone()).expect("boot oneshot bridge sim");
    assert!(!sim.current_map().collision[4 + 2]);

    // Player walks onto the one-shot opened bridge, then triggers hot reload on an unchanged pack.
    let mut snapshot = sim.hot_reload_snapshot();
    snapshot.save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    snapshot.save.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;

    let (reloaded, outcome) = WorldSim::new(db)
        .expect("remount pack")
        .restore_hot_reload_snapshot(snapshot)
        .expect("hot reload");
    assert!(!reloaded.current_map().collision[4 + 2]);
    assert!(
        outcome.note.is_none(),
        "hot reload must not drop one-shot init bridge or relocate player: {:?}",
        outcome.note
    );

    // Restoring a save containing only a no-op copy (src == dst) leaves map_tile_copies empty,
    // so provenance must stay ReevaluateInit rather than PreserveActive.
    let mut noop_sim = WorldSim::new(make_db(
        make_test_map(
            2,
            1,
            vec![make_layer("bg1", 10, vec![cell(1), cell(2)])],
            vec![false; 2],
            None,
            None,
        ),
        None,
    ))
    .expect("boot noop sim");
    let mut noop_save = noop_sim.to_save_data();
    noop_save.map_tile_copies.push(AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 1,
        height: 1,
        dst_x: 0,
        dst_y: 0,
        mask: 1,
    });
    noop_sim
        .restore_save(&noop_save)
        .expect("restore noop save");
    assert!(noop_sim.map_tile_copies().is_empty());
    assert_eq!(
        noop_sim.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
}

#[test]
fn hot_reload_refreshes_altered_or_removed_init_and_changed_gates_after_unchanged_reload() {
    let make_room_db = |width: u16, script: Option<&str>| {
        let cells = usize::from(width) * 2;
        let mut bg1 = vec![cell(1); cells];
        bg1[0] = cell(9);
        if width >= 2 {
            bg1[1] = cell(19);
        }
        let mut collision = vec![false; cells];
        if width >= 3 {
            collision[usize::from(width) + 2] = true; // tile (2, 1) statically solid
        }
        let map = make_test_map(
            width,
            2,
            vec![make_layer("bg1", 10, bg1)],
            collision,
            None,
            script.is_some().then_some("room"),
        );
        make_db(map, script)
    };

    let oneshot_v1 = r#"
        handler init("room") {
            if not flag("once") {
                set_flag("once", true)
                copy_tiles(0, 0, 1, 1, 2, 1, 9)
            }
        }
    "#;
    let oneshot_unrelated_edit = r#"
        handler init("room") {
            if not flag("once") {
                set_flag("once", true)
                copy_tiles(0, 0, 1, 1, 2, 1, 9)
            }
        }
        handler activate("unrelated_npc") {
            set_flag("talked", true)
        }
    "#;
    let altered_init = r#"
        handler init("room") {
            copy_tiles(1, 0, 1, 1, 2, 1, 9)
        }
    "#;

    let sim = WorldSim::new(make_room_db(4, Some(oneshot_v1))).expect("boot oneshot sim");
    let mut snap = sim.hot_reload_snapshot();
    assert_eq!(snap.tile_edits, HotReloadTileEditPolicy::ReevaluateInit);
    snap.save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    snap.save.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;

    // 1. Unrelated script handler edit keeps one-shot bridge and retains ReevaluateInit provenance.
    let (reloaded_same, outcome_same) =
        WorldSim::new(make_room_db(4, Some(oneshot_unrelated_edit)))
            .expect("mount unrelated edit")
            .restore_hot_reload_snapshot(snap)
            .expect("reload unrelated edit");
    assert!(outcome_same.state_preserved);
    assert!(outcome_same.note.is_none());
    assert!(!reloaded_same.current_map().collision[4 + 2]);
    assert_eq!(tile_ids(reloaded_same.current_map(), "bg1")[4 + 2], 9);
    let snap_after_same = reloaded_same.hot_reload_snapshot();
    assert_eq!(
        snap_after_same.tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // 2. Subsequent edit to `init` still refreshes tile art instead of sticking to the old copy.
    let (reloaded_altered, outcome_altered) = WorldSim::new(make_room_db(4, Some(altered_init)))
        .expect("mount altered init")
        .restore_hot_reload_snapshot(snap_after_same.clone())
        .expect("reload altered init");
    assert!(outcome_altered.state_preserved);
    assert!(outcome_altered.note.is_none());
    assert!(!reloaded_altered.current_map().collision[4 + 2]);
    assert_eq!(tile_ids(reloaded_altered.current_map(), "bg1")[4 + 2], 19);

    // 3. Removing `init` (and map script binding) drops the old init copy and relocates player.
    let (reloaded_removed, outcome_removed) = WorldSim::new(make_room_db(4, None))
        .expect("mount removed init")
        .restore_hot_reload_snapshot(snap_after_same.clone())
        .expect("reload removed init");
    assert!(outcome_removed.state_preserved);
    assert!(reloaded_removed.current_map().collision[4 + 2]);
    assert!(reloaded_removed.map_tile_copies().is_empty());
    assert!(
        outcome_removed
            .note
            .as_deref()
            .is_some_and(|n| n.contains("repositioned"))
    );

    // 4. Shrinking map invalidates unchanged one-shot init coordinates cleanly.
    let (reloaded_shrunk, outcome_shrunk) = WorldSim::new(make_room_db(2, Some(oneshot_v1)))
        .expect("mount shrunk map")
        .restore_hot_reload_snapshot(snap_after_same)
        .expect("reload shrunk map");
    assert!(outcome_shrunk.state_preserved);
    assert!(reloaded_shrunk.map_tile_copies().is_empty());
    assert!(
        outcome_shrunk
            .note
            .as_deref()
            .is_some_and(|n| n.contains("edits"))
    );

    // 5. Lowering a gate (`gold`) in the snapshot forces re-evaluation even on unchanged `init`.
    let gold_script = r#"
        handler init("room") {
            if has_gold(100) {
                copy_tiles(0, 0, 1, 1, 2, 1, 9)
            }
        }
    "#;
    let gold_db = make_room_db(4, Some(gold_script));
    let mut gold_sim = WorldSim::new(gold_db.clone()).expect("boot gold sim");
    let mut rich = gold_sim.to_save_data();
    rich.gold = 100;
    rich.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    rich.player_y_subpx = (16 + 8) * SUBPIXELS_PER_PIXEL;
    gold_sim.restore_save(&rich).expect("restore rich");
    assert!(!gold_sim.current_map().collision[4 + 2]);

    let mut poor_snap = gold_sim.hot_reload_snapshot();
    poor_snap.save.gold = 0;
    let (reloaded_poor, outcome_poor) = WorldSim::new(gold_db)
        .expect("mount same gold db")
        .restore_hot_reload_snapshot(poor_snap)
        .expect("reload with lowered gold");
    assert!(outcome_poor.state_preserved);
    assert!(reloaded_poor.current_map().collision[4 + 2]);
    assert!(reloaded_poor.map_tile_copies().is_empty());
    assert!(
        outcome_poor
            .note
            .as_deref()
            .is_some_and(|n| n.contains("repositioned"))
    );
}

#[test]
fn hot_reload_preserves_oneshot_init_offscreen_scratch_overlays_and_collision() {
    let make_scratch_db = |patch_tiles: [u16; 4]| {
        let mut live_bg1 = vec![cell(50); 16];
        live_bg1[2] = cell(70);
        live_bg1[3] = cell(71);
        live_bg1[6] = cell(72);
        live_bg1[7] = cell(73);
        let mut collision = vec![false; 16];
        for idx in [2, 3, 6, 7] {
            collision[idx] = true; // visible cell (3, 2) starts solid
        }
        let mut map = make_test_map(
            4,
            4,
            vec![make_layer("bg1", 10, live_bg1)],
            collision,
            Some(TileCopyConfig {
                cell_tiles: 2,
                canvas_width: 6,
                canvas_height: 6,
                crop_origin_x: 2,
                crop_origin_y: 2,
                patches: vec![TileCopyPatch {
                    x: 4,
                    y: 0,
                    width: 1,
                    height: 1,
                    layers: vec![TileCopyLayerPatch {
                        name: "bg1".to_string(),
                        tiles: patch_tiles.into_iter().map(cell).collect(),
                    }],
                    collision: vec![false; 4],
                }],
            }),
            Some("room"),
        );
        map.actors.push(ActorSpawn {
            id: "restore_switch".to_string(),
            name: "Restore".to_string(),
            sprite: "switch".to_string(),
            tile_x: 0,
            tile_y: 1,
            solid: true,
            tint: [255, 255, 255, 255],
        });
        let script = r#"
            handler init("room") {
                if not flag("once") {
                    set_flag("once", true)
                    copy_tiles(3, 2, 1, 1, 4, 4, 9)
                    copy_tiles(4, 0, 1, 1, 3, 2, 9)
                }
            }
            handler activate("restore_switch") {
                copy_tiles(4, 4, 1, 1, 3, 2, 9)
            }
        "#;
        make_db(map, Some(script))
    };

    let sim = WorldSim::new(make_scratch_db([200, 201, 202, 203])).expect("boot scratch sim");
    let bg1_boot = tile_ids(sim.current_map(), "bg1");
    assert_eq!(
        [bg1_boot[2], bg1_boot[3], bg1_boot[6], bg1_boot[7]],
        [200, 201, 202, 203]
    );
    assert!(!sim.current_map().collision[2]);

    // 1. Player standing on the opened overlay survives hot reload, and edited patch art refreshes.
    let mut on_overlay = sim.hot_reload_snapshot();
    on_overlay.save.player_x_subpx = (2 * 16 + 8) * SUBPIXELS_PER_PIXEL;
    on_overlay.save.player_y_subpx = 8 * SUBPIXELS_PER_PIXEL;
    let (reloaded_on_overlay, outcome_overlay) =
        WorldSim::new(make_scratch_db([210, 211, 212, 213]))
            .expect("mount updated patch art")
            .restore_hot_reload_snapshot(on_overlay)
            .expect("reload overlay");
    assert!(outcome_overlay.state_preserved);
    assert!(outcome_overlay.note.is_none());
    let bg1_reloaded = tile_ids(reloaded_on_overlay.current_map(), "bg1");
    assert_eq!(
        [
            bg1_reloaded[2],
            bg1_reloaded[3],
            bg1_reloaded[6],
            bg1_reloaded[7]
        ],
        [210, 211, 212, 213]
    );
    assert!(!reloaded_on_overlay.current_map().collision[2]);
    assert_eq!(
        reloaded_on_overlay.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // 2. Offscreen scratch at (4, 4) also persists across hot reload so interactive restore works.
    let (mut reloaded_at_switch, outcome_switch) =
        WorldSim::new(make_scratch_db([200, 201, 202, 203]))
            .expect("mount reload for scratch restore")
            .restore_hot_reload_snapshot(sim.hot_reload_snapshot())
            .expect("reload at switch");
    assert!(outcome_switch.state_preserved);
    assert!(outcome_switch.note.is_none());
    reloaded_at_switch.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    let bg1_restored = tile_ids(reloaded_at_switch.current_map(), "bg1");
    assert_eq!(
        [
            bg1_restored[2],
            bg1_restored[3],
            bg1_restored[6],
            bg1_restored[7]
        ],
        [70, 71, 72, 73]
    );
    for idx in [2, 3, 6, 7] {
        assert!(reloaded_at_switch.current_map().collision[idx]);
    }
    assert_eq!(
        reloaded_at_switch.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::PreserveActive
    );
}

#[test]
fn restore_save_with_noop_copies_preserves_init_and_provenance() {
    let map = make_test_map(
        3,
        1,
        vec![make_layer("bg1", 10, vec![cell(7), cell(1), cell(2)])],
        vec![false; 3],
        None,
        Some("room"),
    );
    let script = r#"
        handler init("room") {
            copy_tiles(0, 0, 1, 1, 1, 0, 1)
        }
    "#;
    let db = make_db(map, Some(script));
    let noop = AppliedTileCopy {
        src_x: 0,
        src_y: 0,
        width: 1,
        height: 1,
        dst_x: 0,
        dst_y: 0,
        mask: 1,
    };

    // 1. Save with only a no-op copy does not wipe `init` or flip provenance to PreserveActive.
    let mut sim_only_noop = WorldSim::new(db.clone()).expect("boot init sim");
    let mut only_noop = sim_only_noop.to_save_data();
    only_noop.map_tile_copies = vec![noop];
    sim_only_noop
        .restore_save(&only_noop)
        .expect("restore only-noop save");
    assert_eq!(tile_ids(sim_only_noop.current_map(), "bg1"), vec![7, 7, 2]);
    assert_eq!(sim_only_noop.map_tile_copies().len(), 1);
    assert_eq!(
        sim_only_noop.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // 2. Save with `init`'s copy plus a trailing no-op keeps ReevaluateInit provenance.
    let mut sim_plus_noop = WorldSim::new(db.clone()).expect("boot second init sim");
    let mut plus_noop = sim_plus_noop.to_save_data();
    plus_noop.map_tile_copies.push(noop);
    sim_plus_noop
        .restore_save(&plus_noop)
        .expect("restore init+noop save");
    assert_eq!(tile_ids(sim_plus_noop.current_map(), "bg1"), vec![7, 7, 2]);
    assert_eq!(sim_plus_noop.map_tile_copies().len(), 1);
    assert_eq!(
        sim_plus_noop.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // 3. Save whose overwritten prefix compacts down to `init`'s exact copy keeps ReevaluateInit.
    let mut sim_compacted = WorldSim::new(db).expect("boot third init sim");
    let mut compacted = sim_compacted.to_save_data();
    let init_op = compacted.map_tile_copies[0];
    compacted.map_tile_copies = vec![
        AppliedTileCopy {
            src_x: 2,
            src_y: 0,
            width: 1,
            height: 1,
            dst_x: 1,
            dst_y: 0,
            mask: 1,
        },
        init_op,
    ];
    sim_compacted
        .restore_save(&compacted)
        .expect("restore compacted-to-init save");
    assert_eq!(tile_ids(sim_compacted.current_map(), "bg1"), vec![7, 7, 2]);
    assert_eq!(sim_compacted.map_tile_copies(), &[init_op]);
    assert_eq!(
        sim_compacted.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );
}
