//! Exercise bank selection through extraction and the public GPU plane rasterizer.

#[path = "support/load_event.rs"]
mod load_event;
#[path = "support/lzss.rs"]
mod test_lzss;

use std::collections::BTreeMap;

use pendulum_importer::maps::{
    INDOOR_FIELD_BOTTOM_BLANK_ROWS, LOCATION_TABLE_OFFSET, MAP_PTRS_OFFSET,
};
use pendulum_importer::{
    EVENT_PTR_TABLE_OFFSET, HIROM_4MB_SIZE, RomImage, TileAssembly, extract_maps,
};
use pendulum_schema::BlendMode;
use test_lzss::wrap_lzss_literals;

fn layered_room() -> (Vec<u8>, TileAssembly, TileAssembly) {
    let mut bytes = vec![0u8; HIROM_4MB_SIZE];

    let mut l12_metatiles = vec![[0u16; 4]; 259];
    l12_metatiles[1] = [0x0001; 4]; // low priority, tile 2
    l12_metatiles[257] = [0x0002; 4]; // low priority, bank 1, tile 3
    l12_metatiles[2] = [0x2001; 4]; // high priority, tile 2
    l12_metatiles[258] = [0x2002; 4]; // high priority, bank 1, tile 3
    let l12_asm = TileAssembly {
        metatiles: l12_metatiles,
    };
    let l3_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x0003; 4]],
    };

    let mut raw_map = vec![0u8; 6 + 256 * 3];
    raw_map[0] = 0x00;
    raw_map[1] = 0x80; // has_l3
    raw_map[4] = 0x4B; // TM=$13, TS=$04 (BG3 on subscreen)
    raw_map[5] = 0x43; // CGADSUB=$43 (half-blend)
    let l1_off = 6;
    let l2_off = l1_off + 256;
    let l3_off = l2_off + 256;
    raw_map[l1_off..l1_off + 4].copy_from_slice(&[1, 1, 2, 1]);
    raw_map[l2_off..l2_off + 4].copy_from_slice(&[1, 1, 2, 1]);
    raw_map[l3_off] = 1;

    raw_map.extend_from_slice(&[0x01, 0x02, 0x00]); // cell 0: L1 bank 1, L2 bank 0
    raw_map.extend_from_slice(&[0x02, 0x01, 0x00]); // cell 1: L1 bank 0, L2 bank 1
    raw_map.extend_from_slice(&[0x01, 0x02, 0x00]); // cell 2: high-priority L1 bank 1 over L2 bank 0
    raw_map.extend_from_slice(&[0x04, 0x03, 0x00]); // cell 3: non-bank bit only -> bank 0
    raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 252]);

    let lz_map = wrap_lzss_literals(&raw_map);
    bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
    bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);

    let loc0 = LOCATION_TABLE_OFFSET;
    bytes[loc0] = 0xFF;
    bytes[loc0 + 4..loc0 + 6].copy_from_slice(&1u16.to_le_bytes());
    bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 3, 0]);

    (bytes, l12_asm, l3_asm)
}

#[test]
fn load_event_keeps_all_three_layers_and_collision_before_the_first_actor_wait() {
    use pendulum_core::{AppliedTileCopy, ScriptHandlerKind, ScriptOp, ScriptProgram};
    use pendulum_importer::extract_location_events;

    let (mut bytes, l12, l3) = layered_room();
    // A one-cell copy transfers the two banked layers, then the third
    // layer at the same coordinates. The second write shares properties.
    let mut hook = Vec::new();
    for planes in [0x3B, 0x3C] {
        hook.extend_from_slice(&[0xE4, 12, 9, 12, 9, 1, 0, planes]);
    }
    load_event::write_load_event(&mut bytes, &[0xAD, 8], &hook);
    let rom = RomImage::from_bytes(bytes).unwrap();
    let mut maps = extract_maps(&rom, &[Some(l12)], &[Some(l3)]).unwrap();
    let events = extract_location_events(&rom, &mut maps, &BTreeMap::new()).unwrap();
    let [script] = events.scripts.as_slice() else {
        panic!("expected one map script");
    };
    let program = ScriptProgram::parse(&script.source).unwrap();
    let init = program
        .handler(&ScriptHandlerKind::Init, &maps[0].id)
        .unwrap();
    let copy = |mask| {
        ScriptOp::CopyTiles(AppliedTileCopy {
            src_x: 12,
            src_y: 9,
            width: 1,
            height: 1,
            dst_x: 1,
            dst_y: 0,
            mask,
        })
    };
    let [first, second, ScriptOp::Wait { .. }] = init else {
        panic!("expected both copies at load before the wait, got {init:?}");
    };
    assert_eq!(*first, copy(11));
    assert_eq!(*second, copy(12));
}

#[test]
fn extract_maps_applies_p0_bank_bits_and_snes_mode1_bg1_over_bg2_priority() {
    use pendulum_core::{PpuPlaneFormat, TileSheet, TileSheetData, rasterize_map_planes_for_gpu};
    use pendulum_schema::{PaletteDef, Rgba8};

    let (bytes, l12_asm, l3_asm) = layered_room();
    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let maps = extract_maps(&rom, &[Some(l12_asm)], &[Some(l3_asm)]).expect("extract maps");
    assert_eq!(maps.len(), 1);
    let map = &maps[0];
    assert_eq!(map.bottom_blank_rows, INDOOR_FIELD_BOTTOM_BLANK_ROWS);
    assert_eq!(map.bottom_blank_rows, 13);
    let bg1 = map.layers.iter().find(|l| l.name == "bg1").expect("bg1");
    let bg2 = map.layers.iter().find(|l| l.name == "bg2").expect("bg2");
    let bg3 = map.layers.iter().find(|l| l.name == "bg3").expect("bg3");

    assert!(bg1.z_order > bg2.z_order);
    assert!(bg3.z_order > bg1.z_order);
    assert_eq!(bg3.blend, BlendMode::AlphaHalf);

    // Cell 0 (p0=0x01): L1 resolves metatile 257 (tile 3), L2 resolves metatile 1 (tile 2), L3 stays tile 4.
    assert_eq!(
        (bg1.tiles[0].tile, bg2.tiles[0].tile, bg3.tiles[0].tile),
        (3, 2, 4)
    );
    // Cell 1 (p0=0x02): L1 resolves metatile 1 (tile 2), L2 resolves metatile 257 (tile 3).
    assert_eq!((bg1.tiles[2].tile, bg2.tiles[2].tile), (2, 3));
    // Cell 2 (p0=0x01, high priority): L1 resolves metatile 258 (tile 3), L2 resolves metatile 2 (tile 2).
    assert_eq!((bg1.tiles[4].tile, bg2.tiles[4].tile), (3, 2));
    assert!(bg1.tiles[4].high_priority && bg2.tiles[4].high_priority);
    // Cell 3 (p0=0x04): neither bank bit set -> both layers stay in bank 0 (tile 2).
    assert_eq!((bg1.tiles[6].tile, bg2.tiles[6].tile), (2, 2));

    let pal = PaletteDef {
        id: "loc_000".to_string(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            Rgba8 {
                r: 20,
                g: 40,
                b: 200,
                a: 255,
            },
            Rgba8 {
                r: 200,
                g: 40,
                b: 20,
                a: 255,
            },
            Rgba8 {
                r: 40,
                g: 200,
                b: 40,
                a: 255,
            },
        ],
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };
    let mut indices = vec![0u8; 32 * 8];
    for row in indices.as_chunks_mut::<32>().0 {
        for (x, px) in row.iter_mut().enumerate() {
            *px = (x / 8) as u8;
        }
    }
    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "ts_l12_000".to_string(),
        TileSheet {
            width: 32,
            height: 8,
            data: TileSheetData::Indexed {
                indices,
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        },
    );

    let planes = rasterize_map_planes_for_gpu(map, Some(&pal), 0, &tilesets);
    assert_eq!(planes.len(), 2);
    let low_plane = &planes[0];
    let high_plane = &planes[1];
    assert!(!low_plane.high_priority && high_plane.high_priority);
    assert_eq!(low_plane.format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(high_plane.format, PpuPlaneFormat::IndexedPalette8);

    // Opaque BG1 paints over opaque BG2 in both low- and high-priority lanes.
    assert_eq!(&low_plane.pixels[0..4], &[2, 0, 0, 255]); // cell 0: BG1 bank-1 (idx 2) over BG2 bank-0 (idx 1)
    assert_eq!(&low_plane.pixels[64..68], &[1, 0, 0, 255]); // cell 1: BG1 bank-0 (idx 1) over BG2 bank-1 (idx 2)
    assert_eq!(&high_plane.pixels[128..132], &[2, 0, 0, 255]); // cell 2: high-priority BG1 (idx 2) over BG2 (idx 1)
    assert_eq!(&low_plane.pixels[192..196], &[1, 0, 0, 255]); // cell 3: p0=0x04 stays bank-0 (idx 1)
}

#[test]
fn extract_maps_decodes_bg3_additive_5bit_and_rasterizes_exact_gpu_sum() {
    use pendulum_core::{
        PpuPlaneFormat, TileSheet, TileSheetData, rasterize_map_planes,
        rasterize_map_planes_for_gpu,
    };
    use pendulum_importer::bgr555_to_rgba8;
    use pendulum_schema::{PaletteDef, Rgba8};

    let mut bytes = vec![0u8; HIROM_4MB_SIZE];

    // Metatile 1 on L2 uses tile 1, sub-palette 7, low priority (word = 7<<10 | 0 = 0x1C00).
    // Metatile 1 on L3 uses tile 1, sub-palette 6, low priority (word = 6<<10 | 0 = 0x1800).
    let l12_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x1C00; 4]],
    };
    let l3_asm = TileAssembly {
        metatiles: vec![[0; 4], [0x1800; 4]],
    };

    let mut raw_map = vec![0u8; 6 + 256 * 3];
    raw_map[0] = 0x00;
    raw_map[1] = 0x80; // has_l3
    raw_map[4] = 0x4B; // TM=$13, TS=$04
    raw_map[5] = 0x03; // CGADSUB=$03 (unhalved add on BG1/BG2)
    let l1_off = 6;
    let l2_off = l1_off + 256;
    let l3_off = l2_off + 256;
    raw_map[l2_off] = 1;
    raw_map[l3_off] = 1;
    raw_map.extend_from_slice(&[0x80, 0x00, 0x01, 0x00]);

    let lz_map = wrap_lzss_literals(&raw_map);
    bytes[0x2A_0000..0x2A_0000 + lz_map.len()].copy_from_slice(&lz_map);
    bytes[MAP_PTRS_OFFSET + 3..MAP_PTRS_OFFSET + 6].copy_from_slice(&[0x00, 0x00, 0xEA]);

    let loc0 = LOCATION_TABLE_OFFSET;
    bytes[loc0] = 0xFF;
    bytes[loc0 + 4..loc0 + 6].copy_from_slice(&1u16.to_le_bytes());
    bytes[loc0 + 10..loc0 + 14].copy_from_slice(&[0, 0, 0, 0]);

    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let maps = extract_maps(&rom, &[Some(l12_asm)], &[Some(l3_asm)]).expect("extract maps");
    assert_eq!(maps.len(), 1);
    let map = &maps[0];
    let bg3 = map.layers.iter().find(|l| l.name == "bg3").expect("bg3");

    // Build a realistic 128-color SNES location palette (sub-palette 0 and every sub-palette's
    // index 0 are transparent, exercising the non-all-opaque multi-plane flattening path).
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    let mut colors = vec![transparent; 128];
    // 4bpp sub-palette 7, cidx 1 => pidx 113: RGB5 (23, 12, 20) -> (189, 99, 165).
    colors[7 * 16 + 1] = bgr555_to_rgba8(23 | (12 << 5) | (20 << 10), 255);
    // 2bpp sub-palette 6, cidx 1 => pidx 25: RGB5 (6, 3, 8) -> (49, 25, 66).
    colors[6 * 4 + 1] = bgr555_to_rgba8(6 | (3 << 5) | (8 << 10), 255);
    let pal = PaletteDef {
        id: "loc_000".to_string(),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };

    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "ts_l12_000".to_string(),
        TileSheet {
            width: 8,
            height: 8,
            data: TileSheetData::Indexed {
                indices: vec![1u8; 64],
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        },
    );
    tilesets.insert(
        "ts_l3_00".to_string(),
        TileSheet {
            width: 8,
            height: 8,
            data: TileSheetData::Indexed {
                indices: vec![1u8; 64],
                bpp: 2,
                fallback_palette: Vec::new(),
            },
        },
    );

    let cpu_planes = rasterize_map_planes(map, Some(&pal), 0, &tilesets);
    let gpu_planes = rasterize_map_planes_for_gpu(map, Some(&pal), 0, &tilesets);
    assert_eq!(cpu_planes.len(), 1);
    assert_eq!(gpu_planes.len(), 1);
    assert_eq!(gpu_planes[0].format, PpuPlaneFormat::Rgba8Srgb);
    assert_eq!(gpu_planes[0].blend, BlendMode::Normal);
    assert_eq!(&cpu_planes[0].pixels[0..4], &[239, 123, 230, 255]);
    assert_eq!(&gpu_planes[0].pixels[0..4], &[239, 123, 230, 255]);
    assert_eq!(cpu_planes[0].pixels, gpu_planes[0].pixels);
    // Check the emitted mod-facing token independently of the Rust enum.
    assert_eq!(serde_json::to_value(bg3.blend).unwrap(), "additive_5bit");
}
