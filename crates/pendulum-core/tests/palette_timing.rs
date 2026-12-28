use std::collections::BTreeMap;

use pendulum_core::{
    GameDatabase, InputFrame, SaveData, TileSheet, TileSheetData, WorldSim,
    composite_mode7_ground_rgba_with_clocks, eval_cycled_palette, palette_cycle_signature,
    rasterize_map_planes_for_gpu_with_clocks, rasterize_map_planes_with_clocks,
};
use pendulum_schema::{
    ActorSpawn, BlendMode, MapDef, MapKind, MapLayer, MapSpawn, PaletteDef, PaletteKeyframeAnim,
    Rgba8, ShopDef, SpawnAnchor, SpriteAnimDef, TileAnimationDef, TileAnimationFrame, TileCell,
};

fn rgba(r: u8, g: u8, b: u8) -> Rgba8 {
    Rgba8 { r, g, b, a: 255 }
}

fn synth_map(id: &str, kind: MapKind, palette: &str) -> MapDef {
    MapDef {
        id: id.to_owned(),
        name: id.to_owned(),
        width: 4,
        height: 4,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: None,
        palette: Some(palette.to_owned()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: Vec::new(),
        collision: vec![false; 16],
        spawns: vec![MapSpawn {
            id: "default".to_owned(),
            tile_x: 1,
            tile_y: 1,
            facing: "down".to_owned(),
            anchor: SpawnAnchor::Center,
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

fn synth_db() -> GameDatabase {
    let base_color = rgba(5, 10, 15);
    let f0 = rgba(30, 60, 90);
    let f1 = rgba(60, 90, 120);
    let f2 = rgba(90, 120, 150);
    let f3 = rgba(120, 150, 180);

    let mut maps = BTreeMap::new();
    maps.insert(
        "room".to_owned(),
        synth_map("room", MapKind::Interior, "pal_indoor"),
    );
    maps.insert(
        "ow_test".to_owned(),
        synth_map("ow_test", MapKind::Overworld, "pal_ow"),
    );

    let mut palettes = BTreeMap::new();
    palettes.insert(
        "pal_indoor".to_owned(),
        PaletteDef {
            id: "pal_indoor".to_owned(),
            colors: vec![rgba(0, 0, 0), base_color],
            cycles: Vec::new(),
            keyframes: vec![PaletteKeyframeAnim {
                start_index: 1,
                interval_ticks: 10,
                initial_delay_ticks: 0,
                frames: vec![vec![f0], vec![f1], vec![f2], vec![f3]],
            }],
            reset_on_map_enter: false,
        },
    );
    palettes.insert(
        "pal_ow".to_owned(),
        PaletteDef {
            id: "pal_ow".to_owned(),
            colors: vec![rgba(0, 0, 0), base_color],
            cycles: Vec::new(),
            keyframes: vec![PaletteKeyframeAnim {
                start_index: 1,
                interval_ticks: 10,
                initial_delay_ticks: 10,
                frames: vec![vec![f0], vec![f1], vec![f2], vec![f3]],
            }],
            reset_on_map_enter: true,
        },
    );

    let mut shops = BTreeMap::new();
    shops.insert(
        "pause_shop".to_owned(),
        ShopDef {
            name: "Pause Shop".to_owned(),
            items: Vec::new(),
        },
    );

    GameDatabase {
        pack_ids: vec!["synth".to_owned()],
        entry_map: "room".to_owned(),
        entry_spawn: Some("default".to_owned()),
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
        maps,
        scripts: BTreeMap::new(),
        palettes,
        sprite_anims: BTreeMap::new(),
        rules: Default::default(),
        presentation: Default::default(),
    }
}

#[test]
fn opt_in_map_palette_clock_resets_pauses_and_preserves_indoor_global_clock() {
    let db = synth_db();
    let base_color = rgba(5, 10, 15);
    let f0 = rgba(30, 60, 90);
    let f1 = rgba(60, 90, 120);
    let f3 = rgba(120, 150, 180);

    let mut sim = WorldSim::new(db).expect("boot synthetic sim");
    let indoor_pal = sim.db().palettes["pal_indoor"].clone();
    let ow_pal = sim.db().palettes["pal_ow"].clone();

    // Advance 47 ticks on the indoor map (non-multiple of 40 so global vs map clock diverge).
    for _ in 0..47 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 47);
    assert_eq!(sim.map_tick_count(), 47);
    assert!(
        serde_json::to_value(sim.portable_save_data())
            .unwrap()
            .get("map_tick")
            .is_none()
    );
    assert_eq!(sim.palette_tick_for(Some(&indoor_pal)), 47);
    assert_eq!(
        eval_cycled_palette(&indoor_pal, sim.palette_tick_for(Some(&indoor_pal)))[1],
        f0
    );

    // Entering `ow_test` resets `map_tick` to 0 while preserving global `tick_count`.
    sim.enter_map("ow_test", Some("default"))
        .expect("enter ow_test");
    assert_eq!(sim.tick_count(), 47);
    assert_eq!(sim.map_tick_count(), 0);
    assert_eq!(sim.palette_tick_for(Some(&ow_pal)), 0);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        base_color
    );

    // Pre-delay hold (`map_tick = 9`) -> first keyframe (`map_tick = 10`) -> checkpoint `56`.
    for _ in 0..9 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 9);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        base_color
    );

    sim.tick(InputFrame::default());
    assert_eq!(sim.map_tick_count(), 10);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        f0
    );

    for _ in 0..46 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 103);
    assert_eq!(sim.map_tick_count(), 56);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        f0
    );

    // Mutation control: disabling `reset_on_map_enter` reads global tick 103 (frame 1, not frame 0).
    let mut mutated_ow_pal = ow_pal.clone();
    mutated_ow_pal.reset_on_map_enter = false;
    assert_eq!(sim.palette_tick_for(Some(&mutated_ow_pal)), 103);
    assert_eq!(
        eval_cycled_palette(&mutated_ow_pal, sim.palette_tick_for(Some(&mutated_ow_pal)))[1],
        f1
    );

    // Pause across a modal shop overlay: global `tick_count` advances while `map_tick` holds at 56.
    sim.open_shop("pause_shop").expect("open shop");
    for _ in 0..23 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 126);
    assert_eq!(sim.map_tick_count(), 56);
    sim.close_shop();

    // Advance 67 active ticks (`map_tick = 123`) -> frame 3.
    for _ in 0..67 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 193);
    assert_eq!(sim.map_tick_count(), 123);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        f3
    );

    // Exiting to `room` resets `map_tick`, while indoor default palette still reads global `tick_count`.
    sim.enter_map("room", Some("default")).expect("return room");
    assert_eq!(sim.tick_count(), 193);
    assert_eq!(sim.map_tick_count(), 0);
    assert_eq!(sim.palette_tick_for(Some(&indoor_pal)), 193);
    assert_eq!(
        eval_cycled_palette(&indoor_pal, sim.palette_tick_for(Some(&indoor_pal)))[1],
        f3
    );

    // Re-entering `ow_test` resets `map_tick` again; 98 -> frame 0, +67 -> 165 -> frame 3.
    for _ in 0..12 {
        sim.tick(InputFrame::default());
    }
    sim.enter_map("ow_test", Some("default"))
        .expect("re-enter ow_test");
    assert_eq!(sim.map_tick_count(), 0);
    for _ in 0..98 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 98);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        f0
    );
    for _ in 0..67 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 165);
    assert_eq!(
        eval_cycled_palette(&ow_pal, sim.palette_tick_for(Some(&ow_pal)))[1],
        f3
    );
}

#[test]
fn save_load_legacy_save_and_hot_reload_preserve_map_palette_clock() {
    let db = synth_db();
    let f3 = rgba(120, 150, 180);

    let mut sim = WorldSim::new(db.clone()).expect("boot synthetic sim");
    for _ in 0..47 {
        sim.tick(InputFrame::default());
    }
    sim.enter_map("ow_test", Some("default"))
        .expect("enter ow_test");
    for _ in 0..123 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.tick_count(), 170);
    assert_eq!(sim.map_tick_count(), 123);

    // Full SaveData JSON round-trip preserves both global and map-local clocks.
    let saved = sim.to_save_data();
    assert_eq!(saved.tick, 170);
    assert_eq!(saved.map_tick, 123);
    assert_eq!(sim.portable_save_data().map_tick, 123);
    let json = serde_json::to_string(&saved).expect("serialize save");
    let decoded: SaveData = serde_json::from_str(&json).expect("deserialize save");
    assert_eq!(decoded.map_tick, 123);

    let mut restored = WorldSim::new(db.clone()).expect("fresh sim");
    restored.restore_save(&decoded).expect("restore save");
    assert_eq!(restored.tick_count(), 170);
    assert_eq!(restored.map_tick_count(), 123);
    let ow_pal = restored.db().palettes["pal_ow"].clone();
    assert_eq!(
        eval_cycled_palette(&ow_pal, restored.palette_tick_for(Some(&ow_pal)))[1],
        f3
    );

    // Legacy SaveData JSON omitting `map_tick` defaults `map_tick` to 0 cleanly.
    let mut legacy_val = serde_json::to_value(&saved).expect("save json value");
    legacy_val
        .as_object_mut()
        .expect("save object")
        .remove("map_tick");
    let legacy_save: SaveData = serde_json::from_value(legacy_val).expect("parse legacy save");
    assert_eq!(legacy_save.map_tick, 0);

    // Hot reload snapshot preserves both global `tick` and `map_tick`.
    let snapshot = sim.hot_reload_snapshot();
    let (reloaded, outcome) = WorldSim::new(db)
        .expect("fresh reload sim")
        .restore_hot_reload_snapshot(snapshot)
        .expect("restore hot reload");
    assert!(outcome.state_preserved);
    assert_eq!(reloaded.tick_count(), 170);
    assert_eq!(reloaded.map_tick_count(), 123);
    assert_eq!(
        palette_cycle_signature(Some(&ow_pal), reloaded.palette_tick_for(Some(&ow_pal))),
        palette_cycle_signature(Some(&ow_pal), 123)
    );
}

#[test]
fn separate_clocks_drive_tile_animations_and_map_palette_independently() {
    // Tile 1 uses palette index 1; tile 2 uses palette index 2 (16x8 indexed 4bpp sheet).
    let mut indices = vec![0u8; 16 * 8];
    for y in 0..8usize {
        for x in 0..8usize {
            indices[y * 16 + x] = 1;
            indices[y * 16 + 8 + x] = 2;
        }
    }
    let mut tilesets = BTreeMap::new();
    tilesets.insert(
        "dual_clock_ts".to_owned(),
        TileSheet {
            width: 16,
            height: 8,
            data: TileSheetData::Indexed {
                indices,
                bpp: 4,
                fallback_palette: Vec::new(),
            },
        },
    );

    let pal = PaletteDef {
        id: "dual_clock_pal".to_owned(),
        colors: vec![
            Rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            rgba(8, 8, 8),
            rgba(16, 16, 16),
        ],
        cycles: Vec::new(),
        keyframes: vec![PaletteKeyframeAnim {
            start_index: 1,
            interval_ticks: 10,
            initial_delay_ticks: 10,
            frames: vec![
                vec![rgba(40, 80, 120), rgba(160, 40, 20)],
                vec![rgba(200, 120, 40), rgba(24, 224, 64)],
            ],
        }],
        reset_on_map_enter: true,
    };

    let mut map = synth_map("dual_clock_map", MapKind::Overworld, "dual_clock_pal");
    map.width = 1;
    map.height = 1;
    map.tileset = Some("dual_clock_ts".to_owned());
    map.collision = vec![false];
    map.tile_animations = vec![TileAnimationDef {
        tile_id: 1,
        tileset: None,
        frames: vec![
            TileAnimationFrame {
                tile: 1,
                duration_ticks: 15,
            },
            TileAnimationFrame {
                tile: 2,
                duration_ticks: 15,
            },
        ],
    }];
    // Base Normal layer plus an Additive5Bit layer so the GPU path resolves
    // baked addition with `eval_cycled_palette(pal, pal_tick)`.
    map.layers = vec![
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
            tiles: vec![TileCell {
                tile: 1,
                palette: 0,
                flip_x: false,
                flip_y: false,
                high_priority: false,
            }],
        },
        MapLayer {
            name: "bg2".to_owned(),
            z_order: 1,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Additive5Bit,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell {
                tile: 1,
                palette: 0,
                flip_x: false,
                flip_y: false,
                high_priority: false,
            }],
        },
    ];

    // At pal_tick=10 (keyframe 0: index 2 = (160, 40, 20)) and sim_tick=20 (tile 2 -> index 2),
    // the baked Additive5Bit result must combine tile 2 from sim_tick=20 with keyframe 0 from
    // pal_tick=10 rather than collapsing both clocks to either 10 or 20.
    let pal_tick = 10u64;
    let sim_tick = 20u64;
    let expected_px = pendulum_core::blend_pixel(
        rgba(160, 40, 20),
        rgba(160, 40, 20),
        BlendMode::Additive5Bit,
        1.0,
    );
    let expected = [expected_px.r, expected_px.g, expected_px.b, expected_px.a];

    let cpu_planes =
        rasterize_map_planes_with_clocks(&map, Some(&pal), pal_tick, sim_tick, &tilesets);
    assert_eq!(&cpu_planes[0].pixels[0..4], &expected);

    let gpu_planes =
        rasterize_map_planes_for_gpu_with_clocks(&map, Some(&pal), pal_tick, sim_tick, &tilesets);
    assert_eq!(&gpu_planes[0].pixels[0..4], &expected);

    // Negative controls: conflating both clocks to either `sim_tick` or `pal_tick` disagrees.
    let all_sim =
        rasterize_map_planes_for_gpu_with_clocks(&map, Some(&pal), sim_tick, sim_tick, &tilesets);
    let all_pal =
        rasterize_map_planes_for_gpu_with_clocks(&map, Some(&pal), pal_tick, pal_tick, &tilesets);
    assert_ne!(&all_sim[0].pixels[0..4], &expected);
    assert_ne!(&all_pal[0].pixels[0..4], &expected);

    // Direct Mode 7 ground check with diverging clocks + negative controls.
    let (_, _, m7_ground) =
        composite_mode7_ground_rgba_with_clocks(&map, Some(&pal), pal_tick, sim_tick, &tilesets);
    assert_eq!(&m7_ground[0..4], &expected);
    let (_, _, m7_all_sim) =
        composite_mode7_ground_rgba_with_clocks(&map, Some(&pal), sim_tick, sim_tick, &tilesets);
    let (_, _, m7_all_pal) =
        composite_mode7_ground_rgba_with_clocks(&map, Some(&pal), pal_tick, pal_tick, &tilesets);
    assert_ne!(&m7_all_sim[0..4], &expected);
    assert_ne!(&m7_all_pal[0..4], &expected);
}

#[test]
fn hot_reload_from_non_opt_in_map_preserves_map_tick_when_mod_enables_reset_on_map_enter() {
    let db = synth_db();
    let mut sim = WorldSim::new(db.clone()).expect("boot synthetic sim");
    for _ in 0..37 {
        sim.tick(InputFrame::default());
    }
    assert_eq!(sim.map_tick_count(), 37);
    // Portable disk save omits `map_tick` when neither the map nor sprites use the map clock.
    assert_eq!(sim.portable_save_data().map_tick, 0);

    // Hot-reload from non-opt-in `room` into a mod enabling `reset_on_map_enter` on `pal_indoor`
    // must keep `map_tick = 37`.
    let snapshot = sim.hot_reload_snapshot();
    assert_eq!(snapshot.save.map_tick, 37);

    let mut modded_db = db;
    modded_db
        .palettes
        .get_mut("pal_indoor")
        .expect("pal_indoor")
        .reset_on_map_enter = true;
    let (reloaded, outcome) = WorldSim::new(modded_db)
        .expect("boot modded db")
        .restore_hot_reload_snapshot(snapshot)
        .expect("restore hot reload");
    assert!(outcome.state_preserved);
    assert_eq!(reloaded.map_tick_count(), 37);
}

#[test]
fn portable_save_data_preserves_map_tick_when_live_sprite_uses_map_clock() {
    let mut db = synth_db();
    db.sprite_anims.insert(
        "npc_clock".to_owned(),
        SpriteAnimDef {
            id: "npc_clock".to_owned(),
            sheet: "sprites/npc_clock.png".to_owned(),
            palette: Some("pal_ow".to_owned()),
            hitbox: None,
            clips: BTreeMap::new(),
        },
    );
    db.maps
        .get_mut("room")
        .expect("room")
        .actors
        .push(ActorSpawn {
            id: "clock_watcher".to_owned(),
            name: "Watcher".to_owned(),
            sprite: "npc_clock".to_owned(),
            tile_x: 1,
            tile_y: 1,
            solid: false,
            tint: [255, 255, 255, 255],
        });

    let mut sim = WorldSim::new(db).expect("boot sim with opt-in sprite");
    for _ in 0..29 {
        sim.tick(InputFrame::default());
    }
    let save = sim.portable_save_data();
    assert_eq!(save.map_tick, 29);

    // Turning `reset_on_map_enter` off omits `map_tick` from portable disk saves again.
    let mut plain_db = synth_db();
    plain_db.sprite_anims.insert(
        "npc_plain".to_owned(),
        SpriteAnimDef {
            id: "npc_plain".to_owned(),
            sheet: "sprites/npc_plain.png".to_owned(),
            palette: Some("pal_indoor".to_owned()),
            hitbox: None,
            clips: BTreeMap::new(),
        },
    );
    let mut plain_sim = WorldSim::new(plain_db).expect("boot plain sim");
    for _ in 0..29 {
        plain_sim.tick(InputFrame::default());
    }
    assert_eq!(plain_sim.portable_save_data().map_tick, 0);
}
