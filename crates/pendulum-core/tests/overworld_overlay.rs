use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use kit_pack::manifest::{MANIFEST_FILE, PackKind};
use pendulum_core::{
    ContentError, ContentStack, GameDatabase, InputFrame, OverlayPriorityLane, PpuPlaneFormat,
    SaveData, TileSheet, TileSheetData, TiledError, WorldSim, blend_pixel,
    composite_overlay_plane_rgba, eval_cycled_palette, eval_layer_drift_px, eval_overlay_scroll_px,
    map_def_to_tiled, map_tileset_bpps, rasterize_map_planes_for_gpu_with_clocks,
    rasterize_map_planes_with_clocks, rasterize_overlay_planes_for_gpu_with_clocks,
    rasterize_overlay_planes_with_clocks, resolve_animated_tile, tiled_to_map_def,
};
use pendulum_schema::{
    BlendMode, LayerDriftClock, LayerOverlaySpec, LayerScrollOrigin, MapDef, MapKind, MapLayer,
    MapSpawn, PackManifest, PaletteDef, PaletteKeyframeAnim, PendulumExt, Rgba8, ShopDef,
    SpawnAnchor, TileAnimationDef, TileAnimationFrame, TileCell,
};

fn rgba(r: u8, g: u8, b: u8) -> Rgba8 {
    Rgba8 { r, g, b, a: 255 }
}

fn expand5(c5: u16) -> u8 {
    Rgba8::expand_channel_5bit(c5)
}

fn solid_overlay_map(id: &str, width: u16, height: u16, overlay: LayerOverlaySpec) -> MapDef {
    let ov_cells = usize::from(overlay.width_tiles) * usize::from(overlay.height_tiles);
    MapDef {
        id: id.to_owned(),
        name: id.to_owned(),
        width,
        height,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind: MapKind::Overworld,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: None,
        palette: Some("pal_ow".to_owned()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![
            MapLayer {
                name: "bg1".to_owned(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    TileCell {
                        tile: 1,
                        ..TileCell::default()
                    };
                    usize::from(width) * usize::from(height)
                ],
            },
            MapLayer {
                name: "bg3".to_owned(),
                z_order: 10,
                tileset: None,
                tileset_bpp: Some(2),
                blend: BlendMode::AlphaHalf,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: Some(overlay),
                tiles: vec![
                    TileCell {
                        tile: 2,
                        high_priority: true,
                        ..TileCell::default()
                    };
                    ov_cells
                ],
            },
        ],
        collision: vec![false; usize::from(width) * usize::from(height)],
        spawns: vec![
            MapSpawn {
                id: "spawn_a".to_owned(),
                tile_x: 55, // 55 * 8 = 440 px -> cam_tl = (312, 168) on 256x224
                tile_y: 35, // 35 * 8 = 280 px
                facing: "down".to_owned(),
                anchor: SpawnAnchor::Origin,
            },
            MapSpawn {
                id: "spawn_b".to_owned(),
                tile_x: 35, // 35 * 8 = 280 px -> cam_tl = (152, 168)
                tile_y: 35,
                facing: "down".to_owned(),
                anchor: SpawnAnchor::Origin,
            },
        ],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

fn minimal_db(maps: Vec<MapDef>, palettes: Vec<PaletteDef>, entry_map: &str) -> GameDatabase {
    let mut shops = BTreeMap::new();
    shops.insert(
        "pause_shop".to_owned(),
        ShopDef {
            name: "Pause Shop".to_owned(),
            items: Vec::new(),
        },
    );
    GameDatabase {
        pack_ids: vec!["synth_overlay".to_owned()],
        entry_map: entry_map.to_owned(),
        entry_spawn: Some("spawn_a".to_owned()),
        characters: BTreeMap::new(),
        enemies: BTreeMap::new(),
        enemy_ai: BTreeMap::new(),
        techs: BTreeMap::new(),
        items: BTreeMap::new(),
        shops,
        eras: BTreeMap::new(),
        minigames: BTreeMap::new(),
        endings: BTreeMap::new(),
        flags: BTreeMap::new(),
        dialogue: BTreeMap::new(),
        maps: maps.into_iter().map(|m| (m.id.clone(), m)).collect(),
        scripts: BTreeMap::new(),
        palettes: palettes.into_iter().map(|p| (p.id.clone(), p)).collect(),
        sprite_anims: BTreeMap::new(),
        rules: Default::default(),
        presentation: Default::default(),
    }
}

/// Test 3 — `MapEntryCamera` scroll origin vs `World` origin counterexample,
/// walk camera delta wrap, re-entry reset, and save/hot-reload persistence.
#[test]
fn test_3_map_entry_camera_scroll_origin_vs_world_origin_counterexample() {
    let spec = LayerOverlaySpec {
        width_tiles: 64,
        height_tiles: 32,
        wrap: true,
        scroll_origin: LayerScrollOrigin::MapEntryCamera,
        reset_on_map_enter: true,
        high_priority_over_obj: true,
        drift: None,
    };
    let pal = PaletteDef {
        id: "pal_ow".to_owned(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            rgba(33, 66, 99),
            rgba(230, 230, 230),
        ],
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };
    let map = solid_overlay_map("ow_scroll", 192, 128, spec.clone());
    let db = minimal_db(vec![map], vec![pal], "ow_scroll");
    let mut sim = WorldSim::new(db).expect("boot overworld scroll sim");

    // Entered at (440, 280) -> cam_tl = (312, 168), but MapEntryCamera starts at (0, 0).
    assert_eq!(sim.logical_camera_top_left_px(), (312, 168));
    assert_eq!(sim.overlay_cam_delta_px(), (0, 0));
    assert_eq!(sim.overlay_scroll_px(&spec), (0, 0));

    // Counterexample: World origin starts at (312, 168) != (0, 0).
    let world_origin_spec = LayerOverlaySpec {
        scroll_origin: LayerScrollOrigin::World,
        ..spec.clone()
    };
    assert_eq!(sim.overlay_scroll_px(&world_origin_spec), (312, 168));

    // Pure scroll evaluation for walk delta (+17, -9) wraps mod 512x256 -> (17, 247).
    assert_eq!(
        eval_overlay_scroll_px(&spec, 8, (312 + 17, 168 - 9), (17, -9), 0, 0),
        (17, 247)
    );

    // Live WorldSim movement updates overlay_cam_delta_px identically to camera delta.
    for _ in 0..10 {
        sim.tick(InputFrame {
            move_x: 1,
            move_y: -1,
            ..InputFrame::default()
        });
    }
    let moved_tl = sim.logical_camera_top_left_px();
    let expected_delta = (moved_tl.0 - 312, moved_tl.1 - 168);
    assert_ne!(expected_delta, (0, 0), "walk must move camera");
    assert_eq!(sim.overlay_cam_delta_px(), expected_delta);
    assert_eq!(
        sim.overlay_scroll_px(&spec),
        (
            expected_delta.0.rem_euclid(512),
            expected_delta.1.rem_euclid(256),
        )
    );

    // Save/load preserves overlay_cam_delta_px; legacy saves without the field default to (0, 0).
    let saved = sim.to_save_data();
    assert_eq!(saved.overlay_cam_delta_px, expected_delta);
    let mut restored = WorldSim::new(sim.db().clone()).expect("fresh sim");
    restored.restore_save(&saved).expect("restore save");
    assert_eq!(restored.overlay_cam_delta_px(), expected_delta);

    let snapshot = sim.hot_reload_snapshot();
    let (reloaded, outcome) = WorldSim::new(sim.db().clone())
        .expect("fresh reload sim")
        .restore_hot_reload_snapshot(snapshot)
        .expect("restore hot reload");
    assert!(outcome.state_preserved);
    assert_eq!(reloaded.overlay_cam_delta_px(), expected_delta);

    let mut legacy_json = serde_json::to_value(&saved).expect("serialize save");
    legacy_json
        .as_object_mut()
        .expect("object")
        .remove("overlay_cam_delta_px");
    let legacy: SaveData = serde_json::from_value(legacy_json).expect("legacy save decode");
    assert_eq!(legacy.overlay_cam_delta_px, (0, 0));
    let mut legacy_sim = WorldSim::new(sim.db().clone()).expect("fresh legacy sim");
    legacy_sim
        .restore_save(&legacy)
        .expect("restore legacy save");
    assert_eq!(legacy_sim.overlay_cam_delta_px(), (0, 0));

    // Re-entering at spawn_b (280, 280) resets overlay scroll back to (0, 0).
    sim.enter_map("ow_scroll", Some("spawn_b"))
        .expect("re-enter at spawn_b");
    assert_eq!(sim.logical_camera_top_left_px(), (152, 168));
    assert_eq!(sim.overlay_cam_delta_px(), (0, 0));
    assert_eq!(sim.overlay_scroll_px(&spec), (0, 0));
}

/// Test 4 — `IntervalStep` truncation vs `FixedPoint16_16` floor counterexample,
/// plus step-by-step 16.16 carry equivalence against Bank `$C2:0F38`.
#[test]
fn test_4_interval_step_truncation_vs_fixed_point_16_16_counterexample() {
    let era0_drift = LayerDriftClock::IntervalStep {
        step_x_px: -1,
        period_x_ticks: 4,
        step_y_px: 1,
        period_y_ticks: 8,
    };
    let expected = [
        (0u64, (0i64, 0i64)),
        (1, (0, 0)),
        (2, (0, 0)),
        (3, (0, 0)),
        (4, (-1, 0)),
        (55, (-13, 6)),
        (56, (-14, 7)),
        (97, (-24, 12)),
        (122, (-30, 15)),
        (164, (-41, 20)),
    ];
    for (t, want) in expected {
        assert_eq!(eval_layer_drift_px(era0_drift, t), want, "tick {t}");
    }

    // Counterexample: 16.16 FixedPoint(-0x4000, +0x2000) floors toward -infinity and
    // disagrees by -1 px on every tick where t % 4 != 0 (including 55, 97, 122).
    let fp_counterexample = LayerDriftClock::FixedPoint16_16 {
        vel_x_subpx: -0x4000,
        vel_y_subpx: 0x2000,
    };
    for t in [55u64, 97, 122] {
        let interval = eval_layer_drift_px(era0_drift, t);
        let fp = eval_layer_drift_px(fp_counterexample, t);
        assert_eq!(fp.0, interval.0 - 1, "counterexample mismatch at tick {t}");
    }

    // Period 0 disables that axis cleanly without panicking.
    assert_eq!(
        eval_layer_drift_px(
            LayerDriftClock::IntervalStep {
                step_x_px: -1,
                period_x_ticks: 0,
                step_y_px: 2,
                period_y_ticks: 0,
            },
            100
        ),
        (0, 0)
    );

    // Step-by-step unsigned 16-bit fractional carry equivalence (Bank $C2:0F38) over t=0..=256.
    for (vx, vy) in [
        (0xFFFC_8931u32 as i32, 0x0002_0000i32),
        (0xFFEE_ADF4u32 as i32, 0xFFF6_0000u32 as i32),
    ] {
        let fp = LayerDriftClock::FixedPoint16_16 {
            vel_x_subpx: vx,
            vel_y_subpx: vy,
        };
        assert_eq!(eval_layer_drift_px(fp, 0), (0, 0));

        let mut fx = 0u32;
        let mut fy = 0u32;
        let mut ix = 0i64;
        let mut iy = 0i64;
        let vx_lo = (vx as u32) & 0xFFFF;
        let vy_lo = (vy as u32) & 0xFFFF;
        let vx_hi = i64::from(vx >> 16);
        let vy_hi = i64::from(vy >> 16);

        for t in 1u64..=256 {
            let sx = fx + vx_lo;
            let cx = i64::from(sx >> 16);
            fx = sx & 0xFFFF;
            ix += vx_hi + cx;

            let sy = fy + vy_lo;
            let cy = i64::from(sy >> 16);
            fy = sy & 0xFFFF;
            iy += vy_hi + cy;

            assert_eq!(
                eval_layer_drift_px(fp, t),
                (ix, iy),
                "carry mismatch for ({vx:#x}, {vy:#x}) at tick {t}"
            );
        }
    }
}

/// Test 5 — Shared map-entry clock, menu pause freeze, and dual-clock isolation.
#[test]
fn test_5_shared_map_entry_clock_menu_pause_and_dual_clock_isolation() {
    let base_c = rgba(10, 10, 10);
    let f0 = rgba(33, 66, 99);
    let f1 = rgba(66, 99, 132);
    let f2 = rgba(99, 132, 165);
    let f3 = rgba(132, 165, 198);

    let pal_ow = PaletteDef {
        id: "pal_ow".to_owned(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            base_c,
            rgba(230, 230, 230),
        ],
        cycles: Vec::new(),
        keyframes: vec![PaletteKeyframeAnim {
            start_index: 1,
            interval_ticks: 10,
            initial_delay_ticks: 10,
            frames: vec![vec![f0], vec![f1], vec![f2], vec![f3]],
        }],
        reset_on_map_enter: true,
    };

    let spec_b = LayerOverlaySpec {
        width_tiles: 64,
        height_tiles: 32,
        wrap: true,
        scroll_origin: LayerScrollOrigin::MapEntryCamera,
        reset_on_map_enter: true,
        high_priority_over_obj: true,
        drift: Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 8,
        }),
    };

    let map_a = MapDef {
        id: "map_a".to_owned(),
        name: "Map A".to_owned(),
        width: 8,
        height: 8,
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
        layers: Vec::new(),
        collision: vec![false; 64],
        spawns: vec![MapSpawn {
            id: "spawn_a".to_owned(),
            tile_x: 2,
            tile_y: 2,
            facing: "down".to_owned(),
            anchor: SpawnAnchor::Origin,
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    };
    let mut map_b = solid_overlay_map("map_b", 64, 64, spec_b.clone());
    map_b.tile_animations = vec![TileAnimationDef {
        tile_id: 1,
        tileset: None,
        frames: vec![
            TileAnimationFrame {
                tile: 1,
                duration_ticks: 20,
            },
            TileAnimationFrame {
                tile: 2,
                duration_ticks: 20,
            },
        ],
    }];

    let db = minimal_db(vec![map_a, map_b.clone()], vec![pal_ow.clone()], "map_a");
    let mut sim = WorldSim::new(db).expect("boot dual-clock sim");

    // Advance 47 ticks on map_a so global sim_tick diverges from map_tick.
    for _ in 0..47 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 47);

    // Enter map_b: map_tick resets to 0 while sim_tick stays at 47.
    sim.enter_map("map_b", Some("spawn_a"))
        .expect("enter map_b");
    assert_eq!(sim.tick_count(), 47);
    assert_eq!(sim.map_tick_count(), 0);
    assert_eq!(sim.overlay_scroll_px(&spec_b), (0, 0));

    // Advance 55 active ticks -> map_tick=55 (palette f0, drift (-13,+6)), sim_tick=102.
    for _ in 0..55 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 55);
    assert_eq!(sim.tick_count(), 102);
    assert_eq!(
        eval_cycled_palette(&pal_ow, sim.palette_tick_for(Some(&pal_ow)))[1],
        f0
    );
    assert_eq!(sim.overlay_scroll_px(&spec_b), (512 - 13, 6));
    // Tile animation stays on global sim_tick (102 -> frame 1 = tile 2), not map_tick (55 -> tile 2 vs check at 105 vs 58):
    // Verify at sim_tick=102 (102 % 40 = 22 -> tile 2) while at sim_tick=47 (47 % 40 = 7 -> tile 1).
    assert_eq!(resolve_animated_tile(&map_b, None, 1, sim.tick_count()), 2);

    // Pause for 30 frames via modal shop: map_tick, palette, drift, and scroll stay frozen.
    sim.open_shop("pause_shop").expect("open pause shop");
    for _ in 0..30 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 55);
    assert_eq!(sim.tick_count(), 132);
    assert_eq!(
        eval_cycled_palette(&pal_ow, sim.palette_tick_for(Some(&pal_ow)))[1],
        f0
    );
    assert_eq!(sim.overlay_scroll_px(&spec_b), (512 - 13, 6));
    sim.close_shop();

    // Advance 67 active ticks -> map_tick=122 (palette f3, drift (-30, +15)).
    for _ in 0..67 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 122);
    assert_eq!(sim.tick_count(), 199);
    assert_eq!(
        eval_cycled_palette(&pal_ow, sim.palette_tick_for(Some(&pal_ow)))[1],
        f3
    );
    assert_eq!(sim.overlay_scroll_px(&spec_b), (512 - 30, 15));

    // Negative control: an overlay with reset_on_map_enter=false reads global sim_tick=199.
    let global_spec = LayerOverlaySpec {
        reset_on_map_enter: false,
        ..spec_b.clone()
    };
    assert_eq!(
        sim.overlay_scroll_px(&global_spec),
        (
            (-(199i32 / 4)).rem_euclid(512),
            (199i32 / 8).rem_euclid(256)
        )
    );

    // Exit to map_a and re-enter map_b: map_tick & scroll reset to 0 while sim_tick stays monotonic.
    sim.enter_map("map_a", Some("spawn_a"))
        .expect("exit to map_a");
    sim.enter_map("map_b", Some("spawn_a"))
        .expect("re-enter map_b");
    assert_eq!(sim.map_tick_count(), 0);
    assert_eq!(sim.tick_count(), 199);
    assert_eq!(
        eval_cycled_palette(&pal_ow, sim.palette_tick_for(Some(&pal_ow)))[1],
        base_c
    );
    assert_eq!(sim.overlay_scroll_px(&spec_b), (0, 0));
}

/// Test 6 — Exhaustive 1,024-pair 5-bit `AlphaHalf` proof + counterexamples,
/// explicit `tileset_bpp = Some(2)` without `_l3_` filename sniffing,
/// and 16×16 priority ordering (`BG3(hi)` over `BG2(hi)` & `OBJ` at `VOFS + 1`, `BG3(lo)` behind `BG1(lo)`).
#[test]
fn test_6_exact_5bit_alpha_half_and_priority_over_obj_at_vofs_plus_1() {
    fn srgb_to_lin(u: u8) -> f64 {
        let c = f64::from(u) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    fn lin_to_srgb(l: f64) -> u8 {
        let c = if l <= 0.003_130_8 {
            12.92 * l
        } else {
            1.055 * l.powf(1.0 / 2.4) - 0.055
        };
        (c.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    let mut banker_8bit_fails = 0usize;
    let mut old_rust_8bit_fails = 0usize;
    let mut gpu_linear_srgb_fails = 0usize;
    for d5 in 0u16..=31 {
        let d8 = expand5(d5);
        for s5 in 0u16..=31 {
            let s8 = expand5(s5);
            let want = expand5((d5 + s5) >> 1);
            let got = blend_pixel(
                rgba(d8, d8, d8),
                rgba(s8, s8, s8),
                BlendMode::AlphaHalf,
                1.0,
            );
            assert_eq!(got.r, want, "5-bit AlphaHalf mismatch at ({d5}, {s5})");

            // Counterexample A: 8-bit midpoint with ties-to-even (Python round) fails 640/1024.
            let sum = u16::from(d8) + u16::from(s8);
            let ties_even = ((sum >> 1) + ((sum & 1) & ((sum >> 1) & 1))) as u8;
            if ties_even != want {
                banker_8bit_fails += 1;
            }
            // Counterexample B: previous Rust 8-bit `(0.5*d8 + 0.5*s8).round()` fails even more pairs.
            let old_rust = (0.5 * f32::from(d8) + 0.5 * f32::from(s8)).round() as u8;
            if old_rust != want {
                old_rust_8bit_fails += 1;
            }
            // Counterexample C: GPU linear-light sRGB hardware alpha blend fails 949/1024.
            let gpu_lin =
                lin_to_srgb((128.0 / 255.0) * srgb_to_lin(s8) + (127.0 / 255.0) * srgb_to_lin(d8));
            if gpu_lin != want {
                gpu_linear_srgb_fails += 1;
            }
        }
    }
    assert_eq!(banker_8bit_fails, 640);
    assert!(old_rust_8bit_fails >= 640);
    assert_eq!(gpu_linear_srgb_fails, 949);

    // 16x16 scene with non-`_l3_` 2bpp tileset ID (`custom_mist`).
    let mut colors = vec![
        Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        64
    ];
    let bg1_lo = rgba(expand5(4), expand5(4), expand5(4));
    let bg2_hi = rgba(expand5(10), expand5(10), expand5(10));
    let obj_c = rgba(expand5(20), expand5(20), expand5(20));
    let bg3_lo = rgba(expand5(14), expand5(14), expand5(14));
    let bg3_hi = rgba(expand5(30), expand5(30), expand5(30));

    // 4bpp sub-palette 1 (offset 16): color 1 = bg1_lo, color 2 = bg2_hi.
    colors[16 + 1] = bg1_lo;
    colors[16 + 2] = bg2_hi;
    // 2bpp sub-palette 1 (offset 4): color 1 = bg3_lo, color 2 = bg3_hi.
    colors[4 + 1] = bg3_lo;
    colors[4 + 2] = bg3_hi;

    let pal = PaletteDef {
        id: "scene_pal".to_owned(),
        colors: colors.clone(),
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };

    // 4bpp tileset (2 tiles: 16x8): tile 1 = color 1, tile 2 = color 2.
    let mut ts4_idx = vec![0u8; 16 * 8];
    for y in 0..8 {
        for x in 0..8 {
            ts4_idx[y * 16 + x] = 1;
            ts4_idx[y * 16 + 8 + x] = 2;
        }
    }
    // 2bpp tileset ("custom_mist" — deliberately NO "_l3_" substring!).
    // Tile 1 = color 1 (bg3_lo), Tile 2 = color 2 (bg3_hi).
    let mut ts2_idx = vec![0u8; 16 * 8];
    for y in 0..8 {
        for x in 0..8 {
            ts2_idx[y * 16 + x] = 1;
            ts2_idx[y * 16 + 8 + x] = 2;
        }
    }
    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "main_4bpp".to_owned(),
        TileSheet {
            width: 16,
            height: 8,
            data: TileSheetData::Indexed {
                indices: ts4_idx,
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        },
    );
    tilesets.insert(
        "custom_mist".to_owned(),
        TileSheet {
            width: 16,
            height: 8,
            data: TileSheetData::Indexed {
                indices: ts2_idx,
                // Even if the sheet metadata was loaded with default 4bpp, layer.tileset_bpp = Some(2) wins!
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        },
    );

    let cell = |tile: u16, high_priority: bool| TileCell {
        tile,
        palette: 1,
        flip_x: false,
        flip_y: false,
        high_priority,
    };
    let map = MapDef {
        id: "scene_16".to_owned(),
        name: "Scene 16".to_owned(),
        width: 2,
        height: 2,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind: MapKind::Overworld,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some("main_4bpp".to_owned()),
        palette: Some("scene_pal".to_owned()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![
            MapLayer {
                name: "bg1".to_owned(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    cell(1, false), // (0,0): BG1(lo)
                    TileCell::default(),
                    TileCell::default(),
                    TileCell::default(),
                ],
            },
            MapLayer {
                name: "bg2".to_owned(),
                z_order: 5,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    TileCell::default(),
                    cell(2, true), // (1,0): BG2(hi)
                    TileCell::default(),
                    TileCell::default(),
                ],
            },
            MapLayer {
                name: "bg3".to_owned(),
                z_order: 10,
                tileset: Some("custom_mist".to_owned()),
                tileset_bpp: Some(2),
                blend: BlendMode::AlphaHalf,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: Some(LayerOverlaySpec {
                    width_tiles: 2,
                    height_tiles: 2,
                    wrap: true,
                    scroll_origin: LayerScrollOrigin::MapEntryCamera,
                    reset_on_map_enter: true,
                    high_priority_over_obj: true,
                    drift: None,
                }),
                tiles: vec![
                    cell(1, false),      // (0,0): BG3(lo) -> must stay behind BG1(lo)
                    cell(2, true),       // (1,0): BG3(hi) -> half-adds over BG2(hi)
                    TileCell::default(), // (0,1): empty
                    cell(2, true),       // (1,1): BG3(hi) -> half-adds over OBJ
                ],
            },
        ],
        collision: vec![false; 4],
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };

    assert_eq!(map_tileset_bpps(&map).get("custom_mist"), Some(&2));
    assert_eq!(map_tileset_bpps(&map).get("main_4bpp"), Some(&4));

    let base_planes = rasterize_map_planes_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    let overlay_planes = rasterize_overlay_planes_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    let gpu_overlays =
        rasterize_overlay_planes_for_gpu_with_clocks(&map, Some(&pal), 0, 0, &tilesets);

    assert_eq!(overlay_planes.len(), 2);
    assert_eq!(overlay_planes[0].lane, OverlayPriorityLane::BehindLowBg);
    assert_eq!(
        overlay_planes[1].lane,
        OverlayPriorityLane::AboveObjAndHighBg
    );
    assert_eq!(gpu_overlays.len(), 2);

    // Composite 16x16 scene in SNES Mode 1 priority order:
    // BG3(lo) -> BG1(lo) -> OBJ (at x=8..16, y=8..16) -> BG2(hi) -> BG3(hi) at VOFS+1.
    let mut fb = vec![0u8; 16 * 16 * 4];
    for chunk in fb.as_chunks_mut::<4>().0 {
        chunk[3] = 255;
    }

    // 1. BG3(lo) behind low BG
    composite_overlay_plane_rgba(
        &mut fb,
        16,
        16,
        &overlay_planes[0],
        Some(&colors),
        (0, 0),
        1,
    );

    // 2. BG1(lo)
    let bg1_plane = base_planes.iter().find(|p| !p.high_priority).unwrap();
    for i in 0..16 * 16 {
        let a = bg1_plane.pixels[i * 4 + 3];
        if a > 0 {
            fb[i * 4..i * 4 + 4].copy_from_slice(&bg1_plane.pixels[i * 4..i * 4 + 4]);
        }
    }

    // 3. OBJ sprite at (8..16, 8..16)
    for y in 8..16 {
        for x in 8..16 {
            let off = (y * 16 + x) * 4;
            fb[off..off + 4].copy_from_slice(&[obj_c.r, obj_c.g, obj_c.b, 255]);
        }
    }

    // 4. BG2(hi)
    let bg2_plane = base_planes.iter().find(|p| p.high_priority).unwrap();
    for i in 0..16 * 16 {
        let a = bg2_plane.pixels[i * 4 + 3];
        if a > 0 {
            fb[i * 4..i * 4 + 4].copy_from_slice(&bg2_plane.pixels[i * 4..i * 4 + 4]);
        }
    }

    // 5. BG3(hi) over BG2(hi) and OBJ at scanline offset +1 (VOFS + 1).
    composite_overlay_plane_rgba(
        &mut fb,
        16,
        16,
        &overlay_planes[1],
        Some(&colors),
        (0, 0),
        1,
    );

    let px_at = |x: usize, y: usize| -> [u8; 4] {
        let off = (y * 16 + x) * 4;
        [fb[off], fb[off + 1], fb[off + 2], fb[off + 3]]
    };

    // (2, 2): BG1(lo) completely occludes BG3(lo).
    assert_eq!(px_at(2, 2), [bg1_lo.r, bg1_lo.g, bg1_lo.b, 255]);
    // (10, 2): BG3(hi) half-adds over BG2(hi) -> expand5((10 + 30) >> 1) = expand5(20).
    let over_bg2 = expand5((10 + 30) >> 1);
    assert_eq!(px_at(10, 2), [over_bg2, over_bg2, over_bg2, 255]);
    // (10, 10): BG3(hi) half-adds over OBJ -> expand5((20 + 30) >> 1) = expand5(25).
    let over_obj = expand5((20 + 30) >> 1);
    assert_eq!(px_at(10, 10), [over_obj, over_obj, over_obj, 255]);

    // Check +1 scanline offset boundary explicitly on a 1-row-marked overlay:
    // BG3(lo) is only on overlay rows y=0..8; at screen y=7 with VOFS+1 it samples overlay y=8 (empty),
    // while at screen y=15 with VOFS+1 it wraps to overlay y=0 (BG3(lo) visible over black backdrop!).
    let mut wrap_fb = vec![0u8; 16 * 16 * 4];
    for chunk in wrap_fb.as_chunks_mut::<4>().0 {
        chunk[3] = 255;
    }
    composite_overlay_plane_rgba(
        &mut wrap_fb,
        16,
        16,
        &overlay_planes[0],
        Some(&colors),
        (0, 0),
        1,
    );
    let expected_wrap = expand5(14 >> 1);
    assert_eq!(
        &wrap_fb[(7 * 16 + 2) * 4..(7 * 16 + 2) * 4 + 4],
        &[0, 0, 0, 255],
        "screen y=7 with VOFS+1 samples overlay y=8 (transparent)"
    );
    assert_eq!(
        &wrap_fb[(15 * 16 + 2) * 4..(15 * 16 + 2) * 4 + 4],
        &[expected_wrap, expected_wrap, expected_wrap, 255],
        "screen y=15 with VOFS+1 wraps to overlay y=0 (BG3(lo))"
    );
}

/// Test 7 — Unified tick boundary (`t = 55` vs `t = 56`), strict overlay/bpp validation,
/// and Tiled TMJ round-trip for `overlay` + `tileset_bpp`.
#[test]
fn test_7_unified_tick_boundary_validation_and_tiled_roundtrip() {
    let f0 = rgba(33, 66, 99);
    let f1 = rgba(66, 99, 132);
    let pal = PaletteDef {
        id: "pal_ow".to_owned(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            rgba(10, 10, 10),
            rgba(230, 230, 230),
        ],
        cycles: Vec::new(),
        keyframes: vec![PaletteKeyframeAnim {
            start_index: 1,
            interval_ticks: 10,
            initial_delay_ticks: 10,
            frames: vec![vec![f0], vec![f1]],
        }],
        reset_on_map_enter: true,
    };
    let spec = LayerOverlaySpec {
        width_tiles: 64,
        height_tiles: 32,
        wrap: true,
        scroll_origin: LayerScrollOrigin::MapEntryCamera,
        reset_on_map_enter: true,
        high_priority_over_obj: true,
        drift: Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 8,
        }),
    };
    let map = solid_overlay_map("ow_boundary", 64, 64, spec.clone());
    let db = minimal_db(vec![map.clone()], vec![pal.clone()], "ow_boundary");
    let mut sim = WorldSim::new(db).expect("boot boundary sim");

    for _ in 0..55 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 55);
    assert_eq!(sim.palette_tick_for(Some(&pal)), 55);
    assert_eq!(sim.overlay_scroll_px(&spec), (512 - 13, 6));

    sim.tick(InputFrame::default());
    assert_eq!(sim.map_tick_count(), 56);
    assert_eq!(sim.palette_tick_for(Some(&pal)), 56);
    assert_eq!(sim.overlay_scroll_px(&spec), (512 - 14, 7));

    // Tiled TMJ round-trip preserves `tileset_bpp` and full `LayerOverlaySpec`.
    let tiled = map_def_to_tiled(&map).expect("export map with overlay to tiled");
    let roundtripped = tiled_to_map_def(&tiled).expect("reimport map with overlay from tiled");
    assert_eq!(roundtripped.layers[1].tileset_bpp, Some(2));
    assert_eq!(roundtripped.layers[1].overlay, Some(spec.clone()));
    assert_eq!(roundtripped.layers[1].tiles.len(), 64 * 32);

    // Validation rejects zero overlay dimensions, mismatched tile counts, and unsupported bpp.
    let load_bad_map = |tag: &str, bad_map: &MapDef| -> ContentError {
        let dir: PathBuf = std::env::temp_dir().join(format!(
            "pendulum-overlay-val-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("maps")).expect("create maps dir");
        fs::create_dir_all(dir.join("palettes")).expect("create palettes dir");
        let manifest = PackManifest::try_new(
            "bad_overlay",
            "Bad Overlay",
            "0.1.0",
            PackKind::TotalConversion,
        )
        .expect("manifest")
        .with_game(PendulumExt {
            entry_map: Some(bad_map.id.clone()),
            entry_spawn: Some("spawn_a".to_owned()),
        });
        fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("palettes/pal_ow.json"),
            serde_json::to_vec_pretty(&pal).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(format!("maps/{}.json", bad_map.id)),
            serde_json::to_vec_pretty(bad_map).unwrap(),
        )
        .unwrap();
        let stack = ContentStack::mount([&dir]).expect("mount bad overlay pack");
        let err = stack
            .load_database()
            .expect_err("invalid overlay map must fail load_database");
        let _ = fs::remove_dir_all(&dir);
        err
    };

    let mut bad_dims = map.clone();
    bad_dims.layers[1].overlay.as_mut().unwrap().width_tiles = 0;
    assert!(matches!(
        load_bad_map("dims", &bad_dims),
        ContentError::InvalidLayerOverlay { .. }
    ));

    let mut bad_len = map.clone();
    bad_len.layers[1].tiles.pop();
    assert!(matches!(
        load_bad_map("len", &bad_len),
        ContentError::InvalidLayerOverlay { .. }
    ));

    let mut bad_bpp = map;
    bad_bpp.layers[1].tileset_bpp = Some(3);
    assert!(matches!(
        load_bad_map("bpp", &bad_bpp),
        ContentError::InvalidLayerOverlay { .. }
    ));
}

#[test]
fn shared_tileset_and_cached_2bpp_sheet_preserve_4bpp_stride_for_default_layers() {
    let transparent = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    let color_2bpp = rgba(11, 22, 33);
    let color_4bpp = rgba(44, 55, 66);
    let mut colors = vec![rgba(1, 1, 1); 32];
    colors[0] = transparent;
    colors[4 + 1] = color_2bpp;
    colors[16 + 1] = color_4bpp;
    let pal = PaletteDef {
        id: "pal_shared".to_owned(),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };

    let cell = TileCell {
        tile: 1,
        palette: 1,
        flip_x: false,
        flip_y: false,
        high_priority: false,
    };
    let ov_spec = LayerOverlaySpec {
        width_tiles: 1,
        height_tiles: 1,
        wrap: true,
        scroll_origin: LayerScrollOrigin::World,
        reset_on_map_enter: false,
        high_priority_over_obj: false,
        drift: None,
    };
    let map = MapDef {
        id: "shared_bpp".to_owned(),
        name: "Shared BPP".to_owned(),
        width: 1,
        height: 1,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some("shared_ts".to_owned()),
        palette: Some("pal_shared".to_owned()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![
            MapLayer {
                name: "bg1".to_owned(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![cell],
            },
            MapLayer {
                name: "ov_4bpp".to_owned(),
                z_order: 5,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: Some(ov_spec.clone()),
                tiles: vec![cell],
            },
            MapLayer {
                name: "ov_2bpp".to_owned(),
                z_order: 10,
                tileset: None,
                tileset_bpp: Some(2),
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: Some(ov_spec),
                tiles: vec![cell],
            },
        ],
        collision: vec![false],
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };
    assert_eq!(map_tileset_bpps(&map).get("shared_ts"), Some(&4));

    // Also verify layer ordering independence when 2bpp layer precedes 4bpp layer without map.tileset.
    let mut map_rev = map.clone();
    map_rev.tileset = None;
    map_rev.layers = vec![
        MapLayer {
            tileset: Some("shared_ts".to_owned()),
            ..map.layers[2].clone()
        },
        MapLayer {
            tileset: Some("shared_ts".to_owned()),
            ..map.layers[0].clone()
        },
    ];
    assert_eq!(map_tileset_bpps(&map_rev).get("shared_ts"), Some(&4));

    // Cached TileSheet tagged bpp: 2 must still be sampled with stride 16 on tileset_bpp: None layers.
    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "shared_ts".to_owned(),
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

    let cpu_planes = rasterize_map_planes_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    assert_eq!(cpu_planes.len(), 1);
    assert_eq!(
        &cpu_planes[0].pixels[0..4],
        &[color_4bpp.r, color_4bpp.g, color_4bpp.b, 255]
    );

    let gpu_planes = rasterize_map_planes_for_gpu_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    assert_eq!(gpu_planes.len(), 1);
    assert_eq!(gpu_planes[0].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(gpu_planes[0].pixels[0], 17);

    let ov_gpu = rasterize_overlay_planes_for_gpu_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    assert_eq!(ov_gpu.len(), 2);
    assert_eq!(ov_gpu[0].layer_name, "ov_4bpp");
    assert_eq!(ov_gpu[0].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(ov_gpu[0].pixels[0], 17);
    assert_eq!(ov_gpu[1].layer_name, "ov_2bpp");
    assert_eq!(ov_gpu[1].format, PpuPlaneFormat::IndexedPalette8);
    assert_eq!(ov_gpu[1].pixels[0], 5);

    let ov_cpu = rasterize_overlay_planes_with_clocks(&map, Some(&pal), 0, 0, &tilesets);
    assert_eq!(ov_cpu.len(), 2);
    assert_eq!(ov_cpu[0].layer_name, "ov_4bpp");
    assert_eq!(
        &ov_cpu[0].pixels[0..4],
        &[color_4bpp.r, color_4bpp.g, color_4bpp.b, 255]
    );
    assert_eq!(ov_cpu[1].layer_name, "ov_2bpp");
    assert_eq!(
        &ov_cpu[1].pixels[0..4],
        &[color_2bpp.r, color_2bpp.g, color_2bpp.b, 255]
    );
}

#[test]
fn tiled_import_rejects_transposed_overlay_priority_layer() {
    let map = solid_overlay_map(
        "ov_prio_dim",
        64,
        64,
        LayerOverlaySpec {
            width_tiles: 4,
            height_tiles: 2,
            wrap: true,
            scroll_origin: LayerScrollOrigin::World,
            reset_on_map_enter: false,
            high_priority_over_obj: false,
            drift: None,
        },
    );
    let mut tiled = map_def_to_tiled(&map).expect("export map with overlay priority");
    assert!(tiled_to_map_def(&tiled).is_ok());
    let prio = tiled
        .layers
        .iter_mut()
        .find(|layer| layer.name == "bg3:priority")
        .expect("exported bg3:priority layer");
    prio.width = Some(2);
    prio.height = Some(4);
    let err = tiled_to_map_def(&tiled).expect_err("transposed priority layer must fail");
    assert!(
        matches!(
            err,
            TiledError::DimensionMismatch {
                ref layer,
                expected: 4,
                actual: 2,
            } if layer == "bg3:priority"
        ),
        "unexpected error: {err:?}"
    );
}
