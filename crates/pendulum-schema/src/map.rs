use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Blend semantics mirroring SNES PPU color math while remaining mod-friendly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Normal,
    Additive,
    Subtractive,
    AlphaHalf,
}

/// A single tile cell in a map layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileCell {
    /// Zero means empty/transparent; non-zero indexes into the map's tileset (1-based).
    pub tile: u16,
    /// SNES background sub-palette index (`0..=7`).
    #[serde(default)]
    pub palette: u8,
    #[serde(default)]
    pub flip_x: bool,
    #[serde(default)]
    pub flip_y: bool,
    /// High-priority tiles render above standard actors (bridges, overhangs, roofs).
    #[serde(default)]
    pub high_priority: bool,
}

/// One SNES-semantic background layer (`bg1`, `bg2`, `bg3`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MapLayer {
    pub name: String,
    pub z_order: i16,
    /// Optional layer-specific tileset override (e.g. a 2bpp `bg3` tileset).
    #[serde(default)]
    pub tileset: Option<String>,
    #[serde(default)]
    pub blend: BlendMode,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default = "default_parallax")]
    pub parallax_x: f32,
    #[serde(default = "default_parallax")]
    pub parallax_y: f32,
    /// Row-major `width * height` cells.
    pub tiles: Vec<TileCell>,
}

const fn default_opacity() -> f32 {
    1.0
}

const fn default_parallax() -> f32 {
    1.0
}

/// Named entry point on a map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MapSpawn {
    pub id: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_facing")]
    pub facing: String,
}

fn default_facing() -> String {
    "down".to_string()
}

/// Rectangular exit trigger warping the party to another map and spawn point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MapExit {
    pub id: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_one")]
    pub width: u16,
    #[serde(default = "default_one")]
    pub height: u16,
    pub target_map: String,
    pub target_spawn: String,
}

const fn default_one() -> u16 {
    1
}

/// Interactive actor (NPC, prop, trigger) placed on a map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActorSpawn {
    pub id: String,
    pub name: String,
    pub sprite: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_true")]
    pub solid: bool,
    /// RGBA accent color used when rendering placeholder/untextured sandbox sprites.
    #[serde(default = "default_actor_color")]
    pub tint: [u8; 4],
}

const fn default_true() -> bool {
    true
}

const fn default_actor_color() -> [u8; 4] {
    [235, 195, 95, 255]
}

/// Complete map definition (`maps/<map_id>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MapDef {
    pub id: String,
    pub name: String,
    pub width: u16,
    pub height: u16,
    #[serde(default = "default_tile_size")]
    pub tile_size: u16,
    #[serde(default)]
    pub tileset: Option<String>,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub music: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
    pub layers: Vec<MapLayer>,
    /// Row-major `width * height` solidity flags (`true` blocks movement).
    pub collision: Vec<bool>,
    #[serde(default)]
    pub spawns: Vec<MapSpawn>,
    #[serde(default)]
    pub exits: Vec<MapExit>,
    #[serde(default)]
    pub actors: Vec<ActorSpawn>,
}

const fn default_tile_size() -> u16 {
    16
}
