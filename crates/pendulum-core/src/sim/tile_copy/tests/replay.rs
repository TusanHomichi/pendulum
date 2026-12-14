use super::*;

fn room() -> MapDef {
    make_test_map(
        5,
        1,
        vec![make_layer("bg1", 10, [10, 20, 30, 40, 50].map(cell).into())],
        vec![false, true, false, false, false],
        None,
        None,
    )
}

fn copy(src_x: u16, dst_x: u16, width: u16) -> AppliedTileCopy {
    AppliedTileCopy {
        src_x,
        src_y: 0,
        width,
        height: 1,
        dst_x,
        dst_y: 0,
        mask: TILE_COPY_MASK_BG1,
    }
}

#[test]
fn replacing_a_whole_chain_removes_writes_read_only_by_dead_operations() {
    let mut sim = WorldSim::new(make_db(room(), None)).unwrap();
    let replace = copy(3, 1, 2);
    for _ in 0..=MAX_SAVED_TILE_COPIES {
        for op in [copy(0, 1, 1), copy(1, 2, 1), replace] {
            assert!(sim.apply_tile_copy(op));
        }
    }
    assert_eq!(sim.map_tile_copies(), &[replace]);
    assert_eq!(tile_ids(sim.current_map(), "bg1"), [10, 40, 50, 40, 50]);
}

#[test]
fn a_reader_outside_the_replacement_keeps_the_whole_dependency_chain() {
    let mut sim = WorldSim::new(make_db(room(), None)).unwrap();
    let ops = [copy(0, 1, 1), copy(1, 2, 1), copy(2, 3, 1), copy(3, 1, 2)];
    for op in ops {
        assert!(sim.apply_tile_copy(op));
    }
    assert_eq!(sim.map_tile_copies(), &ops);
    let mut restored = WorldSim::new(make_db(room(), None)).unwrap();
    restored.restore_save(&sim.portable_save_data()).unwrap();
    assert_eq!(
        tile_ids(restored.current_map(), "bg1"),
        [10, 10, 50, 10, 50]
    );
}

#[test]
fn replacing_tiles_keeps_a_previous_write_to_collision() {
    let mut sim = WorldSim::new(make_db(room(), None)).unwrap();
    let op = AppliedTileCopy {
        mask: TILE_COPY_MASK_BG1 | TILE_COPY_MASK_COLLISION,
        ..copy(1, 2, 1)
    };
    assert!(sim.apply_tile_copy(op));
    assert!(sim.apply_tile_copy(copy(4, 2, 1)));
    assert_eq!(sim.map_tile_copies().len(), 2);
    let mut restored = WorldSim::new(make_db(room(), None)).unwrap();
    restored.restore_save(&sim.portable_save_data()).unwrap();
    assert!(restored.current_map().collision[2]);
    assert_eq!(tile_ids(restored.current_map(), "bg1")[2], 50);
}

#[test]
fn malformed_grids_are_refused_before_any_saved_edit_or_progress_is_applied() {
    let mut save = WorldSim::new(make_db(room(), None))
        .unwrap()
        .portable_save_data();
    save.map_tile_copies.push(copy(0, 1, 1));
    save.gold = 123;
    let mut collision = room();
    collision.collision.pop();
    let mut layer = room();
    layer.layers[0].tiles.pop();
    let mut duplicate = room();
    duplicate.layers.push(duplicate.layers[0].clone());
    for map in [collision, layer, duplicate] {
        let mut sim = WorldSim::new(make_db(map, None)).unwrap();
        let before = sim.portable_save_data();
        assert!(matches!(
            sim.restore_save(&save),
            Err(SimError::InvalidTileCopy { .. })
        ));
        assert_eq!(sim.portable_save_data(), before);
    }
}

#[test]
fn full_log_interrupts_the_handler_before_it_can_reward_a_rejected_copy() {
    use crate::script::ScriptOp;

    let mut sim = WorldSim::new(make_db(room(), None)).unwrap();
    // Every shift reads from its predecessor. Even after all the values
    // are equal, replay on a different base must preserve the operations.
    let shift = copy(0, 1, 4);
    let queue_shift = |sim: &mut WorldSim| {
        sim.pending_ops
            .extend([ScriptOp::CopyTiles(shift), ScriptOp::GiveGold { amount: 1 }]);
    };
    for _ in 1..MAX_SAVED_TILE_COPIES {
        assert!(sim.apply_tile_copy(shift));
    }
    let gold = sim.gold();
    queue_shift(&mut sim);
    assert!(!sim.drain_script_queue());
    assert_eq!(sim.gold(), gold + 1);
    let full = sim.portable_save_data();
    assert_eq!(full.map_tile_copies.len(), MAX_SAVED_TILE_COPIES);
    queue_shift(&mut sim);
    assert!(sim.drain_script_queue());
    assert_eq!(sim.portable_save_data(), full);
    assert!(sim.pending_ops.is_empty());
    assert!(!sim.drain_script_queue());
    assert_eq!(sim.gold(), gold + 1);
}

#[test]
fn overlapping_sparse_patches_share_one_cumulative_plane_budget() {
    // All coordinates and all individual buffers fit. Only their sum
    // distinguishes these two configurations.
    let patch = TileCopyPatch {
        x: 0,
        y: 0,
        width: 512,
        height: 512,
        layers: vec![],
        collision: vec![false; 512 * 512],
    };
    let mut map = room();
    map.tile_copy = Some(TileCopyConfig {
        cell_tiles: 1,
        canvas_width: 512,
        canvas_height: 512,
        crop_origin_x: 0,
        crop_origin_y: 0,
        patches: vec![patch; 4],
    });
    validate_map_tile_copy(&map).expect("exactly one canvas per plane");
    map.tile_copy.as_mut().unwrap().patches.push(TileCopyPatch {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        layers: vec![TileCopyLayerPatch {
            name: "bg1".into(),
            tiles: vec![cell(4)],
        }],
        collision: vec![],
    });
    assert!(matches!(
        validate_map_tile_copy(&map),
        Err(ContentError::InvalidTileCopy { .. })
    ));
}

#[test]
fn compacted_replay_matches_individual_masked_writes_on_another_base() {
    // A compacted log must preserve data dependencies even when the data
    // that made two writes appear redundant changes on a later load.
    let width: u16 = 7;
    let height: u16 = 5;
    let len = width * height;
    let distinct = make_test_map(
        width,
        height,
        ["bg1", "bg2", "bg3"]
            .into_iter()
            .zip([10, 20, 30])
            .map(|(name, z)| make_layer(name, z, (0..len).map(|id| cell(id + 1)).collect()))
            .collect(),
        (0..len).map(|id| id % 3 == 1).collect(),
        None,
        None,
    );
    let mut uniform = distinct.clone();
    for layer in &mut uniform.layers {
        layer.tiles.fill(cell(1));
    }
    uniform.collision.fill(false);
    let mut seed = 0x594a_720c_u32;
    let mut pick = |limit: u16| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) as u16 % limit
    };
    let mut pruned = 0;
    for _ in 0..32 {
        let mut sim = WorldSim::new(make_db(uniform.clone(), None)).unwrap();
        let mut expected = distinct.clone();
        let mut writes = 0;
        for _ in 0..90 {
            let w = 1 + pick(width);
            let h = 1 + pick(height);
            let op = AppliedTileCopy {
                src_x: pick(width - w + 1),
                src_y: pick(height - h + 1),
                width: w,
                height: h,
                dst_x: pick(width - w + 1),
                dst_y: pick(height - h + 1),
                mask: (pick(15) + 1) as u8,
            };
            assert!(sim.apply_tile_copy(op));
            if (op.src_x, op.src_y) != (op.dst_x, op.dst_y) {
                writes += 1;
            }
            for y in 0..h {
                for x in 0..w {
                    let src = usize::from((op.src_y + y) * width + op.src_x + x);
                    let dst = usize::from((op.dst_y + y) * width + op.dst_x + x);
                    for (n, layer) in expected.layers.iter_mut().enumerate() {
                        if op.mask & (1 << n) != 0 {
                            layer.tiles[dst] = layer.tiles[src];
                        }
                    }
                    if op.mask & 8 != 0 {
                        expected.collision[dst] = expected.collision[src];
                    }
                }
            }
        }
        let save = sim.portable_save_data();
        pruned += writes - save.map_tile_copies.len();
        let mut restored = WorldSim::new(make_db(distinct.clone(), None)).unwrap();
        restored.restore_save(&save).unwrap();
        assert_eq!(restored.current_map().layers, expected.layers);
        assert_eq!(restored.current_map().collision, expected.collision);
    }
    assert!(pruned > 0);
}
