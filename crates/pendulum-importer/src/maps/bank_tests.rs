use super::*;
use crate::rom::HIROM_4MB_SIZE;
use crate::tilesets::tests::wrap_lzss_literals;

#[test]
fn decode_raw_map_preserves_p0_metatile_bank_bits_across_rle_and_wrapping() {
    // L1 = 32x16 (512), L2 = 16x16 (256), L3 = 16x16 (256, enabled).
    let mut bytes = vec![0u8; 6 + 512 + 256 + 256];
    bytes[0] = 0x01;
    bytes[1] = 0x80;
    let l1_off = 6;
    let l2_off = l1_off + 512;
    let l3_off = l2_off + 256;

    bytes[l1_off..l1_off + 6].copy_from_slice(&[1, 1, 1, 1, 7, 7]);
    bytes[l2_off..l2_off + 6].copy_from_slice(&[1, 1, 1, 1, 9, 9]);
    bytes[l3_off] = 5;

    // Put the opposite selector in the second byte so a one-byte
    // indexing error flips both layers. The fourth cell also sets an
    // unrelated bit. The last record is a two-cell property run.
    bytes.extend_from_slice(&[0x01, 0x02, 0x00]);
    bytes.extend_from_slice(&[0x02, 0x01, 0x00]);
    bytes.extend_from_slice(&[0x03, 0x00, 0x00]);
    bytes.extend_from_slice(&[0x04, 0x03, 0x00]);
    bytes.extend_from_slice(&[0x87, 0x00, 0x00, 0x02]);

    let raw = decode_raw_map(&bytes).expect("raw map");
    assert_eq!((raw.l1_w, raw.l1_h, raw.l2_w, raw.l2_h), (32, 16, 16, 16));
    assert_eq!(raw.metatile_banks.len(), 512);
    assert_eq!(raw.metatile_banks[0], RawMap::L1_BANK_BIT);
    assert_eq!(raw.metatile_banks[1], RawMap::L2_BANK_BIT);
    assert_eq!(
        raw.metatile_banks[2],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(raw.metatile_banks[3], 0);
    assert_eq!(
        raw.metatile_banks[4],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(
        raw.metatile_banks[5],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(raw.metatile_banks[6], 0);

    // A repeat count of zero encodes 256 cells. Both 8-bit grids stay
    // constant as the bank changes halfway down this map.
    let mut runs = bytes[..6 + 512 + 256 + 256].to_vec();
    runs.extend_from_slice(&[0x81, 0x02, 0, 0, 0x82, 0x01, 0, 0]);
    let expanded = decode_raw_map(&runs).expect("two property runs");
    assert_eq!(expanded.metatile_banks[..256], [RawMap::L1_BANK_BIT; 256]);
    assert_eq!(expanded.metatile_banks[256..], [RawMap::L2_BANK_BIT; 256]);

    // Public 8-bit grid fields remain intact alongside 9-bit bank resolution.
    assert_eq!((raw.l1[0], raw.l2[1]), (1, 1));
    assert_eq!(
        (raw.l1_metatile(0, 0), raw.l2_metatile(0, 0)),
        (Some(257), Some(1))
    );
    assert_eq!(
        (raw.l1_metatile(1, 0), raw.l2_metatile(1, 0)),
        (Some(1), Some(257))
    );
    assert_eq!(
        (raw.l1_metatile(2, 0), raw.l2_metatile(2, 0)),
        (Some(257), Some(257))
    );
    assert_eq!(
        (raw.l1_metatile(3, 0), raw.l2_metatile(3, 0)),
        (Some(1), Some(1))
    );
    assert_eq!(
        (raw.l1_metatile(4, 0), raw.l2_metatile(5, 0)),
        (Some(263), Some(265))
    );
    // Wrapped L2 coordinates keep the bank bit paired with the wrapped L2 cell.
    assert_eq!(raw.l2_metatile(17, 0), Some(257));
    // L3 never applies L1/L2 p0 bank bits.
    assert_eq!(raw.l3_metatile(0, 0), Some(5));
}

#[test]
fn extract_maps_applies_p0_bank_bits_and_snes_mode1_bg1_over_bg2_priority() {
    use pendulum_core::{PpuPlaneFormat, TileSheet, TileSheetData, rasterize_map_planes_for_gpu};
    use pendulum_schema::{PaletteDef, Rgba8};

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

    let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
    let maps = extract_maps(&rom, &[Some(l12_asm)], &[Some(l3_asm)]).expect("extract maps");
    assert_eq!(maps.len(), 1);
    let map = &maps[0];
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
