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

/// Playable party member learning progression entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TechLearnEntry {
    pub tech_id: String,
    pub tp_required: u16,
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
    pub learnable_techs: Vec<TechLearnEntry>,
    #[serde(default)]
    pub starting_equipment: Vec<String>,
}

/// Combat damage and resistance elements.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Element {
    #[default]
    Physical,
    Lightning,
    Water,
    Fire,
    Shadow,
}

/// Target response to a combat element.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ElementAffinity {
    #[default]
    Normal,
    Weak,
    Resist,
    Immune,
    Absorb,
}

/// Multi-part boss structural role linking core and appendage segments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MultipartRole {
    #[default]
    Standard,
    Core,
    Part,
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
    pub elemental_affinities: BTreeMap<Element, ElementAffinity>,
    #[serde(default)]
    pub status_immunities: Vec<StatusEffect>,
    #[serde(default)]
    pub ai_script: Option<String>,
    /// Optional group key linking multi-part boss segments together.
    #[serde(default)]
    pub multipart_group: Option<String>,
    #[serde(default)]
    pub multipart_role: MultipartRole,
    #[serde(default)]
    pub protected_while_parts_alive: bool,
}

/// Area-of-effect shape evaluated on live 2D battle coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum AoeGeometry {
    #[default]
    Single,
    Circle {
        radius_px: u16,
    },
    Line {
        width_px: u16,
    },
    CasterRing {
        radius_px: u16,
    },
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
    pub required_techs: Vec<String>,
    #[serde(default)]
    pub participant_mp_costs: Vec<u16>,
    #[serde(default)]
    pub element: Element,
    #[serde(default)]
    pub inflicts_status: Vec<StatusEffect>,
    #[serde(default)]
    pub cures_status: Vec<StatusEffect>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_heal: bool,
    #[serde(default)]
    pub targets_allies: bool,
}

impl TechDef {
    pub const fn is_ally_targeted(&self) -> bool {
        self.is_heal || self.targets_allies
    }
}

fn default_attack_label() -> String {
    "Strike".to_string()
}

const fn default_power_pct() -> u16 {
    100
}

const fn default_revive_hp_pct() -> u8 {
    50
}

/// Predicate evaluated by data-driven enemy turn and counter AI rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnemyAiCondition {
    Always,
    HpBelowPct { pct: u8 },
    HpAtOrAbovePct { pct: u8 },
    TurnModulo { every: u16, offset: u16 },
    AliveAlliesLessThan { count: usize },
    MultipartPartsAlive { min: usize },
    MultipartPartsDead,
    OnDamaged,
    OnPhysicalHit,
    OnElementHit { element: Element },
}

/// Target selection strategy for an enemy AI action.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnemyTargetPolicy {
    #[default]
    Rotating,
    LowestHp,
    HighestHp,
    SelfTarget,
    AllParty,
    AllEnemies,
    DeadMultipartPart,
}

/// Action executed when an enemy AI rule fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnemyAiAction {
    Attack {
        #[serde(default = "default_attack_label")]
        label: String,
        #[serde(default = "default_power_pct")]
        power_pct: u16,
        #[serde(default)]
        element: Element,
        #[serde(default)]
        target: EnemyTargetPolicy,
        #[serde(default)]
        inflicts_status: Vec<StatusEffect>,
    },
    Skill {
        label: String,
        power: u16,
        #[serde(default)]
        element: Element,
        #[serde(default)]
        aoe: AoeGeometry,
        #[serde(default)]
        target: EnemyTargetPolicy,
        #[serde(default)]
        inflicts_status: Vec<StatusEffect>,
    },
    Heal {
        label: String,
        power: u16,
        #[serde(default)]
        target: EnemyTargetPolicy,
    },
    Buff {
        label: String,
        statuses: Vec<StatusEffect>,
        #[serde(default)]
        target: EnemyTargetPolicy,
    },
    ReviveMultipartPart {
        label: String,
        #[serde(default = "default_revive_hp_pct")]
        hp_pct: u8,
    },
}

/// One prioritized condition-action rule inside an enemy AI script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnemyAiRule {
    pub condition: EnemyAiCondition,
    pub action: EnemyAiAction,
    #[serde(default)]
    pub cooldown_turns: u16,
}

/// Data-driven enemy AI definition (`data/enemy_ai.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnemyAiDef {
    #[serde(default)]
    pub turn_rules: Vec<EnemyAiRule>,
    #[serde(default)]
    pub counter_rules: Vec<EnemyAiRule>,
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

/// Time-era / campaign-chapter definition (`data/eras.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EraDef {
    pub name: String,
    #[serde(default)]
    pub year_label: String,
    pub overworld_map: String,
    #[serde(default)]
    pub default_spawn: Option<String>,
    /// Optional flag that must be true before the player can time-jump directly to this era.
    #[serde(default)]
    pub unlock_flag: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
}
