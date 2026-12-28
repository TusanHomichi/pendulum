use pendulum_schema::{Element, ElementAffinity, StatusEffect};

use crate::rules::CompiledRules;

use super::types::{BattleCombatant, DamagePopup, POPUP_MAX_TICKS, PopupKind};

pub const SLEEP_TICKS: u16 = 480;
pub const STOP_TICKS: u16 = 360;
pub const SLOW_TICKS: u16 = 600;
pub const HASTE_TICKS: u16 = 600;
pub const BLIND_TICKS: u16 = 540;
pub const PROTECT_TICKS: u16 = 720;
pub const BARRIER_TICKS: u16 = 720;
pub const CHAOS_TICKS: u16 = 420;
pub const LOCK_TICKS: u16 = 480;
pub const POISON_TICKS: u16 = u16::MAX;
pub const POISON_PERIOD_TICKS: u16 = 120;

/// Compact 3-character HUD badge for an active combat status effect.
pub const fn status_short_label(status: StatusEffect) -> &'static str {
    match status {
        StatusEffect::Poison => "PSN",
        StatusEffect::Sleep => "SLP",
        StatusEffect::Stop => "STP",
        StatusEffect::Slow => "SLW",
        StatusEffect::Haste => "HST",
        StatusEffect::Blind => "BLD",
        StatusEffect::Protect => "PRT",
        StatusEffect::Barrier => "BAR",
        StatusEffect::Chaos => "CHS",
        StatusEffect::Lock => "LCK",
    }
}

pub const fn default_duration(status: StatusEffect) -> u16 {
    match status {
        StatusEffect::Poison => POISON_TICKS,
        StatusEffect::Sleep => SLEEP_TICKS,
        StatusEffect::Stop => STOP_TICKS,
        StatusEffect::Slow => SLOW_TICKS,
        StatusEffect::Haste => HASTE_TICKS,
        StatusEffect::Blind => BLIND_TICKS,
        StatusEffect::Protect => PROTECT_TICKS,
        StatusEffect::Barrier => BARRIER_TICKS,
        StatusEffect::Chaos => CHAOS_TICKS,
        StatusEffect::Lock => LOCK_TICKS,
    }
}

/// Applies `status` unless `target` is defeated or immune.
///
/// Enforces mutual exclusion between `Slow` and `Haste`, returning `true` when
/// newly applied or when an existing finite duration was refreshed.
pub fn apply_status(target: &mut BattleCombatant, status: StatusEffect) -> bool {
    if !target.is_alive() || target.status_immunities.contains(&status) {
        return false;
    }
    match status {
        StatusEffect::Slow => {
            target.statuses.remove(&StatusEffect::Haste);
        }
        StatusEffect::Haste => {
            target.statuses.remove(&StatusEffect::Slow);
        }
        StatusEffect::Poison if !target.has_status(StatusEffect::Poison) => {
            target.poison_tick_accum = 0;
        }
        _ => {}
    }
    let dur = default_duration(status);
    let prev = target.statuses.insert(status, dur);
    prev != Some(dur)
}

/// Removes any active statuses matching `list`, returning those actually cured.
pub fn cure_statuses(target: &mut BattleCombatant, list: &[StatusEffect]) -> Vec<StatusEffect> {
    let mut cured = Vec::new();
    for &status in list {
        if target.statuses.remove(&status).is_some() {
            if status == StatusEffect::Poison {
                target.poison_tick_accum = 0;
            }
            cured.push(status);
        }
    }
    cured
}

/// Clears all statuses and poison progress on defeat or revival.
pub fn clear_all_statuses(target: &mut BattleCombatant) {
    target.statuses.clear();
    target.poison_tick_accum = 0;
}

/// Per-tick ATB increment honoring Sleep/Stop freeze and Slow/Haste speed modifiers.
pub fn atb_increment_for(combatant: &BattleCombatant) -> u16 {
    atb_increment_for_rules(combatant, &CompiledRules::default())
}

/// Per-tick ATB increment honoring optional pack `battle.atb_increment` formula overrides.
pub fn atb_increment_for_rules(combatant: &BattleCombatant, rules: &CompiledRules) -> u16 {
    if !combatant.is_alive() || combatant.is_incapacitated() {
        return 0;
    }
    rules.atb_increment(
        combatant.speed,
        combatant.has_status(StatusEffect::Slow),
        combatant.has_status(StatusEffect::Haste),
    )
}

/// Advances finite status durations and periodic Poison drain for one 60Hz tick.
pub fn tick_combatant_statuses(combatant: &mut BattleCombatant, popups: &mut Vec<DamagePopup>) {
    if !combatant.is_alive() {
        return;
    }
    combatant.statuses.retain(|_, ticks| {
        if *ticks == u16::MAX {
            return true;
        }
        *ticks = ticks.saturating_sub(1);
        *ticks > 0
    });

    if combatant.has_status(StatusEffect::Poison) {
        combatant.poison_tick_accum = combatant.poison_tick_accum.saturating_add(1);
        if combatant.poison_tick_accum >= POISON_PERIOD_TICKS {
            combatant.poison_tick_accum = 0;
            let dot = (combatant.max_hp / 16).max(1);
            let next_hp = combatant.hp.saturating_sub(dot).max(1);
            let drained = combatant.hp.saturating_sub(next_hp);
            combatant.hp = next_hp;
            if drained > 0 {
                popups.push(DamagePopup {
                    value: drained,
                    kind: PopupKind::Damage,
                    x_subpx: combatant.x_subpx,
                    y_subpx: combatant.y_subpx,
                    age_ticks: 0,
                    max_ticks: POPUP_MAX_TICKS,
                });
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementalOutcome {
    Damage(u32),
    Immune,
    Absorb(u32),
}

/// Resolves elemental affinity, Protect/Barrier halving, and multi-part Core protection.
pub fn resolve_elemental_damage(
    raw_damage: u32,
    element: Element,
    target: &BattleCombatant,
    core_protected: bool,
) -> ElementalOutcome {
    resolve_elemental_damage_with_rules(
        raw_damage,
        element,
        target,
        core_protected,
        &CompiledRules::default(),
    )
}

/// Resolves elemental affinity and defensive modifiers, honoring any pack
/// `battle.elemental_modifier_pct` rule table override while staying bit-exact
/// with compiled Rust defaults when unoverridden.
pub fn resolve_elemental_damage_with_rules(
    raw_damage: u32,
    element: Element,
    target: &BattleCombatant,
    core_protected: bool,
    rules: &CompiledRules,
) -> ElementalOutcome {
    let affinity = target
        .elemental_affinities
        .get(&element)
        .copied()
        .unwrap_or(ElementAffinity::Normal);
    if let Some(pct) = rules.eval_elemental_modifier_pct(
        affinity,
        target.has_status(StatusEffect::Protect),
        target.has_status(StatusEffect::Barrier),
        element == Element::Physical,
        core_protected,
    ) {
        if pct == 0 {
            return ElementalOutcome::Immune;
        }
        if pct < 0 {
            let scaled = (u64::from(raw_damage.max(1)).saturating_mul(pct.unsigned_abs()) / 100)
                .clamp(1, u64::from(u32::MAX)) as u32;
            return ElementalOutcome::Absorb(scaled);
        }
        let scaled = (u64::from(raw_damage.max(1)).saturating_mul(pct as u64) / 100)
            .clamp(1, u64::from(u32::MAX)) as u32;
        return ElementalOutcome::Damage(scaled);
    }
    let mut dmg = match affinity {
        ElementAffinity::Immune => return ElementalOutcome::Immune,
        ElementAffinity::Absorb => return ElementalOutcome::Absorb(raw_damage.max(1)),
        ElementAffinity::Weak => raw_damage.max(1).saturating_mul(2),
        ElementAffinity::Resist => (raw_damage.max(1) / 2).max(1),
        ElementAffinity::Normal => raw_damage.max(1),
    };
    if element == Element::Physical && target.has_status(StatusEffect::Protect) {
        dmg = (dmg / 2).max(1);
    }
    if element != Element::Physical && target.has_status(StatusEffect::Barrier) {
        dmg = (dmg / 2).max(1);
    }
    if core_protected {
        dmg = (dmg / 2).max(1);
    }
    ElementalOutcome::Damage(dmg.max(1))
}

/// Deterministic Blind miss rule on physical attacks.
pub fn is_blind_miss(attacker: &BattleCombatant, element: Element, turn_counter: u32) -> bool {
    attacker.has_status(StatusEffect::Blind)
        && element == Element::Physical
        && !turn_counter.is_multiple_of(2)
}

/// Physical hits snap targets out of Sleep and Chaos.
pub fn on_physical_hit_wake(target: &mut BattleCombatant) {
    target.statuses.remove(&StatusEffect::Sleep);
    target.statuses.remove(&StatusEffect::Chaos);
}

/// Shared hit pipeline handling Blind misses, elemental affinities, protections, popups, and status infliction.
#[allow(clippy::too_many_arguments)]
pub fn apply_offensive_hit(
    target: &mut BattleCombatant,
    core_protected: bool,
    raw_damage: u32,
    element: Element,
    inflicts_status: &[StatusEffect],
    blind_miss: bool,
    popups: &mut Vec<DamagePopup>,
    queued_sfx: &mut Vec<String>,
) -> bool {
    apply_offensive_hit_with_rules(
        target,
        core_protected,
        raw_damage,
        element,
        inflicts_status,
        blind_miss,
        &CompiledRules::default(),
        popups,
        queued_sfx,
    )
}

/// Shared hit pipeline with optional pack rule overrides.
#[allow(clippy::too_many_arguments)]
pub fn apply_offensive_hit_with_rules(
    target: &mut BattleCombatant,
    core_protected: bool,
    raw_damage: u32,
    element: Element,
    inflicts_status: &[StatusEffect],
    blind_miss: bool,
    rules: &CompiledRules,
    popups: &mut Vec<DamagePopup>,
    queued_sfx: &mut Vec<String>,
) -> bool {
    if !target.is_alive() {
        return false;
    }
    if blind_miss {
        popups.push(DamagePopup {
            value: 0,
            kind: PopupKind::Miss,
            x_subpx: target.x_subpx,
            y_subpx: target.y_subpx,
            age_ticks: 0,
            max_ticks: POPUP_MAX_TICKS,
        });
        return false;
    }

    match resolve_elemental_damage_with_rules(raw_damage, element, target, core_protected, rules) {
        ElementalOutcome::Immune => {
            popups.push(DamagePopup {
                value: 0,
                kind: PopupKind::Immune,
                x_subpx: target.x_subpx,
                y_subpx: target.y_subpx,
                age_ticks: 0,
                max_ticks: POPUP_MAX_TICKS,
            });
            false
        }
        ElementalOutcome::Absorb(amount) => {
            let gained = (target.hp.saturating_add(amount)).min(target.max_hp) - target.hp;
            target.hp = target.hp.saturating_add(gained);
            popups.push(DamagePopup {
                value: gained,
                kind: PopupKind::Heal,
                x_subpx: target.x_subpx,
                y_subpx: target.y_subpx,
                age_ticks: 0,
                max_ticks: POPUP_MAX_TICKS,
            });
            queued_sfx.push("sfx.heal".to_string());
            false
        }
        ElementalOutcome::Damage(dmg) => {
            target.hp = target.hp.saturating_sub(dmg);
            if target.hp == 0 {
                target.atb = 0;
                clear_all_statuses(target);
            } else if element == Element::Physical {
                on_physical_hit_wake(target);
            }
            popups.push(DamagePopup {
                value: dmg,
                kind: PopupKind::Damage,
                x_subpx: target.x_subpx,
                y_subpx: target.y_subpx,
                age_ticks: 0,
                max_ticks: POPUP_MAX_TICKS,
            });
            if target.is_alive() {
                for &status in inflicts_status {
                    if apply_status(target, status) {
                        popups.push(DamagePopup {
                            value: 0,
                            kind: PopupKind::Status(status_short_label(status).to_string()),
                            x_subpx: target.x_subpx,
                            y_subpx: target.y_subpx,
                            age_ticks: 0,
                            max_ticks: POPUP_MAX_TICKS,
                        });
                    }
                }
            }
            true
        }
    }
}
