use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::map::HdmaEffectConfig;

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

/// Per-level HP or MP gain applied while leveling up to `max_level`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LevelGrowthTier {
    pub max_level: u8,
    pub gain: u8,
}

/// Per-character level-up growth curves (`hp_tiers`, `mp_tiers`, and 1/100 stat growth rates).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CharacterGrowth {
    #[serde(default)]
    pub hp_tiers: Vec<LevelGrowthTier>,
    #[serde(default)]
    pub mp_tiers: Vec<LevelGrowthTier>,
    #[serde(default)]
    pub power_rate: u8,
    #[serde(default)]
    pub defense_rate: u8,
    #[serde(default)]
    pub speed_rate: u8,
    #[serde(default)]
    pub hit_rate: u8,
    #[serde(default)]
    pub evade_rate: u8,
    #[serde(default)]
    pub magic_rate: u8,
    #[serde(default)]
    pub magic_defense_rate: u8,
}

/// Playable party member definition (`data/characters.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CharacterDef {
    pub name: String,
    pub sprite: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portrait: Option<String>,
    #[serde(default)]
    pub level: u8,
    pub base_stats: CharacterStats,
    #[serde(default)]
    pub hit: u16,
    #[serde(default)]
    pub evade: u16,
    #[serde(default)]
    pub starting_techs: Vec<String>,
    #[serde(default)]
    pub learnable_techs: Vec<TechLearnEntry>,
    #[serde(default)]
    pub starting_equipment: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth: Option<CharacterGrowth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exp_to_next: Vec<u16>,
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

/// Condition that triggers a boss enemy's mid-battle form transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnemyPhaseTrigger {
    OnDefeat,
    HpAtOrBelowPct { pct: u8 },
    AfterTurns { turns: u16 },
    MultipartPartsDead,
}

/// Mid-battle boss form swap, add spawn, battlefield HDMA, and music shift rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EnemyPhaseTransition {
    pub trigger: EnemyPhaseTrigger,
    pub next_enemy_id: String,
    pub banner: String,
    #[serde(default)]
    pub spawn_enemies: Vec<String>,
    #[serde(default)]
    pub music: Option<String>,
    #[serde(default)]
    pub hdma_effect: Option<HdmaEffectConfig>,
    #[serde(default = "default_true_bool")]
    pub heal_to_full: bool,
    #[serde(default = "default_true_bool")]
    pub clear_statuses: bool,
    #[serde(default = "default_phase_shake_px")]
    pub shake_intensity_px: u8,
}

const fn default_true_bool() -> bool {
    true
}

const fn default_phase_shake_px() -> u8 {
    4
}

/// Enemy definition (`data/enemies.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EnemyDef {
    pub name: String,
    pub sprite: String,
    #[serde(default)]
    pub level: u8,
    pub stats: CharacterStats,
    #[serde(default)]
    pub stamina: u16,
    #[serde(default)]
    pub hit: u16,
    #[serde(default)]
    pub evade: u16,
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
    #[serde(default)]
    pub phase_transitions: Vec<EnemyPhaseTransition>,
    /// Whether the party can flee from encounters containing this enemy (`false` for bosses).
    #[serde(default = "default_can_flee", skip_serializing_if = "is_true")]
    pub can_flee: bool,
}

const fn default_can_flee() -> bool {
    true
}

const fn is_true(v: &bool) -> bool {
    *v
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
    pub revive: bool,
    #[serde(default)]
    pub targets_allies: bool,
    #[serde(default)]
    pub is_magic: bool,
    #[serde(default)]
    pub steals_item: bool,
    #[serde(default = "default_hit_count")]
    pub hit_count: u8,
}

const fn default_hit_count() -> u8 {
    1
}

impl TechDef {
    pub const fn is_ally_targeted(&self) -> bool {
        self.is_heal || self.revive || self.targets_allies
    }
}

fn default_attack_label() -> String {
    "Strike".to_string()
}

fn default_wait_label() -> String {
    "Wait".to_string()
}

fn default_flee_label() -> String {
    "Flee".to_string()
}

const fn default_power_pct() -> u16 {
    100
}

const fn default_revive_hp_pct() -> u8 {
    50
}

const fn default_revive_ally_hp_pct() -> u8 {
    100
}

/// Arithmetic mode used when an enemy AI action mutates a combat stat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnemyStatOp {
    Set,
    Add,
    Sub,
}

/// Enemy battle stat addressed by AI stat-comparison conditions (`0x09`, `0x0B`, `0x18`, `0x23..=0x27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnemyStatKind {
    Stamina,
    Speed,
    Magic,
    Hit,
    Evade,
    MagicDefense,
    Power,
    Defense,
}

/// Runtime enemy battle stat or elemental affinity change applied by an enemy AI action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "stat", rename_all = "snake_case")]
pub enum EnemyStatChange {
    Stamina {
        op: EnemyStatOp,
        value: u16,
    },
    Power {
        op: EnemyStatOp,
        value: u16,
    },
    Speed {
        op: EnemyStatOp,
        value: u16,
    },
    Magic {
        op: EnemyStatOp,
        value: u16,
    },
    Hit {
        op: EnemyStatOp,
        value: u16,
    },
    Evade {
        op: EnemyStatOp,
        value: u16,
    },
    Defense {
        op: EnemyStatOp,
        value: u16,
    },
    MagicDefense {
        op: EnemyStatOp,
        value: u16,
    },
    ElementAffinity {
        element: Element,
        affinity: ElementAffinity,
    },
}

/// Predicate evaluated by data-driven enemy turn and counter AI rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnemyAiCondition {
    Always,
    HpBelow {
        hp: u32,
    },
    HpBelowPct {
        pct: u8,
    },
    HpAtOrAbovePct {
        pct: u8,
    },
    TurnModulo {
        every: u16,
        offset: u16,
    },
    ChancePct {
        pct: u8,
    },
    AllOf {
        conditions: Vec<EnemyAiCondition>,
    },
    AliveAlliesLessThan {
        count: usize,
    },
    AlivePartyLessThan {
        count: usize,
    },
    EnemyPresent {
        enemy_id: String,
    },
    EnemyAbsent {
        enemy_id: String,
    },
    AllEnemiesOfKind {
        enemy_id: String,
    },
    AnyEnemyNotOfKind {
        enemy_id: String,
        #[serde(default)]
        exclude_self: bool,
    },
    AllyTargetIs {
        target: EnemyTargetPolicy,
        enemy_id: String,
    },
    TimesHitAtLeast {
        count: u16,
    },
    AiCounterAtLeast {
        count: u16,
    },
    AiCounterAtMost {
        count: u16,
    },
    StatEquals {
        target: EnemyTargetPolicy,
        stat: EnemyStatKind,
        value: u16,
    },
    StatBelow {
        target: EnemyTargetPolicy,
        stat: EnemyStatKind,
        value: u16,
    },
    StatAbove {
        target: EnemyTargetPolicy,
        stat: EnemyStatKind,
        value: u16,
    },
    StatusActive {
        #[serde(default)]
        on_enemies: bool,
        status: StatusEffect,
    },
    MultipartPartsAlive {
        min: usize,
    },
    MultipartPartsDead,
    OnDamaged,
    OnDefeated,
    OnPhysicalHit,
    OnMagicHit,
    OnTechHit {
        tech_id: String,
    },
    OnElementHit {
        element: Element,
    },
}

/// Target selection strategy for an enemy AI action.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnemyTargetPolicy {
    #[default]
    Rotating,
    RandomParty,
    NearestParty,
    FarthestParty,
    LastAttacker,
    LowestHp,
    HighestHp,
    SelfTarget,
    AllParty,
    AllEnemies,
    OtherAllies,
    NearestAlly,
    FarthestAlly,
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
    ModifyStats {
        label: String,
        changes: Vec<EnemyStatChange>,
        #[serde(default)]
        target: EnemyTargetPolicy,
    },
    AdjustAiCounter {
        #[serde(default = "default_wait_label")]
        label: String,
        #[serde(default)]
        delta: i16,
        #[serde(default)]
        reset: bool,
    },
    Transform {
        label: String,
        enemy_id: String,
        #[serde(default)]
        reset_hp: bool,
    },
    ReviveAlly {
        label: String,
        #[serde(default = "default_revive_ally_hp_pct")]
        hp_pct: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fixed_hp: Option<u32>,
        #[serde(default = "default_true_bool")]
        revive_all: bool,
    },
    ReviveMultipartPart {
        label: String,
        #[serde(default = "default_revive_hp_pct")]
        hp_pct: u8,
    },
    Wait {
        #[serde(default = "default_wait_label")]
        label: String,
    },
    Flee {
        #[serde(default = "default_flee_label")]
        label: String,
    },
    RandomChoice {
        choices: Vec<EnemyAiAction>,
    },
    Cycle {
        steps: Vec<EnemyAiAction>,
    },
    Sequence {
        steps: Vec<EnemyAiAction>,
        #[serde(default)]
        min_alive_allies: usize,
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
    pub grants_status: Vec<StatusEffect>,
    #[serde(default)]
    pub targets_all_allies: bool,
    #[serde(default)]
    pub power_bonus: i16,
    #[serde(default)]
    pub speed_bonus: i16,
    #[serde(default)]
    pub magic_bonus: i16,
    #[serde(default)]
    pub defense_bonus: i16,
    #[serde(default)]
    pub magic_defense_bonus: i16,
    #[serde(default)]
    pub hit_bonus: i16,
    #[serde(default)]
    pub evade_bonus: i16,
    #[serde(default)]
    pub crit_rate: u8,
    /// Restricted character IDs allowed to equip this item (empty means any character).
    #[serde(default)]
    pub equip_users: Vec<String>,
    /// Passive elemental affinities granted while equipped (armor/helm/accessory).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub elemental_affinities: BTreeMap<Element, ElementAffinity>,
    /// Passive status immunities granted while equipped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_immunities: Vec<StatusEffect>,
    /// Passive battle-start buffs granted while equipped (e.g. Haste, Protect, Barrier).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_statuses: Vec<StatusEffect>,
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
pub type DialogueTable = BTreeMap<String, DialogueEntry>;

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

/// Interactive campaign or fairground minigame definition (`data/minigames.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MinigameDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub music: Option<String>,
    /// Story flag persistently set to `true` when the minigame is won (never cleared on loss).
    #[serde(default)]
    pub win_flag: Option<String>,
    /// Flag always updated with the latest outcome (`true` on win, `false` on loss/forfeit).
    #[serde(default)]
    pub result_flag: Option<String>,
    #[serde(default)]
    pub reward_gold: u32,
    #[serde(default)]
    pub reward_item: Option<String>,
    #[serde(default = "default_reward_item_count")]
    pub reward_item_count: u16,
    #[serde(default)]
    pub first_win_only_item: bool,
    pub kind: MinigameKind,
}

/// Minigame gameplay ruleset (`mode7_race` or `timed_reflex`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MinigameKind {
    Mode7Race(Mode7RaceConfig),
    TimedReflex(TimedReflexConfig),
}

/// Configuration for a Mode 7 projected straight/looping speedway race.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Mode7RaceConfig {
    pub track_map: String,
    #[serde(default = "default_racer_name")]
    pub racer_name: String,
    #[serde(default = "default_rival_name")]
    pub rival_name: String,
    pub start_tile_x: u16,
    pub start_tile_y: u16,
    #[serde(default = "default_road_half_width_px")]
    pub road_half_width_px: u16,
    #[serde(default = "default_course_length_px")]
    pub course_length_px: u32,
    #[serde(default = "default_race_base_speed")]
    pub base_speed_subpx: u16,
    #[serde(default = "default_race_boost_speed")]
    pub boost_speed_subpx: u16,
    #[serde(default = "default_race_steer_speed")]
    pub steer_speed_subpx: u16,
    #[serde(default = "default_race_boost_charges")]
    pub boost_charges: u8,
    #[serde(default = "default_race_boost_ticks")]
    pub boost_duration_ticks: u16,
    #[serde(default = "default_rival_speed")]
    pub rival_speed_subpx: u16,
    #[serde(default = "default_rival_surge_speed")]
    pub rival_surge_subpx: u16,
    #[serde(default = "default_race_countdown_ticks")]
    pub countdown_ticks: u16,
    #[serde(default = "default_race_time_limit_ticks")]
    pub time_limit_ticks: u16,
}

/// Configuration for a timed pendulum/bell reflex minigame (`0..=1000` meter centered at `500`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimedReflexConfig {
    #[serde(default = "default_reflex_rounds")]
    pub rounds: u8,
    #[serde(default = "default_reflex_target_score")]
    pub target_score: u32,
    #[serde(default = "default_reflex_speed")]
    pub cursor_speed: u16,
    #[serde(default = "default_reflex_good_half_width")]
    pub good_half_width: u16,
    #[serde(default = "default_reflex_perfect_half_width")]
    pub perfect_half_width: u16,
    #[serde(default = "default_reflex_good_points")]
    pub good_points: u32,
    #[serde(default = "default_reflex_perfect_points")]
    pub perfect_points: u32,
    #[serde(default = "default_reflex_round_ticks")]
    pub round_time_ticks: u16,
}

impl Default for TimedReflexConfig {
    fn default() -> Self {
        Self {
            rounds: default_reflex_rounds(),
            target_score: default_reflex_target_score(),
            cursor_speed: default_reflex_speed(),
            good_half_width: default_reflex_good_half_width(),
            perfect_half_width: default_reflex_perfect_half_width(),
            good_points: default_reflex_good_points(),
            perfect_points: default_reflex_perfect_points(),
            round_time_ticks: default_reflex_round_ticks(),
        }
    }
}

/// Branching campaign ending definition (`data/endings.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EndingDef {
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub required_flags: Vec<String>,
    #[serde(default)]
    pub forbidden_flags: Vec<String>,
    #[serde(default)]
    pub required_party: Vec<String>,
    #[serde(default)]
    pub min_clear_count: u8,
    #[serde(default)]
    pub epilogue_lines: Vec<String>,
    #[serde(default)]
    pub credits: Vec<String>,
    #[serde(default)]
    pub music: Option<String>,
    #[serde(default = "default_true_bool")]
    pub unlocks_new_game_plus: bool,
}

const fn default_reward_item_count() -> u16 {
    1
}

fn default_racer_name() -> String {
    "Brass Skimmer".to_string()
}

fn default_rival_name() -> String {
    "Rival".to_string()
}

const fn default_road_half_width_px() -> u16 {
    48
}

const fn default_course_length_px() -> u32 {
    960
}

const fn default_race_base_speed() -> u16 {
    48
}

const fn default_race_boost_speed() -> u16 {
    80
}

const fn default_race_steer_speed() -> u16 {
    32
}

const fn default_race_boost_charges() -> u8 {
    3
}

const fn default_race_boost_ticks() -> u16 {
    45
}

const fn default_rival_speed() -> u16 {
    50
}

const fn default_rival_surge_speed() -> u16 {
    4
}

const fn default_race_countdown_ticks() -> u16 {
    60
}

const fn default_race_time_limit_ticks() -> u16 {
    900
}

const fn default_reflex_rounds() -> u8 {
    3
}

const fn default_reflex_target_score() -> u32 {
    200
}

const fn default_reflex_speed() -> u16 {
    20
}

const fn default_reflex_good_half_width() -> u16 {
    140
}

const fn default_reflex_perfect_half_width() -> u16 {
    55
}

const fn default_reflex_good_points() -> u32 {
    60
}

const fn default_reflex_perfect_points() -> u32 {
    100
}

const fn default_reflex_round_ticks() -> u16 {
    240
}
