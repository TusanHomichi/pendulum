use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 8-bit RGBA color entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    #[serde(default = "default_alpha")]
    pub a: u8,
}

impl Rgba8 {
    /// Scale the low five bits to the nearest 8-bit channel value.
    pub const fn expand_channel_5bit(c5: u16) -> u8 {
        (((c5 & 0x001F) * 255 + 15) / 31) as u8
    }
}

const fn default_alpha() -> u8 {
    255
}

const fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

const fn is_false(value: &bool) -> bool {
    !*value
}

/// Optional SNES-style animated palette color cycling range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaletteCycle {
    pub start_index: u8,
    pub end_index: u8,
    /// Number of 60Hz ticks between shifts.
    pub interval_ticks: u16,
    #[serde(default)]
    pub reverse: bool,
}

/// SNES-style keyframe palette animation replacing a contiguous CGRAM color range each frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaletteKeyframeAnim {
    /// First CGRAM palette index replaced (`0..=255`).
    pub start_index: u8,
    /// Number of 60Hz ticks each keyframe remains active.
    pub interval_ticks: u16,
    /// Optional 60Hz ticks after clock start before the first keyframe applies (`0` starts immediately).
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub initial_delay_ticks: u16,
    /// Ordered sequence of replacement color slices written starting at `start_index`.
    pub frames: Vec<Vec<Rgba8>>,
}

/// Indexed palette definition (`palettes/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaletteDef {
    pub id: String,
    pub colors: Vec<Rgba8>,
    #[serde(default)]
    pub cycles: Vec<PaletteCycle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyframes: Vec<PaletteKeyframeAnim>,
    /// Optional map-entry animation clock (`false` uses the global simulation tick clock; `true` uses active ticks elapsed since entering the current map).
    #[serde(default, skip_serializing_if = "is_false")]
    pub reset_on_map_enter: bool,
}
