use pendulum_core::{AppliedTileCopy, validate_tile_copy_op_for_map};
use pendulum_schema::{BlendMode, MapKind, MapLayer, MapSpawn, SpawnAnchor};

use super::*;

fn make_test_map(width: u16, height: u16, has_l3: bool) -> MapDef {
    let tile_count = usize::from(width) * usize::from(height);
    let mut layers = vec![
        MapLayer {
            name: "bg1".to_string(),
            z_order: 5,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell::default(); tile_count],
        },
        MapLayer {
            name: "bg2".to_string(),
            z_order: 0,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell::default(); tile_count],
        },
    ];
    if has_l3 {
        layers.push(MapLayer {
            name: "bg3".to_string(),
            z_order: 10,
            tileset: None,
            tileset_bpp: Some(2),
            blend: BlendMode::AlphaHalf,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell::default(); tile_count],
        });
    }
    MapDef {
        id: "loc_000".to_string(),
        name: "Location 000".to_string(),
        width,
        height,
        tile_size: 8,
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
        layers,
        collision: vec![false; tile_count],
        spawns: vec![MapSpawn {
            id: "default".to_string(),
            tile_x: 0,
            tile_y: 0,
            facing: "down".to_string(),
            anchor: SpawnAnchor::Center,
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

#[test]
fn decode_copy_tiles_op_maps_both_opcodes_masks_and_rejects_unsupported_inputs() {
    // Both 0xE4 and 0xE5 decode inclusive source bounds to (src_x, src_y, w, h, dst_x, dst_y, mask).
    let e4 = decode_copy_tiles_op(&[0xE4, 8, 9, 11, 10, 14, 14, 0x2F], true).expect("0xE4");
    assert_eq!(e4.opcode, 0xE4);
    assert_eq!(
        (
            e4.src_x, e4.src_y, e4.width, e4.height, e4.dst_x, e4.dst_y, e4.mask
        ),
        (8, 9, 4, 2, 14, 14, 15)
    );
    assert!(!e4.has_unmodeled_p1);
    assert!(!e4.has_split_collision);

    let e5_no_l3 = decode_copy_tiles_op(&[0xE5, 14, 14, 17, 15, 8, 9, 0x3F], false).expect("0xE5");
    assert_eq!(e5_no_l3.opcode, 0xE5);
    assert_eq!(
        e5_no_l3.mask,
        TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2 | TILE_COPY_MASK_COLLISION
    );
    assert!(e5_no_l3.has_unmodeled_p1);
    assert!(!e5_no_l3.has_split_collision);

    // Bank-paired L1/L2, full p0, p2-only, L3-only, and exact 64x64 corner.
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 0, 0, 63, 63, 0x41], false)
            .unwrap()
            .mask,
        TILE_COPY_MASK_BG1
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE5, 1, 1, 2, 2, 3, 3, 0x82], false)
            .unwrap()
            .mask,
        TILE_COPY_MASK_BG2
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 1, 1, 2, 2, 3, 3, 0xC3], false)
            .unwrap()
            .mask,
        TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2
    );
    let p0_only_shape =
        decode_copy_tiles_op(&[0xE4, 1, 1, 1, 1, 2, 2, 0x0B], false).expect("L1+L2+p0");
    assert_eq!(p0_only_shape.mask, TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2);
    assert!(p0_only_shape.has_split_collision);
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 1, 1, 1, 1, 2, 2, 0x20], false),
        Err(TileCopySkipReason::SplitCollision)
    );
    let both = decode_copy_tiles_op(&[0xE4, 1, 1, 1, 1, 2, 2, 0x2B], false).unwrap();
    assert_eq!(
        both.mask,
        TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2 | TILE_COPY_MASK_COLLISION
    );
    assert!(!both.has_split_collision);
    let partial = decode_copy_tiles_op(&[0xE5, 1, 1, 1, 1, 2, 2, 0x24], true).unwrap();
    assert_eq!(partial.mask, TILE_COPY_MASK_BG3);
    assert!(partial.has_split_collision);
    let mut audit = TileCopyImportAudit::default();
    audit.record_emitted(partial);
    audit.record_emitted(both);
    audit.record_skipped(TileCopySkipReason::SplitCollision);
    let mut total = TileCopyImportAudit::default();
    total.merge(audit);
    assert_eq!(total.total_emitted(), 2);
    assert_eq!(total.total_skipped(), 1);
    assert_eq!(total.emitted_with_split_collision, 1);
    assert_eq!(total.skipped_split_collision, 1);
    assert_eq!(
        decode_copy_tiles_op(&[0xE5, 1, 1, 1, 1, 2, 2, 0x04], true)
            .unwrap()
            .mask,
        TILE_COPY_MASK_BG3
    );

    // Discriminating rejections: truncated, inverted, OOB, zero flags, split-bank, unmodeled-only.
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 1, 1, 0, 0], true),
        Err(TileCopySkipReason::Truncated)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 5, 1, 4, 2, 0, 0, 0x2F], true),
        Err(TileCopySkipReason::InvertedRect)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE5, 1, 5, 2, 4, 0, 0, 0x2F], true),
        Err(TileCopySkipReason::InvertedRect)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 60, 0, 64, 0, 0, 0, 0x2F], true),
        Err(TileCopySkipReason::OutOfBounds)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 3, 0, 61, 0, 0x2F], true),
        Err(TileCopySkipReason::OutOfBounds)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 0, 0, 0, 0, 0x00], true),
        Err(TileCopySkipReason::ZeroFlags)
    );
    for split_flags in [
        0x08,
        0x18,
        0x01,
        0x02,
        0x40,
        0x80,
        0x41 | 0x80,
        0x82 | 0x40,
        0x03,
    ] {
        assert_eq!(
            decode_copy_tiles_op(&[0xE4, 0, 0, 1, 1, 2, 2, split_flags], true),
            Err(TileCopySkipReason::SplitBank),
            "expected SplitBank for flags 0x{split_flags:02X}"
        );
    }
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 1, 1, 2, 2, 0x10], true),
        Err(TileCopySkipReason::UnmodeledPlanesOnly)
    );
    assert_eq!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 1, 1, 2, 2, 0x04], false),
        Err(TileCopySkipReason::UnmodeledPlanesOnly)
    );
}

#[test]
fn build_tile_copy_config_handles_crop_origin_p0_banks_sparse_dims_and_off_map_scratch() {
    // RawMap: L1=32x16, L2=16x16, L3=16x16 (has_l3=true).
    // Visible crop at (6, 4)..=(13, 11) -> 16x16 8px tiles with crop_origin=(6, 4).
    let mut l1 = vec![0u8; 32 * 16];
    let mut l2 = vec![0u8; 16 * 16];
    let mut l3 = vec![0u8; 16 * 16];
    let mut metatile_banks = vec![0u8; 32 * 16];
    let mut solid = vec![false; 32 * 16];

    // Off-screen source BEFORE crop origin at (2, 2): L1=1 + bank1 (257), L2=1 + bank1 (257), L3=1, solid=true.
    l1[2 * 32 + 2] = 1;
    l2[2 * 16 + 2] = 1;
    l3[2 * 16 + 2] = 1;
    metatile_banks[2 * 32 + 2] = RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT;
    solid[2 * 32 + 2] = true;

    // Cell at (17, 2) is inside L1 (32w) but outside L2 (16w): L1 must populate, L2 must stay default (not wrap!).
    l1[2 * 32 + 17] = 1;
    l2[2 * 16 + 1] = 1; // would falsely appear at x=17 if L2 wrapped!

    let raw = RawMap {
        l1_w: 32,
        l1_h: 16,
        l2_w: 16,
        l2_h: 16,
        l3_w: 16,
        l3_h: 16,
        has_l3: true,
        bg3_blend: pendulum_schema::BlendMode::Normal,
        l1,
        l2,
        l3,
        metatile_banks,
        solid: solid.clone(),
    };

    let mut l12_metatiles = vec![[0u16; 4]; 258];
    l12_metatiles[1] = [0x0005; 4]; // bank 0 -> tile 6
    l12_metatiles[257] = [0x0009; 4]; // bank 1 -> tile 10
    let l12_asm = TileAssembly {
        metatiles: l12_metatiles,
    };
    let l3_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0003; 4]], // tile 4
    };

    let mut map = make_test_map(16, 16, true);
    let mut reqs = MapTileCopyReqs::default();
    // 1. Duplicate source rect before crop origin with split masks -> coalesced to mask=15.
    reqs.record(
        TileCopyRect {
            x: 2,
            y: 2,
            width: 2,
            height: 2,
        },
        TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG3,
    );
    reqs.record(
        TileCopyRect {
            x: 2,
            y: 2,
            width: 2,
            height: 2,
        },
        TILE_COPY_MASK_BG2 | TILE_COPY_MASK_COLLISION,
    );
    // 2. Source rect completely inside visible crop (6..14, 4..12) -> skipped (no patch).
    reqs.record(
        TileCopyRect {
            x: 7,
            y: 5,
            width: 2,
            height: 2,
        },
        15,
    );
    // 3. Off-map scratch rect outside all raw planes (40, 40) -> skipped (canvas stays 64x64).
    reqs.record(
        TileCopyRect {
            x: 40,
            y: 40,
            width: 4,
            height: 4,
        },
        15,
    );
    // 4. Rect straddling L2 width boundary (15..19, 2..4): L2 must NOT wrap x=16..18.
    reqs.record(
        TileCopyRect {
            x: 15,
            y: 2,
            width: 4,
            height: 2,
        },
        TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2,
    );

    let cfg = build_tile_copy_config(
        &map,
        &raw,
        &solid,
        Some(&l12_asm),
        Some(&l3_asm),
        (6, 4),
        &reqs,
    )
    .expect("tile copy config");
    assert_eq!(cfg.cell_tiles, 2);
    assert_eq!((cfg.canvas_width, cfg.canvas_height), (64, 64));
    assert_eq!((cfg.crop_origin_x, cfg.crop_origin_y), (6, 4));
    assert_eq!(cfg.patches.len(), 2);

    // Patch 0: (2, 2) 2x2 has coalesced bg1 (bank 1 -> tile 10), bg2 (bank 1 -> tile 10), bg3 (tile 4), collision.
    let p0 = &cfg.patches[0];
    assert_eq!((p0.x, p0.y, p0.width, p0.height), (2, 2, 2, 2));
    assert_eq!(p0.layers.len(), 3);
    assert_eq!(p0.layers[0].name, "bg1");
    assert_eq!(p0.layers[0].tiles[0].tile, 10);
    assert_eq!(p0.layers[1].name, "bg2");
    assert_eq!(p0.layers[1].tiles[0].tile, 10);
    assert_eq!(p0.layers[2].name, "bg3");
    assert_eq!(p0.layers[2].tiles[0].tile, 4);
    assert_eq!(p0.collision.len(), 16);
    assert!(p0.collision[0] && p0.collision[1] && p0.collision[4] && p0.collision[5]);
    assert!(!p0.collision[2]);

    // Patch 1: (15, 2) 4x2 -> bg1 has tile 6 at local mx=2 (x=17); bg2 is omitted because x=15 is 0 and x=16..18 do NOT wrap!
    let p1 = &cfg.patches[1];
    assert_eq!((p1.x, p1.y, p1.width, p1.height), (15, 2, 4, 2));
    assert_eq!(p1.layers.len(), 1);
    assert_eq!(p1.layers[0].name, "bg1");
    assert_eq!(p1.layers[0].tiles[4].tile, 6); // mx=2 -> tx=4

    // Core validates both off-crop and off-map scratch copy_tiles against this config.
    map.tile_copy = Some(cfg);
    validate_tile_copy_op_for_map(
        &map,
        &AppliedTileCopy {
            src_x: 7,
            src_y: 5,
            width: 4,
            height: 4,
            dst_x: 40,
            dst_y: 40,
            mask: 15,
        },
    )
    .expect("off-map scratch destination validates on 64x64 canvas");

    // Sparse missing assembly still emits collision patch without panicking or emitting empty layers.
    let sparse = build_tile_copy_config(&map, &raw, &solid, None, None, (6, 4), &reqs)
        .expect("sparse config");
    assert_eq!(sparse.patches.len(), 1);
    assert!(sparse.patches[0].layers.is_empty());
    assert_eq!(sparse.patches[0].collision.len(), 16);

    // Untouched map stays None.
    assert!(
        build_tile_copy_config(
            &map,
            &raw,
            &solid,
            Some(&l12_asm),
            Some(&l3_asm),
            (6, 4),
            &MapTileCopyReqs::default(),
        )
        .is_none()
    );
}

#[test]
fn mixed_full_p0_without_both_low_layers_is_split_bank() {
    for flags in [0x09, 0x0A, 0x0C, 0x28, 0x29, 0x2A, 0x2C] {
        assert_eq!(
            decode_copy_tiles_op(&[0xE4, 0, 0, 1, 1, 2, 2, flags], true),
            Err(TileCopySkipReason::SplitBank),
            "full p0 (0x08) mutates both L1/L2 bank bits; flags 0x{flags:02X} must reject SplitBank"
        );
    }
}

#[test]
fn build_tile_copy_config_respects_core_combined_patch_budget() {
    let mut l1 = vec![0u8; 64 * 64];
    let mut l2 = vec![0u8; 64 * 64];
    let mut l3 = vec![0u8; 64 * 64];
    let mut solid = vec![false; 64 * 64];
    l1[0] = 1;
    l2[0] = 1;
    l3[0] = 1;
    solid[0] = true;
    let raw = RawMap {
        l1_w: 64,
        l1_h: 64,
        l2_w: 64,
        l2_h: 64,
        l3_w: 64,
        l3_h: 64,
        has_l3: true,
        bg3_blend: pendulum_schema::BlendMode::Normal,
        l1,
        l2,
        l3,
        metatile_banks: vec![0u8; 64 * 64],
        solid: solid.clone(),
    };
    let l12_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0005; 4]],
    };
    let l3_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0003; 4]],
    };
    let mut map = make_test_map(16, 16, true);
    let mut reqs = MapTileCopyReqs::default();
    // 19 distinct rects (<< MAX_TILE_COPY_PATCHES=1024) sum to 1,070,080 > 1,048,576 core budget.
    for i in 0..19u16 {
        reqs.record(
            TileCopyRect {
                x: 0,
                y: 0,
                width: 64 - i,
                height: 64,
            },
            15,
        );
    }
    let cfg = build_tile_copy_config(
        &map,
        &raw,
        &solid,
        Some(&l12_asm),
        Some(&l3_asm),
        (0, 0),
        &reqs,
    )
    .expect("tile_copy config");
    map.tile_copy = Some(cfg);
    pendulum_core::map_def_to_tiled(&map)
        .expect("importer tile_copy config must satisfy core combined patch budget");
}

#[test]
fn p2_only_does_not_fabricate_walkable_when_src_and_dst_p0_differ() {
    // Non-route raw.solid: src=(p0=0x00,p2=0x80)->false, dst=(p0=0x04,p2=0x00)->false.
    // Retail P2-only (0x20) leaves dst.p0=0x04 with src.p2=0x80 -> solid=true.
    let mut non_route = vec![0u8; 6 + 256 * 2];
    non_route.extend_from_slice(&[0x00, 0x00, 0x80, 0x04, 0x00, 0x00, 0x80, 0x00, 0x00, 254]);
    let (raw_nr, _) = decode_with_terrain(&non_route).expect("non-route raw");
    assert!(!raw_nr.solid[0] && !raw_nr.solid[1]);

    // Route terrain (solid_metatile): src=(p0=0x00,p2=0x01)->false, dst=(p0=0x04,p2=0x08)->false.
    // Retail P2-only (0x20) yields (p0=0x04,p2=0x01) -> second==0 -> solid=true.
    let mut route_map = vec![0u8; 6 + 256 * 2];
    route_map.extend_from_slice(&[0x00, 0x00, 0x01, 0x04, 0x00, 0x08, 0x80, 0x00, 0x00, 254]);
    let (_, terrain) = decode_with_terrain(&route_map).expect("route raw");
    assert!(!terrain[0] && !terrain[1]);

    // Pre-baked single-plane collision copy cannot preserve destination p0 shape on P2-only (0x20).
    assert!(
        decode_copy_tiles_op(&[0xE4, 0, 0, 0, 0, 1, 0, 0x20], false).is_err(),
        "P2-only without p0 fabricates walkable collision when src.p0 != dst.p0"
    );
}

#[test]
fn paired_p0_copy_allows_disjoint_l3_and_p2_followups_while_rejecting_overlap_and_clobber() {
    let disjoint = [0xE4, 8, 9, 11, 10, 14, 14, 0x3C];
    // Standalone 0x3C remains SplitBank.
    assert_eq!(
        decode_copy_tiles_op(&disjoint, true),
        Err(TileCopySkipReason::SplitBank)
    );
    // Disjoint prior 0x3B proves L1/L2 banks already match src -> 0x3C emits BG3 | COLLISION.
    let paired = decode_copy_tiles_op_with_prior(&disjoint, true, 0x3B).expect("paired 0x3C");
    assert_eq!(paired.mask, TILE_COPY_MASK_BG3 | TILE_COPY_MASK_COLLISION);
    assert!(!paired.has_split_collision);

    // Self-overlapping (10..=11, 10..=11) -> (11..=12, 10..=11) MUST still reject 0x3C as SplitBank.
    let overlapping = [0xE4, 10, 10, 11, 11, 11, 10, 0x3C];
    assert_eq!(
        decode_copy_tiles_op_with_prior(&overlapping, true, 0x3B),
        Err(TileCopySkipReason::SplitBank)
    );

    // Disjoint prior 0x0B (L1|L2|p0) makes a follow-up 0x20 (p2-only) exact collision.
    let p2_after_p0 = decode_copy_tiles_op_with_prior(&[0xE4, 2, 2, 3, 3, 6, 6, 0x20], false, 0x0B)
        .expect("p2 after p0");
    assert_eq!(p2_after_p0.mask, TILE_COPY_MASK_COLLISION);
    assert!(!p2_after_p0.has_split_collision);

    // Disjoint prior 0x3B makes 0x0C (L3|p0) pure BG3 without split collision, and 0x08 a no-op.
    let l3_p0_after = decode_copy_tiles_op_with_prior(&[0xE4, 2, 2, 3, 3, 6, 6, 0x0C], true, 0x3B)
        .expect("0x0C after 0x3B");
    assert_eq!(l3_p0_after.mask, TILE_COPY_MASK_BG3);
    assert!(!l3_p0_after.has_split_collision);
    assert_eq!(
        decode_copy_tiles_op_with_prior(&[0xE4, 2, 2, 3, 3, 6, 6, 0x08], true, 0x3B),
        Err(TileCopySkipReason::UnmodeledPlanesOnly)
    );
}
