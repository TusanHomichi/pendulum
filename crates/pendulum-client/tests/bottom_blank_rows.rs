//! Independent synthetic tests for opt-in `MapDef::bottom_blank_rows`:
//! pure pack/sim validation plus ignored software-Vulkan Offscreen pixel checks
//! covering scanline-211 boundaries, +1 scanline coexistence, straddling sprites,
//! on-map battle persistence, overlay suppression, map switching, centered 208-px
//! rooms, Mode 7 suppression, default-zero non-regression, and overlay mod overrides.
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use bevy::prelude::KeyCode;
use kit_pack::PackKind;
use pendulum_core::{ContentStack, InputFrame, WorldSim};
use pendulum_schema::{ActorSpawn, CharacterStats, EnemyDef, MapExit, MapKind, MultipartRole};

use support::{
    BASE, BLACK, BLUE, CYAN, GREEN, H, IDX_CYAN, IDX_GREEN, IDX_RED, IDX_YELLOW, MAGENTA, RED,
    Scratch, TilesetBuilder, W, YELLOW, assert_pack_stack_valid, base_map, bg_layer,
    boot_offscreen_hidden, build_mode7_flight_pack, fill_row, pixel, probe_palette, tile_cell,
    write_json, write_overlay_manifest, write_root_pack_skeleton, write_solid_sprite,
};

/// 4-tile (64x16) indexed tileset encoding exact scanline-211 boundary markers
/// (accounting for the 2D PPU +1 scanline shift):
/// - Tile 1: solid BASE
/// - Tile 2 (row 13 on 256x256 -> map_y 208..=223):
///   local_y 3 (map_y 211 -> screen_y 210) = YELLOW (last visible row),
///   local_y 4 (map_y 212 -> screen_y 211) = GREEN (first blanked row),
///   local_y 5..=15 = CYAN
/// - Tile 3 (row 14 on 256x256 -> map_y 224..=239):
///   local_y 0 (map_y 224 -> screen_y 223) = RED (last blanked row)
/// - Tile 4 (row 12 on 256x208 -> map_y 192..=207, centered at screen_y 8..=215):
///   local_y 11 (map_y 203 -> screen_y 210) = YELLOW,
///   local_y 12..=15 (map_y 204..=207 -> screen_y 211..=214) = GREEN
fn boundary_tileset_indices() -> (u32, u32, Vec<u8>) {
    let mut ts = TilesetBuilder::new(4);
    ts.fill_row(2, 3, IDX_YELLOW);
    ts.fill_row(2, 4, IDX_GREEN);
    for ly in 5..16 {
        ts.fill_row(2, ly, IDX_CYAN);
    }
    ts.fill_row(3, 0, IDX_RED);
    ts.fill_row(4, 11, IDX_YELLOW);
    for ly in 12..16 {
        ts.fill_row(4, ly, IDX_GREEN);
    }
    ts.into_indices()
}

fn default_enemies() -> BTreeMap<String, EnemyDef> {
    BTreeMap::from([(
        "enemy.probe".to_string(),
        EnemyDef {
            name: "Probe Foe".to_string(),
            sprite: "probe_foe".to_string(),
            level: 1,
            stats: CharacterStats {
                hp: 50,
                mp: 0,
                power: 6,
                speed: 6,
                magic: 4,
                defense: 5,
                magic_defense: 5,
            },
            stamina: 0,
            hit: 8,
            evade: 4,
            exp: 5,
            gold: 10,
            tech_points: 1,
            drop_item: None,
            charm_item: None,
            elemental_affinities: BTreeMap::new(),
            status_immunities: Vec::new(),
            ai_script: None,
            multipart_group: None,
            multipart_role: MultipartRole::default(),
            protected_while_parts_alive: false,
            phase_transitions: Vec::new(),
            can_flee: true,
        },
    )])
}

fn build_indoor_and_overworld_pack(root: &Path, id: &str, indoor_blank_rows: u8) {
    let pal = probe_palette("probe_pal");
    let (w, h) = (16usize, 16usize);
    let mut tiles = vec![tile_cell(1); w * h];
    fill_row(&mut tiles, w, 13, 2);
    fill_row(&mut tiles, w, 14, 3);

    let mut indoor = base_map(
        "probe_indoor",
        (w, h),
        "boundary",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, tiles.clone())],
        (3, 3, "down"),
    );
    indoor.bottom_blank_rows = indoor_blank_rows;
    indoor.script = Some("probe_indoor".to_string());
    indoor.exits = vec![MapExit {
        id: "to_overworld".to_string(),
        tile_x: 4,
        tile_y: 3,
        width: 1,
        height: 1,
        target_map: "probe_overworld".to_string(),
        target_spawn: "start".to_string(),
    }];
    indoor.actors = vec![
        ActorSpawn {
            id: "battle_npc".to_string(),
            name: "Battle Trigger".to_string(),
            sprite: "probe_foe".to_string(),
            tile_x: 3,
            tile_y: 4,
            solid: true,
            tint: [0, 0, 255, 255],
        },
        // Centered at map_y = 216 (map_y 208..=223 -> screen_y 207..=222), straddling 210/211.
        ActorSpawn {
            id: "straddle_prop".to_string(),
            name: "Boundary Marker".to_string(),
            sprite: "straddle_spr".to_string(),
            tile_x: 10,
            tile_y: 13,
            solid: false,
            tint: [255, 0, 255, 255],
        },
    ];

    let mut overworld = base_map(
        "probe_overworld",
        (w, h),
        "boundary",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, tiles)],
        (3, 3, "left"),
    );
    overworld.kind = MapKind::Overworld;
    overworld.exits = vec![MapExit {
        id: "to_indoor".to_string(),
        tile_x: 2,
        tile_y: 3,
        width: 1,
        height: 1,
        target_map: "probe_indoor".to_string(),
        target_spawn: "start".to_string(),
    }];

    write_root_pack_skeleton(
        root,
        id,
        PackKind::TotalConversion,
        indoor,
        &pal,
        boundary_tileset_indices(),
    );
    write_json(&root.join("data/enemies.json"), &default_enemies());
    write_json(&root.join("maps/probe_overworld.json"), &overworld);
    write_solid_sprite(root, "straddle_spr", MAGENTA);
    write_solid_sprite(root, "probe_foe", BLUE);

    fs::create_dir_all(root.join("scripts")).expect("create scripts dir");
    fs::write(
        root.join("scripts/probe_indoor.script"),
        "handler activate(\"battle_npc\") {\n  start_battle(\"probe_fight\", \"enemy.probe\")\n}\n",
    )
    .expect("write indoor battle script");
}

fn build_unblank_overlay_mod(overlay_root: &Path, requires_root_id: &str) {
    write_overlay_manifest(
        overlay_root,
        "probe_unblank_overlay",
        "Probe Unblank Overlay",
        requires_root_id,
    );
    let patch_path = overlay_root.join("patches/maps/probe_indoor.json");
    fs::create_dir_all(patch_path.parent().unwrap()).expect("create patches/maps dir");
    fs::write(&patch_path, r#"{ "bottom_blank_rows": 0 }"#).expect("write map patch");
}

fn build_small_208_pack(root: &Path) {
    let pal = probe_palette("probe_pal");
    let (w, h) = (16usize, 13usize); // 256x208 -> centered at screen_y 8..=215
    let mut tiles = vec![tile_cell(1); w * h];
    fill_row(&mut tiles, w, 12, 4);
    let mut map = base_map(
        "probe_208",
        (w, h),
        "boundary",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, tiles)],
        (3, 3, "down"),
    );
    map.bottom_blank_rows = 13;
    write_root_pack_skeleton(
        root,
        "probe_208_root",
        PackKind::TotalConversion,
        map,
        &pal,
        boundary_tileset_indices(),
    );
}

fn assert_bottom_13_all_black(rgb: &[u8], label: &str) {
    for y in 211..H {
        for x in 0..W {
            assert_eq!(
                pixel(rgb, x, y),
                BLACK,
                "{label}: expected BLACK at ({x}, {y})"
            );
        }
    }
}

#[test]
fn synthetic_bottom_blank_probe_packs_validate_and_step_core_sim() {
    let dir = Scratch::new("validate");

    let p_blank = dir.path().join("p_blank");
    build_indoor_and_overworld_pack(&p_blank, "probe_blank_root", 13);

    let p_zero = dir.path().join("p_zero");
    build_indoor_and_overworld_pack(&p_zero, "probe_zero_root", 0);

    let p_overlay = dir.path().join("p_overlay");
    build_unblank_overlay_mod(&p_overlay, "probe_blank_root");

    let p_208 = dir.path().join("p_208");
    build_small_208_pack(&p_208);

    let p_mode7 = dir.path().join("p_mode7");
    build_mode7_flight_pack(&p_mode7, "probe_mode7_blank", 13);

    let stacks: Vec<Vec<PathBuf>> = vec![
        vec![p_blank.clone()],
        vec![p_zero.clone()],
        vec![p_blank.clone(), p_overlay.clone()],
        vec![p_208],
        vec![p_mode7.clone()],
    ];
    for packs in &stacks {
        assert_pack_stack_valid(packs);
    }

    // Default-zero map omits bottom_blank_rows in serialized JSON and loads as 0.
    let raw_zero_map =
        fs::read_to_string(p_zero.join("maps/probe_indoor.json")).expect("read default indoor map");
    assert!(
        !raw_zero_map.contains("bottom_blank_rows"),
        "default-zero map JSON must omit bottom_blank_rows"
    );
    let zero_stack = ContentStack::mount([&p_zero]).expect("mount default-zero root");
    let zero_db = zero_stack.load_database().expect("load default-zero db");
    assert_eq!(zero_db.maps["probe_indoor"].bottom_blank_rows, 0);

    // Verify battle trigger & indoor <-> overworld warp mechanics in core sim.
    let stack = ContentStack::mount([&p_blank]).expect("mount blank root");
    let mut sim = WorldSim::new(stack.load_database().expect("load db")).expect("boot sim");
    assert_eq!(sim.current_map().id, "probe_indoor");
    assert_eq!(sim.current_map().bottom_blank_rows, 13);
    sim.tick(InputFrame {
        confirm_pressed: true,
        ..InputFrame::default()
    });
    assert!(
        sim.active_battle().is_some(),
        "confirm facing battle_npc must start on-map battle"
    );

    let mut walk_sim = WorldSim::new(stack.load_database().expect("load db")).expect("boot walk");
    for _ in 0..24 {
        if walk_sim.current_map().id == "probe_overworld" {
            break;
        }
        walk_sim.tick(InputFrame {
            move_x: 1,
            ..InputFrame::default()
        });
    }
    assert_eq!(walk_sim.current_map().id, "probe_overworld");
    assert_eq!(walk_sim.current_map().bottom_blank_rows, 0);

    for _ in 0..24 {
        if walk_sim.current_map().id == "probe_indoor" {
            break;
        }
        walk_sim.tick(InputFrame {
            move_x: -1,
            ..InputFrame::default()
        });
    }
    assert_eq!(walk_sim.current_map().id, "probe_indoor");
    assert_eq!(walk_sim.current_map().bottom_blank_rows, 13);

    // Overlay patch resets bottom_blank_rows to 0 cleanly.
    let patched_stack = ContentStack::mount([&p_blank, &p_overlay]).expect("mount overlay");
    let patched_db = patched_stack.load_database().expect("load patched db");
    assert_eq!(patched_db.maps["probe_indoor"].bottom_blank_rows, 0);

    // Mode 7 probe starts in active flight despite bottom_blank_rows: 13.
    let m7_stack = ContentStack::mount([&p_mode7]).expect("mount mode7");
    let m7_sim = WorldSim::new(m7_stack.load_database().expect("load m7 db")).expect("boot m7");
    assert!(m7_sim.is_mode7_active());
    assert_eq!(m7_sim.current_map().bottom_blank_rows, 13);
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_indoor_bottom_blank_boundary_sprite_battle_overlay_and_map_switch() {
    let dir = Scratch::new("offscreen_main");
    let pack = dir.path().join("pack");
    build_indoor_and_overworld_pack(&pack, "probe_blank_root", 13);

    let mut host = boot_offscreen_hidden(
        std::slice::from_ref(&pack),
        &dir.path().join("session_main"),
    );

    // 1. Indoor field: row 210 visible (with +1 scanline & straddling sprite), rows 211..=223 BLACK.
    let field_rgb = host.rgb24().expect("read field frame");
    assert_eq!(pixel(&field_rgb, 80, 209), BASE);
    assert_eq!(pixel(&field_rgb, 80, 210), YELLOW);
    assert_eq!(pixel(&field_rgb, 168, 206), BASE);
    assert_eq!(pixel(&field_rgb, 168, 207), MAGENTA);
    assert_eq!(pixel(&field_rgb, 168, 210), MAGENTA);
    assert_bottom_13_all_black(&field_rgb, "indoor field");

    // 2. Field Menu (KeyC) suppresses blanking on the exact frame it opens and restores on close.
    host.step(&[KeyCode::KeyC]).expect("open field menu");
    assert!(host.menu_open(), "Field Menu must open on KeyC");
    let menu_rgb = host.rgb24().expect("read menu frame");
    assert_eq!(pixel(&menu_rgb, 8, 210), YELLOW);
    assert_eq!(pixel(&menu_rgb, 8, 211), GREEN);
    assert_eq!(pixel(&menu_rgb, 8, 212), CYAN);
    assert_eq!(pixel(&menu_rgb, 8, 223), RED);

    host.step(&[KeyCode::Escape]).expect("close field menu");
    assert!(!host.menu_open(), "Field Menu must close on Escape");
    let after_menu_rgb = host.rgb24().expect("read post-menu frame");
    assert_eq!(pixel(&after_menu_rgb, 80, 210), YELLOW);
    assert_bottom_13_all_black(&after_menu_rgb, "after menu close");

    // 3. Settings overlay (F1) suppresses blanking on the exact frame it opens and restores on close.
    host.step(&[KeyCode::F1]).expect("open settings");
    assert!(host.settings_open(), "Settings must open on F1");
    let settings_rgb = host.rgb24().expect("read settings frame");
    assert_eq!(pixel(&settings_rgb, 8, 210), YELLOW);
    assert_eq!(pixel(&settings_rgb, 8, 211), GREEN);
    assert_eq!(pixel(&settings_rgb, 8, 212), CYAN);
    assert_eq!(pixel(&settings_rgb, 8, 223), RED);

    host.step(&[KeyCode::Escape]).expect("close settings");
    assert!(!host.settings_open(), "Settings must close on Escape");
    let after_settings_rgb = host.rgb24().expect("read post-settings frame");
    assert_eq!(pixel(&after_settings_rgb, 80, 210), YELLOW);
    assert_bottom_13_all_black(&after_settings_rgb, "after settings close");

    // 4. Seamless on-map battle on the same indoor map preserves bottom 13 blank rows.
    host.step(&[KeyCode::KeyZ]).expect("latch confirm");
    host.step(&[]).expect("execute battle trigger");
    assert!(
        host.sim().active_battle().is_some(),
        "expected active on-map battle"
    );
    let battle_rgb = host.rgb24().expect("read battle frame");
    assert_eq!(pixel(&battle_rgb, 4, 210), YELLOW);
    assert_bottom_13_all_black(&battle_rgb, "on-map indoor battle");

    // 5. Indoor -> Overworld -> Indoor map switch toggles blanking immediately.
    let mut switch_host = boot_offscreen_hidden(
        std::slice::from_ref(&pack),
        &dir.path().join("session_switch"),
    );
    let initial_rgb = switch_host.rgb24().expect("read initial indoor frame");
    assert_eq!(pixel(&initial_rgb, 80, 210), YELLOW);
    assert_bottom_13_all_black(&initial_rgb, "initial indoor before warp");

    for _ in 0..24 {
        if switch_host.sim().current_map().id == "probe_overworld" {
            break;
        }
        switch_host
            .step(&[KeyCode::ArrowRight])
            .expect("step toward overworld exit");
    }
    assert_eq!(switch_host.sim().current_map().id, "probe_overworld");
    let ow_rgb = switch_host.rgb24().expect("read overworld frame");
    assert_eq!(pixel(&ow_rgb, 80, 210), YELLOW);
    assert_eq!(pixel(&ow_rgb, 80, 211), GREEN);
    assert_eq!(pixel(&ow_rgb, 80, 212), CYAN);
    assert_eq!(pixel(&ow_rgb, 80, 223), RED);

    for _ in 0..24 {
        if switch_host.sim().current_map().id == "probe_indoor" {
            break;
        }
        switch_host
            .step(&[KeyCode::ArrowLeft])
            .expect("step back to indoor exit");
    }
    assert_eq!(switch_host.sim().current_map().id, "probe_indoor");
    let return_rgb = switch_host.rgb24().expect("read returned indoor frame");
    assert_eq!(pixel(&return_rgb, 80, 210), YELLOW);
    assert_eq!(pixel(&return_rgb, 168, 210), MAGENTA);
    assert_bottom_13_all_black(&return_rgb, "returned indoor after warp");
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_small_208_room_mode7_and_default_zero_mod_controls() {
    let dir = Scratch::new("offscreen_controls");

    // 1. Centered 256x208 room with bottom_blank_rows: 13 masks only y = 211..=215 (joining 216..=223).
    let p_208 = dir.path().join("p_208");
    build_small_208_pack(&p_208);
    let mut small = boot_offscreen_hidden(
        std::slice::from_ref(&p_208),
        &dir.path().join("session_208"),
    );
    let small_rgb = small.rgb24().expect("read 208 room frame");
    for y in 0..8 {
        assert_eq!(
            pixel(&small_rgb, 80, y),
            BLACK,
            "top letterbox row {y} must be BLACK"
        );
    }
    assert_eq!(pixel(&small_rgb, 80, 8), BASE);
    assert_eq!(pixel(&small_rgb, 80, 209), BASE);
    assert_eq!(pixel(&small_rgb, 80, 210), YELLOW);
    assert_bottom_13_all_black(&small_rgb, "centered 208 room");

    // Positive control: opening Field Menu suppresses blanking and reveals real 208-px rows 211..=214.
    small.step(&[KeyCode::KeyC]).expect("open 208 field menu");
    assert!(small.menu_open(), "Field Menu must open on 208-px room");
    let small_menu_rgb = small.rgb24().expect("read 208 menu frame");
    assert_eq!(pixel(&small_menu_rgb, 8, 210), YELLOW);
    assert_eq!(pixel(&small_menu_rgb, 8, 211), GREEN);
    assert_eq!(pixel(&small_menu_rgb, 8, 214), GREEN);
    assert_eq!(pixel(&small_menu_rgb, 8, 215), BLACK);

    // 2. Mode 7 suppresses blanking even when the map sets bottom_blank_rows: 13.
    let p_mode7 = dir.path().join("p_mode7");
    build_mode7_flight_pack(&p_mode7, "probe_mode7_blank", 13);
    let mut mode7 = boot_offscreen_hidden(
        std::slice::from_ref(&p_mode7),
        &dir.path().join("session_mode7"),
    );
    mode7.step(&[]).expect("mode7 step 1");
    mode7.step(&[]).expect("mode7 step 2");
    assert!(mode7.sim().is_mode7_active());
    let m7_rgb = mode7.rgb24().expect("read mode7 frame");
    assert_eq!(pixel(&m7_rgb, 4, 111), BLUE);
    assert_eq!(pixel(&m7_rgb, 4, 112), GREEN);
    assert_eq!(pixel(&m7_rgb, 4, 210), GREEN);
    assert_eq!(pixel(&m7_rgb, 4, 211), GREEN);
    assert_eq!(pixel(&m7_rgb, 4, 223), GREEN);

    // 3. Default-zero control: identical indoor map with bottom_blank_rows: 0 shows all 224 rows
    // and the unclipped bottom half of the straddling sprite.
    let p_zero = dir.path().join("p_zero");
    build_indoor_and_overworld_pack(&p_zero, "probe_zero_root", 0);
    let mut zero = boot_offscreen_hidden(
        std::slice::from_ref(&p_zero),
        &dir.path().join("session_zero"),
    );
    let zero_rgb = zero.rgb24().expect("read zero-blank frame");
    assert_eq!(pixel(&zero_rgb, 80, 210), YELLOW);
    assert_eq!(pixel(&zero_rgb, 80, 211), GREEN);
    assert_eq!(pixel(&zero_rgb, 80, 212), CYAN);
    assert_eq!(pixel(&zero_rgb, 80, 223), RED);
    assert_eq!(pixel(&zero_rgb, 168, 210), MAGENTA);
    assert_eq!(pixel(&zero_rgb, 168, 211), MAGENTA);
    assert_eq!(pixel(&zero_rgb, 168, 222), MAGENTA);
    assert_eq!(pixel(&zero_rgb, 168, 223), RED);

    // 4. Overlay mod override: sparse patch setting bottom_blank_rows: 0 over a 13-row root restores all 224 rows.
    let p_blank = dir.path().join("p_blank");
    let p_overlay = dir.path().join("p_overlay");
    build_indoor_and_overworld_pack(&p_blank, "probe_blank_root", 13);
    build_unblank_overlay_mod(&p_overlay, "probe_blank_root");
    let mut modded =
        boot_offscreen_hidden(&[p_blank, p_overlay], &dir.path().join("session_modded"));
    let mod_rgb = modded.rgb24().expect("read unblanked overlay frame");
    assert_eq!(pixel(&mod_rgb, 80, 210), YELLOW);
    assert_eq!(pixel(&mod_rgb, 80, 211), GREEN);
    assert_eq!(pixel(&mod_rgb, 80, 212), CYAN);
    assert_eq!(pixel(&mod_rgb, 80, 223), RED);
    assert_eq!(pixel(&mod_rgb, 168, 211), MAGENTA);
}
