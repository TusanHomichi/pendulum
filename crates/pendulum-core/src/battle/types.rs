use std::collections::BTreeMap;

use pendulum_schema::{Element, ElementAffinity, MultipartRole, StatusEffect};
use thiserror::Error;

use crate::sim::SUBPIXELS_PER_PIXEL;

/// Errors raised when starting a battle with invalid or incomplete database state.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BattleError {
    #[error("cannot start battle with an empty party")]
    EmptyParty,
    #[error("encounter '{0}' has no enemies")]
    EmptyEncounter(String),
    #[error("party character '{0}' was not found in database")]
    MissingCharacter(String),
    #[error("encounter enemy '{0}' was not found in database")]
    MissingEnemy(String),
    #[error("enemy '{enemy}' references missing drop item '{item}'")]
    MissingDropItem { enemy: String, item: String },
}

/// Maximum ATB gauge value before a combatant's turn triggers.
pub const ATB_MAX: u16 = 1000;
/// Number of 60Hz ticks combatants slide from overworld spots into battle formation.
pub const BATTLE_INTRO_TICKS: u16 = 24;
/// Number of 60Hz ticks each attack/tech/item action animation plays.
pub const ACTION_ANIM_TICKS: u16 = 24;
/// Number of 60Hz ticks a mid-battle boss phase transition banner pauses action.
pub const PHASE_TRANSITION_TICKS: u16 = 45;
/// Number of 60Hz ticks floating damage/heal popups stay visible.
pub const POPUP_MAX_TICKS: u16 = 48;

/// ATB timing behavior mirroring classic Active vs Wait modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BattleMode {
    #[default]
    Active,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombatantSide {
    Party,
    Enemy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupKind {
    Damage,
    Critical,
    Heal,
    Miss,
    Status(String),
    Immune,
}

/// Floating damage, heal, or miss readout anchored in map pixel coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagePopup {
    pub value: u32,
    pub kind: PopupKind,
    pub x_subpx: i32,
    pub y_subpx: i32,
    pub age_ticks: u16,
    pub max_ticks: u16,
}

impl DamagePopup {
    /// Current screen-space position in logical map pixels (top-down origin), including upward arc.
    pub fn pos_px(&self) -> (f32, f32) {
        let base_x = self.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let base_y = self.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let t = (f32::from(self.age_ticks) / 16.0).clamp(0.0, 2.0);
        let bounce = if t < 1.0 {
            10.0 * (1.0 - (t - 0.5).powi(2) * 4.0).max(0.0)
        } else {
            0.0
        };
        let rise = f32::from(self.age_ticks) * 0.28;
        (base_x, base_y - 12.0 - bounce - rise)
    }
}

/// Loot and level-up summary calculated when all enemies are defeated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BattleRewards {
    pub exp: u32,
    pub gold: u32,
    pub tech_points: u16,
    pub items: Vec<String>,
    pub level_ups: Vec<(String, u8)>,
    pub learned_techs: Vec<(String, String)>,
}

/// Lifecycle phase of an active on-map battle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BattlePhase {
    Intro {
        ticks_remaining: u16,
    },
    Active,
    ActionAnim {
        actor_name: String,
        label: String,
        ticks_remaining: u16,
    },
    PhaseTransition {
        actor_name: String,
        banner: String,
        ticks_remaining: u16,
    },
    Victory {
        rewards: BattleRewards,
        ticks_elapsed: u16,
    },
    Defeat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingPartyAction {
    Attack,
    Tech(String),
    Item(String),
}

/// Interactive command menu cursor state when a party member's ATB gauge is full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BattleMenuFocus {
    Command {
        selected: usize,
    },
    TechSelect {
        selected: usize,
    },
    ItemSelect {
        selected: usize,
    },
    TargetEnemy {
        action: PendingPartyAction,
        selected_enemy: usize,
    },
    TargetAlly {
        action: PendingPartyAction,
        selected_ally: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BattleTickOutcome {
    Ongoing,
    FinishedVictory(BattleRewards),
    FinishedFled,
    FinishedDefeat,
}

/// Runtime combatant (ally or enemy) participating in a seamless on-map battle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BattleCombatant {
    pub id: String,
    pub def_id: String,
    pub name: String,
    pub sprite: String,
    pub side: CombatantSide,
    pub level: u8,
    pub exp: u32,
    pub tech_points: u16,
    pub hp: u32,
    pub max_hp: u32,
    pub mp: u16,
    pub max_mp: u16,
    pub power: u16,
    pub speed: u16,
    pub magic: u16,
    pub defense: u16,
    pub magic_defense: u16,
    pub stamina: u16,
    pub hit: u16,
    pub evade: u16,
    pub crit_rate: u8,
    pub atb: u16,
    pub x_subpx: i32,
    pub y_subpx: i32,
    pub prev_x_subpx: i32,
    pub prev_y_subpx: i32,
    pub home_x_subpx: i32,
    pub home_y_subpx: i32,
    pub start_x_subpx: i32,
    pub start_y_subpx: i32,
    pub tint: [u8; 4],
    pub techs: Vec<String>,
    pub exp_reward: u32,
    pub gold_reward: u32,
    pub tp_reward: u16,
    pub drop_item: Option<String>,
    pub charm_item: Option<String>,
    pub statuses: BTreeMap<StatusEffect, u16>,
    pub poison_tick_accum: u16,
    pub elemental_affinities: BTreeMap<Element, ElementAffinity>,
    pub status_immunities: Vec<StatusEffect>,
    pub ai_script: Option<String>,
    pub multipart_group: Option<String>,
    pub multipart_role: MultipartRole,
    pub protected_while_parts_alive: bool,
    pub phase_index: u8,
    pub ai_turns_taken: u16,
    pub times_hit: u16,
    pub ai_counter: u16,
    pub last_attacker_party_idx: Option<usize>,
    pub rule_cooldowns: BTreeMap<usize, u16>,
    pub counter_cooldowns: BTreeMap<usize, u16>,
    pub ai_cycle_cursors: BTreeMap<usize, usize>,
    /// Original field-encounter slot index (`0..=7`) from `start_field_battle`, if any.
    pub field_slot: Option<u8>,
}

impl BattleCombatant {
    pub const fn is_alive(&self) -> bool {
        self.hp > 0
    }

    pub fn has_status(&self, status: StatusEffect) -> bool {
        self.statuses.contains_key(&status)
    }

    pub fn is_incapacitated(&self) -> bool {
        self.has_status(StatusEffect::Sleep) || self.has_status(StatusEffect::Stop)
    }

    pub fn is_locked(&self) -> bool {
        self.has_status(StatusEffect::Lock)
    }

    pub fn is_confused(&self) -> bool {
        self.has_status(StatusEffect::Chaos)
    }

    pub fn is_ready(&self) -> bool {
        self.hp > 0 && self.atb >= ATB_MAX && !self.is_incapacitated()
    }

    pub fn atb_fraction(&self) -> f32 {
        (f32::from(self.atb) / f32::from(ATB_MAX)).clamp(0.0, 1.0)
    }

    pub fn pos_px(&self) -> (f32, f32) {
        (
            self.x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
            self.y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32,
        )
    }

    pub fn pos_interpolated_px(&self, alpha: f32) -> (f32, f32) {
        let a = alpha.clamp(0.0, 1.0);
        let px = self.prev_x_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let py = self.prev_y_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let (cx, cy) = self.pos_px();
        (px + (cx - px) * a, py + (cy - py) * a)
    }
}
