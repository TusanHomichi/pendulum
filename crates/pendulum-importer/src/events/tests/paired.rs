use super::*;
use pendulum_core::{AppliedTileCopy, ScriptOp};

/// One object with two handlers, in a synthetic room with a movable viewport.
fn two_handlers(bounds: [u8; 4], init: &[u8], hook: &[u8]) -> RomImage {
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];
    let room = LOCATION_TABLE_OFFSET + 10;
    bytes[room..room + bounds.len()].copy_from_slice(&bounds);
    let mut ev = vec![0u8; 1 + OBJ_SLOT_TABLE_BYTES];
    ev[0] = 1;
    let mut append = |body: &[u8]| {
        let start = u16::try_from(ev.len() - 1).unwrap();
        ev.extend_from_slice(body);
        ev.push(0);
        start
    };
    let init = append(init);
    let hook = append(hook);
    let idle = append(&[]);
    for (i, dst) in ev[1..=OBJ_SLOT_TABLE_BYTES]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .enumerate()
    {
        let offset = match i {
            0 => init,
            1 => hook,
            _ => idle,
        };
        dst.copy_from_slice(&offset.to_le_bytes());
    }
    let stream = wrap_lzss_literals(&ev);
    bytes[0x37_0000..0x37_0000 + stream.len()].copy_from_slice(&stream);
    bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3].copy_from_slice(&[0, 0, 0xF7]);
    RomImage::from_bytes(bytes).expect("synthetic event table")
}

#[test]
fn obj00_slot1_paired_0x3b_0x3c_emits_l3_ops_builds_bg3_patch_and_round_trips_saves() {
    use pendulum_core::{GameDatabase, HotReloadTileEditPolicy, WorldSim};
    use pendulum_schema::{BlendMode, FlagDef, TileCell};

    use crate::maps::RawMap;
    use crate::tile_copy::build_tile_copy_config;
    use crate::tilesets::TileAssembly;

    // A discarded one-byte branch must leave no flag dependency.
    let init = [0x16, 0x11, 0x02, 0x06, 0x02, 0xFF];
    // Back up a 3x2 patch, then optionally restore from an off-screen bank.
    let mut hook = Vec::new();
    for (x, y, dx, dy) in [(7, 8, 7, 13), (33, 41, 7, 8)] {
        if x == 33 {
            // Gate the second pair. Both eight-byte copies belong to this branch.
            hook.extend_from_slice(&[0x16, 0x0A, 0x08, 0x86, 17]);
        }
        for mask in [0x3B, 0x3C] {
            hook.extend_from_slice(&[0xE4, x, y, x + 2, y + 1, dx, dy, mask]);
        }
    }
    let rom = two_handlers([3, 4, 18, 19], &init, &hook);
    let mut map = make_empty_map("loc_000", 32, 32);
    let tile_count = 32 * 32;
    map.layers = vec![
        MapLayer {
            name: "bg1".to_string(),
            z_order: 5,
            tileset: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            tiles: vec![TileCell::default(); tile_count],
        },
        MapLayer {
            name: "bg2".to_string(),
            z_order: 0,
            tileset: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            tiles: vec![TileCell::default(); tile_count],
        },
        MapLayer {
            name: "bg3".to_string(),
            z_order: 10,
            tileset: None,
            blend: BlendMode::AlphaHalf,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            tiles: vec![
                TileCell {
                    tile: 2,
                    ..TileCell::default()
                };
                tile_count
            ],
        },
    ];
    map.collision = vec![false; tile_count];

    let mut maps = vec![map];
    let extracted =
        extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
    let src = &extracted.scripts[0].source;
    assert_eq!(extracted.tile_copy_audit.emitted_sync_0xe4, 4, "{src}");
    assert_eq!(extracted.tile_copy_audit.skipped_split_bank, 0, "{src}");
    assert!(extracted.referenced_flags.contains("rom_7f010a_b3"));
    assert!(
        !extracted.referenced_flags.contains("rom_7f0011_b1"),
        "pruned dead branch flag must not leak"
    );

    let mut raw_l1 = vec![0u8; 64 * 64];
    let mut raw_l2 = vec![0u8; 64 * 64];
    let mut raw_l3 = vec![0u8; 64 * 64];
    let mut solid = vec![false; 64 * 64];
    raw_l1[41 * 64 + 33] = 1;
    raw_l2[41 * 64 + 33] = 1;
    raw_l3[41 * 64 + 33] = 1;
    solid[41 * 64 + 33] = true;
    let raw = RawMap {
        l1_w: 64,
        l1_h: 64,
        l2_w: 64,
        l2_h: 64,
        l3_w: 64,
        l3_h: 64,
        has_l3: true,
        l1: raw_l1,
        l2: raw_l2,
        l3: raw_l3,
        metatile_banks: vec![0u8; 64 * 64],
        solid: solid.clone(),
    };
    let l12_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0005; 4]],
    };
    let l3_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0007; 4]], // tile 8
    };
    let map_reqs = extracted.tile_copy_reqs.get("loc_000").expect("reqs");
    let cfg = build_tile_copy_config(
        &maps[0],
        &raw,
        &solid,
        Some(&l12_asm),
        Some(&l3_asm),
        (3, 4),
        map_reqs,
    )
    .expect("tile_copy config");
    let offscreen_patch = cfg
        .patches
        .iter()
        .find(|p| (p.x, p.y, p.width, p.height) == (33, 41, 3, 2))
        .expect("off-screen (33,41) patch");
    assert!(
        offscreen_patch.layers.iter().any(|l| l.name == "bg3"),
        "paired 0x3B+0x3C must populate bg3 off-screen patch"
    );
    maps[0].tile_copy = Some(cfg);

    let program = ScriptProgram::parse(src).expect("parse script");
    let db = GameDatabase {
        pack_ids: vec!["test".to_string()],
        entry_map: "loc_000".to_string(),
        entry_spawn: Some("default".to_string()),
        characters: BTreeMap::new(),
        enemies: BTreeMap::new(),
        enemy_ai: BTreeMap::new(),
        techs: BTreeMap::new(),
        items: BTreeMap::new(),
        shops: BTreeMap::new(),
        eras: BTreeMap::new(),
        minigames: BTreeMap::new(),
        endings: BTreeMap::new(),
        flags: BTreeMap::from([(
            "rom_7f010a_b3".to_string(),
            FlagDef {
                description: String::new(),
                default_value: true,
                legacy_address: None,
            },
        )]),
        dialogue: BTreeMap::new(),
        maps: BTreeMap::from([("loc_000".to_string(), maps.remove(0))]),
        scripts: BTreeMap::from([("loc_000".to_string(), program)]),
        palettes: BTreeMap::new(),
        sprite_anims: BTreeMap::new(),
    };

    let sim = WorldSim::new(db.clone()).expect("boot sim");
    let expected_ops = [(7, 8, 7, 13), (33, 41, 7, 8)]
        .into_iter()
        .flat_map(|(src_x, src_y, dst_x, dst_y)| {
            [11, 12].map(|mask| AppliedTileCopy {
                src_x,
                src_y,
                width: 3,
                height: 2,
                dst_x,
                dst_y,
                mask,
            })
        })
        .collect::<Vec<_>>();
    let mut save = sim.to_save_data();
    assert_eq!(save.map_tile_copies, expected_ops);
    // The visible grid starts at (3, 4). Cell (7, 8) begins at tile (8, 8).
    let bg3_tile = |s: &WorldSim| {
        s.current_map()
            .layers
            .iter()
            .find(|l| l.name == "bg3")
            .unwrap()
            .tiles[8 * 32 + 8]
            .tile
    };
    assert_eq!(bg3_tile(&sim), 8, "bg3 must receive off-screen L3 metatile");

    // Existing save from an earlier pack carrying both the 4 ops and a removed dead flag restores cleanly.
    save.flags.insert("rom_7f0011_b1".to_string(), false);
    let mut restored = WorldSim::new(db.clone()).expect("fresh sim");
    restored.restore_save(&save).expect("restore existing save");
    assert_eq!(
        bg3_tile(&restored),
        8,
        "replaying saved mask=12 op must preserve bg3 tiles instead of zero-wiping"
    );
    assert_eq!(
        restored.hot_reload_snapshot().tile_edits,
        HotReloadTileEditPolicy::ReevaluateInit
    );

    // Forced replay path (e.g. interactive 0xE5 edit or save whose flag differs from init):
    // replaying saved mask=12 must still populate bg3=8 rather than zero-wiping from an empty patch.
    let mut forced_replay_save = save;
    forced_replay_save
        .flags
        .insert("rom_7f010a_b3".to_string(), false);
    let mut replayed = WorldSim::new(db).expect("fresh sim");
    replayed
        .restore_save(&forced_replay_save)
        .expect("forced replay save");
    assert_eq!(
        bg3_tile(&replayed),
        8,
        "forced replay of saved mask=12 must preserve bg3 tiles instead of zero-wiping"
    );
}

#[test]
fn paired_tile_copy_handles_interleaved_reversed_conditional_and_rejects_overlap_or_clobber() {
    use pendulum_schema::{BlendMode, TileCell};

    let hook = [
        // 1. Reversed adjacent 0x3C + 0x3B on disjoint (2,2)->(6,6) => coalesced mask=15.
        0xE4, 2, 2, 2, 2, 6, 6, 0x3C, 0xE4, 2, 2, 2, 2, 6, 6, 0x3B,
        // 2. Interleaved disjoint (3,3)->(7,7) and (4,4)->(8,8) + conditional L3 follow-up.
        0xE4, 3, 3, 3, 3, 7, 7, 0x3B, 0xE4, 4, 4, 4, 4, 8, 8, 0x3B, 0xE4, 3, 3, 3, 3, 7, 7, 0x3C,
        0x16, 0x57, 0x40, 0x06, 0x09, // if flag("rom_7f0057_b6") (8B body -> rel=9)
        0xE4, 4, 4, 4, 4, 8, 8, 0x3C,
        // 3. Self-overlapping (10..=11,10..=11)->(11..=12,10..=11): 0x3C MUST reject SplitBank.
        0xE4, 10, 10, 11, 11, 11, 10, 0x3B, 0xE4, 10, 10, 11, 11, 11, 10, 0x3C,
        // 4. Source clobbered by intervening copy: 0x3C MUST reject SplitBank.
        0xE4, 20, 20, 20, 20, 24, 20, 0x3B, 0xE4, 30, 30, 30, 30, 20, 20, 0x3B, 0xE4, 20, 20, 20,
        20, 24, 20, 0x3C,
        // 5. Conditional-only predecessor (no else): unconditional 0x3C MUST reject SplitBank.
        0x16, 0x57, 0x80, 0x06, 0x09, // if flag("rom_7f0057_b7") (8B body -> rel=9)
        0xE4, 40, 40, 40, 40, 44, 40, 0x3B, 0xE4, 40, 40, 40, 40, 44, 40, 0x3C,
    ];
    let rom = two_handlers([0, 0, 7, 7], &[], &hook);
    let mut map = make_empty_map("loc_000", 16, 16);
    map.layers.push(MapLayer {
        name: "bg3".to_string(),
        z_order: 10,
        tileset: None,
        blend: BlendMode::AlphaHalf,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y: 1.0,
        tiles: vec![TileCell::default(); 256],
    });
    let mut maps = vec![map];
    let extracted =
        extract_location_events(&rom, &mut maps, &BTreeMap::new()).expect("extract events");
    let src = &extracted.scripts[0].source;
    let program = ScriptProgram::parse(src).expect("compiled copy script");
    let ops = program
        .handler(&ScriptHandlerKind::Init, "loc_000")
        .expect("init handler");
    let mut copies = Vec::new();
    fn collect(ops: &[ScriptOp], guarded: bool, out: &mut Vec<(bool, AppliedTileCopy)>) {
        for op in ops {
            match op {
                ScriptOp::CopyTiles(copy) => out.push((guarded, *copy)),
                ScriptOp::If {
                    then_ops, else_ops, ..
                } => {
                    collect(then_ops, true, out);
                    collect(else_ops, true, out);
                }
                _ => {}
            }
        }
    }
    collect(ops, false, &mut copies);
    let copy = |src_x, src_y, width, height, dst_x, dst_y, mask| AppliedTileCopy {
        src_x,
        src_y,
        width,
        height,
        dst_x,
        dst_y,
        mask,
    };
    assert!(copies.contains(&(false, copy(2, 2, 1, 1, 6, 6, 15))));
    assert!(copies.contains(&(false, copy(3, 3, 1, 1, 7, 7, 12))));
    assert!(copies.contains(&(true, copy(4, 4, 1, 1, 8, 8, 12))));
    assert!(extracted.referenced_flags.contains("rom_7f0057_b6"));
    // Check both arms for wrongly accepted partial edits.
    for rejected in [
        copy(10, 10, 2, 2, 11, 10, 12),
        copy(20, 20, 1, 1, 24, 20, 12),
        copy(40, 40, 1, 1, 44, 40, 12),
    ] {
        assert!(
            !copies.iter().any(|(_, op)| *op == rejected),
            "{rejected:?} in {copies:?}"
        );
    }
    assert_eq!(extracted.tile_copy_audit.skipped_split_bank, 3, "{src}");
}
