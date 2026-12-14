use super::*;

#[test]
fn additive_5bit_blend_pixel_uses_clamped_5bit_math_and_preserves_mod_additive() {
    for c5 in 0..=31u16 {
        assert_eq!(u8_to_rgb5(Rgba8::expand_channel_5bit(c5)), c5);
    }

    // Use independent display levels for all source/destination pairs.
    // These are the nearest 8-bit intensities for equally spaced 5-bit inputs.
    let levels: [u8; 32] = std::array::from_fn(|i| (i as f64 * 255.0 / 31.0).round() as u8);
    for (d, &dst) in levels.iter().enumerate() {
        for (s, &src) in levels.iter().enumerate() {
            let got = blend_pixel(
                rgba(dst, src, 0, 255),
                rgba(src, dst, src, 255),
                BlendMode::Additive5Bit,
                1.0,
            );
            let sum = levels[(d + s).min(31)];
            assert_eq!(got, rgba(sum, sum, src, 255), "levels {d} + {s}");
        }
    }

    let dst = rgba(189, 99, 165, 255);
    let src = rgba(49, 25, 66, 255);

    // Opt-in 5-bit clamped addition: (23+6, 12+3, 20+8) = (29, 15, 28) -> (239, 123, 230).
    // Fails 8-bit gamma add (238, 124, 231) and bit-replication (239, 123, 231).
    assert_eq!(
        blend_pixel(dst, src, BlendMode::Additive5Bit, 1.0),
        rgba(239, 123, 230, 255)
    );

    // Overflow clamps each 5-bit channel to 31 -> 255.
    assert_eq!(
        blend_pixel(
            rgba(230, 189, 140, 255),
            rgba(99, 189, 255, 255),
            BlendMode::Additive5Bit,
            1.0
        ),
        rgba(255, 255, 255, 255)
    );

    // Existing BlendMode::Additive preserves exact 8-bit mod semantics even on 5-bit levels.
    assert_eq!(
        blend_pixel(dst, src, BlendMode::Additive, 1.0),
        rgba(238, 124, 231, 255)
    );

    // Fractional opacity and translucent alpha fall back cleanly to 8-bit alpha-scaled add.
    assert_eq!(
        blend_pixel(dst, src, BlendMode::Additive5Bit, 0.5),
        rgba(214, 112, 198, 255)
    );
    assert_eq!(
        blend_pixel(dst, rgba(49, 25, 66, 128), BlendMode::Additive5Bit, 1.0),
        rgba(214, 112, 198, 255)
    );
    assert_eq!(
        blend_pixel(rgba(189, 99, 165, 128), src, BlendMode::Additive5Bit, 1.0),
        rgba(238, 124, 231, 255)
    );
    assert_eq!(
        blend_pixel(rgba(0, 0, 0, 0), src, BlendMode::Additive5Bit, 1.0),
        src
    );
}

#[test]
fn cpu_and_gpu_plane_builders_match_exact_5bit_addition_across_subpalettes_and_cycles() {
    // 128-color SNES-layout palette with transparent sub-palette 0 and transparent index-0 slots,
    // matching imported location palettes where palette_non_zero_indices_always_opaque is false.
    let mut colors = vec![rgba(0, 0, 0, 0); 128];
    colors[16 + 1] = rgba(82, 82, 82, 255); // 4bpp sub_pal 1, cidx 1 -> RGB5(10, 10, 10)
    colors[6 * 4 + 1] = rgba(49, 25, 66, 255); // 2bpp sub_pal 6, cidx 1 -> RGB5(6, 3, 8)
    colors[7 * 16 + 1] = rgba(189, 99, 165, 255); // 4bpp sub_pal 7, cidx 1 -> RGB5(23, 12, 20)
    colors[7 * 16 + 2] = rgba(33, 58, 99, 255); // 4bpp sub_pal 7, cidx 2 -> RGB5(4, 7, 12)
    let pal = PaletteDef {
        id: "snes_cycle".to_string(),
        colors,
        cycles: vec![PaletteCycle {
            start_index: 7 * 16 + 1,
            end_index: 7 * 16 + 2,
            interval_ticks: 10,
            reverse: false,
        }],
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };

    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "ts_4bpp".to_string(),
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
        "ts_2bpp".to_string(),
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

    let cell = |tile: u16, palette: u8, high_priority: bool| TileCell {
        tile,
        palette,
        flip_x: false,
        flip_y: false,
        high_priority,
    };

    let mut map = MapDef {
        id: "add5_map".to_string(),
        name: "Add5 Map".to_string(),
        width: 3,
        height: 1,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some("ts_4bpp".to_string()),
        palette: Some("snes_cycle".to_string()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![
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
                tiles: vec![cell(1, 7, false), cell(1, 7, false), cell(1, 7, false)],
            },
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
                // col 0: transparent (bg2 shows); col 1: opaque low over bg2; col 2: high overhang.
                tiles: vec![TileCell::default(), cell(1, 1, false), cell(1, 1, true)],
            },
            MapLayer {
                name: "bg3".to_string(),
                z_order: 10,
                tileset: Some("ts_2bpp".to_string()),
                tileset_bpp: Some(2),
                blend: BlendMode::Additive5Bit,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![cell(1, 6, false), cell(1, 6, false), TileCell::default()],
            },
        ],
        collision: vec![false; 3],
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };

    let cpu0 = rasterize_map_planes(&map, Some(&pal), 0, &tilesets);
    let gpu0 = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 0, &tilesets);
    assert_eq!(cpu0.len(), 2);
    assert_eq!(gpu0.len(), 2);
    assert!(!gpu0[0].high_priority && gpu0[1].high_priority);
    assert_eq!(gpu0[0].format, PpuPlaneFormat::Rgba8Srgb);
    assert_eq!(gpu0[0].blend, BlendMode::Normal);
    assert_eq!(gpu0[1].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(gpu0[0].pixels, cpu0[0].pixels);

    // Col 0: bg2 (189,99,165) + bg3 (49,25,66) => exact 5-bit (239,123,230).
    assert_eq!(&gpu0[0].pixels[0..4], &[239, 123, 230, 255]);
    // Col 1: bg1 (82,82,82) over bg2 + bg3 (49,25,66) => RGB5(16,13,18) => (132,107,148).
    let col1_off = 8 * 4;
    assert_eq!(
        &gpu0[0].pixels[col1_off..col1_off + 4],
        &[132, 107, 148, 255]
    );
    // Col 2: high-priority bg1 stays in high_lane as indexed palette entry 17.
    let col2_off = 16 * 4;
    assert_eq!(&gpu0[1].pixels[col2_off..col2_off + 4], &[17, 0, 0, 255]);

    // Tick 10 rotates sub-palette 7 index 1 to (33,58,99) -> RGB5(4+6, 7+3, 12+8) = (82,82,165).
    let cpu10 = rasterize_map_planes(&map, Some(&pal), 10, &tilesets);
    let gpu10 = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 10, &tilesets);
    assert_eq!(&cpu10[0].pixels[0..4], &[82, 82, 165, 255]);
    assert_eq!(&gpu10[0].pixels[0..4], &[82, 82, 165, 255]);
    assert_eq!(gpu10[0].pixels, cpu10[0].pixels);

    // Interleaved Normal layer after bg3 stays ordered above the flattened bg2+bg1+bg3 plane.
    map.layers.push(MapLayer {
        name: "fg_normal".to_string(),
        z_order: 15,
        tileset: None,
        tileset_bpp: None,
        blend: BlendMode::Normal,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y: 1.0,
        overlay: None,
        tiles: vec![TileCell::default(), TileCell::default(), cell(1, 1, false)],
    });
    let ordered = crate::rasterize_map_planes_for_gpu(&map, Some(&pal), 0, &tilesets);
    let low_planes: Vec<_> = ordered.iter().filter(|p| !p.high_priority).collect();
    assert_eq!(low_planes.len(), 2);
    assert_eq!(low_planes[0].format, PpuPlaneFormat::Rgba8Srgb);
    assert_eq!(low_planes[1].format, PpuPlaneFormat::IndexedPalette8);
    assert!(low_planes[0].z < low_planes[1].z);
}

#[test]
fn gpu_additive_5bit_preserves_mod_additive_fallback_parallax_alpha_empty_and_high_lane() {
    let pal = PaletteDef {
        id: "pal".to_string(),
        colors: vec![
            rgba(0, 0, 0, 0),
            rgba(189, 99, 165, 255),
            rgba(49, 25, 66, 255),
        ],
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };
    let cell = |tile: u16, high_priority: bool| TileCell {
        tile,
        palette: 0,
        flip_x: false,
        flip_y: false,
        high_priority,
    };
    let base_map = |bg2_parallax_x: f32,
                    bg2_tiles: Vec<TileCell>,
                    bg3_blend: BlendMode,
                    bg3_opacity: f32,
                    bg3_parallax_x: f32,
                    bg3_tiles: Vec<TileCell>| MapDef {
        id: "neg".to_string(),
        name: "Neg".to_string(),
        width: 2,
        height: 1,
        tile_size: 4,
        bottom_blank_rows: 0,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: None,
        palette: Some("pal".to_string()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![
            MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: bg2_parallax_x,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg2_tiles,
            },
            MapLayer {
                name: "bg3".to_string(),
                z_order: 10,
                tileset: None,
                tileset_bpp: None,
                blend: bg3_blend,
                opacity: bg3_opacity,
                parallax_x: bg3_parallax_x,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg3_tiles,
            },
        ],
        collision: vec![false; 2],
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };

    // 1. Existing mod BlendMode::Additive at opacity=1.0 stays standalone IndexedPalette8 + GPU Additive.
    let mod_add = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive,
        1.0,
        1.0,
        vec![cell(2, false), TileCell::default()],
    );
    let mod_planes = crate::rasterize_map_planes_for_gpu(&mod_add, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(mod_planes.len(), 2);
    assert_eq!(mod_planes[0].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(mod_planes[1].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(mod_planes[1].blend, BlendMode::Additive);

    // 2. Additive5Bit with fractional opacity (< 1.0) stays standalone IndexedPalette8.
    let frac = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        0.45,
        1.0,
        vec![cell(2, false), TileCell::default()],
    );
    let frac_planes = crate::rasterize_map_planes_for_gpu(&frac, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(frac_planes.len(), 2);
    assert_eq!(frac_planes[0].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(frac_planes[1].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(frac_planes[1].blend, BlendMode::Additive5Bit);

    // 3. Additive5Bit with parallax stays standalone parallax plane.
    let parallax_add = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        0.5,
        vec![cell(2, false), TileCell::default()],
    );
    let p_planes =
        crate::rasterize_map_planes_for_gpu(&parallax_add, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(p_planes.len(), 2);
    assert_eq!(p_planes[1].parallax_x, 0.5);
    assert_eq!(p_planes[1].blend, BlendMode::Additive5Bit);
    assert_eq!(p_planes[0].format, PpuPlaneFormat::IndexedPalette8);

    // 4. Additive5Bit over an earlier parallax base does NOT flatten across parallax.
    let parallax_base = base_map(
        0.5,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        1.0,
        vec![cell(2, false), TileCell::default()],
    );
    let pb_planes =
        crate::rasterize_map_planes_for_gpu(&parallax_base, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(pb_planes.len(), 2);
    assert_eq!(pb_planes[0].parallax_x, 0.5);
    assert_eq!(pb_planes[1].blend, BlendMode::Additive5Bit);

    // 5. Additive5Bit with no preceding low-lane base emits standalone indexed plane.
    let no_base = base_map(
        1.0,
        vec![TileCell::default(), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        1.0,
        vec![cell(2, false), TileCell::default()],
    );
    let nb_planes = crate::rasterize_map_planes_for_gpu(&no_base, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(nb_planes.len(), 1);
    assert_eq!(nb_planes[0].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(nb_planes[0].blend, BlendMode::Additive5Bit);

    // 6. Additive5Bit with zero low-priority pixels (high-only) keeps low_lane IndexedPalette8.
    let high_only = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        1.0,
        vec![TileCell::default(), cell(2, true)],
    );
    let ho_planes =
        crate::rasterize_map_planes_for_gpu(&high_only, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(ho_planes.len(), 2);
    assert_eq!(ho_planes[0].format, PpuPlaneFormat::IndexedPalette8);
    assert!(!ho_planes[0].high_priority);
    assert_eq!(ho_planes[1].format, PpuPlaneFormat::IndexedPalette8);
    assert!(ho_planes[1].high_priority);
    assert_eq!(ho_planes[1].blend, BlendMode::Additive5Bit);

    // 7. Additive5Bit with BOTH low and high tiles composites low in 5-bit RGBA and preserves high lane.
    let mixed = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        1.0,
        vec![cell(2, false), cell(2, true)],
    );
    let mixed_planes = crate::rasterize_map_planes_for_gpu(&mixed, Some(&pal), 0, &BTreeMap::new());
    assert_eq!(mixed_planes.len(), 2);
    assert!(!mixed_planes[0].high_priority);
    assert_eq!(mixed_planes[0].format, PpuPlaneFormat::Rgba8Srgb);
    assert_eq!(mixed_planes[0].blend, BlendMode::Normal);
    assert_eq!(&mixed_planes[0].pixels[0..4], &[239, 123, 230, 255]);
    assert!(mixed_planes[1].high_priority);
    assert_eq!(mixed_planes[1].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(mixed_planes[1].blend, BlendMode::Additive5Bit);
    assert!(mixed_planes[1].z >= 15.0);

    // 8. RGBA tileset with palette=None works identically across CPU and GPU builders.
    let mut rgba_tiles = BTreeMap::new();
    let mut sheet_px = vec![rgba(0, 0, 0, 0); 8 * 4];
    for y in 0..4 {
        for x in 0..4 {
            sheet_px[y * 8 + x] = rgba(189, 99, 165, 255);
            sheet_px[y * 8 + 4 + x] = rgba(49, 25, 66, 255);
        }
    }
    rgba_tiles.insert(
        "rgba".to_string(),
        TileSheet {
            width: 8,
            height: 4,
            data: TileSheetData::Rgba(sheet_px),
        },
    );
    let mut rgba_map = base_map(
        1.0,
        vec![cell(1, false), TileCell::default()],
        BlendMode::Additive5Bit,
        1.0,
        1.0,
        vec![cell(2, false), TileCell::default()],
    );
    rgba_map.palette = None;
    rgba_map.tileset = Some("rgba".to_string());
    let cpu_rgba = rasterize_map_planes(&rgba_map, None, 0, &rgba_tiles);
    let gpu_rgba = crate::rasterize_map_planes_for_gpu(&rgba_map, None, 0, &rgba_tiles);
    assert_eq!(cpu_rgba.len(), 1);
    assert_eq!(gpu_rgba.len(), 1);
    assert_eq!(&gpu_rgba[0].pixels[0..4], &[239, 123, 230, 255]);
    assert_eq!(cpu_rgba[0].pixels, gpu_rgba[0].pixels);
}
