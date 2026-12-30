use std::collections::BTreeMap;

use kit_runtime::HookId;
use pendulum_schema::{
    CharacterDef, CharacterStats, Element, ElementAffinity, EnemyAiAction, EnemyAiCondition,
    EnemyStatChange, EnemyStatOp, ItemDef, ItemKind, LevelGrowthTier, StatusEffect,
};

use crate::mod_runtime::{
    HOOK_BATTLE_DAMAGE, HOOK_BATTLE_TURN, HOOK_BATTLE_VICTORY, PendulumHookEvent,
    PendulumModRuntime, ProviderEvalOutcome,
};
use crate::rules::CompiledRules;
use crate::sim::{EquipmentLoadout, PartyVitals};
use crate::vfs::GameDatabase;

use super::BattleState;
use super::types::{BattleCombatant, BattleRewards};

/// Legacy quadratic EXP curve used when a pack does not define `CharacterDef::exp_to_next`.
pub(crate) fn exp_for_next_level(level: u8) -> u32 {
    20 * u32::from(level.max(1)).pow(2)
}

/// EXP required for `def` to gain the next level from `level`, preferring retail `exp_to_next`.
#[cfg(test)]
pub(crate) fn exp_for_next_level_for(def: Option<&CharacterDef>, level: u8) -> u32 {
    exp_for_next_level_for_rules(def, level, &CompiledRules::default())
}

/// EXP required for `def` to gain the next level from `level`, honoring any
/// mounted `progression.curve` provider or `progression.exp_for_next_level` rule override.
/// When a WASM provider faults/poisons, falls back straight to native vanilla EXP
/// (never silently executing a competing `kit-expr` rule formula).
pub(crate) fn exp_for_next_level_with_runtime(
    def: Option<&CharacterDef>,
    level: u8,
    rules: &CompiledRules,
    mod_runtime: Option<&PendulumModRuntime>,
) -> u32 {
    exp_for_next_level_with_runtime_mode(def, level, rules, mod_runtime, false)
}

/// Read-only observational variant of [`exp_for_next_level_with_runtime`] used
/// by UI snapshots and live oracle checkpoints so observational queries never
/// mutate gameplay WASM poison state.
pub(crate) fn exp_for_next_level_observational(
    def: Option<&CharacterDef>,
    level: u8,
    rules: &CompiledRules,
    mod_runtime: Option<&PendulumModRuntime>,
) -> u32 {
    exp_for_next_level_with_runtime_mode(def, level, rules, mod_runtime, true)
}

fn exp_for_next_level_with_runtime_mode(
    def: Option<&CharacterDef>,
    level: u8,
    rules: &CompiledRules,
    mod_runtime: Option<&PendulumModRuntime>,
    observational: bool,
) -> u32 {
    let table_exp = table_exp_for(def, level);
    if let Some(rt) = mod_runtime {
        let outcome = if observational {
            rt.progression_exp_provider_eval_observational(level, table_exp)
        } else {
            rt.progression_exp_provider_eval(level, table_exp)
        };
        match outcome {
            ProviderEvalOutcome::Value(req) => return req,
            ProviderEvalOutcome::Faulted => {
                return if table_exp > 0 {
                    table_exp
                } else {
                    exp_for_next_level(level)
                };
            }
            ProviderEvalOutcome::Absent => {}
        }
    }
    exp_for_next_level_for_rules(def, level, rules)
}

fn table_exp_for(def: Option<&CharacterDef>, level: u8) -> u32 {
    if let Some(def) = def
        && !def.exp_to_next.is_empty()
    {
        let idx = usize::from(level.saturating_sub(1));
        if let Some(&req) = def.exp_to_next.get(idx)
            && req > 0
        {
            return u32::from(req);
        }
        if let Some(&last) = def.exp_to_next.iter().rev().find(|&&v| v > 0) {
            return u32::from(last);
        }
    }
    0
}

/// EXP required for `def` to gain the next level from `level`, honoring any
/// pack `progression.exp_for_next_level` formula override.
pub(crate) fn exp_for_next_level_for_rules(
    def: Option<&CharacterDef>,
    level: u8,
    rules: &CompiledRules,
) -> u32 {
    let table_exp = table_exp_for(def, level);
    if rules.has_formula(crate::rules::SLOT_EXP_FOR_NEXT_LEVEL) {
        return rules.exp_for_next_level(level, table_exp);
    }
    if table_exp > 0 {
        table_exp
    } else {
        exp_for_next_level(level)
    }
}

/// Dispatches `battle.turn` for `actor_id`. Returns `true` if a `Before` hook
/// canceled the combatant's turn.
pub(crate) fn dispatch_battle_turn_hook(
    turn_counter: u32,
    actor_id: &str,
    mod_runtime: Option<&mut PendulumModRuntime>,
) -> bool {
    let Some(rt) = mod_runtime else {
        return false;
    };
    let Ok(hook_id) = HookId::new(HOOK_BATTLE_TURN) else {
        return false;
    };
    if !rt.has_hooks_for(&hook_id) {
        return false;
    }
    let mut event = PendulumHookEvent::BattleTurn {
        turn_counter,
        actor_id: actor_id.to_string(),
    };
    matches!(
        rt.dispatch_with_default(&hook_id, &mut event, |_| {}),
        Ok(outcome) if outcome.canceled
    )
}

/// Dispatches `battle.damage` for a computed `base_damage`, returning
/// `(final_damage, canceled)`.
pub(crate) fn dispatch_battle_damage_hook(
    attacker_id: &str,
    target_id: &str,
    base_damage: u32,
    mod_runtime: Option<&mut PendulumModRuntime>,
) -> (u32, bool) {
    let Some(rt) = mod_runtime else {
        return (base_damage, false);
    };
    let Ok(hook_id) = HookId::new(HOOK_BATTLE_DAMAGE) else {
        return (base_damage, false);
    };
    if !rt.has_hooks_for(&hook_id) {
        return (base_damage, false);
    }
    let mut event = PendulumHookEvent::BattleDamage {
        attacker_id: attacker_id.to_string(),
        target_id: target_id.to_string(),
        damage: base_damage,
    };
    match rt.dispatch_with_default(&hook_id, &mut event, |ev| {
        if let PendulumHookEvent::BattleDamage { damage, .. } = ev {
            *damage = (*damage).max(1);
        }
    }) {
        Ok(outcome) if outcome.canceled => (0, true),
        Ok(_) => {
            if let PendulumHookEvent::BattleDamage { damage, .. } = event {
                (damage.max(1), false)
            } else {
                (base_damage, false)
            }
        }
        Err(_) => (base_damage, false),
    }
}

/// Resolves raw physical strike damage through any registered `battle.damage_model`
/// provider, `CompiledRules` formulas, and `battle.damage` hooks.
/// Returns `(damage, canceled)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_physical_attack_damage_with_runtime(
    attacker_id: &str,
    target_id: &str,
    attacker_power: u16,
    target_defense: u16,
    is_crit: bool,
    crit_rate: u8,
    rules: &CompiledRules,
    mod_runtime: Option<&mut PendulumModRuntime>,
) -> (u32, bool) {
    let mut base_raw = match mod_runtime
        .as_deref()
        .map_or(ProviderEvalOutcome::Absent, |rt| {
            rt.battle_damage_provider_eval(attacker_power, target_defense)
        }) {
        ProviderEvalOutcome::Value(v) => v,
        // Faulted/poisoned WASM falls straight back to native compiled Rust
        // vanilla damage without falling through to a competing `kit-expr` rule.
        ProviderEvalOutcome::Faulted => {
            crate::battle::physical_attack_raw_damage(attacker_power, target_defense)
        }
        ProviderEvalOutcome::Absent => rules.physical_damage(attacker_power, target_defense),
    };
    if is_crit {
        base_raw = rules.crit_damage(base_raw, attacker_power, crit_rate);
    }
    dispatch_battle_damage_hook(attacker_id, target_id, base_raw, mod_runtime)
}

/// Resolves enemy `Attack` damage through `battle.damage_model` (for physical
/// strikes when registered) and `battle.damage` hooks. Returns `(damage, canceled)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_enemy_attack_damage_with_runtime(
    attacker_id: &str,
    attacker_power: u16,
    power_pct: u16,
    element: Element,
    target_id: &str,
    target_defense: u16,
    target_magic_defense: u16,
    mod_runtime: Option<&mut PendulumModRuntime>,
) -> (u32, bool) {
    let raw = if element == Element::Physical {
        match mod_runtime
            .as_deref()
            .map_or(ProviderEvalOutcome::Absent, |rt| {
                rt.battle_damage_provider_eval(attacker_power, target_defense)
            }) {
            ProviderEvalOutcome::Value(provider_dmg) => {
                (provider_dmg.saturating_mul(u32::from(power_pct)) / 100).max(1)
            }
            ProviderEvalOutcome::Faulted | ProviderEvalOutcome::Absent => {
                let base = u32::from(attacker_power) * 2 * u32::from(power_pct) / 100;
                let mit = 256u32.saturating_sub(u32::from(target_defense).min(255));
                ((base.saturating_mul(mit)) >> 8).max(1)
            }
        }
    } else {
        let base = u32::from(attacker_power) * 2 * u32::from(power_pct) / 100;
        let mit = 100u32.saturating_sub(u32::from(target_magic_defense).min(99));
        ((base.saturating_mul(mit)) / 100).max(1)
    };
    dispatch_battle_damage_hook(attacker_id, target_id, raw, mod_runtime)
}

/// Evaluates any registered `battle.ai_policy` provider or pack `ai.policy` rule table
/// for an enemy taking its turn.
pub(crate) fn resolve_enemy_ai_policy_override(
    enemy: &BattleCombatant,
    enemies: &[BattleCombatant],
    party: &[BattleCombatant],
    db: &GameDatabase,
    mod_runtime: Option<&PendulumModRuntime>,
) -> Option<EnemyAiAction> {
    let hp_pct = (u64::from(enemy.hp) * 100 / u64::from(enemy.max_hp.max(1))) as u32;
    if let Some(tag) =
        mod_runtime.and_then(|rt| rt.ai_policy_override(hp_pct, u32::from(enemy.ai_turns_taken)))
        && let Some(action) = crate::rules::parse_ai_policy_tag(&tag, db)
    {
        return Some(action);
    }
    if !db.rules.has_rule_table(crate::rules::RULE_TABLE_AI_POLICY) {
        return None;
    }
    let alive_allies = enemies.iter().filter(|e| e.is_alive()).count();
    let alive_party = party.iter().filter(|p| p.is_alive()).count();
    db.rules
        .eval_ai_policy(
            hp_pct,
            u32::from(enemy.ai_turns_taken),
            u32::from(enemy.times_hit),
            alive_allies,
            alive_party,
            !enemy.statuses.is_empty(),
        )
        .and_then(|tag| crate::rules::parse_ai_policy_tag(&tag, db))
}

impl BattleState {
    pub(super) fn compute_rewards_with_runtime(
        &self,
        db: &GameDatabase,
        mut mod_runtime: Option<&mut PendulumModRuntime>,
    ) -> BattleRewards {
        let mut exp = self.banked_exp;
        let mut gold = self.banked_gold;
        let mut tech_points = self.banked_tp;
        let mut items = self.banked_drops.clone();
        for enemy in &self.enemies {
            exp = exp.saturating_add(enemy.exp_reward);
            gold = gold.saturating_add(enemy.gold_reward);
            tech_points = tech_points.saturating_add(enemy.tp_reward);
            if let Some(item) = &enemy.drop_item {
                items.push(item.clone());
            }
        }
        if let Some(rt) = mod_runtime.as_deref_mut()
            && let Ok(hook_id) = HookId::new(HOOK_BATTLE_VICTORY)
            && rt.has_hooks_for(&hook_id)
        {
            let mut event = PendulumHookEvent::BattleVictory { exp, gold };
            if let Ok(outcome) = rt.dispatch_with_default(&hook_id, &mut event, |_| {}) {
                if outcome.canceled {
                    exp = 0;
                    gold = 0;
                    tech_points = 0;
                    items.clear();
                } else if let PendulumHookEvent::BattleVictory {
                    exp: resolved_exp,
                    gold: resolved_gold,
                } = event
                {
                    exp = resolved_exp;
                    gold = resolved_gold;
                }
            }
        }
        let mut level_ups = Vec::new();
        let mut learned_techs = Vec::new();
        for member in &self.party {
            let def = db.characters.get(&member.def_id);
            let max_level = max_level_for(def);
            let mut lvl = member.level.max(1);
            let mut total_exp = member.exp.saturating_add(exp);
            let mut gained = false;
            while lvl < max_level {
                let req =
                    exp_for_next_level_with_runtime(def, lvl, &db.rules, mod_runtime.as_deref());
                if total_exp < req {
                    break;
                }
                total_exp -= req;
                lvl += 1;
                gained = true;
            }
            if gained {
                level_ups.push((member.name.clone(), lvl));
            }
            if let Some(def) = def {
                let new_tp = member.tech_points.saturating_add(tech_points);
                for entry in &def.learnable_techs {
                    if member.tech_points < entry.tp_required
                        && new_tp >= entry.tp_required
                        && let Some(tech) = db.techs.get(&entry.tech_id)
                    {
                        learned_techs.push((member.name.clone(), tech.name.clone()));
                    }
                }
            }
        }
        BattleRewards {
            exp,
            gold,
            tech_points,
            items,
            level_ups,
            learned_techs,
        }
    }
}

pub(super) fn first_matching(
    list: &[BattleCombatant],
    predicate: impl Fn(&BattleCombatant) -> bool,
) -> Option<usize> {
    list.iter().position(predicate)
}

pub(super) fn first_alive(list: &[BattleCombatant]) -> Option<usize> {
    first_matching(list, BattleCombatant::is_alive)
}

pub(super) fn step_wrap(curr: usize, len: usize, delta: i8) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        (curr + len - 1) % len
    } else if delta > 0 {
        (curr + 1) % len
    } else {
        curr
    }
}

pub(super) fn step_matching(
    list: &[BattleCombatant],
    current: usize,
    delta: i8,
    predicate: impl Fn(&BattleCombatant) -> bool,
) -> Option<usize> {
    if list.is_empty() {
        return None;
    }
    let len = list.len();
    for step in 1..=len {
        let candidate = if delta < 0 {
            (current + len - (step % len)) % len
        } else {
            (current + step) % len
        };
        if predicate(&list[candidate]) {
            return Some(candidate);
        }
    }
    None
}

pub(super) fn step_alive(list: &[BattleCombatant], current: usize, delta: i8) -> Option<usize> {
    step_matching(list, current, delta, BattleCombatant::is_alive)
}

pub(super) fn decrement_cooldowns(cooldowns: &mut BTreeMap<usize, u16>) {
    cooldowns.retain(|_, turns| {
        *turns = turns.saturating_sub(1);
        *turns > 0
    });
}

pub(super) fn condition_requires_on_defeated(condition: &EnemyAiCondition, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    match condition {
        EnemyAiCondition::OnDefeated => true,
        EnemyAiCondition::AllOf { conditions } => conditions
            .iter()
            .any(|child| condition_requires_on_defeated(child, depth + 1)),
        _ => false,
    }
}

pub(super) fn deterministic_ai_roll(seed_a: u32, seed_b: usize, seed_c: u16, salt: usize) -> u32 {
    let mut x = u64::from(seed_a)
        ^ (seed_b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(seed_c).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (salt as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 32) as u32
}

fn apply_stat_op(stat: &mut u16, op: EnemyStatOp, value: u16) {
    *stat = match op {
        EnemyStatOp::Set => value,
        EnemyStatOp::Add => stat.saturating_add(value),
        EnemyStatOp::Sub => stat.saturating_sub(value),
    };
}

pub(super) fn apply_enemy_stat_change(target: &mut BattleCombatant, change: EnemyStatChange) {
    match change {
        EnemyStatChange::Stamina { op, value } => apply_stat_op(&mut target.stamina, op, value),
        EnemyStatChange::Power { op, value } => apply_stat_op(&mut target.power, op, value),
        EnemyStatChange::Speed { op, value } => apply_stat_op(&mut target.speed, op, value),
        EnemyStatChange::Magic { op, value } => apply_stat_op(&mut target.magic, op, value),
        EnemyStatChange::Hit { op, value } => apply_stat_op(&mut target.hit, op, value),
        EnemyStatChange::Evade { op, value } => apply_stat_op(&mut target.evade, op, value),
        EnemyStatChange::Defense { op, value } => {
            apply_stat_op(&mut target.defense, op, value);
            target.defense = target.defense.min(255);
        }
        EnemyStatChange::MagicDefense { op, value } => {
            apply_stat_op(&mut target.magic_defense, op, value);
            target.magic_defense = target.magic_defense.min(255);
        }
        EnemyStatChange::ElementAffinity { element, affinity } => {
            if affinity == ElementAffinity::Normal {
                target.elemental_affinities.remove(&element);
            } else {
                target.elemental_affinities.insert(element, affinity);
            }
        }
    }
}

/// Maximum reachable level for `def` (`99` when using a retail EXP table, otherwise `u8::MAX`).
pub(crate) fn max_level_for(def: Option<&CharacterDef>) -> u8 {
    if def.is_some_and(|d| !d.exp_to_next.is_empty()) {
        99
    } else {
        u8::MAX
    }
}

fn tier_gain_for_level(tiers: &[LevelGrowthTier], next_level: u8) -> u32 {
    for tier in tiers {
        if next_level <= tier.max_level {
            return u32::from(tier.gain);
        }
    }
    tiers.last().map_or(0, |t| u32::from(t.gain))
}

fn grow_stat(base: u16, ups: u32, rate: u8) -> u16 {
    let gain = ((ups.saturating_mul(u32::from(rate))) / 100).min(u32::from(u16::MAX)) as u16;
    let cap = base.max(99);
    base.saturating_add(gain).min(cap)
}

/// Computes base character stats at `level`, honoring `def.level` as the starting baseline and
/// applying per-character retail growth curves when `def.growth` is defined.
pub(crate) fn scaled_character_stats(def: &CharacterDef, level: u8) -> CharacterStats {
    let base = def.base_stats;
    let base_level = def.level.max(1);
    let ups = level.saturating_sub(base_level);

    if let Some(growth) = &def.growth {
        let mut hp = base.hp;
        let mut mp = base.mp;
        let hp_cap = base.hp.max(999);
        let mp_cap = base.mp.max(99);
        for next_lvl in base_level.saturating_add(1)..=level {
            hp = hp
                .saturating_add(tier_gain_for_level(&growth.hp_tiers, next_lvl))
                .min(hp_cap);
            mp = mp
                .saturating_add(tier_gain_for_level(&growth.mp_tiers, next_lvl) as u16)
                .min(mp_cap);
        }
        let ups_u32 = u32::from(ups);
        CharacterStats {
            hp,
            mp,
            power: grow_stat(base.power, ups_u32, growth.power_rate),
            speed: grow_stat(base.speed, ups_u32, growth.speed_rate),
            magic: grow_stat(base.magic, ups_u32, growth.magic_rate),
            defense: grow_stat(base.defense, ups_u32, growth.defense_rate),
            magic_defense: grow_stat(base.magic_defense, ups_u32, growth.magic_defense_rate),
        }
    } else {
        CharacterStats {
            hp: base.hp + u32::from(ups) * 18,
            mp: base.mp + u16::from(ups) * 4,
            power: base.power + u16::from(ups) * 3,
            speed: base.speed + u16::from(ups),
            magic: base.magic + u16::from(ups) * 3,
            defense: base.defense + u16::from(ups) * 2,
            magic_defense: base.magic_defense + u16::from(ups) * 2,
        }
    }
}

/// Computes scaled combat vitals for a party character at their saved level.
pub(crate) fn compute_party_vitals(
    def: &CharacterDef,
    existing: Option<&PartyVitals>,
) -> PartyVitals {
    let default_level = def.level.max(1);
    let level = existing.map_or(default_level, |v| v.level.max(1));
    let scaled = scaled_character_stats(def, level);
    let max_hp = scaled.hp;
    let max_mp = scaled.mp;

    match existing {
        Some(v) => PartyVitals {
            level,
            hp: v.hp.min(max_hp),
            max_hp,
            mp: v.mp.min(max_mp),
            max_mp,
            exp: v.exp,
            tech_points: v.tech_points,
        },
        None => PartyVitals {
            level,
            hp: max_hp,
            max_hp,
            mp: max_mp,
            max_mp,
            exp: 0,
            tech_points: 0,
        },
    }
}

pub(crate) fn tech_heal_amount_with_rules(
    power: u16,
    caster_magic: u16,
    rules: &CompiledRules,
) -> u32 {
    rules.tech_heal(power, caster_magic)
}

/// Computes effective combat stats after applying level growth and equipped items.
pub fn effective_character_stats(
    def: &CharacterDef,
    level: u8,
    loadout: Option<&EquipmentLoadout>,
    items: &BTreeMap<String, ItemDef>,
) -> CharacterStats {
    let scaled = scaled_character_stats(def, level);
    let Some(loadout) = loadout else {
        return scaled;
    };

    let mut power = i32::from(scaled.power);
    let mut speed = i32::from(scaled.speed);
    let mut magic = i32::from(scaled.magic);
    let mut defense = i32::from(scaled.defense);
    let mut magic_defense = i32::from(scaled.magic_defense);

    for item_id in loadout.iter_ids() {
        let Some(item) = items.get(item_id) else {
            continue;
        };
        match item.kind {
            ItemKind::Weapon => power += i32::from(item.power),
            ItemKind::Armor | ItemKind::Helm => defense += i32::from(item.power),
            ItemKind::Accessory => magic_defense += i32::from(item.power),
            ItemKind::Consumable | ItemKind::KeyItem => continue,
        }
        power += i32::from(item.power_bonus);
        speed += i32::from(item.speed_bonus);
        magic += i32::from(item.magic_bonus);
        defense += i32::from(item.defense_bonus);
        magic_defense += i32::from(item.magic_defense_bonus);
    }

    let clamp_stat = |v: i32| v.clamp(1, i32::from(u16::MAX)) as u16;
    CharacterStats {
        hp: scaled.hp,
        mp: scaled.mp,
        power: clamp_stat(power),
        speed: clamp_stat(speed),
        magic: clamp_stat(magic),
        defense: clamp_stat(defense),
        magic_defense: clamp_stat(magic_defense),
    }
}

/// Computes effective `(hit, evade, crit_rate)` after level growth and equipped items.
pub(crate) fn effective_combat_precision(
    def: &CharacterDef,
    level: u8,
    loadout: Option<&EquipmentLoadout>,
    items: &BTreeMap<String, ItemDef>,
) -> (u16, u16, u8) {
    let base_level = def.level.max(1);
    let ups = u32::from(level.saturating_sub(base_level));
    let (mut hit, mut evade) = if let Some(growth) = &def.growth {
        (
            i32::from(grow_stat(def.hit, ups, growth.hit_rate)),
            i32::from(grow_stat(def.evade, ups, growth.evade_rate)),
        )
    } else {
        (i32::from(def.hit), i32::from(def.evade))
    };
    let mut crit_rate = 0u8;

    if let Some(loadout) = loadout {
        for item_id in loadout.iter_ids() {
            let Some(item) = items.get(item_id) else {
                continue;
            };
            if matches!(item.kind, ItemKind::Consumable | ItemKind::KeyItem) {
                continue;
            }
            hit += i32::from(item.hit_bonus);
            evade += i32::from(item.evade_bonus);
            if item.kind == ItemKind::Weapon && item.crit_rate > 0 {
                crit_rate = crit_rate.max(item.crit_rate.min(100));
            }
        }
    }

    (
        hit.clamp(0, i32::from(u16::MAX)) as u16,
        evade.clamp(0, i32::from(u16::MAX)) as u16,
        crit_rate,
    )
}

const fn affinity_protection_rank(aff: ElementAffinity) -> u8 {
    match aff {
        ElementAffinity::Weak => 0,
        ElementAffinity::Normal => 1,
        ElementAffinity::Resist => 2,
        ElementAffinity::Immune => 3,
        ElementAffinity::Absorb => 4,
    }
}

/// Aggregates passive elemental affinities, status immunities, and battle-start auto-statuses
/// from a character's equipped weapon, armor, helm, and accessory.
pub(crate) fn collect_equipment_passives(
    loadout: Option<&EquipmentLoadout>,
    items: &BTreeMap<String, ItemDef>,
) -> (
    BTreeMap<Element, ElementAffinity>,
    Vec<StatusEffect>,
    BTreeMap<StatusEffect, u16>,
) {
    let mut affinities: BTreeMap<Element, ElementAffinity> = BTreeMap::new();
    let mut immunities: Vec<StatusEffect> = Vec::new();
    let mut auto_statuses: BTreeMap<StatusEffect, u16> = BTreeMap::new();

    let Some(loadout) = loadout else {
        return (affinities, immunities, auto_statuses);
    };

    for item_id in loadout.iter_ids() {
        let Some(item) = items.get(item_id) else {
            continue;
        };
        if matches!(item.kind, ItemKind::Consumable | ItemKind::KeyItem) {
            continue;
        }
        for (&elem, &aff) in &item.elemental_affinities {
            affinities
                .entry(elem)
                .and_modify(|existing| {
                    if affinity_protection_rank(aff) > affinity_protection_rank(*existing) {
                        *existing = aff;
                    }
                })
                .or_insert(aff);
        }
        for &status in &item.status_immunities {
            if !immunities.contains(&status) {
                immunities.push(status);
            }
        }
        for &status in &item.auto_statuses {
            auto_statuses.insert(status, 6000);
        }
    }

    (affinities, immunities, auto_statuses)
}

#[cfg(test)]
impl BattleState {
    pub(super) fn execute_party_enemy_action(
        &mut self,
        party_idx: usize,
        action: super::types::PendingPartyAction,
        target_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        self.execute_party_enemy_action_with_runtime(
            party_idx, action, target_idx, db, queued_sfx, None,
        );
    }

    pub(super) fn execute_enemy_turn(
        &mut self,
        enemy_idx: usize,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        self.execute_enemy_turn_with_runtime(enemy_idx, db, queued_sfx, None);
    }

    pub(super) fn compute_rewards(&self, db: &GameDatabase) -> BattleRewards {
        self.compute_rewards_with_runtime(db, None)
    }

    pub(super) fn trigger_enemy_counter(
        &mut self,
        enemy_idx: usize,
        hit_element: Element,
        hit_tech_id: Option<&str>,
        defeated: bool,
        db: &GameDatabase,
        queued_sfx: &mut Vec<String>,
    ) {
        self.trigger_enemy_counter_with_runtime(
            enemy_idx,
            hit_element,
            hit_tech_id,
            defeated,
            db,
            queued_sfx,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use pendulum_schema::CharacterGrowth;

    use super::*;

    fn sample_hero(
        level: u8,
        growth: Option<CharacterGrowth>,
        exp_to_next: Vec<u16>,
    ) -> CharacterDef {
        CharacterDef {
            name: "Vanguard".to_string(),
            sprite: "pc_0".to_string(),
            portrait: None,
            level,
            base_stats: CharacterStats {
                hp: 70,
                mp: 8,
                power: 5,
                speed: 12,
                magic: 5,
                defense: 8,
                magic_defense: 2,
            },
            hit: 8,
            evade: 8,
            starting_techs: Vec::new(),
            learnable_techs: Vec::new(),
            starting_equipment: Vec::new(),
            growth,
            exp_to_next,
        }
    }

    #[test]
    fn high_starting_level_does_not_double_scale_stats() {
        let late_joiner = sample_hero(37, None, Vec::new());
        let vitals = compute_party_vitals(&late_joiner, None);
        assert_eq!(vitals.level, 37);
        assert_eq!(vitals.max_hp, 70);
        assert_eq!(vitals.max_mp, 8);
        let stats = scaled_character_stats(&late_joiner, 37);
        assert_eq!(stats, late_joiner.base_stats);

        let next = scaled_character_stats(&late_joiner, 38);
        assert_eq!(next.hp, 88);
        assert_eq!(next.power, 8);
    }

    #[test]
    fn per_character_growth_tiers_rates_and_caps_match_retail_progression() {
        let growth = CharacterGrowth {
            hp_tiers: vec![
                LevelGrowthTier {
                    max_level: 10,
                    gain: 13,
                },
                LevelGrowthTier {
                    max_level: 99,
                    gain: 21,
                },
            ],
            mp_tiers: vec![
                LevelGrowthTier {
                    max_level: 34,
                    gain: 2,
                },
                LevelGrowthTier {
                    max_level: 99,
                    gain: 1,
                },
            ],
            power_rate: 133,
            defense_rate: 128,
            speed_rate: 0,
            hit_rate: 100,
            evade_rate: 50,
            magic_rate: 50,
            magic_defense_rate: 50,
        };
        let hero = sample_hero(1, Some(growth), vec![20, 40, 70]);

        // Level 1 -> Level 11: 9 levels in tier 1 (+13 HP) + 1 level in tier 2 (+21 HP) = +138 HP -> 208.
        let lv11 = scaled_character_stats(&hero, 11);
        assert_eq!(lv11.hp, 70 + 9 * 13 + 21);
        assert_eq!(lv11.mp, 8 + 10 * 2);
        assert_eq!(lv11.power, 5 + (10 * 133) / 100);
        assert_eq!(lv11.defense, 8 + (10 * 128) / 100);
        assert_eq!(lv11.speed, 12); // speed_rate == 0 keeps base speed constant
        assert_eq!(lv11.magic, 5 + (10 * 50) / 100);
        assert_eq!(lv11.magic_defense, 2 + (10 * 50) / 100);

        // Level 99 caps at 999 HP, 99 MP, and 99 base stats.
        let lv99 = scaled_character_stats(&hero, 99);
        assert_eq!(lv99.hp, 999);
        assert_eq!(lv99.mp, 99);
        assert_eq!(lv99.power, 99);
        assert_eq!(lv99.defense, 99);
        assert_eq!(lv99.speed, 12);

        // Retail EXP curve lookup and level cap.
        assert_eq!(exp_for_next_level_for(Some(&hero), 1), 20);
        assert_eq!(exp_for_next_level_for(Some(&hero), 2), 40);
        assert_eq!(exp_for_next_level_for(Some(&hero), 3), 70);
        assert_eq!(max_level_for(Some(&hero)), 99);
        assert_eq!(max_level_for(None), u8::MAX);
    }

    #[test]
    fn equipment_power_bonus_hit_evade_and_crit_apply_cleanly() {
        let hero = sample_hero(
            1,
            Some(CharacterGrowth {
                hit_rate: 100,
                evade_rate: 50,
                ..CharacterGrowth::default()
            }),
            Vec::new(),
        );
        let mut items = BTreeMap::new();
        items.insert(
            "w1".to_string(),
            ItemDef {
                name: "Blade".to_string(),
                kind: ItemKind::Weapon,
                power: 15,
                crit_rate: 20,
                hit_bonus: 4,
                ..ItemDef::default()
            },
        );
        items.insert(
            "a1".to_string(),
            ItemDef {
                name: "Crest".to_string(),
                kind: ItemKind::Accessory,
                power: 0,
                power_bonus: 10,
                evade_bonus: 6,
                ..ItemDef::default()
            },
        );
        let loadout = EquipmentLoadout {
            weapon: Some("w1".to_string()),
            accessory: Some("a1".to_string()),
            ..EquipmentLoadout::default()
        };

        let stats = effective_character_stats(&hero, 5, Some(&loadout), &items);
        assert_eq!(stats.power, 5 + 15 + 10);
        assert_eq!(stats.magic_defense, 2); // accessory power=0 does not inflate magic_defense

        let (hit, evade, crit) = effective_combat_precision(&hero, 5, Some(&loadout), &items);
        assert_eq!(hit, 8 + 4 + 4);
        assert_eq!(evade, 8 + 2 + 6);
        assert_eq!(crit, 20);
    }
}
