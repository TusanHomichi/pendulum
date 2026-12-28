use std::collections::BTreeMap;

use pendulum_schema::{
    CharacterDef, CharacterStats, Element, ElementAffinity, ItemDef, ItemKind, LevelGrowthTier,
    StatusEffect,
};

use crate::rules::CompiledRules;
use crate::sim::{EquipmentLoadout, PartyVitals};

/// Legacy quadratic EXP curve used when a pack does not define `CharacterDef::exp_to_next`.
pub(crate) fn exp_for_next_level(level: u8) -> u32 {
    20 * u32::from(level.max(1)).pow(2)
}

/// EXP required for `def` to gain the next level from `level`, preferring retail `exp_to_next`.
pub(crate) fn exp_for_next_level_for(def: Option<&CharacterDef>, level: u8) -> u32 {
    exp_for_next_level_for_rules(def, level, &CompiledRules::default())
}

/// EXP required for `def` to gain the next level from `level`, honoring any
/// pack `progression.exp_for_next_level` formula override.
pub(crate) fn exp_for_next_level_for_rules(
    def: Option<&CharacterDef>,
    level: u8,
    rules: &CompiledRules,
) -> u32 {
    let mut table_exp = 0u32;
    if let Some(def) = def
        && !def.exp_to_next.is_empty()
    {
        let idx = usize::from(level.saturating_sub(1));
        if let Some(&req) = def.exp_to_next.get(idx)
            && req > 0
        {
            table_exp = u32::from(req);
        } else if let Some(&last) = def.exp_to_next.iter().rev().find(|&&v| v > 0) {
            table_exp = u32::from(last);
        }
    }
    if rules.has_formula(crate::rules::SLOT_EXP_FOR_NEXT_LEVEL) {
        return rules.exp_for_next_level(level, table_exp);
    }
    if table_exp > 0 {
        table_exp
    } else {
        exp_for_next_level(level)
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
