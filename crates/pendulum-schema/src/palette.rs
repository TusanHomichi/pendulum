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

const fn default_alpha() -> u8 {
    255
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

/// Indexed palette definition (`assets/palettes/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaletteDef {
    pub id: String,
    pub colors: Vec<Rgba8>,
    #[serde(default)]
    pub cycles: Vec<PaletteCycle>,
}
