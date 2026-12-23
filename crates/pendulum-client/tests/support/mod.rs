//! Shared synthetic probe pack builders, scratch dirs, and pixel helpers for
//! PPU scanline and bottom-blank-row integration tests.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kit_pack::PackKind;
use pendulum_client::ClientDisplayOptions;
use pendulum_client::offscreen::Offscreen;
use pendulum_core::validate_packs;
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use pendulum_schema::{
    BlendMode, CharacterDef, CharacterStats, MapDef, MapKind, MapLayer, MapSpawn, Mode7Config,
    PackManifest, PaletteDef, PendulumExt, Rgba8, SpawnAnchor, SpriteAnimDef, SpriteClip,
    SpriteFrame, TileCell,
};

pub const W: usize = SNES_LOGICAL_WIDTH as usize;
pub const H: usize = SNES_LOGICAL_HEIGHT as usize;

pub const BLACK: [u8; 3] = [0, 0, 0];
pub const RED: [u8; 3] = [255, 0, 0];
pub const GREEN: [u8; 3] = [0, 255, 0];
pub const BLUE: [u8; 3] = [0, 0, 255];
pub const YELLOW: [u8; 3] = [255, 255, 0];
pub const CYAN: [u8; 3] = [0, 255, 255];
pub const MAGENTA: [u8; 3] = [255, 0, 255];
pub const WHITE: [u8; 3] = [255, 255, 255];
pub const BASE: [u8; 3] = [64, 64, 64];

pub const IDX_RED: u8 = 1;
pub const IDX_GREEN: u8 = 2;
pub const IDX_BLUE: u8 = 3;
pub const IDX_YELLOW: u8 = 4;
pub const IDX_CYAN: u8 = 5;
pub const IDX_MAGENTA: u8 = 6;
pub const IDX_WHITE: u8 = 7;
const IDX_BASE: u8 = 8;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pendulum-probe-{label}-{}-{seq}",
            std::process::id(),
        ));
        fs::create_dir(&path).expect("create fresh scratch dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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

pub fn probe_palette(id: &str) -> PaletteDef {
    let mut colors = vec![rgba(BLACK); 16];
    colors[0] = Rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    colors[usize::from(IDX_RED)] = rgba(RED);
    colors[usize::from(IDX_GREEN)] = rgba(GREEN);
    colors[usize::from(IDX_BLUE)] = rgba(BLUE);
    colors[usize::from(IDX_YELLOW)] = rgba(YELLOW);
    colors[usize::from(IDX_CYAN)] = rgba(CYAN);
    colors[usize::from(IDX_MAGENTA)] = rgba(MAGENTA);
    colors[usize::from(IDX_WHITE)] = rgba(WHITE);
    colors[usize::from(IDX_BASE)] = rgba(BASE);
    PaletteDef {
        id: id.to_string(),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    }
}

pub struct TilesetBuilder {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl TilesetBuilder {
    pub fn new(tile_count: u32) -> Self {
        let width = tile_count * 16;
        let height = 16;
        Self {
            width,
            height,
            pixels: vec![IDX_BASE; (width * height) as usize],
        }
    }

    pub fn set_px(&mut self, tile_1based: u32, lx: u32, ly: u32, idx: u8) {
        let x = (tile_1based - 1) * 16 + lx;
        self.pixels[(ly * self.width + x) as usize] = idx;
    }

    pub fn fill_row(&mut self, tile_1based: u32, ly: u32, idx: u8) {
        for lx in 0..16 {
            self.set_px(tile_1based, lx, ly, idx);
        }
    }

    pub fn into_indices(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.pixels)
    }
}

pub fn write_indexed_png(path: &Path, width: u32, height: u32, indices: &[u8], pal: &PaletteDef) {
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

pub fn write_rgba_png(path: &Path, width: u32, height: u32, rgba_bytes: &[u8]) {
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

pub fn write_json<T: serde::Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create json parent dir");
    }
    let bytes = serde_json::to_vec_pretty(value).expect("serialize json");
    fs::write(path, bytes).expect("write json");
}

fn default_characters() -> BTreeMap<String, CharacterDef> {
    BTreeMap::from([(
        "hero.probe".to_string(),
        CharacterDef {
            name: "Probe".to_string(),
            sprite: "probe_hero".to_string(),
            portrait: None,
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
    )])
}

pub fn tile_cell(tile: u16) -> TileCell {
    TileCell {
        tile,
        ..TileCell::default()
    }
}

pub fn fill_row(tiles: &mut [TileCell], width: usize, row: usize, tile: u16) {
    tiles[row * width..(row + 1) * width].fill(tile_cell(tile));
}

pub fn bg_layer(name: &str, z_order: i16, parallax_y: f32, tiles: Vec<TileCell>) -> MapLayer {
    MapLayer {
        name: name.to_string(),
        z_order,
        tileset: None,
        tileset_bpp: None,
        blend: BlendMode::Normal,
        opacity: 1.0,
        parallax_x: 1.0,
        parallax_y,
        overlay: None,
        tiles,
    }
}

pub fn base_map(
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
        bottom_blank_rows: 0,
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
            anchor: SpawnAnchor::Center,
            id: "start".to_string(),
            tile_x: spawn.0,
            tile_y: spawn.1,
            facing: spawn.2.to_string(),
        }],
        exits: Vec::new(),
        actors: Vec::new(),
    }
}

pub fn write_root_pack_skeleton(
    root: &Path,
    id: &str,
    kind: PackKind,
    map: MapDef,
    pal: &PaletteDef,
    tileset_indices: (u32, u32, Vec<u8>),
) {
    let manifest = PackManifest::try_new(id, id, "0.1.0", kind)
        .unwrap()
        .with_game(PendulumExt {
            entry_map: Some(map.id.clone()),
            entry_spawn: Some("start".to_string()),
        });
    write_json(
        &root.join("mod.json"),
        &manifest.to_value_compact_game().unwrap(),
    );
    write_json(&root.join("data/characters.json"), &default_characters());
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

pub fn write_overlay_manifest(overlay_root: &Path, id: &str, name: &str, requires_root_id: &str) {
    let manifest = PackManifest::try_new(id, name, "0.1.0", PackKind::Overlay)
        .unwrap()
        .with_requires(
            kit_pack::manifest::PackId::new(requires_root_id).unwrap(),
            Default::default(),
        );
    write_json(
        &overlay_root.join("mod.json"),
        &manifest.to_value_compact_game().unwrap(),
    );
}

pub fn write_solid_sprite(root: &Path, sprite_id: &str, rgb: [u8; 3]) {
    let mut spr_rgba = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        spr_rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    let sheet_rel = format!("sprites/{sprite_id}.png");
    write_rgba_png(&root.join(&sheet_rel), 16, 16, &spr_rgba);
    let clips = BTreeMap::from([(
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
    )]);
    write_json(
        &root.join(format!("sprites/{sprite_id}.json")),
        &SpriteAnimDef {
            id: sprite_id.to_string(),
            sheet: sheet_rel,
            palette: None,
            hitbox: None,
            clips,
        },
    );
}

pub fn build_mode7_flight_pack(root: &Path, id: &str, bottom_blank_rows: u8) {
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
    map.bottom_blank_rows = bottom_blank_rows;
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
        landable: Vec::new(),
    });
    write_root_pack_skeleton(
        root,
        id,
        PackKind::TotalConversion,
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

pub fn assert_pack_stack_valid(packs: &[PathBuf]) {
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
}

pub fn boot_offscreen_hidden(packs: &[PathBuf], session_dir: &Path) -> Offscreen {
    Offscreen::with_display_options(
        packs,
        session_dir,
        ClientDisplayOptions {
            show_status_banner: false,
        },
    )
    .expect("boot hidden-banner offscreen")
}

pub fn pixel(rgb: &[u8], x: usize, y: usize) -> [u8; 3] {
    assert_eq!(rgb.len(), W * H * 3);
    let i = (y * W + x) * 3;
    [rgb[i], rgb[i + 1], rgb[i + 2]]
}
