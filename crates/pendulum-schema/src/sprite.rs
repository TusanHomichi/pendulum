use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One animation frame within a sprite sheet (`assets/sprites/*.anim.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpriteFrame {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    #[serde(default)]
    pub offset_x: i16,
    #[serde(default)]
    pub offset_y: i16,
    #[serde(default)]
    pub flip_x: bool,
    #[serde(default)]
    pub flip_y: bool,
    /// Number of 60Hz simulation ticks this frame remains visible.
    #[serde(default = "default_duration_ticks")]
    pub duration_ticks: u16,
}

const fn default_duration_ticks() -> u16 {
    6
}

/// Ordered sequence of frames for a named animation clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpriteClip {
    #[serde(default = "default_looping")]
    pub looping: bool,
    pub frames: Vec<SpriteFrame>,
}

const fn default_looping() -> bool {
    true
}

/// Logical collision/interaction bounds relative to sprite origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpriteHitbox {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// Sprite sheet animation metadata (`assets/sprites/*.anim.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpriteAnimDef {
    pub id: String,
    pub sheet: String,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub hitbox: Option<SpriteHitbox>,
    #[serde(default)]
    pub clips: BTreeMap<String, SpriteClip>,
}
