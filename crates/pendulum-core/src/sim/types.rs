use std::collections::BTreeMap;

use pendulum_schema::{CharacterStats, ItemKind, MapDef, MapSpawn, SpawnAnchor};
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
    pub confirm_held: bool,
    pub cancel_held: bool,
    pub dash_held: bool,
    pub dash_pressed: bool,
}

/// Active dialogue box awaiting player confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDialogue {
    pub dialogue_id: String,
    pub speaker: Option<String>,
    pub lines: Vec<String>,
}

/// Active branching choice prompt awaiting player selection and confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveChoice {
    pub dialogue_id: String,
    pub speaker: Option<String>,
    pub lines: Vec<String>,
    pub options: Vec<String>,
    pub selected: usize,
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
    pub anim_override: Option<u8>,
    pub anim_looping: bool,
    pub pose_override: Option<u8>,
    pub sprite_priority: u8,
    pub palette_override: Option<u8>,
    pub speed_override_subpx: Option<u16>,
}

impl ActorState {
    pub(crate) fn from_spawn(a: &pendulum_schema::ActorSpawn, tile_px: i32) -> Self {
        let x = tile_center_subpx(i32::from(a.tile_x), tile_px);
        let y = tile_center_subpx(i32::from(a.tile_y), tile_px);
        Self {
            id: a.id.clone(),
            name: a.name.clone(),
            sprite: a.sprite.clone(),
            x_subpx: x,
            y_subpx: y,
            prev_x_subpx: x,
            prev_y_subpx: y,
            facing: Direction::Down,
            solid: a.solid,
            visible: true,
            tint: a.tint,
            anim_override: None,
            anim_looping: false,
            pose_override: None,
            sprite_priority: crate::ppu_actor::DEFAULT_ACTOR_SPRITE_PRIORITY,
            palette_override: None,
            speed_override_subpx: None,
        }
    }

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

/// Active screen fade, camera shake, and portal effect state driven by scripted events.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScreenEffectState {
    pub fade_alpha: f32,
    pub fade_color: [u8; 3],
    pub shake_intensity_px: u8,
    pub shake_ticks_remaining: u16,
    pub shake_total_ticks: u16,
    pub shake_offset_x_px: f32,
    pub shake_offset_y_px: f32,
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
pub(crate) enum CameraPanMode {
    /// Linear interpolation across a fixed number of 60Hz ticks.
    Duration {
        start_x_px: f32,
        start_y_px: f32,
        elapsed_ticks: u16,
        total_ticks: u16,
    },
    /// Independent per-axis constant pixel stepping (`$C0:91AC`: `1 px/tick`).
    StepPerTick {
        current_x_px: f32,
        current_y_px: f32,
        speed_px: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CameraPanState {
    pub(crate) target_x_px: f32,
    pub(crate) target_y_px: f32,
    pub(crate) mode: CameraPanMode,
    pub(crate) clear_on_finish: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FadeTween {
    pub(crate) start_alpha: f32,
    pub(crate) target_alpha: f32,
    pub(crate) elapsed_ticks: u16,
    pub(crate) total_ticks: u16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MusicVolumeTween {
    pub(crate) start_scale: f32,
    pub(crate) target_scale: f32,
    pub(crate) elapsed_ticks: u16,
    pub(crate) total_ticks: u16,
}

/// Equipment slot on a party character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquipmentSlot {
    Weapon,
    Armor,
    Helm,
    Accessory,
}

impl EquipmentSlot {
    pub const ALL: [Self; 4] = [Self::Weapon, Self::Armor, Self::Helm, Self::Accessory];

    pub const fn from_item_kind(kind: ItemKind) -> Option<Self> {
        match kind {
            ItemKind::Weapon => Some(Self::Weapon),
            ItemKind::Armor => Some(Self::Armor),
            ItemKind::Helm => Some(Self::Helm),
            ItemKind::Accessory => Some(Self::Accessory),
            ItemKind::Consumable | ItemKind::KeyItem => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Weapon => "Weapon",
            Self::Armor => "Armor",
            Self::Helm => "Helm",
            Self::Accessory => "Accessory",
        }
    }
}

/// Equipped item IDs per character, persisted across maps and saves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquipmentLoadout {
    #[serde(default)]
    pub weapon: Option<String>,
    #[serde(default)]
    pub armor: Option<String>,
    #[serde(default)]
    pub helm: Option<String>,
    #[serde(default)]
    pub accessory: Option<String>,
}

impl EquipmentLoadout {
    pub fn get(&self, slot: EquipmentSlot) -> Option<&str> {
        match slot {
            EquipmentSlot::Weapon => self.weapon.as_deref(),
            EquipmentSlot::Armor => self.armor.as_deref(),
            EquipmentSlot::Helm => self.helm.as_deref(),
            EquipmentSlot::Accessory => self.accessory.as_deref(),
        }
    }

    pub fn get_mut(&mut self, slot: EquipmentSlot) -> &mut Option<String> {
        match slot {
            EquipmentSlot::Weapon => &mut self.weapon,
            EquipmentSlot::Armor => &mut self.armor,
            EquipmentSlot::Helm => &mut self.helm,
            EquipmentSlot::Accessory => &mut self.accessory,
        }
    }

    pub fn iter_ids(&self) -> impl Iterator<Item = &str> {
        [
            self.weapon.as_deref(),
            self.armor.as_deref(),
            self.helm.as_deref(),
            self.accessory.as_deref(),
        ]
        .into_iter()
        .flatten()
    }
}

/// Active merchant shop UI state opened by `open_shop("<shop_id>")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveShop {
    pub shop_id: String,
    pub name: String,
    pub items: Vec<String>,
}

/// Interactive special-screen modal opened by a script command (`0xC8` dispatch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecialScreen {
    PartySwitch,
    SaveMenu,
    RenameCharacter(String),
    RenameVehicle,
}

/// Snapshot of one character's vitals, effective stats, gear, and techs for JRPG menus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterStatusView {
    pub id: String,
    pub name: String,
    pub level: u8,
    pub hp: u32,
    pub max_hp: u32,
    pub mp: u16,
    pub max_mp: u16,
    pub exp: u32,
    pub exp_to_next: u32,
    pub tech_points: u16,
    pub stats: CharacterStats,
    pub equipment: EquipmentLoadout,
    pub techs: Vec<String>,
    pub in_active_party: bool,
}

/// Action validation errors returned by field menu and shop operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RpgActionError {
    #[error("unknown character '{0}'")]
    UnknownCharacter(String),
    #[error("unknown item '{0}'")]
    UnknownItem(String),
    #[error("unknown tech '{0}'")]
    UnknownTech(String),
    #[error("unknown shop '{0}'")]
    UnknownShop(String),
    #[error("none in inventory")]
    NotInInventory,
    #[error("item cannot be used here")]
    NotConsumable,
    #[error("item cannot be equipped")]
    NotEquippable,
    #[error("character cannot equip this item")]
    CannotEquipForCharacter,
    #[error("equipment slot is already empty")]
    SlotEmpty,
    #[error("target is knocked out")]
    TargetKnockedOut,
    #[error("it would have no effect")]
    NoEffect,
    #[error("not enough MP")]
    NotEnoughMp,
    #[error("tech cannot be used outside battle")]
    NotUsableInField,
    #[error("active party is already full")]
    PartyFull,
    #[error("cannot remove the last active party member")]
    LastActiveMember,
    #[error("no shop is currently open")]
    ShopNotOpen,
    #[error("item is not sold by this shop")]
    ItemNotSoldInShop,
    #[error("not enough GP")]
    InsufficientGold,
    #[error("cannot sell this item")]
    UnsellableItem,
    #[error("inventory is full for this item")]
    InventoryFull,
}

/// Persisted progression for a playable character, even before recruitment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyVitals {
    pub level: u8,
    pub hp: u32,
    pub max_hp: u32,
    pub mp: u16,
    pub max_mp: u16,
    /// Progress within the current level. Battle rewards subtract each level cost.
    pub exp: u32,
    pub tech_points: u16,
}

impl PartyVitals {
    /// Include completed levels using the vanilla curve.
    /// Invalid save data can exceed the range of a checkpoint field.
    pub fn cumulative_exp(&self, def: &pendulum_schema::CharacterDef) -> Option<u32> {
        self.cumulative_exp_with_rules(def, &crate::rules::CompiledRules::default())
    }

    /// Include completed levels using the mounted pack's `CompiledRules` curve
    /// (matching battle victory level-up costs).
    pub fn cumulative_exp_with_rules(
        &self,
        def: &pendulum_schema::CharacterDef,
        rules: &crate::rules::CompiledRules,
    ) -> Option<u32> {
        (1..self.level).try_fold(self.exp, |total, level| {
            total.checked_add(crate::battle::exp_for_next_level_for_rules(
                Some(def),
                level,
                rules,
            ))
        })
    }
}

pub use crate::script::AppliedTileCopy;

const fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

const fn is_zero_pair_i32(value: &(i32, i32)) -> bool {
    value.0 == 0 && value.1 == 0
}

/// Snapshot captured when the party is defeated in battle, pausing world simulation
/// until the player retries the area, loads a save slot, or returns to the title screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameOverState {
    pub map_id: String,
    pub map_name: String,
    pub party_names: Vec<String>,
    pub gold: u32,
    pub tick: u64,
}

/// Portable save game payload keyed by string IDs and active pack list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveData {
    pub pack_ids: Vec<String>,
    pub tick: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub map_tick: u64,
    #[serde(default, skip_serializing_if = "is_zero_pair_i32")]
    pub overlay_cam_delta_px: (i32, i32),
    pub map_id: String,
    pub player_x_subpx: i32,
    pub player_y_subpx: i32,
    pub facing: Direction,
    pub flags: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, u16>,
    pub inventory: BTreeMap<String, u16>,
    #[serde(default)]
    pub party: Vec<String>,
    #[serde(default)]
    pub roster: Vec<String>,
    #[serde(default)]
    pub gold: u32,
    #[serde(default)]
    pub party_vitals: BTreeMap<String, PartyVitals>,
    #[serde(default)]
    pub equipment: BTreeMap<String, EquipmentLoadout>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_names: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle_name_override: Option<String>,
    #[serde(default)]
    pub parked_vehicles: BTreeMap<String, (i32, i32)>,
    #[serde(default)]
    pub current_era: Option<String>,
    #[serde(default)]
    pub clear_count: u8,
    #[serde(default)]
    pub unlocked_endings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub map_tile_copies: Vec<AppliedTileCopy>,
}

#[derive(Debug, Error)]
pub enum SimError {
    #[error("map '{0}' does not exist in loaded database")]
    UnknownMap(String),
    #[error("map '{map}' spawn '{spawn}' places the player outside map bounds")]
    InvalidSpawn { map: String, spawn: String },
    #[error("era '{0}' does not exist in loaded database")]
    UnknownEra(String),
    #[error("save has not cleared the campaign yet; New Game+ requires a cleared save")]
    NotClearedForNewGamePlus,
    #[error(
        "save requires missing pack(s) [{}]; loaded packs are [{}]",
        missing.join(", "),
        loaded.join(", ")
    )]
    IncompatiblePacks {
        missing: Vec<String>,
        loaded: Vec<String>,
    },
    #[error("character '{0}' in save does not exist in loaded database")]
    UnknownCharacter(String),
    #[error("item '{0}' in save does not exist in loaded database")]
    UnknownItem(String),
    #[error("character '{character}' cannot equip '{item}' in {slot} slot")]
    InvalidEquipment {
        character: String,
        item: String,
        slot: &'static str,
    },
    #[error("parked vehicle on map '{map}' has out-of-bounds coordinates ({x_subpx}, {y_subpx})")]
    InvalidParkedVehicle {
        map: String,
        x_subpx: i32,
        y_subpx: i32,
    },
    #[error("map '{map}' has invalid tile copy configuration or state: {reason}")]
    InvalidTileCopy { map: String, reason: String },
}

pub(crate) const fn tile_origin_subpx(tile: i32, tile_px: i32) -> i32 {
    tile * tile_px * SUBPIXELS_PER_PIXEL
}

pub(crate) const fn tile_center_subpx(tile: i32, tile_px: i32) -> i32 {
    (tile * tile_px + tile_px / 2) * SUBPIXELS_PER_PIXEL
}

pub(crate) fn spawn_pos_subpx(spawn: &MapSpawn, tile_px: i32) -> (i32, i32) {
    let tx = i32::from(spawn.tile_x);
    let ty = i32::from(spawn.tile_y);
    match spawn.anchor {
        SpawnAnchor::Center => (
            tile_center_subpx(tx, tile_px),
            tile_center_subpx(ty, tile_px),
        ),
        SpawnAnchor::Origin => (
            tile_origin_subpx(tx, tile_px),
            tile_origin_subpx(ty, tile_px),
        ),
    }
}

pub(crate) fn resolve_map_spawn(map: &MapDef, spawn_id: Option<&str>) -> (i32, i32, Direction) {
    let tile_px = i32::from(map.tile_size);
    let spawn = spawn_id
        .and_then(|sid| map.spawns.iter().find(|s| s.id == sid))
        .or_else(|| map.spawns.first());
    match spawn {
        Some(sp) => {
            let (x, y) = spawn_pos_subpx(sp, tile_px);
            (x, y, Direction::from_name(&sp.facing))
        }
        None => (
            tile_center_subpx(1, tile_px),
            tile_center_subpx(1, tile_px),
            Direction::Down,
        ),
    }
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
