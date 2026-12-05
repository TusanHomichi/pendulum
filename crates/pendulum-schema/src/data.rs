use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A table of string-keyed records supporting record-level mod merging and
/// tombstone deletion (`"_delete": true`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RecordTable<T>(pub BTreeMap<String, RecordEntry<T>>);

impl<T> Default for RecordTable<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

/// Either a full record definition or a tombstone removing a record from earlier packs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RecordEntry<T> {
    Delete {
        #[serde(rename = "_delete")]
        delete: bool,
    },
    Value(T),
}

/// Base attributes for a playable character or enemy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CharacterStats {
    pub hp: u32,
    pub mp: u16,
    pub power: u16,
    pub speed: u16,
    pub magic: u16,
    pub defense: u16,
    pub magic_defense: u16,
}

/// Playable party member definition (`data/characters.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CharacterDef {
    pub name: String,
    pub sprite: String,
    #[serde(default)]
    pub level: u8,
    pub base_stats: CharacterStats,
    #[serde(default)]
    pub starting_techs: Vec<String>,
    #[serde(default)]
    pub starting_equipment: Vec<String>,
}

/// Enemy definition (`data/enemies.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnemyDef {
    pub name: String,
    pub sprite: String,
    #[serde(default)]
    pub level: u8,
    pub stats: CharacterStats,
    pub exp: u32,
    pub gold: u32,
    pub tech_points: u16,
    #[serde(default)]
    pub drop_item: Option<String>,
    #[serde(default)]
    pub charm_item: Option<String>,
    #[serde(default)]
    pub ai_script: Option<String>,
    /// Optional group key linking multi-part boss segments together.
    #[serde(default)]
    pub multipart_group: Option<String>,
}

/// Area-of-effect shape evaluated on live 2D battle coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum AoeGeometry {
    Single,
    Circle { radius_px: u16 },
    Line { width_px: u16 },
    CasterRing { radius_px: u16 },
    AllScreen,
}

/// Single-actor or coordinated multi-actor combo technique category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TechKind {
    Single,
    Dual,
    Triple,
}

/// Combat status ailments and buffs shared by items, techs, and battle rules.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StatusEffect {
    Poison,
    Sleep,
    Stop,
    Slow,
    Haste,
    Blind,
    Protect,
    Barrier,
    Chaos,
    Lock,
}

/// Combat technique definition (`data/techs.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TechDef {
    pub name: String,
    pub kind: TechKind,
    pub mp_cost: u16,
    pub power: u16,
    pub aoe: AoeGeometry,
    #[serde(default)]
    pub participants: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_heal: bool,
}

/// Item category (`data/items.json`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    #[default]
    Consumable,
    Weapon,
    Armor,
    Helm,
    Accessory,
    KeyItem,
}

/// Inventory item definition (`data/items.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemDef {
    pub name: String,
    pub kind: ItemKind,
    #[serde(default)]
    pub price: u32,
    #[serde(default)]
    pub power: u16,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mp_restore: u16,
    #[serde(default)]
    pub revive: bool,
    #[serde(default)]
    pub cures_status: Vec<StatusEffect>,
    #[serde(default)]
    pub speed_bonus: i16,
    #[serde(default)]
    pub magic_bonus: i16,
    #[serde(default)]
    pub defense_bonus: i16,
    #[serde(default)]
    pub magic_defense_bonus: i16,
    /// Restricted character IDs allowed to equip this item (empty means any character).
    #[serde(default)]
    pub equip_users: Vec<String>,
}

/// Named story flag declaration (`data/flags.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagDef {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_value: bool,
    /// Optional legacy bit address when mapped from an imported ROM.
    #[serde(default)]
    pub legacy_address: Option<String>,
}

/// One dialogue box entry (`data/dialogue/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DialogueEntry {
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub portrait: Option<String>,
    pub lines: Vec<String>,
}

/// Keyed dialogue table supporting record-level mod merging (`data/dialogue/*.json`).
pub type DialogueTable = RecordTable<DialogueEntry>;

/// Shop inventory definition (`data/shops.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShopDef {
    pub name: String,
    #[serde(default)]
    pub items: Vec<String>,
}
