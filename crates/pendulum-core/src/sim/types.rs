use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Fixed-point subpixels per logical pixel (16 subpixels = 1 pixel).
pub const SUBPIXELS_PER_PIXEL: i32 = 16;

/// Player walk speed in subpixels per 60Hz tick (1.5 px/tick = 90 px/sec).
pub const WALK_SPEED_SUBPX: i32 = 24;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    #[default]
    Down,
    Left,
    Right,
}

impl Direction {
    pub fn from_name(name: &str) -> Self {
        match name {
            "up" => Self::Up,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Down,
        }
    }

    pub const fn unit_delta(self) -> (i32, i32) {
        match self {
            Self::Up => (0, -1),
            Self::Down => (0, 1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
        }
    }

    pub(crate) fn from_delta(dx: i32, dy: i32, fallback: Self) -> Self {
        if dx == 0 && dy == 0 {
            return fallback;
        }
        if dx.abs() >= dy.abs() {
            if dx < 0 { Self::Left } else { Self::Right }
        } else if dy < 0 {
            Self::Up
        } else {
            Self::Down
        }
    }
}

/// Deterministic per-tick player input snapshot consumed by [`super::WorldSim::tick`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputFrame {
    pub move_x: i8,
    pub move_y: i8,
    pub confirm_pressed: bool,
    pub cancel_pressed: bool,
}

/// Active dialogue box awaiting player confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDialogue {
    pub dialogue_id: String,
    pub speaker: Option<String>,
    pub lines: Vec<String>,
}

/// Runtime actor instance on the active map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorState {
    pub id: String,
    pub name: String,
    pub sprite: String,
    pub x_subpx: i32,
    pub y_subpx: i32,
    pub prev_x_subpx: i32,
    pub prev_y_subpx: i32,
    pub facing: Direction,
    pub solid: bool,
    pub visible: bool,
    pub tint: [u8; 4],
}

impl ActorState {
    pub fn pos_px(&self) -> (f32, f32) {
        subpx_to_px(self.x_subpx, self.y_subpx)
    }

    pub fn pos_interpolated_px(&self, alpha: f32) -> (f32, f32) {
        interpolate_subpx(
            self.prev_x_subpx,
            self.prev_y_subpx,
            self.x_subpx,
            self.y_subpx,
            alpha,
        )
    }
}

/// Trailing party companion state rendered behind the party leader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyFollower {
    pub character_id: String,
    pub name: String,
    pub sprite: String,
    pub x_subpx: i32,
    pub y_subpx: i32,
    pub prev_x_subpx: i32,
    pub prev_y_subpx: i32,
    pub facing: Direction,
}

impl PartyFollower {
    pub fn pos_px(&self) -> (f32, f32) {
        subpx_to_px(self.x_subpx, self.y_subpx)
    }

    pub fn pos_interpolated_px(&self, alpha: f32) -> (f32, f32) {
        interpolate_subpx(
            self.prev_x_subpx,
            self.prev_y_subpx,
            self.x_subpx,
            self.y_subpx,
            alpha,
        )
    }
}

/// Scripted camera focus override in logical map pixels (top-down origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraOverride {
    pub x_px: f32,
    pub y_px: f32,
}

/// Active screen fade and portal effect state driven by scripted events.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScreenEffectState {
    pub fade_alpha: f32,
    pub portal_ticks_remaining: u16,
    pub portal_total_ticks: u16,
}

impl ScreenEffectState {
    /// Normalized portal progress in `0.0..=1.0`, or `None` when inactive.
    pub fn portal_progress(&self) -> Option<f32> {
        if self.portal_ticks_remaining == 0 || self.portal_total_ticks == 0 {
            return None;
        }
        let elapsed = self
            .portal_total_ticks
            .saturating_sub(self.portal_ticks_remaining);
        Some((f32::from(elapsed) / f32::from(self.portal_total_ticks)).clamp(0.0, 1.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MoveTarget {
    Player,
    Actor(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveMove {
    pub(crate) target: MoveTarget,
    pub(crate) target_x_subpx: i32,
    pub(crate) target_y_subpx: i32,
    pub(crate) speed_subpx: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CameraPanState {
    pub(crate) start_x_px: f32,
    pub(crate) start_y_px: f32,
    pub(crate) target_x_px: f32,
    pub(crate) target_y_px: f32,
    pub(crate) elapsed_ticks: u16,
    pub(crate) total_ticks: u16,
    pub(crate) clear_on_finish: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FadeTween {
    pub(crate) start_alpha: f32,
    pub(crate) target_alpha: f32,
    pub(crate) elapsed_ticks: u16,
    pub(crate) total_ticks: u16,
}

/// Persisted progression vitals for one party character across battles and saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyVitals {
    pub level: u8,
    pub hp: u32,
    pub max_hp: u32,
    pub mp: u16,
    pub max_mp: u16,
    pub exp: u32,
    pub tech_points: u16,
}

/// Portable save game payload keyed by string IDs and active pack list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveData {
    pub pack_ids: Vec<String>,
    pub tick: u64,
    pub map_id: String,
    pub player_x_subpx: i32,
    pub player_y_subpx: i32,
    pub facing: Direction,
    pub flags: BTreeMap<String, bool>,
    pub inventory: BTreeMap<String, u16>,
    #[serde(default)]
    pub party: Vec<String>,
    #[serde(default)]
    pub gold: u32,
    #[serde(default)]
    pub party_vitals: BTreeMap<String, PartyVitals>,
}

#[derive(Debug, Error)]
pub enum SimError {
    #[error("map '{0}' does not exist in loaded database")]
    UnknownMap(String),
}

pub(crate) const fn tile_center_subpx(tile: i32, tile_px: i32) -> i32 {
    (tile * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL
}

pub(crate) fn subpx_to_px(x_subpx: i32, y_subpx: i32) -> (f32, f32) {
    (
        x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
        y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
    )
}

pub(crate) fn interpolate_subpx(
    prev_x: i32,
    prev_y: i32,
    curr_x: i32,
    curr_y: i32,
    alpha: f32,
) -> (f32, f32) {
    let a = alpha.clamp(0.0, 1.0);
    let (px, py) = subpx_to_px(prev_x, prev_y);
    let (cx, cy) = subpx_to_px(curr_x, curr_y);
    (px + (cx - px) * a, py + (cy - py) * a)
}

pub(crate) fn step_point_toward(
    x: i32,
    y: i32,
    target_x: i32,
    target_y: i32,
    speed_subpx: i32,
) -> (i32, i32, bool) {
    let dx = target_x - x;
    let dy = target_y - y;
    let nx = x + dx.signum() * dx.abs().min(speed_subpx);
    let ny = y + dy.signum() * dy.abs().min(speed_subpx);
    let arrived = nx == target_x && ny == target_y;
    (nx, ny, arrived)
}
