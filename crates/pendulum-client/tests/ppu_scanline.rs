//! Discriminating synthetic PPU scanline checks (pure pack validation plus
//! ignored software-Vulkan Offscreen pixel tests with positive & negative controls).
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bevy::prelude::KeyCode;
use kit_pack::PackKind;
use pendulum_client::ClientDisplayOptions;
use pendulum_client::offscreen::Offscreen;
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use pendulum_core::{ContentStack, WorldSim, validate_packs};
use pendulum_schema::{
    ActorSpawn, BlendMode, CharacterDef, CharacterStats, HdmaEffectConfig, HdmaPreset, MapDef,
    MapKind, MapLayer, MapSpawn, ModFile, Mode7Config, PaletteDef, PendulumExt, Rgba8,
    SpriteAnimDef, SpriteClip, SpriteFrame, TileCell,
};

const W: usize = SNES_LOGICAL_WIDTH as usize;
const H: usize = SNES_LOGICAL_HEIGHT as usize;

const BLACK: [u8; 3] = [0, 0, 0];
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const CYAN: [u8; 3] = [0, 255, 255];
const MAGENTA: [u8; 3] = [255, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];
const BASE: [u8; 3] = [64, 64, 64];

const IDX_RED: u8 = 1;
const IDX_GREEN: u8 = 2;
const IDX_BLUE: u8 = 3;
const IDX_YELLOW: u8 = 4;
const IDX_CYAN: u8 = 5;
const IDX_MAGENTA: u8 = 6;
const IDX_WHITE: u8 = 7;
const IDX_BASE: u8 = 8;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pendulum-ppu-scanline-{label}-{}-{seq}",
            std::process::id(),
        ));
        fs::create_dir(&path).expect("create fresh scratch dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn probe_palette(id: &str) -> PaletteDef {
    let mut colors = vec![
        Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        },
        rgba(RED),
        rgba(GREEN),
        rgba(BLUE),
        rgba(YELLOW),
        rgba(CYAN),
        rgba(MAGENTA),
        rgba(WHITE),
        rgba(BASE),
    ];
    while colors.len() < 16 {
        colors.push(rgba(BLACK));
    }
    PaletteDef {
        id: id.to_string(),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
    }
}

const fn rgba(rgb: [u8; 3]) -> Rgba8 {
    Rgba8 {
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: 255,
    }
}

/// Builds a 9-tile (144x16) indexed tileset where each tile encodes single-scanline
/// and window-edge markers:
/// - Tile 1: solid BASE
/// - Tile 2: local_y 0 = MAGENTA (clipped), local_y 1 = RED
/// - Tile 3: local_y 7 = GREEN (map_y 23 in row 1)
/// - Tile 4: local_y 0 = CYAN (sprite top anchor), local_y 15 = WHITE (sprite bottom anchor)
/// - Tile 5: local_y 15 = YELLOW (last row of tile)
/// - Tile 6: local_x 0 = WHITE (left window edge)
/// - Tile 7: local_x 15 = CYAN (right window edge)
/// - Tile 8: local_y 0 = GREEN (row 224 reveal on scrolling map)
/// - Tile 9: transparent except local_y 8 = BLUE, local_y 9 = WHITE, local_y 10 = CYAN (parallax)
fn probe_tileset_indices() -> (u32, u32, Vec<u8>) {
    let tile_count = 9u32;
    let width = tile_count * 16;
    let height = 16u32;
    let mut pixels = vec![IDX_BASE; (width * height) as usize];
    let mut set_px = |tile_1based: u32, lx: u32, ly: u32, idx: u8| {
        let x = (tile_1based - 1) * 16 + lx;
        pixels[(ly * width + x) as usize] = idx;
    };

    for lx in 0..16 {
        // Tile 2: row 0 clipped magenta, row 1 visible red.
        set_px(2, lx, 0, IDX_MAGENTA);
        set_px(2, lx, 1, IDX_RED);
        // Tile 3: local_y 7 green.
        set_px(3, lx, 7, IDX_GREEN);
        // Tile 4: local_y 0 cyan, local_y 15 white.
        set_px(4, lx, 0, IDX_CYAN);
        set_px(4, lx, 15, IDX_WHITE);
        // Tile 5: local_y 15 yellow.
        set_px(5, lx, 15, IDX_YELLOW);
        // Tile 8: local_y 0 green.
        set_px(8, lx, 0, IDX_GREEN);
        // Tile 9: transparent background with single-row parallax markers at local_y 8, 9, 10.
        for ly in 0..16 {
            let idx = match ly {
                8 => IDX_BLUE,
                9 => IDX_WHITE,
                10 => IDX_CYAN,
                _ => 0,
            };
            set_px(9, lx, ly, idx);
        }
    }
    for ly in 0..16 {
        // Tile 6: left window edge x = 0 white.
        set_px(6, 0, ly, IDX_WHITE);
        // Tile 7: right window edge x = 15 cyan.
        set_px(7, 15, ly, IDX_CYAN);
    }

    (width, height, pixels)
}

fn write_indexed_png(path: &Path, width: u32, height: u32, indices: &[u8], pal: &PaletteDef) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create png parent dir");
    }
    let rgb: Vec<u8> = pal.colors.iter().flat_map(|c| [c.r, c.g, c.b]).collect();
    let trns: Vec<u8> = pal.colors.iter().map(|c| c.a).collect();
    let file = File::create(path).expect("create indexed png");
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(&rgb);
    encoder.set_trns(&trns);
    let mut writer = encoder.write_header().expect("write indexed png header");
    writer
        .write_image_data(indices)
        .expect("write indexed png pixels");
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba_bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create png parent dir");
    }
    let file = File::create(path).expect("create rgba png");
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("write rgba png header");
    writer
        .write_image_data(rgba_bytes)
        .expect("write rgba png pixels");
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create json parent dir");
    }
    let bytes = serde_json::to_vec_pretty(value).expect("serialize json");
    fs::write(path, bytes).expect("write json");
}

fn default_character() -> BTreeMap<String, CharacterDef> {
    let mut chars = BTreeMap::new();
    chars.insert(
        "hero.probe".to_string(),
        CharacterDef {
            name: "Probe".to_string(),
            sprite: "probe_hero".to_string(),
            level: 1,
            base_stats: CharacterStats {
                hp: 100,
                mp: 20,
                power: 10,
                speed: 10,
                magic: 10,
                defense: 10,
                magic_defense: 10,
            },
            hit: 10,
            evade: 10,
            starting_techs: Vec::new(),
            learnable_techs: Vec::new(),
            starting_equipment: Vec::new(),
            growth: None,
            exp_to_next: Vec::new(),
        },
    );
    chars
}

fn tile_cell(tile: u16) -> TileCell {
    TileCell {
        tile,
        ..TileCell::default()
    }
}

fn fill_row(tiles: &mut [TileCell], width: usize, row: usize, tile: u16) {
    tiles[row * width..(row + 1) * width].fill(tile_cell(tile));
}

fn write_root_pack_skeleton(
    root: &Path,
    id: &str,
    kind: PackKind,
    entry_map: &str,
    map: MapDef,
    pal: &PaletteDef,
    tileset_indices: (u32, u32, Vec<u8>),
) {
    let manifest = ModFile::new(id, id, "0.1.0", kind).with_game(PendulumExt {
        entry_map: Some(entry_map.to_string()),
        entry_spawn: Some("start".to_string()),
    });
    write_json(&root.join("mod.json"), &manifest);
    write_json(&root.join("data/characters.json"), &default_character());
    write_json(&root.join(format!("palettes/{}.json", pal.id)), pal);
    write_json(&root.join(format!("maps/{}.json", map.id)), &map);
    if let Some(ts_id) = &map.tileset {
        write_indexed_png(
            &root.join(format!("tilesets/{ts_id}.png")),
            tileset_indices.0,
            tileset_indices.1,
            &tileset_indices.2,
            pal,
        );
    }
}

fn bg_layer(name: &str, z_order: i16, parallax_y: f32, tiles: Vec<TileCell>) -> MapLayer {
    MapLayer {
        name: name.to_string(),
        z_order,
        tileset: None,
        blend: BlendMode::Normal,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y,
        tiles,
    }
}

fn base_map(
    id: &str,
    size: (usize, usize),
    tileset: &str,
    pal_id: &str,
    layers: Vec<MapLayer>,
    spawn: (u16, u16, &str),
) -> MapDef {
    MapDef {
        id: id.to_string(),
        name: id.to_string(),
        width: size.0 as u16,
        height: size.1 as u16,
        tile_size: 16,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some(tileset.to_string()),
        palette: Some(pal_id.to_string()),
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers,
        collision: vec![false; size.0 * size.1],
        spawns: vec![MapSpawn {
            anchor: pendulum_schema::SpawnAnchor::Center,
            id: "start".to_string(),
            tile_x: spawn.0,
            tile_y: spawn.1,
            facing: spawn.2.to_string(),
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

fn build_256x224_probe_pack(root: &Path, kind: PackKind, id: &str) {
    let pal = probe_palette("probe_pal");
    let (width, height) = (16usize, 14usize);
    let mut tiles = vec![tile_cell(1); width * height];
    fill_row(&mut tiles, width, 0, 2);
    fill_row(&mut tiles, width, 1, 3);
    fill_row(&mut tiles, width, 6, 4);
    fill_row(&mut tiles, width, 13, 5);
    tiles[4 * width] = tile_cell(6);
    tiles[4 * width + (width - 1)] = tile_cell(7);

    let mut map = base_map(
        "probe_224",
        (width, height),
        "probe",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, tiles)],
        (1, 10, "down"),
    );
    map.actors.push(ActorSpawn {
        id: "probe_actor".to_string(),
        name: "Probe Actor".to_string(),
        sprite: "probe_actor_spr".to_string(),
        tile_x: 8,
        tile_y: 6,
        solid: false,
        tint: [0, 0, 255, 255],
    });
    write_root_pack_skeleton(
        root,
        id,
        kind,
        "probe_224",
        map,
        &pal,
        probe_tileset_indices(),
    );

    // 16x16 solid BLUE RGBA actor sprite anchored at tile (8, 6) => map_x 128..144, map_y 96..112.
    let mut spr_rgba = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        spr_rgba.extend_from_slice(&[BLUE[0], BLUE[1], BLUE[2], 255]);
    }
    write_rgba_png(&root.join("sprites/probe_actor_spr.png"), 16, 16, &spr_rgba);
    let mut clips = BTreeMap::new();
    clips.insert(
        "idle_down".to_string(),
        SpriteClip {
            looping: true,
            frames: vec![SpriteFrame {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
                offset_x: 0,
                offset_y: 0,
                flip_x: false,
                flip_y: false,
                duration_ticks: 6,
            }],
        },
    );
    write_json(
        &root.join("sprites/probe_actor_spr.json"),
        &SpriteAnimDef {
            id: "probe_actor_spr".to_string(),
            sheet: "sprites/probe_actor_spr.png".to_string(),
            palette: None,
            hitbox: None,
            clips,
        },
    );
}

fn build_scrolling_parallax_pack(root: &Path, south_clamped: bool) {
    let pal = probe_palette("probe_pal");
    let (width, height) = (16usize, 16usize);
    let mut bg2 = vec![tile_cell(1); width * height];
    let mut bg1 = vec![tile_cell(0); width * height];
    let spawn_tile_y = if south_clamped {
        // South-clamped VOFS_y = 32: row 2 (map_y 32..47) -> screen_y 0 samples map_y 33 (RED);
        // row 15 (map_y 240..255) -> screen_y 222 samples map_y 255 (YELLOW); screen_y 223 BLACK.
        fill_row(&mut bg2, width, 2, 2);
        fill_row(&mut bg2, width, 15, 5);
        // The fixed plane samples from its center at map_y=16 plus one scanline.
        // A whole-pixel displacement stays visible regardless of half-pixel rounding.
        bg1[width + 10..=width + 13].fill(tile_cell(9));
        14
    } else {
        // North-clamped VOFS_y = 0: row 0 -> map_y 1 RED at screen_y 0,
        // row 13 -> map_y 223 YELLOW at screen_y 222, row 14 -> map_y 224 GREEN at screen_y 223.
        fill_row(&mut bg2, width, 0, 2);
        fill_row(&mut bg2, width, 13, 5);
        fill_row(&mut bg2, width, 14, 8);
        // Parallax_y = 0.5 plane on columns 10..=13 (x = 160..224), row 0 (plane_map_y 0..16):
        // unshifted plane_y = 136 => screen_y 0 samples plane_map_y 9 (WHITE), screen_y 1 -> 10 (CYAN).
        bg1[10..=13].fill(tile_cell(9));
        2
    };

    let layers = vec![
        bg_layer("bg2", 0, 1.0, bg2),
        bg_layer("bg1", 1, if south_clamped { 0.0 } else { 0.5 }, bg1),
    ];
    let map = base_map(
        "probe_256",
        (width, height),
        "probe",
        &pal.id,
        layers,
        (2, spawn_tile_y, "down"),
    );
    let id = if south_clamped {
        "probe_scroll_south"
    } else {
        "probe_scroll_north"
    };
    write_root_pack_skeleton(
        root,
        id,
        PackKind::TotalConversion,
        "probe_256",
        map,
        &pal,
        probe_tileset_indices(),
    );
}

fn build_hdma_spotlight_pack(root: &Path) {
    let pal = probe_palette("probe_pal");
    let (width, height) = (16usize, 14usize);
    let white_tile = vec![IDX_WHITE; 16 * 16];
    let mut map = base_map(
        "probe_hdma",
        (width, height),
        "solid_white",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, vec![tile_cell(1); width * height])],
        (1, 10, "down"),
    );
    map.hdma = Some(HdmaEffectConfig {
        preset: HdmaPreset::SpotlightWindow,
        tint_strength: 1.0,
        top_tint: [0, 0, 0, 255],
        bottom_tint: [0, 0, 0, 255],
        window_radius: 0.25,
        window_softness: 0.01,
        ..HdmaEffectConfig::default()
    });
    write_root_pack_skeleton(
        root,
        "probe_hdma_pack",
        PackKind::TotalConversion,
        "probe_hdma",
        map,
        &pal,
        (16, 16, white_tile),
    );
}

fn build_small_room_192_pack(root: &Path) {
    let pal = probe_palette("probe_pal");
    let (width, height) = (16usize, 12usize); // 256x192 (< 224 -> centered at y = 16..208)
    let mut tiles = vec![tile_cell(1); width * height];
    fill_row(&mut tiles, width, 0, 2);
    fill_row(&mut tiles, width, 11, 5);
    let map = base_map(
        "probe_192",
        (width, height),
        "probe",
        &pal.id,
        vec![bg_layer("bg2", 0, 1.0, tiles)],
        (1, 8, "down"),
    );
    write_root_pack_skeleton(
        root,
        "probe_small_room",
        PackKind::TotalConversion,
        "probe_192",
        map,
        &pal,
        probe_tileset_indices(),
    );
}

fn build_rgba_overlay_mod(overlay_root: &Path, requires_root_id: &str) {
    let mut manifest = ModFile::new(
        "probe_rgba_overlay",
        "Probe RGBA Overlay",
        "0.1.0",
        PackKind::Overlay,
    );
    manifest
        .requires
        .insert(requires_root_id.to_string(), "*".to_string());
    write_json(&overlay_root.join("mod.json"), &manifest);

    let pal = probe_palette("probe_pal");
    let (w, h, indices) = probe_tileset_indices();
    let mut rgba_bytes = Vec::with_capacity((w * h * 4) as usize);
    for idx in indices {
        let c = pal.colors[usize::from(idx)];
        rgba_bytes.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }
    write_rgba_png(
        &overlay_root.join("assets/tilesets/probe.png"),
        w,
        h,
        &rgba_bytes,
    );
}

fn build_mode7_flight_pack(root: &Path) {
    let pal = probe_palette("probe_pal");
    let (width, height) = (16usize, 16usize);
    let green_tile = vec![IDX_GREEN; 16 * 16];
    let mut map = base_map(
        "probe_mode7",
        (width, height),
        "solid_green",
        &pal.id,
        vec![bg_layer("bg1", 0, 1.0, vec![tile_cell(1); width * height])],
        (8, 8, "up"),
    );
    map.kind = MapKind::Overworld;
    map.script = Some("probe_mode7".to_string());
    map.mode7 = Some(Mode7Config {
        horizon_fraction: 0.5,
        focal_length: 1.0,
        cruise_altitude_px: 32.0,
        wrap_edges: true,
        sky_top: [BLUE[0], BLUE[1], BLUE[2], 255],
        sky_horizon: [BLUE[0], BLUE[1], BLUE[2], 255],
        fog_strength: 0.0,
        vehicle_spawn: Some([8, 8]),
        vehicle_name: Some("Probe Craft".to_string()),
        landing_zones: Vec::new(),
    });
    write_root_pack_skeleton(
        root,
        "probe_mode7_pack",
        PackKind::TotalConversion,
        "probe_mode7",
        map,
        &pal,
        (16, 16, green_tile),
    );
    fs::create_dir_all(root.join("scripts")).expect("create scripts dir");
    fs::write(
        root.join("scripts/probe_mode7.script"),
        "handler init(\"probe_mode7\") {\n  board_vehicle()\n}\n",
    )
    .expect("write mode7 script");
}

fn pixel(rgb: &[u8], x: usize, y: usize) -> [u8; 3] {
    assert_eq!(rgb.len(), W * H * 3);
    let i = (y * W + x) * 3;
    [rgb[i], rgb[i + 1], rgb[i + 2]]
}

fn diff_coords(a: &[u8], b: &[u8]) -> Vec<(usize, usize)> {
    assert_eq!(a.len(), W * H * 3);
    assert_eq!(b.len(), W * H * 3);
    let mut diffs = Vec::new();
    for y in 0..H {
        for x in 0..W {
            if pixel(a, x, y) != pixel(b, x, y) {
                diffs.push((x, y));
            }
        }
    }
    diffs
}

#[test]
fn synthetic_probe_packs_pass_strict_validation_and_boot_core_sim() {
    let dir = Scratch::new("validate");

    let p224 = dir.path().join("p224");
    build_256x224_probe_pack(&p224, PackKind::TotalConversion, "probe_224_root");

    let p256_n = dir.path().join("p256_n");
    build_scrolling_parallax_pack(&p256_n, false);

    let p256_s = dir.path().join("p256_s");
    build_scrolling_parallax_pack(&p256_s, true);

    let phdma = dir.path().join("phdma");
    build_hdma_spotlight_pack(&phdma);

    let p192 = dir.path().join("p192");
    build_small_room_192_pack(&p192);

    let psandbox = dir.path().join("psandbox");
    let pover = dir.path().join("pover");
    build_256x224_probe_pack(&psandbox, PackKind::Sandbox, "synth_sandbox");
    build_rgba_overlay_mod(&pover, "synth_sandbox");

    let pm7 = dir.path().join("pm7");
    build_mode7_flight_pack(&pm7);

    let stacks: Vec<Vec<PathBuf>> = vec![
        vec![p224],
        vec![p256_n],
        vec![p256_s],
        vec![phdma],
        vec![p192],
        vec![psandbox, pover],
        vec![pm7.clone()],
    ];
    for packs in &stacks {
        let report = validate_packs(packs);
        assert_eq!(
            report.error_count(),
            0,
            "pack errors for {packs:?}:\n{}",
            report.format_human_strict(true)
        );
        assert_eq!(
            report.warning_count(),
            0,
            "pack warnings for {packs:?}:\n{}",
            report.format_human_strict(true)
        );
        let stack = ContentStack::mount(packs).expect("mount synthetic pack");
        let db = stack.load_database().expect("load synthetic db");
        let sim = WorldSim::new(db).expect("boot synthetic sim");
        assert_eq!(sim.tick_count(), 0);
    }

    let m7_stack = ContentStack::mount([&pm7]).expect("mount mode7 pack");
    let m7_sim = WorldSim::new(m7_stack.load_database().expect("load mode7 db")).expect("boot m7");
    assert!(
        m7_sim.is_mode7_active(),
        "mode7 probe pack must enter flight on init"
    );
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_256x224_scanline_shift_sprite_lock_window_edges_and_ui_controls() {
    let dir = Scratch::new("offscreen_224");
    let pack = dir.path().join("pack");
    build_256x224_probe_pack(&pack, PackKind::TotalConversion, "probe_224_root");

    let hidden = ClientDisplayOptions {
        show_status_banner: false,
    };
    let mut clean = Offscreen::with_display_options(
        std::slice::from_ref(&pack),
        &dir.path().join("session_clean"),
        hidden,
    )
    .expect("boot clean offscreen");
    let frame = clean.rgb24().expect("read clean frame");

    // Positive controls: +1 scanline world sampling on 256x224 interior.
    // map_y=0 (MAGENTA) is clipped; screen_y=0 samples map_y=1 (RED).
    assert_eq!(pixel(&frame, 80, 0), RED);
    assert_eq!(pixel(&frame, 80, 1), BASE, "screen_y=1 base");
    // map_y=23 (GREEN) renders at screen_y=22; negative controls at y=21 and y=23 are BASE.
    assert_eq!(pixel(&frame, 80, 21), BASE, "screen_y=21 (dy=+2 guard)");
    assert_eq!(pixel(&frame, 80, 22), GREEN);
    assert_eq!(pixel(&frame, 80, 23), BASE, "screen_y=23 (dy=0 guard)");
    // map_y=223 (YELLOW) renders at screen_y=222; screen_y=223 is ClearColor::BLACK
    // (negative control against row-0 MAGENTA wrap and row-223 YELLOW duplication).
    assert_eq!(pixel(&frame, 80, 222), YELLOW);
    for x in 0..W {
        assert_eq!(
            pixel(&frame, x, 223),
            BLACK,
            "row 223 at x={x} must be ClearColor::BLACK (not wrapped/duplicated)"
        );
    }
    // Horizontal window edges remain unshifted (dx=0).
    assert_eq!(pixel(&frame, 0, 63), WHITE);
    assert_eq!(pixel(&frame, 1, 63), BASE, "x=1 interior");
    assert_eq!(pixel(&frame, 255, 63), CYAN);
    assert_eq!(pixel(&frame, 254, 63), BASE, "x=254 interior");

    // World-space actor sprite (16x16 BLUE at map_x=128..144, map_y=96..112) stays
    // pixel-locked to BG markers at map_y=96 (CYAN -> screen_y=95) and map_y=111 (WHITE -> 110).
    assert_eq!(pixel(&frame, 120, 95), CYAN);
    assert_eq!(pixel(&frame, 120, 110), WHITE);
    assert_eq!(pixel(&frame, 136, 94), BASE, "row above actor sprite");
    assert_eq!(pixel(&frame, 136, 95), BLUE);
    assert_eq!(pixel(&frame, 136, 110), BLUE);
    assert_eq!(pixel(&frame, 136, 111), BASE, "row below actor sprite");

    // Negative control 1: StatusBanner on UiCamera stays at exact 0-offset (top: 12px, left: 12px).
    let mut with_banner = Offscreen::with_display_options(
        std::slice::from_ref(&pack),
        &dir.path().join("session_banner"),
        ClientDisplayOptions {
            show_status_banner: true,
        },
    )
    .expect("boot banner offscreen");
    let banner_frame = with_banner.rgb24().expect("read banner frame");
    let banner_diffs = diff_coords(&frame, &banner_frame);
    assert!(!banner_diffs.is_empty(), "expected StatusBanner pixels");
    let min_x = banner_diffs.iter().map(|&(x, _)| x).min().unwrap();
    let min_y = banner_diffs.iter().map(|&(_, y)| y).min().unwrap();
    assert_eq!(min_x, 12, "StatusBanner left edge must stay at x=12");
    assert_eq!(
        min_y, 12,
        "StatusBanner top edge must stay at exact y=12 (0-offset UiCamera)"
    );

    // Negative control 2: real Field Menu overlay (KeyC) renders on UiCamera, keeps world outside
    // menu box bit-for-bit identical, and pauses world simulation.
    clean.step(&[KeyCode::KeyC]).expect("open Field Menu");
    assert!(clean.menu_open(), "Field Menu must open on KeyC");
    let menu_frame = clean.rgb24().expect("read menu frame");
    let save_on_open = clean.sim().to_save_data();
    clean.step(&[]).expect("step while Field Menu open");
    assert_eq!(
        clean.sim().to_save_data(),
        save_on_open,
        "world simulation must stay paused while Field Menu is open"
    );
    let menu_diffs = diff_coords(&frame, &menu_frame);
    assert!(
        menu_diffs.iter().any(|&(_, y)| y >= 64),
        "Field Menu must render visible pixels below StatusBanner region"
    );
    assert!(
        menu_diffs.iter().all(|&(x, y)| x >= 25 && y >= 17),
        "Field Menu diffs must remain anchored at unshifted UiCamera top-left origin"
    );
    assert_eq!(pixel(&menu_frame, 80, 0), RED);
    assert_eq!(pixel(&menu_frame, 10, 223), BLACK);

    // Negative control 3: real Settings overlay (F1) renders on UiCamera without shifting world.
    let mut settings_host = Offscreen::with_display_options(
        std::slice::from_ref(&pack),
        &dir.path().join("session_settings"),
        hidden,
    )
    .expect("boot settings offscreen");
    settings_host.step(&[KeyCode::F1]).expect("open Settings");
    assert!(settings_host.settings_open(), "Settings must open on F1");
    let settings_frame = settings_host.rgb24().expect("read settings frame");
    let settings_save = settings_host.sim().to_save_data();
    settings_host.step(&[]).expect("step while Settings open");
    assert_eq!(
        settings_host.sim().to_save_data(),
        settings_save,
        "world simulation must stay paused while Settings is open"
    );
    let settings_diffs = diff_coords(&frame, &settings_frame);
    assert!(
        settings_diffs.iter().any(|&(_, y)| y >= 64),
        "Settings overlay must render visible pixels below StatusBanner region"
    );
    assert!(
        settings_diffs.iter().all(|&(x, y)| x >= 45 && y >= 11),
        "Settings diffs must remain anchored at unshifted UiCamera top-left origin"
    );
    assert_eq!(pixel(&settings_frame, 80, 0), RED);
    assert_eq!(pixel(&settings_frame, 10, 223), BLACK);
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_scrolling_parallax_hdma_and_small_room_edges() {
    let dir = Scratch::new("offscreen_edges");
    let hidden = ClientDisplayOptions {
        show_status_banner: false,
    };

    // 1. North-clamped 256x256 scrolling map + parallax_y = 0.5 plane.
    let north_pack = dir.path().join("north");
    build_scrolling_parallax_pack(&north_pack, false);
    let mut north = Offscreen::with_display_options(
        std::slice::from_ref(&north_pack),
        &dir.path().join("session_north"),
        hidden,
    )
    .expect("boot north scroll");
    let north_rgb = north.rgb24().expect("read north scroll");
    assert_eq!(pixel(&north_rgb, 64, 0), RED);
    assert_eq!(pixel(&north_rgb, 64, 222), YELLOW);
    assert_eq!(
        pixel(&north_rgb, 64, 223),
        GREEN,
        "scrolling map row 223 must reveal real map_y=224 (not black or duplicated row 223)"
    );
    // Parallax layer (parallax_y = 0.5) at x = 180: plane_map_y=8 (BLUE) is clipped;
    // screen_y=0 samples plane_map_y=9 (WHITE), screen_y=1 samples plane_map_y=10 (CYAN).
    assert_eq!(pixel(&north_rgb, 180, 0), WHITE);
    assert_eq!(pixel(&north_rgb, 180, 1), CYAN);

    // 2. South-clamped 256x256 scrolling map (VOFS_y = 32): row 223 is ClearColor::BLACK.
    let south_pack = dir.path().join("south");
    build_scrolling_parallax_pack(&south_pack, true);
    let mut south = Offscreen::with_display_options(
        std::slice::from_ref(&south_pack),
        &dir.path().join("session_south"),
        hidden,
    )
    .expect("boot south scroll");
    let south_rgb = south.rgb24().expect("read south scroll");
    assert_eq!(pixel(&south_rgb, 64, 0), RED);
    assert_eq!(pixel(&south_rgb, 64, 222), YELLOW);
    assert_eq!(pixel(&south_rgb, 64, 223), BLACK);
    // Tile row 1 has markers at plane y = 24, 25 and 26. The visible
    // origin is 17. Feeding the shifted camera into parallax moves them down.
    assert_eq!(pixel(&south_rgb, 180, 7), BLUE);
    assert_eq!(pixel(&south_rgb, 180, 8), WHITE);
    assert_eq!(pixel(&south_rgb, 180, 9), CYAN);

    // 3. HDMA SpotlightWindow centered on shifted MainCamera viewport (symmetric top/bottom).
    let hdma_pack = dir.path().join("hdma");
    build_hdma_spotlight_pack(&hdma_pack);
    let mut hdma = Offscreen::with_display_options(
        std::slice::from_ref(&hdma_pack),
        &dir.path().join("session_hdma"),
        hidden,
    )
    .expect("boot hdma");
    let hdma_rgb = hdma.rgb24().expect("read hdma");
    assert_eq!(pixel(&hdma_rgb, 128, 53), BLACK);
    assert_eq!(pixel(&hdma_rgb, 128, 56), WHITE);
    assert_eq!(pixel(&hdma_rgb, 128, 167), WHITE);
    assert_eq!(pixel(&hdma_rgb, 128, 170), BLACK);
    for row in [54usize, 55] {
        let mirror = H - 1 - row;
        assert_eq!(
            pixel(&hdma_rgb, 128, row),
            pixel(&hdma_rgb, 128, mirror),
            "HDMA SpotlightWindow symmetry row {row} vs {mirror}",
        );
    }

    // 4. Small room (256x192 < 224) letterboxed to y=16..208 with +1 scanline inside output_rect.
    let small_pack = dir.path().join("small");
    build_small_room_192_pack(&small_pack);
    let mut small = Offscreen::with_display_options(
        std::slice::from_ref(&small_pack),
        &dir.path().join("session_small"),
        hidden,
    )
    .expect("boot small room");
    let small_rgb = small.rgb24().expect("read small room");
    assert_eq!(pixel(&small_rgb, 80, 15), BLACK);
    assert_eq!(pixel(&small_rgb, 80, 16), RED);
    assert_eq!(pixel(&small_rgb, 80, 206), YELLOW);
    assert_eq!(pixel(&small_rgb, 80, 207), BLACK);
    assert_eq!(pixel(&small_rgb, 80, 208), BLACK);
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn offscreen_sandbox_rgba_mod_policy_and_mode7_negative_control() {
    let dir = Scratch::new("offscreen_policy");
    let hidden = ClientDisplayOptions {
        show_status_banner: false,
    };

    // 1. Sandbox root + RGBA overlay mod follows the exact same +1 scanline 2D PPU rule.
    let sandbox_root = dir.path().join("sandbox_root");
    let rgba_overlay = dir.path().join("rgba_overlay");
    build_256x224_probe_pack(&sandbox_root, PackKind::Sandbox, "synth_sandbox");
    build_rgba_overlay_mod(&rgba_overlay, "synth_sandbox");
    let mut modded = Offscreen::with_display_options(
        &[sandbox_root, rgba_overlay],
        &dir.path().join("session_mod"),
        hidden,
    )
    .expect("boot sandbox + rgba overlay");
    let mod_rgb = modded.rgb24().expect("read sandbox + rgba overlay");
    assert_eq!(pixel(&mod_rgb, 80, 0), RED);
    assert_eq!(pixel(&mod_rgb, 80, 22), GREEN);
    assert_eq!(pixel(&mod_rgb, 80, 222), YELLOW);
    assert_eq!(pixel(&mod_rgb, 80, 223), BLACK);

    // 2. Negative control: Mode 7 flight projection stays unshifted (horizon_fraction = 0.5 ->
    // sky strictly on screen_y 0..=111, ground strictly on screen_y 112..=223).
    let m7_pack = dir.path().join("mode7");
    build_mode7_flight_pack(&m7_pack);
    let mut mode7 = Offscreen::with_display_options(
        std::slice::from_ref(&m7_pack),
        &dir.path().join("session_mode7"),
        hidden,
    )
    .expect("boot mode7");
    mode7.step(&[]).expect("mode7 step 1");
    mode7.step(&[]).expect("mode7 step 2");
    assert!(mode7.sim().is_mode7_active(), "expected active Mode 7 view");
    let m7_rgb = mode7.rgb24().expect("read mode7 frame");
    // Probe x = 4 (strictly left of Mode7FlightHudPanel's left: 12px and centered craft).
    assert_eq!(
        pixel(&m7_rgb, 4, 111),
        BLUE,
        "Mode 7 scanline 111 (above 0.5 horizon) must stay sky"
    );
    assert_eq!(
        pixel(&m7_rgb, 4, 112),
        GREEN,
        "Mode 7 scanline 112 (below 0.5 horizon) must stay ground"
    );
}
