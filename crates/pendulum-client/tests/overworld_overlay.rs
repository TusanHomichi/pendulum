//! Synthetic overworld `BG3` overlay tests (non-ignored pack/clock validation plus
//! ignored software-Vulkan Offscreen readback verifying exact 5-bit `AlphaHalf` &
//! `Additive5Bit`, priority over `BG2(hi)` and `OBJ`, `BG3(lo)` occlusion, `+1` scanline
//! offset, torus wrapping, drift, and Field Menu pause).
#[allow(dead_code)]
mod support;

use std::path::Path;

use bevy::prelude::KeyCode;
use kit_pack::PackKind;
use pendulum_core::{ContentStack, WorldSim, map_tileset_bpps};
use pendulum_schema::{
    ActorSpawn, BlendMode, LayerDriftClock, LayerOverlaySpec, LayerScrollOrigin, MapDef, MapKind,
    MapLayer, MapSpawn, PaletteDef, Rgba8, SpawnAnchor, TileCell,
};

use support::{
    Scratch, assert_pack_stack_valid, boot_offscreen_hidden, pixel, write_indexed_png,
    write_root_pack_skeleton, write_solid_sprite,
};

const fn expand5(c5: u16) -> u8 {
    Rgba8::expand_channel_5bit(c5)
}

const fn rgb5(r: u16, g: u16, b: u16) -> [u8; 3] {
    [expand5(r), expand5(g), expand5(b)]
}

const fn rgba5(r: u16, g: u16, b: u16) -> Rgba8 {
    let [r, g, b] = rgb5(r, g, b);
    Rgba8 { r, g, b, a: 255 }
}

const BG1_LO_5: [u16; 3] = [4, 12, 20];
const BG2_HI_5: [u16; 3] = [10, 18, 26];
const OBJ_5: [u16; 3] = [20, 8, 16];
const BG3_LO_5: [u16; 3] = [14, 24, 6];
const BG3_HI_5: [u16; 3] = [30, 15, 7];
const BG3_MARK_5: [u16; 3] = [6, 3, 8];

fn build_overlay_probe_pack(
    root: &Path,
    id: &str,
    blend: BlendMode,
    drift: Option<LayerDriftClock>,
) {
    // 64-color palette:
    // - 2bpp sub-palette 1 (offset 4): color 1 = BG3_LO_5, color 2 = BG3_HI_5, color 3 = BG3_MARK_5.
    // - 4bpp sub-palette 1 (offset 16): color 1 = BG1_LO_5, color 2 = BG2_HI_5.
    let mut colors = vec![
        Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        64
    ];
    colors[4 + 1] = rgba5(BG3_LO_5[0], BG3_LO_5[1], BG3_LO_5[2]);
    colors[4 + 2] = rgba5(BG3_HI_5[0], BG3_HI_5[1], BG3_HI_5[2]);
    colors[4 + 3] = rgba5(BG3_MARK_5[0], BG3_MARK_5[1], BG3_MARK_5[2]);
    colors[16 + 1] = rgba5(BG1_LO_5[0], BG1_LO_5[1], BG1_LO_5[2]);
    colors[16 + 2] = rgba5(BG2_HI_5[0], BG2_HI_5[1], BG2_HI_5[2]);

    let pal = PaletteDef {
        id: "overlay_pal".to_owned(),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    };

    // 4bpp 8x8 tileset (2 tiles: 16x8): tile 1 = index 1 (BG1_LO), tile 2 = index 2 (BG2_HI).
    let mut main_idx = vec![0u8; 16 * 8];
    for y in 0..8 {
        for x in 0..8 {
            main_idx[y * 16 + x] = 1;
            main_idx[y * 16 + 8 + x] = 2;
        }
    }

    // 2bpp 8x8 tileset ("custom_mist" — deliberately NO "_l3_" substring):
    // - tile 1: solid index 1 (BG3_LO)
    // - tile 2: solid index 2 (BG3_HI)
    // - tile 3: single-row scanline marker at local_y == 1 (index 3), row 0 = index 2, rest transparent
    let mut mist_idx = vec![0u8; 24 * 8];
    for y in 0..8 {
        for x in 0..8 {
            mist_idx[y * 24 + x] = 1;
            mist_idx[y * 24 + 8 + x] = 2;
        }
    }
    for x in 0..8 {
        mist_idx[16 + x] = 2; // tile 3 local_y = 0 (clipped at screen_y = 0 by VOFS+1)
        mist_idx[24 + 16 + x] = 3; // tile 3 local_y = 1 (visible at screen_y = 0)
    }

    // 32x28 map at tile_size = 8 -> exact 256x224 viewport with cam_tl = (0, 0).
    let (w, h) = (32usize, 28usize);
    let cell = |tile: u16, high_priority: bool| TileCell {
        tile,
        palette: 1,
        flip_x: false,
        flip_y: false,
        high_priority,
    };

    // BG1(lo) fills whole map with BG1_LO_5.
    let bg1_tiles = vec![cell(1, false); w * h];
    // BG2(hi) fills right half cols 16..24, rows 4..12 with BG2_HI_5.
    let mut bg2_tiles = vec![TileCell::default(); w * h];
    for ty in 4..12 {
        for tx in 16..24 {
            bg2_tiles[ty * w + tx] = cell(2, true);
        }
    }

    // 64x32 (512x256) wrapping BG3 overlay:
    // - (tx 2..8, ty 4..12): prio=0 (BG3_LO) -> must stay occluded behind BG1(lo)
    // - (tx 16..24, ty 4..12): prio=1 (BG3_HI) -> composites over BG2(hi)
    // - (tx 16..24, ty 14..20): prio=1 (BG3_HI) -> composites over OBJ actor sprite
    // - (tx 10, ty 0): tile 3 prio=1 -> tests +1 scanline offset at (x=84, screen_y=0)
    // - (tx 63, ty 10): tile 2 prio=1 -> wraps onto screen_x = 0 after 4 ticks of drift_x = -1/4!
    let mut bg3_tiles = vec![TileCell::default(); 64 * 32];
    for ty in 4..12 {
        for tx in 2..8 {
            bg3_tiles[ty * 64 + tx] = cell(1, false);
        }
        for tx in 16..24 {
            bg3_tiles[ty * 64 + tx] = cell(2, true);
        }
    }
    for ty in 14..20 {
        for tx in 16..24 {
            bg3_tiles[ty * 64 + tx] = cell(2, true);
        }
    }
    bg3_tiles[10] = cell(3, true);
    bg3_tiles[10 * 64 + 63] = cell(2, true);

    let map = MapDef {
        id: "ow_probe".to_owned(),
        name: "Overworld Overlay Probe".to_owned(),
        width: w as u16,
        height: h as u16,
        tile_size: 8,
        bottom_blank_rows: 0,
        kind: MapKind::Overworld,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some("main_4bpp".to_owned()),
        palette: Some(pal.id.clone()),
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
                tiles: bg1_tiles,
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
                tiles: bg2_tiles,
            },
            MapLayer {
                name: "bg3".to_owned(),
                z_order: 10,
                tileset: Some("custom_mist".to_owned()),
                tileset_bpp: Some(2),
                blend,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: Some(LayerOverlaySpec {
                    width_tiles: 64,
                    height_tiles: 32,
                    wrap: true,
                    scroll_origin: LayerScrollOrigin::MapEntryCamera,
                    reset_on_map_enter: true,
                    high_priority_over_obj: true,
                    drift,
                }),
                tiles: bg3_tiles,
            },
        ],
        collision: vec![false; w * h],
        spawns: vec![MapSpawn {
            id: "start".to_owned(),
            tile_x: 1,
            tile_y: 25,
            facing: "down".to_owned(),
            anchor: SpawnAnchor::Center,
        }],
        exits: Vec::new(),
        actors: vec![ActorSpawn {
            id: "obj_probe".to_owned(),
            name: "OBJ Probe".to_owned(),
            sprite: "obj_probe_spr".to_owned(),
            // tile (20, 16) at tile_size=8 -> center (164, 132), 16x16 sprite spans x=156..172, y=124..140
            tile_x: 20,
            tile_y: 16,
            solid: false,
            tint: [expand5(OBJ_5[0]), expand5(OBJ_5[1]), expand5(OBJ_5[2]), 255],
        }],
    };

    write_root_pack_skeleton(
        root,
        id,
        PackKind::TotalConversion,
        map,
        &pal,
        (16, 8, main_idx),
    );
    write_indexed_png(
        &root.join("tilesets/custom_mist.png"),
        24,
        8,
        &mist_idx,
        &pal,
    );
    write_solid_sprite(root, "obj_probe_spr", rgb5(OBJ_5[0], OBJ_5[1], OBJ_5[2]));
}

#[test]
fn synthetic_overworld_overlay_packs_validate_and_resolve_explicit_2bpp() {
    let dir = Scratch::new("ov_validate");
    let p_half = dir.path().join("half");
    let p_add = dir.path().join("add");
    build_overlay_probe_pack(
        &p_half,
        "ov_half",
        BlendMode::AlphaHalf,
        Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 8,
        }),
    );
    build_overlay_probe_pack(&p_add, "ov_add", BlendMode::Additive5Bit, None);

    for pack in [&p_half, &p_add] {
        assert_pack_stack_valid(std::slice::from_ref(pack));
        let stack = ContentStack::mount([pack]).expect("mount overlay probe");
        let db = stack.load_database().expect("load overlay probe db");
        let map = &db.maps["ow_probe"];
        assert_eq!(map_tileset_bpps(map).get("custom_mist"), Some(&2));
        assert_eq!(map_tileset_bpps(map).get("main_4bpp"), Some(&4));
        let sim = WorldSim::new(db).expect("boot overlay probe sim");
        assert_eq!(sim.map_tick_count(), 0);
        assert_eq!(sim.overlay_cam_delta_px(), (0, 0));
    }
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_bg3_overlay_5bit_alpha_half_additive5bit_priority_wrap_and_scanline_offset() {
    let dir = Scratch::new("ov_offscreen");

    // 1. AlphaHalf with BG3(lo), BG3(hi) over BG2(hi) & OBJ, VOFS+1 marker, torus wrap, and Field Menu pause.
    let half_pack = dir.path().join("half");
    build_overlay_probe_pack(
        &half_pack,
        "ov_half",
        BlendMode::AlphaHalf,
        Some(LayerDriftClock::IntervalStep {
            step_x_px: -1,
            period_x_ticks: 4,
            step_y_px: 1,
            period_y_ticks: 8,
        }),
    );
    let mut host = boot_offscreen_hidden(
        std::slice::from_ref(&half_pack),
        &dir.path().join("session_half"),
    );
    let frame0 = host.rgb24().expect("read frame 0");

    let bg1_rgb = rgb5(BG1_LO_5[0], BG1_LO_5[1], BG1_LO_5[2]);
    let half_bg2_bg3 = rgb5(
        (BG2_HI_5[0] + BG3_HI_5[0]) >> 1,
        (BG2_HI_5[1] + BG3_HI_5[1]) >> 1,
        (BG2_HI_5[2] + BG3_HI_5[2]) >> 1,
    );
    let half_obj_bg3 = rgb5(
        (OBJ_5[0] + BG3_HI_5[0]) >> 1,
        (OBJ_5[1] + BG3_HI_5[1]) >> 1,
        (OBJ_5[2] + BG3_HI_5[2]) >> 1,
    );
    let half_bg1_mark = rgb5(
        (BG1_LO_5[0] + BG3_MARK_5[0]) >> 1,
        (BG1_LO_5[1] + BG3_MARK_5[1]) >> 1,
        (BG1_LO_5[2] + BG3_MARK_5[2]) >> 1,
    );
    let half_bg1_bg3 = rgb5(
        (BG1_LO_5[0] + BG3_HI_5[0]) >> 1,
        (BG1_LO_5[1] + BG3_HI_5[1]) >> 1,
        (BG1_LO_5[2] + BG3_HI_5[2]) >> 1,
    );

    // BG3(lo) at (x=32, y=64) stays completely occluded behind BG1(lo).
    assert_eq!(
        pixel(&frame0, 32, 64),
        bg1_rgb,
        "BG3(lo) must stay behind BG1(lo)"
    );
    // BG3(hi) at (x=160, y=64) half-adds in exact 5-bit over BG2(hi).
    assert_eq!(
        pixel(&frame0, 160, 64),
        half_bg2_bg3,
        "BG3(hi) must exact 5-bit AlphaHalf over BG2(hi)"
    );
    // BG3(hi) at (x=164, y=130) half-adds in exact 5-bit over OBJ actor sprite.
    assert_eq!(
        pixel(&frame0, 164, 130),
        half_obj_bg3,
        "BG3(hi) must exact 5-bit AlphaHalf over OBJ"
    );
    // +1 vertical scanline offset: tile 3 local_y=1 (BG3_MARK_5) renders at screen_y=0,
    // while screen_y=1 samples local_y=2 (transparent -> BG1_LO).
    assert_eq!(
        pixel(&frame0, 84, 0),
        half_bg1_mark,
        "VOFS+1 must sample overlay row 1 at screen_y=0"
    );
    assert_eq!(
        pixel(&frame0, 84, 1),
        bg1_rgb,
        "VOFS+1 must sample transparent overlay row 2 at screen_y=1"
    );
    // Before drift (t=0), screen x=0, y=82 samples overlay x=0 (empty -> BG1_LO).
    assert_eq!(pixel(&frame0, 0, 82), bg1_rgb);

    // Advance 4 active ticks: IntervalStep(-1/4, +1/8) shifts scroll_x to -1 mod 512 = 511,
    // wrapping tile (tx=63, ty=10) onto screen x=0, y=82!
    for _ in 0..4 {
        host.step(&[]).expect("step tick");
    }
    assert_eq!(host.sim().map_tick_count(), 4);
    let frame4 = host.rgb24().expect("read frame 4");
    assert_eq!(
        pixel(&frame4, 0, 82),
        half_bg1_bg3,
        "torus wrap must bring overlay x=511 onto screen x=0 after drift_x=-1"
    );

    // Pause via Field Menu (KeyC): menu opens after FixedUpdate, then freezes map_tick & drift.
    host.step(&[KeyCode::KeyC]).expect("open Field Menu");
    assert!(host.menu_open());
    let tick_on_open = host.sim().map_tick_count();
    for _ in 0..8 {
        host.step(&[]).expect("step while paused");
    }
    assert_eq!(host.sim().map_tick_count(), tick_on_open);

    // 2. Additive5Bit over BG2(hi) and OBJ.
    let add_pack = dir.path().join("add");
    build_overlay_probe_pack(&add_pack, "ov_add", BlendMode::Additive5Bit, None);
    let mut add_host = boot_offscreen_hidden(
        std::slice::from_ref(&add_pack),
        &dir.path().join("session_add"),
    );
    let add_frame = add_host.rgb24().expect("read additive5bit frame");

    let add_bg2_bg3 = rgb5(
        (BG2_HI_5[0] + BG3_HI_5[0]).min(31),
        (BG2_HI_5[1] + BG3_HI_5[1]).min(31),
        (BG2_HI_5[2] + BG3_HI_5[2]).min(31),
    );
    let add_obj_bg3 = rgb5(
        (OBJ_5[0] + BG3_HI_5[0]).min(31),
        (OBJ_5[1] + BG3_HI_5[1]).min(31),
        (OBJ_5[2] + BG3_HI_5[2]).min(31),
    );
    assert_eq!(pixel(&add_frame, 32, 64), bg1_rgb);
    assert_eq!(
        pixel(&add_frame, 160, 64),
        add_bg2_bg3,
        "BG3(hi) must exact 5-bit Additive5Bit over BG2(hi)"
    );
    assert_eq!(
        pixel(&add_frame, 164, 130),
        add_obj_bg3,
        "BG3(hi) must exact 5-bit Additive5Bit over OBJ"
    );
}
