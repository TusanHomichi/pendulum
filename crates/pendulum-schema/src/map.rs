use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Blend semantics mirroring SNES PPU color math while remaining mod-friendly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Normal,
    Additive,
    // Clamped 5-bit addition on opaque, full-strength pixels on a shared
    // background grid. Independent planes use the client's additive blend.
    #[serde(rename = "additive_5bit")]
    Additive5Bit,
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

/// How a wrapping layer's initial scroll offset is anchored on map entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayerScrollOrigin {
    /// World-anchored: layer (0, 0) aligns with map (0, 0) (existing default for BG1/BG2/indoor BG3).
    #[default]
    World,
    /// Map-entry camera-anchored: layer scroll starts at (0, 0) on map entry regardless of spawn
    /// coordinates and integrates camera movement deltas `(dx, dy)` thereafter (SNES overworld BG3).
    MapEntryCamera,
}

/// Deterministic per-active-tick scroll drift clock for a wrapping overlay layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayerDriftClock {
    /// Counter-mask integer stepping (`v += 1`; axis steps by `step_px` whenever `v % period == 0`).
    /// Exact match for Bank `$C2:75C3` (`x: -1/4, y: +1/8`) and `$C2:75FD` (`x: -1/4, y: +1/4`).
    IntervalStep {
        step_x_px: i8,
        /// `0` disables X drift.
        period_x_ticks: u16,
        step_y_px: i8,
        /// `0` disables Y drift.
        period_y_ticks: u16,
    },
    /// Signed 16.16 fixed-point velocity added every active tick (`frac` starts at `0`).
    /// Exact match for Bank `$C2:7702` and `$C2:77F2` via `$C2:0F38`.
    #[serde(rename = "fixed_point_16_16")]
    FixedPoint16_16 { vel_x_subpx: i32, vel_y_subpx: i32 },
}

/// Optional independent-grid wrapping, scroll-origin, priority, and drift spec on [`MapLayer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LayerOverlaySpec {
    /// Independent tile grid width in tiles (e.g. `64`).
    /// `layer.tiles.len()` must equal `width_tiles * height_tiles` (row-major).
    pub width_tiles: u16,
    /// Independent tile grid height in tiles (e.g. `32`).
    pub height_tiles: u16,
    /// Wrap horizontally/vertically as a torus (`rem_euclid` in pixels).
    #[serde(default = "default_true")]
    pub wrap: bool,
    /// Anchor mode on map entry (`World` vs `MapEntryCamera`).
    #[serde(default)]
    pub scroll_origin: LayerScrollOrigin,
    /// Uses `map_tick` (reset on map enter, paused while menu open) when `true`, else `sim_tick`.
    #[serde(default = "default_true")]
    pub reset_on_map_enter: bool,
    /// SNES Mode 1 `BGMODE` bit 3: high-priority cells composite above all OBJ sprites and high-priority BG.
    #[serde(default)]
    pub high_priority_over_obj: bool,
    /// Optional deterministic per-tick drift clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<LayerDriftClock>,
}

/// One SNES-semantic background layer (`bg1`, `bg2`, `bg3`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MapLayer {
    pub name: String,
    pub z_order: i16,
    /// Optional layer-specific tileset override (e.g. a 2bpp `bg3` tileset).
    #[serde(default)]
    pub tileset: Option<String>,
    /// Explicit bits-per-pixel for this layer's indexed tileset (`Some(2)` for 2bpp SNES BG3,
    /// `Some(4)` or `None` for 4bpp). Replaces filename sniffing on `tileset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tileset_bpp: Option<u8>,
    #[serde(default)]
    pub blend: BlendMode,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default = "default_parallax")]
    pub parallax_x: f32,
    #[serde(default = "default_parallax")]
    pub parallax_y: f32,
    /// Optional independent-grid wrapping/scroll/drift overlay specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<LayerOverlaySpec>,
    /// Row-major `width * height` cells (or `overlay.width_tiles * overlay.height_tiles`
    /// when `overlay` is present; one value to the pack engine: a patch replaces the whole layer grid).
    #[schemars(extend("x-pendulum-opaque" = true))]
    pub tiles: Vec<TileCell>,
}

const fn default_opacity() -> f32 {
    1.0
}

const fn default_parallax() -> f32 {
    1.0
}

/// Placement point within a tile cell for a [`MapSpawn`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpawnAnchor {
    /// Center of the tile cell: `(tile * tile_size + tile_size / 2)` pixels.
    #[default]
    Center,
    /// Top-left grid vertex of the tile cell: `(tile * tile_size)` pixels.
    Origin,
}

impl SpawnAnchor {
    #[must_use]
    pub const fn is_center(&self) -> bool {
        matches!(self, Self::Center)
    }
}

/// Named entry point on a map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MapSpawn {
    pub id: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_facing")]
    pub facing: String,
    #[serde(default, skip_serializing_if = "SpawnAnchor::is_center")]
    pub anchor: SpawnAnchor,
}

impl MapSpawn {
    /// A player centered on a vertex straddles the four adjoining tiles.
    /// The top and left edges lack two of those tiles.
    #[must_use]
    pub const fn fits(&self, width: u16, height: u16) -> bool {
        self.tile_x < width
            && self.tile_y < height
            && (self.anchor.is_center() || (self.tile_x > 0 && self.tile_y > 0))
    }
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

/// Map traversal & rendering category (`maps/<map_id>.json`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MapKind {
    #[default]
    Interior,
    Overworld,
}

/// Designated airship landing zone rectangle in tile coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LandingZone {
    pub id: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_one")]
    pub width: u16,
    #[serde(default = "default_one")]
    pub height: u16,
}

/// Mode 7 planar perspective projection & flight settings for an overworld map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Mode7Config {
    #[serde(default = "default_horizon_fraction")]
    pub horizon_fraction: f32,
    #[serde(default = "default_focal_length")]
    pub focal_length: f32,
    #[serde(default = "default_cruise_altitude_px")]
    pub cruise_altitude_px: f32,
    #[serde(default = "default_true")]
    pub wrap_edges: bool,
    #[serde(default = "default_sky_top")]
    pub sky_top: [u8; 4],
    #[serde(default = "default_sky_horizon")]
    pub sky_horizon: [u8; 4],
    #[serde(default = "default_fog_strength")]
    pub fog_strength: f32,
    #[serde(default)]
    pub vehicle_spawn: Option<[u16; 2]>,
    #[serde(default)]
    pub vehicle_name: Option<String>,
    #[serde(default)]
    pub landing_zones: Vec<LandingZone>,
    /// Optional row-major `width * height` aerial-vehicle landing mask (`true`
    /// allows landing). When empty, landing falls back to `landing_zones`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("x-pendulum-opaque" = true))]
    pub landable: Vec<bool>,
}

impl Default for Mode7Config {
    fn default() -> Self {
        Self {
            horizon_fraction: default_horizon_fraction(),
            focal_length: default_focal_length(),
            cruise_altitude_px: default_cruise_altitude_px(),
            wrap_edges: default_true(),
            sky_top: default_sky_top(),
            sky_horizon: default_sky_horizon(),
            fog_strength: default_fog_strength(),
            vehicle_spawn: None,
            vehicle_name: None,
            landing_zones: Vec::new(),
            landable: Vec::new(),
        }
    }
}

const fn default_horizon_fraction() -> f32 {
    0.34
}

const fn default_focal_length() -> f32 {
    1.15
}

const fn default_cruise_altitude_px() -> f32 {
    44.0
}

const fn default_sky_top() -> [u8; 4] {
    [28, 56, 128, 255]
}

const fn default_sky_horizon() -> [u8; 4] {
    [156, 198, 236, 255]
}

const fn default_fog_strength() -> f32 {
    0.65
}

/// Rectangular zone in tile coordinates used by wind shelter and cliff slip triggers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileZone {
    pub id: String,
    pub tile_x: u16,
    pub tile_y: u16,
    #[serde(default = "default_one")]
    pub width: u16,
    #[serde(default = "default_one")]
    pub height: u16,
}

/// Periodic wind-gust and cliff-slip hazard configuration for mountain/ridge maps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WindHazardConfig {
    #[serde(default = "default_wind_calm_ticks")]
    pub calm_ticks: u16,
    #[serde(default = "default_wind_warning_ticks")]
    pub warning_ticks: u16,
    #[serde(default = "default_wind_gust_ticks")]
    pub gust_ticks: u16,
    #[serde(default)]
    pub push_x_subpx: i16,
    #[serde(default = "default_wind_push_y_subpx")]
    pub push_y_subpx: i16,
    #[serde(default)]
    pub calm_flag: Option<String>,
    #[serde(default)]
    pub shelter_zones: Vec<TileZone>,
    #[serde(default)]
    pub slip_zones: Vec<TileZone>,
    #[serde(default)]
    pub slip_reset_spawn: Option<String>,
    #[serde(default)]
    pub slip_reset_map: Option<String>,
}

impl Default for WindHazardConfig {
    fn default() -> Self {
        Self {
            calm_ticks: default_wind_calm_ticks(),
            warning_ticks: default_wind_warning_ticks(),
            gust_ticks: default_wind_gust_ticks(),
            push_x_subpx: 0,
            push_y_subpx: default_wind_push_y_subpx(),
            calm_flag: None,
            shelter_zones: Vec::new(),
            slip_zones: Vec::new(),
            slip_reset_spawn: None,
            slip_reset_map: None,
        }
    }
}

const fn default_wind_calm_ticks() -> u16 {
    120
}

const fn default_wind_warning_ticks() -> u16 {
    45
}

const fn default_wind_gust_ticks() -> u16 {
    90
}

const fn default_wind_push_y_subpx() -> i16 {
    32
}

/// Stage-1 HDMA per-scanline visual effect preset for overworld/interior maps and battles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HdmaPreset {
    #[default]
    None,
    WaterShimmer,
    HeatWave,
    VerticalGradient,
    SpotlightWindow,
}

/// Per-scanline HDMA scroll, vertical gradient tint, and spotlight window settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HdmaEffectConfig {
    #[serde(default)]
    pub preset: HdmaPreset,
    #[serde(default = "default_hdma_wave_amp")]
    pub wave_amplitude_px: f32,
    #[serde(default = "default_hdma_wave_freq")]
    pub wave_frequency: f32,
    #[serde(default = "default_hdma_wave_speed")]
    pub wave_speed: f32,
    #[serde(default = "default_hdma_top_tint")]
    pub top_tint: [u8; 4],
    #[serde(default = "default_hdma_bottom_tint")]
    pub bottom_tint: [u8; 4],
    #[serde(default = "default_hdma_tint_strength")]
    pub tint_strength: f32,
    #[serde(default = "default_hdma_window_radius")]
    pub window_radius: f32,
    #[serde(default = "default_hdma_window_softness")]
    pub window_softness: f32,
}

impl Default for HdmaEffectConfig {
    fn default() -> Self {
        Self {
            preset: HdmaPreset::None,
            wave_amplitude_px: default_hdma_wave_amp(),
            wave_frequency: default_hdma_wave_freq(),
            wave_speed: default_hdma_wave_speed(),
            top_tint: default_hdma_top_tint(),
            bottom_tint: default_hdma_bottom_tint(),
            tint_strength: default_hdma_tint_strength(),
            window_radius: default_hdma_window_radius(),
            window_softness: default_hdma_window_softness(),
        }
    }
}

const fn default_hdma_wave_amp() -> f32 {
    2.0
}

const fn default_hdma_wave_freq() -> f32 {
    4.0
}

const fn default_hdma_wave_speed() -> f32 {
    2.5
}

const fn default_hdma_top_tint() -> [u8; 4] {
    [40, 110, 210, 255]
}

const fn default_hdma_bottom_tint() -> [u8; 4] {
    [16, 40, 112, 255]
}

const fn default_hdma_tint_strength() -> f32 {
    0.18
}

const fn default_hdma_window_radius() -> f32 {
    0.42
}

const fn default_hdma_window_softness() -> f32 {
    0.16
}

/// One frame of a deterministic 60Hz animated background tile sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileAnimationFrame {
    /// 1-based replacement tile ID (`0` is invalid).
    pub tile: u16,
    /// Duration of this frame in 60Hz ticks (must be >= 1; default 12).
    #[serde(default = "default_tile_anim_ticks")]
    pub duration_ticks: u16,
}

/// Deterministic background tile animation replacing `tile_id` across `frames`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileAnimationDef {
    /// 1-based base tile ID placed in `MapLayer.tiles` (`0` is invalid).
    pub tile_id: u16,
    /// Optional tileset ID this animation targets (`None` targets the map's primary tileset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tileset: Option<String>,
    /// Ordered 1-based tile frames cycled by simulation tick.
    pub frames: Vec<TileAnimationFrame>,
}

const fn default_tile_anim_ticks() -> u16 {
    12
}

/// Bitmask targeting the `"bg1"` layer in `copy_tiles`.
pub const TILE_COPY_MASK_BG1: u8 = 0x01;
/// Bitmask targeting the `"bg2"` layer in `copy_tiles`.
pub const TILE_COPY_MASK_BG2: u8 = 0x02;
/// Bitmask targeting the `"bg3"` layer in `copy_tiles`.
pub const TILE_COPY_MASK_BG3: u8 = 0x04;
/// Bitmask targeting the map collision plane in `copy_tiles`.
pub const TILE_COPY_MASK_COLLISION: u8 = 0x08;
/// Union of all valid `copy_tiles` plane bits (`1..=15`).
pub const TILE_COPY_MASK_ALL: u8 =
    TILE_COPY_MASK_BG1 | TILE_COPY_MASK_BG2 | TILE_COPY_MASK_BG3 | TILE_COPY_MASK_COLLISION;
/// Maximum backing-canvas tile count (`512 * 512`) allowed for runtime `copy_tiles`.
pub const MAX_TILE_COPY_CANVAS_TILES: usize = 262_144;
/// Maximum stored tile count across all layers and collision in every patch.
/// One complete backing canvas may be supplied for each copyable plane.
pub const MAX_TILE_COPY_PATCH_TILES: usize =
    MAX_TILE_COPY_CANVAS_TILES * TILE_COPY_MASK_ALL.count_ones() as usize;
/// Maximum number of sparse off-screen patches allowed in one [`TileCopyConfig`].
pub const MAX_TILE_COPY_PATCHES: usize = 1024;

/// Tile payload for one named map layer inside a [`TileCopyPatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileCopyLayerPatch {
    /// Target copyable layer name (`"bg1"`, `"bg2"`, or `"bg3"`).
    pub name: String,
    /// Row-major `(patch.width * cell_tiles) * (patch.height * cell_tiles)` cells
    /// (opaque bulk grid to the pack engine).
    #[schemars(extend("x-pendulum-opaque" = true))]
    pub tiles: Vec<TileCell>,
}

/// One rectangular backing-canvas region pre-populated with off-screen tile/collision data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileCopyPatch {
    /// Top-left X coordinate in backing-canvas copy-cell units.
    pub x: u16,
    /// Top-left Y coordinate in backing-canvas copy-cell units.
    pub y: u16,
    /// Patch width in copy-cell units (must be >= 1).
    pub width: u16,
    /// Patch height in copy-cell units (must be >= 1).
    pub height: u16,
    /// Per-layer tile payloads for this region.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<TileCopyLayerPatch>,
    /// Optional row-major `(width * cell_tiles) * (height * cell_tiles)` solidity flags
    /// (empty means this patch does not supply collision data).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("x-pendulum-opaque" = true))]
    pub collision: Vec<bool>,
}

/// Backing-canvas geometry and sparse off-screen patches for runtime `copy_tiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TileCopyConfig {
    /// Map tiles per logical copy cell along each axis (must be >= 1; default `1`).
    #[serde(default = "default_one")]
    pub cell_tiles: u16,
    /// Backing-canvas width in copy-cell units (must be >= 1).
    pub canvas_width: u16,
    /// Backing-canvas height in copy-cell units (must be >= 1).
    pub canvas_height: u16,
    /// X offset of the visible cropped map inside the backing canvas (in copy-cell units).
    #[serde(default)]
    pub crop_origin_x: u16,
    /// Y offset of the visible cropped map inside the backing canvas (in copy-cell units).
    #[serde(default)]
    pub crop_origin_y: u16,
    /// Sparse backing-canvas patches stamped before the live visible map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<TileCopyPatch>,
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
    /// Bottom display scanlines forced blank (`0` disables blanking; default).
    /// Imported indoor field maps set `13` (211 visible rows inside the
    /// 224-line viewport); overworld, Mode 7, sandbox, and custom maps leave
    /// this at `0`.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub bottom_blank_rows: u8,
    #[serde(default)]
    pub kind: MapKind,
    #[serde(default)]
    pub era: Option<String>,
    #[serde(default)]
    pub mode7: Option<Mode7Config>,
    #[serde(default)]
    pub wind_hazard: Option<WindHazardConfig>,
    #[serde(default)]
    pub hdma: Option<HdmaEffectConfig>,
    #[serde(default)]
    pub tileset: Option<String>,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub music: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tile_animations: Vec<TileAnimationDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_copy: Option<TileCopyConfig>,
    pub layers: Vec<MapLayer>,
    /// Row-major `width * height` solidity flags (`true` blocks movement; one
    /// value to the pack engine, so a patch replaces the whole grid).
    #[schemars(extend("x-pendulum-opaque" = true))]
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

const fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}
