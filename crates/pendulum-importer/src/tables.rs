use std::collections::BTreeMap;

use pendulum_schema::{
    AoeGeometry, CharacterDef, CharacterGrowth, CharacterStats, Element, ElementAffinity, EnemyDef,
    ItemDef, ItemKind, LevelGrowthTier, MultipartRole, ShopDef, StatusEffect, TechDef, TechKind,
    TechLearnEntry,
};

use crate::export::ImportError;
use crate::lzss::decompress_lzss;
use crate::rom::RomImage;
use crate::text::{SubstringDictionary, decode_compressed_inline, decode_fixed_name};

const CHAR_STATS_OFFSET: usize = 0x0C_0000;
const CHAR_STATS_STRIDE: usize = 0x50;
const CHAR_COUNT: usize = 7;
/// Verified US v1.0 file offset of the LZSS-compressed initial SRAM template holding the 7
/// default playable character names (`+0x008A`, 6 bytes each) and time-craft name (`+0x00B4`).
pub const INITIAL_SRAM_LZSS_OFFSET: usize = 0x1B_0000;
const INITIAL_SRAM_NAMES_OFFSET: usize = 0x008A;
const INITIAL_SRAM_NAME_STRIDE: usize = 6;
const INITIAL_SRAM_MAX_BYTES: usize = 1024;
const VEHICLE_NAME_SLOT: usize = 7;
const CHAR_HP_GROWTH_OFFSET: usize = 0x0C_258A;
const CHAR_MP_GROWTH_OFFSET: usize = 0x0C_25C2;
const CHAR_STAT_GROWTH_OFFSET: usize = 0x0C_25FA;
const EXP_TABLE_OFFSET: usize = 0x0C_2634;
const EXP_TABLE_LEN: usize = 98;

const ITEM_COUNT: usize = 242;
const ITEM_NAMES_OFFSET: usize = 0x0C_0B5E;
const ITEM_DESC_PTRS_OFFSET: usize = 0x0C_2EB1;
const WEAPON_STATS_OFFSET: usize = 0x0C_0262;
const ARMOR_STATS_OFFSET: usize = 0x0C_0481;
const ACCESSORY_STATS_OFFSET: usize = 0x0C_052C;
const CONSUMABLE_STATS_OFFSET: usize = 0x0C_05D0;
const EQUIP_PRICE_OFFSET: usize = 0x0C_06A4;
const ACCESSORY_PRICE_OFFSET: usize = 0x0C_0A1C;
const CONSUMABLE_PRICE_OFFSET: usize = 0x0C_0ABF;
const STAT_BONUS_TABLE_OFFSET: usize = 0x0C_29D7;
const STAT_BONUS_COUNT: usize = 22;

const TECH_COUNT: usize = 116;
const TECH_NAMES_OFFSET: usize = 0x0C_15C4;
const TECH_TARGETING_OFFSET: usize = 0x0C_1ACB;
const TECH_CONTROL_OFFSET: usize = 0x0C_1BEB;
const TECH_EFFECT_OFFSET: usize = 0x0C_213F;
const TECH_EFFECT_COUNT: usize = 69;
const TECH_MP_OFFSET: usize = 0x0C_253B;
pub(crate) const TECH_TP_OFFSET: usize = 0x0C_26FA;
const TECH_COMBO_REQS_OFFSET: usize = 0x0C_27FA;
const TECH_MENU_GROUPS_OFFSET: usize = 0x0C_2963;
const TECH_DESC_PTRS_OFFSET: usize = 0x0C_3A09;

const ENEMY_COUNT: usize = 256;
const ENEMY_STATS_OFFSET: usize = 0x0C_4700;
const ENEMY_STATS_STRIDE: usize = 23;
const ENEMY_REWARDS_OFFSET: usize = 0x0C_5E00;
const ENEMY_REWARDS_STRIDE: usize = 7;
const ENEMY_NAMES_OFFSET: usize = 0x0C_6500;

const SHOP_COUNT: usize = 24;
const SHOP_PTRS_OFFSET: usize = 0x0C_2C6D;
const MAX_SHOP_ITEMS: usize = 64;

const BANK_0C_BASE: usize = 0x0C_0000;

fn decompress_initial_sram(rom: &RomImage) -> Option<Vec<u8>> {
    let slice = rom.bytes().get(INITIAL_SRAM_LZSS_OFFSET..)?;
    decompress_lzss(slice, INITIAL_SRAM_MAX_BYTES).ok()
}

/// Extracts the default overworld time-craft name from slot 7 (`+0x00B4`) of the
/// LZSS-compressed initial SRAM template at `0x1B_0000`.
pub fn extract_vehicle_name(rom: &RomImage) -> Option<String> {
    let sram = decompress_initial_sram(rom)?;
    let start = INITIAL_SRAM_NAMES_OFFSET + VEHICLE_NAME_SLOT * INITIAL_SRAM_NAME_STRIDE;
    let raw = sram.get(start..start + INITIAL_SRAM_NAME_STRIDE)?;
    let decoded = decode_fixed_name(raw, false);
    (!decoded.is_empty()).then_some(decoded)
}

/// Extracts the 7 playable characters (`pc_0`..`pc_6`) and their starting stats, growth, EXP curve, and equipment.
pub fn extract_characters(rom: &RomImage) -> Result<BTreeMap<String, CharacterDef>, ImportError> {
    let mut records = BTreeMap::new();
    let exp_to_next = extract_exp_table(rom)?;
    let initial_sram = decompress_initial_sram(rom);

    for i in 0..CHAR_COUNT {
        let base = CHAR_STATS_OFFSET + i * CHAR_STATS_STRIDE;
        let c = rom.slice(base, CHAR_STATS_STRIDE)?;
        let decoded_name = initial_sram
            .as_deref()
            .and_then(|sram| {
                let start = INITIAL_SRAM_NAMES_OFFSET + i * INITIAL_SRAM_NAME_STRIDE;
                sram.get(start..start + INITIAL_SRAM_NAME_STRIDE)
            })
            .map(|raw| decode_fixed_name(raw, false))
            .unwrap_or_default();
        let name = if decoded_name.is_empty() {
            format!("Hero {i}")
        } else {
            decoded_name
        };

        let hp = u32::from(u16::from_le_bytes([c[3], c[4]]));
        let mp = u16::from_le_bytes([c[7], c[8]]);
        let starting_equipment = [c[39], c[40], c[41], c[42]]
            .into_iter()
            .filter(|&item_id| item_id != 0)
            .map(|item_id| format!("item_{item_id:03}"))
            .collect();

        let (starting_techs, learnable_techs) = extract_character_tech_tree(rom, i)?;
        let growth = extract_character_growth(rom, i)?;

        records.insert(
            format!("pc_{i}"),
            CharacterDef {
                name,
                sprite: format!("pc_{i}"),
                portrait: Some(format!("portraits/pc_{i}.png")),
                level: c[18],
                base_stats: CharacterStats {
                    hp,
                    mp,
                    power: u16::from(c[11]),
                    defense: u16::from(c[12]),
                    speed: u16::from(c[13]),
                    magic: u16::from(c[14]),
                    magic_defense: u16::from(c[17]),
                },
                hit: u16::from(c[15]),
                evade: u16::from(c[16]),
                starting_techs,
                learnable_techs,
                starting_equipment,
                growth,
                exp_to_next: exp_to_next.clone(),
            },
        );
    }

    Ok(records)
}

/// Extracts all non-empty items (`item_001`..`item_241`) with categories, stats, bonuses, user masks, and descriptions.
pub fn extract_items(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<BTreeMap<String, ItemDef>, ImportError> {
    let mut records = BTreeMap::new();

    for idx in 1..ITEM_COUNT {
        let raw_name = rom.slice(ITEM_NAMES_OFFSET + idx * 11, 11)?;
        let name = decode_fixed_name(raw_name, true);
        if name.is_empty() {
            continue;
        }

        let description = read_bank_0c_compressed(rom, dict, ITEM_DESC_PTRS_OFFSET + idx * 2)?;
        let mut item = ItemDef {
            name,
            description,
            ..ItemDef::default()
        };

        match idx {
            0x01..=0x5A => {
                let w = rom.slice(WEAPON_STATS_OFFSET + idx * 5, 5)?;
                let eqp = rom.slice(EQUIP_PRICE_OFFSET + idx * 6, 6)?;
                item.kind = ItemKind::Weapon;
                item.power = u16::from(w[0]);
                item.crit_rate = w[2];
                item.price = u32::from(u16::from_le_bytes([eqp[1], eqp[2]]));
                item.equip_users = decode_equip_users(eqp[3]);
                apply_stat_bonus(rom, eqp[4], &mut item)?;
            }
            0x5B..=0x93 => {
                let a = rom.slice(ARMOR_STATS_OFFSET + (idx - 0x5B) * 3, 3)?;
                let eqp = rom.slice(EQUIP_PRICE_OFFSET + idx * 6, 6)?;
                item.kind = if idx <= 0x7B {
                    ItemKind::Armor
                } else {
                    ItemKind::Helm
                };
                item.power = u16::from(a[0]);
                item.price = u32::from(u16::from_le_bytes([eqp[1], eqp[2]]));
                item.equip_users = decode_equip_users(eqp[3]);
                apply_stat_bonus(rom, eqp[4], &mut item)?;
                if a[2] == 0x01 {
                    apply_armor_passive_effect(a[1], &mut item);
                }
            }
            0x94..=0xBC => {
                let acc = rom.slice(ACCESSORY_STATS_OFFSET + (idx - 0x94) * 4, 4)?;
                let ap = rom.slice(ACCESSORY_PRICE_OFFSET + (idx - 0x94) * 4, 4)?;
                item.kind = ItemKind::Accessory;
                item.price = u32::from(u16::from_le_bytes([ap[1], ap[2]]));
                item.equip_users = decode_equip_users(ap[3]);
                match acc[1] {
                    0x40 => apply_stat_bonus(rom, acc[2], &mut item)?,
                    0x80 => apply_accessory_passive_effect(acc[2], acc[3], &mut item),
                    _ => {}
                }
            }
            0xBD..=0xD6 => {
                let rec = rom.slice(CONSUMABLE_STATS_OFFSET + (idx - 0xBD) * 4, 4)?;
                item.kind = ItemKind::Consumable;
                item.price =
                    u32::from(rom.read_u16(CONSUMABLE_PRICE_OFFSET + (idx - 0xBD) * 3 + 1)?);
                decode_consumable_effects(rec, &mut item);
            }
            _ => {
                item.kind = ItemKind::KeyItem;
                item.price =
                    u32::from(rom.read_u16(CONSUMABLE_PRICE_OFFSET + (idx - 0xBD) * 3 + 1)?);
            }
        }

        records.insert(format!("item_{idx:03}"), item);
    }

    Ok(records)
}

/// Extracts all 116 player single, dual, and triple techs (`tech_001`..`tech_116`).
pub fn extract_techs(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<BTreeMap<String, TechDef>, ImportError> {
    let mut records = BTreeMap::new();

    for idx in 1..=TECH_COUNT {
        let raw_name = rom.slice(TECH_NAMES_OFFSET + idx * 11, 11)?;
        let decoded_name = decode_fixed_name(raw_name, true);
        let name = if decoded_name.is_empty() {
            format!("Tech {idx:03}")
        } else {
            decoded_name
        };

        let ctrl = rom.slice(TECH_CONTROL_OFFSET + idx * 11, 11)?;
        let targeting = rom.slice(TECH_TARGETING_OFFSET + idx * 2, 2)?;
        let decoded = decode_player_tech_effects(rom, ctrl, targeting)?;

        let (kind, participants, required_techs, participant_mp_costs, mp_cost) = match idx {
            1..=56 => {
                let pc = (idx - 1) / 8;
                let mp = u16::from(rom.read_u8(TECH_MP_OFFSET + idx)?);
                (
                    TechKind::Single,
                    vec![format!("pc_{pc}")],
                    Vec::new(),
                    vec![mp],
                    mp,
                )
            }
            57..=101 => {
                let group = (idx - 57) / 3;
                let mask = rom.read_u8(TECH_MENU_GROUPS_OFFSET + 7 + group)?;
                let pcs = bits_to_pc_indices(mask);
                let slots = rom.slice(TECH_COMBO_REQS_OFFSET + (idx - 57) * 3, 2)?;
                let (required, per_mp, mp) = combo_requirements(rom, &pcs, slots)?;
                let participants = pcs.into_iter().map(|pc| format!("pc_{pc}")).collect();
                (TechKind::Dual, participants, required, per_mp, mp)
            }
            _ => {
                let group = idx - 102;
                let mask = rom.read_u8(TECH_MENU_GROUPS_OFFSET + 22 + group)?;
                let pcs = bits_to_pc_indices(mask);
                let slots = rom.slice(TECH_COMBO_REQS_OFFSET + (idx - 57) * 3, 3)?;
                let (required, per_mp, mp) = combo_requirements(rom, &pcs, slots)?;
                let participants = pcs.into_iter().map(|pc| format!("pc_{pc}")).collect();
                (TechKind::Triple, participants, required, per_mp, mp)
            }
        };

        let description = read_bank_0c_compressed(rom, dict, TECH_DESC_PTRS_OFFSET + idx * 2)?;

        records.insert(
            format!("tech_{idx:03}"),
            TechDef {
                name,
                kind,
                mp_cost,
                power: decoded.power,
                aoe: decoded.aoe,
                participants,
                required_techs,
                participant_mp_costs,
                element: decoded.element,
                inflicts_status: decoded.inflicts_status,
                cures_status: decoded.cures_status,
                description,
                is_heal: decoded.is_heal,
                revive: decoded.revive,
                targets_allies: decoded.targets_allies,
                is_magic: decoded.is_magic,
                steals_item: decoded.steals_item,
                hit_count: decoded.hit_count,
            },
        );
    }

    Ok(records)
}

/// Extracts all non-empty enemy records (`enemy_000`..`enemy_255`) and drop/charm links.
pub fn extract_enemies(rom: &RomImage) -> Result<BTreeMap<String, EnemyDef>, ImportError> {
    let mut records = BTreeMap::new();

    for idx in 0..ENEMY_COUNT {
        let raw_name = rom.slice(ENEMY_NAMES_OFFSET + idx * 11, 11)?;
        let name = decode_fixed_name(raw_name, false);
        if name.is_empty() {
            continue;
        }

        let stats = rom.slice(
            ENEMY_STATS_OFFSET + idx * ENEMY_STATS_STRIDE,
            ENEMY_STATS_STRIDE,
        )?;
        let rewards = rom.slice(
            ENEMY_REWARDS_OFFSET + idx * ENEMY_REWARDS_STRIDE,
            ENEMY_REWARDS_STRIDE,
        )?;

        let drop_item = non_zero_item_id(rewards[4]);
        let charm_item = non_zero_item_id(rewards[5]);
        let elemental_affinities = decode_enemy_affinities(stats);
        let status_immunities = decode_status_mask(stats[4]);
        let id = format!("enemy_{idx:03}");

        records.insert(
            id.clone(),
            EnemyDef {
                name,
                sprite: id,
                level: stats[2],
                stats: CharacterStats {
                    hp: u32::from(u16::from_le_bytes([stats[0], stats[1]])),
                    mp: 0,
                    power: u16::from(stats[14]),
                    defense: u16::from(stats[15]),
                    speed: u16::from(stats[9]),
                    magic: u16::from(stats[10]),
                    magic_defense: u16::from(stats[13]),
                },
                stamina: u16::from(stats[8]),
                hit: u16::from(stats[11]),
                evade: u16::from(stats[12]),
                exp: u32::from(u16::from_le_bytes([rewards[0], rewards[1]])),
                gold: u32::from(u16::from_le_bytes([rewards[2], rewards[3]])),
                tech_points: u16::from(rewards[6]),
                drop_item,
                charm_item,
                elemental_affinities,
                status_immunities,
                ai_script: None,
                multipart_group: None,
                multipart_role: MultipartRole::Standard,
                protected_while_parts_alive: false,
                phase_transitions: Vec::new(),
                can_flee: (stats[20] & 0x80) == 0,
            },
        );
    }

    Ok(records)
}

/// Extracts all non-empty shop inventories (`shop_00`..`shop_23`).
pub fn extract_shops(rom: &RomImage) -> Result<BTreeMap<String, ShopDef>, ImportError> {
    let mut records = BTreeMap::new();

    for idx in 0..SHOP_COUNT {
        let ptr16 = usize::from(rom.read_u16(SHOP_PTRS_OFFSET + idx * 2)?);
        if ptr16 == 0 {
            continue;
        }
        let start = BANK_0C_BASE + ptr16;
        let mut items = Vec::new();
        for offset in 0..MAX_SHOP_ITEMS {
            let item_id = rom.read_u8(start + offset)?;
            if item_id == 0 {
                break;
            }
            items.push(format!("item_{item_id:03}"));
        }
        if items.is_empty() {
            continue;
        }
        records.insert(
            format!("shop_{idx:02}"),
            ShopDef {
                name: format!("Shop {idx:02}"),
                items,
            },
        );
    }

    Ok(records)
}

fn read_bank_0c_compressed(
    rom: &RomImage,
    dict: &SubstringDictionary,
    ptr_offset: usize,
) -> Result<String, ImportError> {
    let ptr16 = usize::from(rom.read_u16(ptr_offset)?);
    if ptr16 == 0 {
        return Ok(String::new());
    }
    let start = BANK_0C_BASE + ptr16;
    let avail = 1024.min(rom.bytes().len().saturating_sub(start));
    Ok(decode_compressed_inline(rom.slice(start, avail)?, dict))
}

fn non_zero_item_id(id: u8) -> Option<String> {
    (id != 0).then(|| format!("item_{id:03}"))
}

/// Decodes a Bank `$0C` elemental resistance divisor (`4 / r` scaling, bit 7 = absorb, `0` = immune).
pub(crate) fn decode_element_affinity(raw: u8) -> ElementAffinity {
    match raw {
        0x00 | 0xFF => ElementAffinity::Immune,
        r if (r & 0x80) != 0 => ElementAffinity::Absorb,
        1..=3 => ElementAffinity::Weak,
        4 => ElementAffinity::Normal,
        _ => ElementAffinity::Resist,
    }
}

/// Decodes Bank `$0C` tech control element flags (`ctrl[3]` high nibble).
pub(crate) const fn decode_element_flags(flags: u8) -> Element {
    if (flags & 0x80) != 0 {
        Element::Lightning
    } else if (flags & 0x40) != 0 {
        Element::Shadow
    } else if (flags & 0x20) != 0 {
        Element::Water
    } else if (flags & 0x10) != 0 {
        Element::Fire
    } else {
        Element::Physical
    }
}

/// Decodes Bank `$0C` 8-bit negative status ailment mask shared by enemy immunities and tech effects.
pub(crate) fn decode_status_mask(mask: u8) -> Vec<StatusEffect> {
    const STATUS_BITS: [(u8, StatusEffect); 7] = [
        (0x01, StatusEffect::Blind),
        (0x02, StatusEffect::Sleep),
        (0x04, StatusEffect::Chaos),
        (0x08, StatusEffect::Lock),
        (0x20, StatusEffect::Slow),
        (0x40, StatusEffect::Poison),
        (0x80, StatusEffect::Stop),
    ];
    STATUS_BITS
        .into_iter()
        .filter_map(|(bit, status)| ((mask & bit) != 0).then_some(status))
        .collect()
}

fn all_negative_statuses() -> Vec<StatusEffect> {
    decode_status_mask(0xFF)
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, value: T) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn extract_exp_table(rom: &RomImage) -> Result<Vec<u16>, ImportError> {
    let mut table = Vec::with_capacity(EXP_TABLE_LEN);
    for idx in 0..EXP_TABLE_LEN {
        table.push(rom.read_u16(EXP_TABLE_OFFSET + idx * 2)?);
    }
    while table.last() == Some(&0) {
        table.pop();
    }
    Ok(table)
}

fn decode_growth_tiers(raw: &[u8]) -> Vec<LevelGrowthTier> {
    let mut tiers = Vec::new();
    for &[max_level, gain] in raw.as_chunks::<2>().0 {
        if max_level == 0 || max_level == 0xFF || gain == 0 {
            break;
        }
        tiers.push(LevelGrowthTier { max_level, gain });
        if max_level >= 99 {
            break;
        }
    }
    tiers
}

fn extract_character_growth(
    rom: &RomImage,
    pc: usize,
) -> Result<Option<CharacterGrowth>, ImportError> {
    let hp_tiers = decode_growth_tiers(rom.slice(CHAR_HP_GROWTH_OFFSET + pc * 8, 8)?);
    let mp_tiers = decode_growth_tiers(rom.slice(CHAR_MP_GROWTH_OFFSET + pc * 8, 8)?);
    let rates = rom.slice(CHAR_STAT_GROWTH_OFFSET + pc * 7, 7)?;
    if hp_tiers.is_empty() && mp_tiers.is_empty() && rates.iter().all(|&r| r == 0) {
        return Ok(None);
    }
    Ok(Some(CharacterGrowth {
        hp_tiers,
        mp_tiers,
        power_rate: rates[0],
        defense_rate: rates[1],
        speed_rate: rates[2],
        hit_rate: rates[3],
        evade_rate: rates[4],
        magic_rate: rates[5],
        magic_defense_rate: rates[6],
    }))
}

/// Decodes a character's 8 single-tech slots from Bank `$0C` per-slot TP deltas into
/// `starting_techs` and monotonically cumulative `learnable_techs`.
fn extract_character_tech_tree(
    rom: &RomImage,
    pc: usize,
) -> Result<(Vec<String>, Vec<TechLearnEntry>), ImportError> {
    let mut raw_tp = [0u16; 8];
    for (slot, dst) in raw_tp.iter_mut().enumerate() {
        *dst = rom.read_u16(TECH_TP_OFFSET + (pc * 8 + slot) * 2)?;
    }
    let last_nonzero_slot = raw_tp.iter().rposition(|&tp| tp > 0);
    let mut starting_techs = vec![format!("tech_{:03}", pc * 8 + 1)];
    let mut learnable_techs = Vec::new();
    let mut cumulative_tp = 0u16;
    let mut seen_nonzero_after_start = raw_tp[0] > 0;

    for (slot, &tp) in raw_tp.iter().enumerate().skip(1) {
        let has_later_nonzero = last_nonzero_slot.is_some_and(|last| last > slot);
        let tech_id = format!("tech_{:03}", pc * 8 + slot + 1);
        if tp > 0 {
            seen_nonzero_after_start = true;
            cumulative_tp = cumulative_tp.saturating_add(tp);
            learnable_techs.push(TechLearnEntry {
                tech_id,
                tp_required: cumulative_tp,
            });
        } else if has_later_nonzero {
            if !seen_nonzero_after_start {
                starting_techs.push(tech_id);
            } else {
                learnable_techs.push(TechLearnEntry {
                    tech_id,
                    tp_required: cumulative_tp.max(1),
                });
            }
        }
    }
    Ok((starting_techs, learnable_techs))
}

fn decode_equip_users(mask: u8) -> Vec<String> {
    let pcs = bits_to_pc_indices(mask);
    if pcs.is_empty() || pcs.len() == CHAR_COUNT {
        Vec::new()
    } else {
        pcs.into_iter().map(|pc| format!("pc_{pc}")).collect()
    }
}

fn apply_stat_bonus(rom: &RomImage, bonus_idx: u8, item: &mut ItemDef) -> Result<(), ImportError> {
    let idx = usize::from(bonus_idx);
    if idx == 0 || idx >= STAT_BONUS_COUNT {
        return Ok(());
    }
    let pair = rom.slice(STAT_BONUS_TABLE_OFFSET + idx * 2, 2)?;
    let mask = pair[0];
    let bonus = i16::from(pair[1]);
    if bonus == 0 {
        return Ok(());
    }
    if (mask & 0x80) != 0 {
        item.power_bonus = item.power_bonus.saturating_add(bonus);
    }
    if (mask & 0x40) != 0 {
        item.speed_bonus = item.speed_bonus.saturating_add(bonus);
    }
    if (mask & 0x20) != 0 {
        item.defense_bonus = item.defense_bonus.saturating_add(bonus);
    }
    if (mask & 0x10) != 0 {
        item.hit_bonus = item.hit_bonus.saturating_add(bonus);
    }
    if (mask & 0x08) != 0 {
        item.evade_bonus = item.evade_bonus.saturating_add(bonus);
    }
    if (mask & 0x04) != 0 {
        item.magic_bonus = item.magic_bonus.saturating_add(bonus);
    }
    if (mask & 0x02) != 0 {
        item.magic_defense_bonus = item.magic_defense_bonus.saturating_add(bonus);
    }
    Ok(())
}

fn decode_consumable_effects(rec: &[u8], item: &mut ItemDef) {
    match rec[0] {
        0x80 | 0x08 => {
            item.targets_all_allies = rec[0] == 0x08;
            let is_full = (rec[2] & 0x0F) == 0x0F && rec[3] == 0;
            let amount = u16::from(rec[2]).saturating_mul(u16::from(rec[3]));
            if (rec[1] & 0x80) != 0 {
                item.power = if is_full { 999 } else { amount };
            }
            if (rec[1] & 0x40) != 0 {
                item.mp_restore = if is_full { 99 } else { amount };
            }
        }
        0x10 => {
            item.targets_all_allies = true;
            item.power = 999;
            item.mp_restore = 99;
        }
        0x04 => {
            if (rec[1] & 0x80) != 0 {
                item.revive = true;
                item.power = 50;
            } else {
                item.cures_status = all_negative_statuses();
            }
        }
        0x40 if rec[1] == 0x04 => {
            if (rec[2] & 0x04) != 0 {
                push_unique(&mut item.grants_status, StatusEffect::Protect);
            }
            if (rec[2] & 0x40) != 0 {
                push_unique(&mut item.grants_status, StatusEffect::Barrier);
            }
        }
        _ => {}
    }
}

struct DecodedPlayerTech {
    power: u16,
    aoe: AoeGeometry,
    element: Element,
    inflicts_status: Vec<StatusEffect>,
    cures_status: Vec<StatusEffect>,
    is_heal: bool,
    revive: bool,
    targets_allies: bool,
    is_magic: bool,
    steals_item: bool,
    hit_count: u8,
}

fn apply_armor_passive_effect(effect_id: u8, item: &mut ItemDef) {
    match effect_id {
        // Retail elemental resist vests/helms (50% damage).
        0x1A | 0x2A => {
            item.elemental_affinities
                .insert(Element::Fire, ElementAffinity::Resist);
        }
        0x1B | 0x2B => {
            item.elemental_affinities
                .insert(Element::Water, ElementAffinity::Resist);
        }
        0x1C | 0x2C => {
            item.elemental_affinities
                .insert(Element::Shadow, ElementAffinity::Resist);
        }
        0x1D => {
            item.elemental_affinities
                .insert(Element::Lightning, ElementAffinity::Resist);
        }
        // Retail elemental absorb plates.
        0x1F => {
            item.elemental_affinities
                .insert(Element::Fire, ElementAffinity::Absorb);
        }
        0x20 => {
            item.elemental_affinities
                .insert(Element::Water, ElementAffinity::Absorb);
        }
        0x21 => {
            item.elemental_affinities
                .insert(Element::Shadow, ElementAffinity::Absorb);
        }
        0x22 => {
            item.elemental_affinities
                .insert(Element::Lightning, ElementAffinity::Absorb);
        }
        // Full status-immunity armors/helms (e.g. Vigil Hat, Nova Armor, Prism Helm).
        0x2D => {
            for status in all_negative_statuses() {
                push_unique(&mut item.status_immunities, status);
            }
        }
        // Auto-Haste helm.
        0x32 => {
            push_unique(&mut item.auto_statuses, StatusEffect::Haste);
        }
        // Auto-Protect + Barrier armor/helm.
        0x31 | 0x33 => {
            push_unique(&mut item.auto_statuses, StatusEffect::Protect);
            push_unique(&mut item.auto_statuses, StatusEffect::Barrier);
        }
        _ => {}
    }
}

fn apply_accessory_passive_effect(kind: u8, mask: u8, item: &mut ItemDef) {
    match kind {
        0x05 if (mask & 0x80) != 0 => {
            push_unique(&mut item.auto_statuses, StatusEffect::Haste);
        }
        0x06 => {
            if mask == 0xFF {
                for status in all_negative_statuses() {
                    push_unique(&mut item.status_immunities, status);
                }
            } else {
                for status in decode_status_mask(mask) {
                    push_unique(&mut item.status_immunities, status);
                }
            }
        }
        0x08 if (mask & 0x40) != 0 => {
            push_unique(&mut item.auto_statuses, StatusEffect::Barrier);
        }
        0x09 => {
            if (mask & 0x80) != 0 {
                push_unique(&mut item.auto_statuses, StatusEffect::Protect);
            }
            if (mask & 0x04) != 0 {
                push_unique(&mut item.auto_statuses, StatusEffect::Barrier);
            }
            if (mask & 0x20) != 0 {
                item.elemental_affinities
                    .insert(Element::Fire, ElementAffinity::Resist);
            }
            if (mask & 0x02) != 0 {
                item.elemental_affinities
                    .insert(Element::Water, ElementAffinity::Resist);
            }
            if (mask & 0x08) != 0 {
                item.elemental_affinities
                    .insert(Element::Lightning, ElementAffinity::Resist);
            }
        }
        _ => {}
    }
}

fn decode_player_tech_effects(
    rom: &RomImage,
    ctrl: &[u8],
    targeting: &[u8],
) -> Result<DecodedPlayerTech, ImportError> {
    let element = decode_element_flags(ctrl[3]);
    let mut is_magic = (ctrl[3] & 0x02) != 0 && (ctrl[3] & 0x04) == 0;
    let aoe = decode_aoe_geometry(targeting[0], targeting[1]);
    let mut targets_allies = matches!(targeting[0], 0x01 | 0x03 | 0x80 | 0x81);
    let mut revive = targeting[0] == 0x03;
    let mut is_heal = revive;
    let mut steals_item = false;
    let mut power = 0u16;
    let mut hit_count = 1u8;
    let mut inflicts_status = Vec::new();
    let mut cures_status = Vec::new();
    let mut saw_active_effect = false;

    for &slot_byte in &ctrl[5..8] {
        if (slot_byte & 0x80) != 0 {
            continue;
        }
        let eff_idx = usize::from(slot_byte);
        if eff_idx == 0 || eff_idx >= TECH_EFFECT_COUNT {
            continue;
        }
        saw_active_effect = true;
        let eff = rom.slice(TECH_EFFECT_OFFSET + eff_idx * 12, 12)?;
        match eff[0] {
            0x00 if eff[1] > 0 => {
                is_heal = true;
                targets_allies = true;
                power = power.saturating_add(u16::from(eff[1]).saturating_mul(8));
            }
            0x01 => {
                is_heal = true;
                targets_allies = true;
                if (eff[1] & 0x80) != 0 {
                    revive = true;
                }
                if (eff[1] & 0x40) != 0 {
                    for status in all_negative_statuses() {
                        push_unique(&mut cures_status, status);
                    }
                }
                let code = eff[1] & 0x3F;
                let heal_pow = if code == 0x0F {
                    999
                } else {
                    u16::from(code).saturating_mul(8)
                };
                power = power.max(heal_pow);
            }
            0x02 => match eff[1] {
                0x01 => {
                    for status in decode_status_mask(eff[2]) {
                        push_unique(&mut inflicts_status, status);
                    }
                }
                0x03 if (eff[2] & 0x80) != 0 => {
                    targets_allies = true;
                    push_unique(&mut inflicts_status, StatusEffect::Haste);
                }
                0x04 => {
                    targets_allies = true;
                    if (eff[2] & 0x04) != 0 {
                        push_unique(&mut inflicts_status, StatusEffect::Protect);
                    }
                    if (eff[2] & 0x40) != 0 {
                        push_unique(&mut inflicts_status, StatusEffect::Barrier);
                    }
                }
                0x05 => {
                    targets_allies = true;
                    push_unique(&mut inflicts_status, StatusEffect::Protect);
                    push_unique(&mut inflicts_status, StatusEffect::Barrier);
                }
                _ => {}
            },
            0x03 => {
                power = power.saturating_add(u16::from(eff[9]));
                if eff[6] == 0x3C && (ctrl[3] & 0x04) == 0 {
                    is_magic = true;
                }
            }
            0x08 => {
                hit_count = hit_count.max(eff[1].max(1));
                power = power.saturating_add(u16::from(eff[9]));
            }
            0x06 => {
                steals_item = true;
            }
            _ => {
                power = power.saturating_add(u16::from(eff[9]));
            }
        }
    }

    if targeting[0] == 0x00 && saw_active_effect && (is_heal || !inflicts_status.is_empty()) {
        targets_allies = true;
    }

    Ok(DecodedPlayerTech {
        power,
        aoe,
        element,
        inflicts_status,
        cures_status,
        is_heal,
        revive,
        targets_allies,
        is_magic,
        steals_item,
        hit_count,
    })
}

fn decode_enemy_affinities(stats: &[u8]) -> BTreeMap<Element, ElementAffinity> {
    let mapping = [
        (16, Element::Lightning),
        (17, Element::Shadow),
        (18, Element::Water),
        (19, Element::Fire),
    ];
    let mut affinities = BTreeMap::new();
    for (idx, element) in mapping {
        let affinity = decode_element_affinity(stats[idx]);
        if affinity != ElementAffinity::Normal {
            affinities.insert(element, affinity);
        }
    }
    affinities
}

fn decode_aoe_geometry(shape: u8, radius: u8) -> AoeGeometry {
    let px = u16::from(radius.max(1)) * 16;
    match shape {
        0x01 | 0x08 | 0x81 => AoeGeometry::AllScreen,
        0x0B | 0x0C | 0x11 | 0x1B => AoeGeometry::Line { width_px: px },
        0x12 => AoeGeometry::CasterRing { radius_px: px },
        0x0D | 0x0F | 0x13 => AoeGeometry::Circle { radius_px: px },
        _ => AoeGeometry::Single,
    }
}

fn bits_to_pc_indices(mask: u8) -> Vec<usize> {
    (0..CHAR_COUNT)
        .filter(|&pc| (mask & (0x80 >> pc)) != 0)
        .collect()
}

fn combo_requirements(
    rom: &RomImage,
    pcs: &[usize],
    slots: &[u8],
) -> Result<(Vec<String>, Vec<u16>, u16), ImportError> {
    let mut required = Vec::new();
    let mut per_mp = Vec::with_capacity(pcs.len());
    let mut total = 0u16;
    for (idx, &pc) in pcs.iter().enumerate() {
        let slot = slots.get(idx).copied().unwrap_or(0xFF);
        if (1..=8).contains(&slot) {
            let single_idx = pc * 8 + usize::from(slot);
            let mp = u16::from(rom.read_u8(TECH_MP_OFFSET + single_idx)?);
            required.push(format!("tech_{single_idx:03}"));
            per_mp.push(mp);
            total = total.saturating_add(mp);
        } else {
            per_mp.push(0);
        }
    }
    Ok((required, per_mp, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;

    fn encode_ascii(s: &str) -> Vec<u8> {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' => 0xA0 + (b - b'A'),
                b'a'..=b'z' => 0xBA + (b - b'a'),
                b'0'..=b'9' => 0xD4 + (b - b'0'),
                b' ' => 0xEF,
                _ => 0xEF,
            })
            .collect()
    }

    fn write_fixed(buf: &mut [u8], offset: usize, len: usize, text: &str, icon: Option<u8>) {
        let mut rec = vec![0xEFu8; len];
        let mut cursor = 0usize;
        if let Some(ic) = icon {
            rec[0] = ic;
            cursor = 1;
        }
        let encoded = encode_ascii(text);
        let copy_len = encoded.len().min(len - cursor);
        rec[cursor..cursor + copy_len].copy_from_slice(&encoded[..copy_len]);
        buf[offset..offset + len].copy_from_slice(&rec);
    }

    fn build_synthetic_tables_rom() -> RomImage {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Character 0 stats, hit/evade, growth, EXP curve & name.
        let pc0 = CHAR_STATS_OFFSET;
        bytes[pc0 + 3..pc0 + 5].copy_from_slice(&70u16.to_le_bytes());
        bytes[pc0 + 7..pc0 + 9].copy_from_slice(&8u16.to_le_bytes());
        bytes[pc0 + 11] = 5;
        bytes[pc0 + 12] = 8;
        bytes[pc0 + 13] = 12;
        bytes[pc0 + 14] = 5;
        bytes[pc0 + 15] = 8;
        bytes[pc0 + 16] = 8;
        bytes[pc0 + 17] = 2;
        bytes[pc0 + 18] = 1;
        bytes[pc0 + 39] = 0x7C;
        bytes[pc0 + 40] = 0x5B;
        bytes[pc0 + 41] = 0x01;
        let mut init_sram = vec![0u8; INITIAL_SRAM_NAMES_OFFSET + 8 * INITIAL_SRAM_NAME_STRIDE];
        write_fixed(&mut init_sram, INITIAL_SRAM_NAMES_OFFSET, 6, "Hero", None);
        write_fixed(
            &mut init_sram,
            INITIAL_SRAM_NAMES_OFFSET + VEHICLE_NAME_SLOT * INITIAL_SRAM_NAME_STRIDE,
            6,
            "Wing",
            None,
        );
        let lz_sram = wrap_lzss_literals_for_test(&init_sram);
        bytes[INITIAL_SRAM_LZSS_OFFSET..INITIAL_SRAM_LZSS_OFFSET + lz_sram.len()]
            .copy_from_slice(&lz_sram);
        bytes[CHAR_HP_GROWTH_OFFSET..CHAR_HP_GROWTH_OFFSET + 4].copy_from_slice(&[10, 13, 99, 21]);
        bytes[CHAR_MP_GROWTH_OFFSET..CHAR_MP_GROWTH_OFFSET + 4].copy_from_slice(&[34, 2, 99, 1]);
        bytes[CHAR_STAT_GROWTH_OFFSET..CHAR_STAT_GROWTH_OFFSET + 7]
            .copy_from_slice(&[133, 128, 0, 100, 100, 50, 50]);
        bytes[EXP_TABLE_OFFSET..EXP_TABLE_OFFSET + 2].copy_from_slice(&20u16.to_le_bytes());
        bytes[EXP_TABLE_OFFSET + 2..EXP_TABLE_OFFSET + 4].copy_from_slice(&40u16.to_le_bytes());

        // Stat bonus table entries: idx 1 = Speed +1, idx 5 = Magic +2, idx 19 = Power +10 & Def +10.
        bytes[STAT_BONUS_TABLE_OFFSET + 2..STAT_BONUS_TABLE_OFFSET + 4].copy_from_slice(&[0x40, 1]);
        bytes[STAT_BONUS_TABLE_OFFSET + 10..STAT_BONUS_TABLE_OFFSET + 12]
            .copy_from_slice(&[0x04, 2]);
        bytes[STAT_BONUS_TABLE_OFFSET + 38..STAT_BONUS_TABLE_OFFSET + 40]
            .copy_from_slice(&[0xA0, 10]);

        // Item 1 (Weapon), 0x5B (Armor), 0x94 (Accessory), 0xBD (Potion), 0xC6 (Cure), 0xC7 (Revive), 0xC8 (Party Elixir).
        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 11,
            11,
            "Wood Blade",
            Some(0x20),
        );
        bytes[WEAPON_STATS_OFFSET + 5] = 3;
        bytes[WEAPON_STATS_OFFSET + 5 + 2] = 10; // crit rate 10%
        bytes[EQUIP_PRICE_OFFSET + 6 + 1..EQUIP_PRICE_OFFSET + 6 + 3]
            .copy_from_slice(&100u16.to_le_bytes());
        bytes[EQUIP_PRICE_OFFSET + 6 + 3] = 0x80; // pc_0 only
        bytes[EQUIP_PRICE_OFFSET + 6 + 4] = 5; // Magic +2
        bytes[ITEM_DESC_PTRS_OFFSET + 2..ITEM_DESC_PTRS_OFFSET + 4]
            .copy_from_slice(&0x3100u16.to_le_bytes());
        let d0 = encode_ascii("Light blade");
        bytes[0x0C_3100..0x0C_3100 + d0.len()].copy_from_slice(&d0);
        bytes[0x0C_3100 + d0.len()] = 0;

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0x5B * 11,
            11,
            "Cloth Coat",
            Some(0x28),
        );
        bytes[ARMOR_STATS_OFFSET] = 5;
        bytes[EQUIP_PRICE_OFFSET + 0x5B * 6 + 1..EQUIP_PRICE_OFFSET + 0x5B * 6 + 3]
            .copy_from_slice(&80u16.to_le_bytes());
        bytes[EQUIP_PRICE_OFFSET + 0x5B * 6 + 3] = 0xFE; // all 7 PCs -> unrestricted

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0x94 * 11,
            11,
            "Power Crest",
            Some(0x2A),
        );
        bytes[ACCESSORY_STATS_OFFSET..ACCESSORY_STATS_OFFSET + 4]
            .copy_from_slice(&[0x00, 0x40, 19, 0x00]); // Power +10, Defense +10
        bytes[ACCESSORY_PRICE_OFFSET + 1..ACCESSORY_PRICE_OFFSET + 3]
            .copy_from_slice(&500u16.to_le_bytes());
        bytes[ACCESSORY_PRICE_OFFSET + 3] = 0xFE;

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0xBD * 11,
            11,
            "Potion",
            Some(0xFF),
        );
        bytes[CONSUMABLE_STATS_OFFSET..CONSUMABLE_STATS_OFFSET + 4]
            .copy_from_slice(&[0x80, 0x80, 1, 50]);
        bytes[CONSUMABLE_PRICE_OFFSET + 1..CONSUMABLE_PRICE_OFFSET + 3]
            .copy_from_slice(&10u16.to_le_bytes());

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0xC6 * 11,
            11,
            "Panacea",
            Some(0xFF),
        );
        bytes[CONSUMABLE_STATS_OFFSET + (0xC6 - 0xBD) * 4
            ..CONSUMABLE_STATS_OFFSET + (0xC6 - 0xBD) * 4 + 4]
            .copy_from_slice(&[0x04, 0x00, 0x00, 0x00]);

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0xC7 * 11,
            11,
            "Revive Herb",
            Some(0xFF),
        );
        bytes[CONSUMABLE_STATS_OFFSET + (0xC7 - 0xBD) * 4
            ..CONSUMABLE_STATS_OFFSET + (0xC7 - 0xBD) * 4 + 4]
            .copy_from_slice(&[0x04, 0x80, 0x01, 0xF2]);

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0xC8 * 11,
            11,
            "Party Elixir",
            Some(0xFF),
        );
        bytes[CONSUMABLE_STATS_OFFSET + (0xC8 - 0xBD) * 4
            ..CONSUMABLE_STATS_OFFSET + (0xC8 - 0xBD) * 4 + 4]
            .copy_from_slice(&[0x08, 0xC2, 0x0F, 0x00]);

        // Single tech 1 (pc_0 physical spin), tech 2 (Lightning magic), tech 6 (Revive), tech 7 (4-hit physical),
        // tech 9 (pc_1 heal), dual tech 57 (pc_0+pc_1 multi-slot), triple tech 102 & 112 (sentinel).
        write_fixed(&mut bytes, TECH_NAMES_OFFSET + 11, 11, "Spin", Some(0x2F));
        bytes[TECH_MP_OFFSET + 1] = 2;
        bytes[TECH_CONTROL_OFFSET + 11 + 3] = 0x04; // Physical
        bytes[TECH_CONTROL_OFFSET + 11 + 5] = 1;
        bytes[TECH_CONTROL_OFFSET + 11 + 6] = 0x80;
        bytes[TECH_CONTROL_OFFSET + 11 + 7] = 0x80;
        bytes[TECH_EFFECT_OFFSET + 12] = 0x03;
        bytes[TECH_EFFECT_OFFSET + 12 + 6] = 0x3E;
        bytes[TECH_EFFECT_OFFSET + 12 + 9] = 12;
        bytes[TECH_TARGETING_OFFSET + 2] = 0x12; // CasterRing
        bytes[TECH_TARGETING_OFFSET + 3] = 3;

        // Tech 2: Lightning magic single tech.
        write_fixed(&mut bytes, TECH_NAMES_OFFSET + 22, 11, "Bolt", Some(0x2F));
        bytes[TECH_MP_OFFSET + 2] = 2;
        bytes[TECH_CONTROL_OFFSET + 22 + 3] = 0x82; // Lightning + Magic
        bytes[TECH_CONTROL_OFFSET + 22 + 5] = 2;
        bytes[TECH_CONTROL_OFFSET + 22 + 6] = 0x80;
        bytes[TECH_CONTROL_OFFSET + 22 + 7] = 0x80;
        bytes[TECH_EFFECT_OFFSET + 24] = 0x03;
        bytes[TECH_EFFECT_OFFSET + 24 + 6] = 0x3C;
        bytes[TECH_EFFECT_OFFSET + 24 + 9] = 14;
        bytes[TECH_TARGETING_OFFSET + 4] = 0x07;

        // Tech 6: Revive + cure all statuses.
        write_fixed(&mut bytes, TECH_NAMES_OFFSET + 66, 11, "Raise", Some(0x2F));
        bytes[TECH_MP_OFFSET + 6] = 10;
        bytes[TECH_CONTROL_OFFSET + 66 + 5] = 6;
        bytes[TECH_CONTROL_OFFSET + 66 + 6] = 0x80;
        bytes[TECH_CONTROL_OFFSET + 66 + 7] = 0x80;
        bytes[TECH_EFFECT_OFFSET + 6 * 12] = 0x01;
        bytes[TECH_EFFECT_OFFSET + 6 * 12 + 1] = 0xCA;
        bytes[TECH_TARGETING_OFFSET + 12] = 0x03;

        // Tech 7: 4-hit physical flurry.
        write_fixed(&mut bytes, TECH_NAMES_OFFSET + 77, 11, "Flurry", Some(0x2F));
        bytes[TECH_MP_OFFSET + 7] = 12;
        bytes[TECH_CONTROL_OFFSET + 77 + 3] = 0x04;
        bytes[TECH_CONTROL_OFFSET + 77 + 5] = 7;
        bytes[TECH_CONTROL_OFFSET + 77 + 6] = 0x80;
        bytes[TECH_CONTROL_OFFSET + 77 + 7] = 0x80;
        bytes[TECH_EFFECT_OFFSET + 7 * 12] = 0x08;
        bytes[TECH_EFFECT_OFFSET + 7 * 12 + 1] = 4;
        bytes[TECH_EFFECT_OFFSET + 7 * 12 + 9] = 29;
        bytes[TECH_TARGETING_OFFSET + 14] = 0x07;

        // Tech 9: pc_1 single ally heal.
        bytes[TECH_MP_OFFSET + 9] = 3; // pc_1 slot 1
        bytes[TECH_CONTROL_OFFSET + 9 * 11 + 5] = 9;
        bytes[TECH_CONTROL_OFFSET + 9 * 11 + 6] = 0x80;
        bytes[TECH_CONTROL_OFFSET + 9 * 11 + 7] = 0x80;
        bytes[TECH_EFFECT_OFFSET + 9 * 12] = 0x00;
        bytes[TECH_EFFECT_OFFSET + 9 * 12 + 1] = 5;
        bytes[TECH_TARGETING_OFFSET + 18] = 0x80;

        // pc_0 TP deltas: slot 0 = 5, slot 1 = 10, slot 2 = 0 (mid-tree awakened), slot 3 = 45.
        bytes[TECH_TP_OFFSET..TECH_TP_OFFSET + 2].copy_from_slice(&5u16.to_le_bytes());
        bytes[TECH_TP_OFFSET + 2..TECH_TP_OFFSET + 4].copy_from_slice(&10u16.to_le_bytes());
        bytes[TECH_TP_OFFSET + 4..TECH_TP_OFFSET + 6].copy_from_slice(&0u16.to_le_bytes());
        bytes[TECH_TP_OFFSET + 6..TECH_TP_OFFSET + 8].copy_from_slice(&45u16.to_le_bytes());
        // pc_3 TP deltas: slots 0..1 = 0 (innate starting techs), slot 2 = 5.
        bytes[TECH_TP_OFFSET + (3 * 8 + 2) * 2..TECH_TP_OFFSET + (3 * 8 + 2) * 2 + 2]
            .copy_from_slice(&5u16.to_le_bytes());

        // Dual tech 57 -> group 0 (mask 0xC0 = pc_0 + pc_1), slots [1, 1, 255] => mp = 2 + 3 = 5.
        // Uses two active effect slots [1, 2, 0x80] -> summed power = 12 + 14 = 26.
        write_fixed(
            &mut bytes,
            TECH_NAMES_OFFSET + 57 * 11,
            11,
            "AuraSpin",
            Some(0x2F),
        );
        bytes[TECH_CONTROL_OFFSET + 57 * 11 + 3] = 0x82;
        bytes[TECH_CONTROL_OFFSET + 57 * 11 + 5] = 1;
        bytes[TECH_CONTROL_OFFSET + 57 * 11 + 6] = 2;
        bytes[TECH_CONTROL_OFFSET + 57 * 11 + 7] = 0x80;
        bytes[TECH_MENU_GROUPS_OFFSET + 7] = 0xC0;
        bytes[TECH_COMBO_REQS_OFFSET..TECH_COMBO_REQS_OFFSET + 3].copy_from_slice(&[1, 1, 255]);
        bytes[TECH_TARGETING_OFFSET + 57 * 2] = 0x08; // AllScreen

        // Triple tech 102 -> group 0 (mask 0xE0 = pc_0+pc_1+pc_2), slots [1, 1, 1].
        bytes[TECH_MP_OFFSET + 17] = 4; // pc_2 slot 1
        bytes[TECH_MENU_GROUPS_OFFSET + 22] = 0xE0;
        bytes[TECH_COMBO_REQS_OFFSET + 45 * 3..TECH_COMBO_REQS_OFFSET + 45 * 3 + 3]
            .copy_from_slice(&[1, 1, 1]);

        // Triple tech 112 -> sentinel [0xFF, 0xFF, 0xFF] must yield mp_cost = 0 cleanly.
        bytes[TECH_MENU_GROUPS_OFFSET + 22 + 10] = 0x62;
        bytes[TECH_COMBO_REQS_OFFSET + (112 - 57) * 3..TECH_COMBO_REQS_OFFSET + (112 - 57) * 3 + 3]
            .copy_from_slice(&[0xFF, 0xFF, 0xFF]);

        // Enemy 0 (Weak Lightning = 0x02, Immune Shadow = 0x00, Resist Water = 0x08, Absorb Fire = 0x84).
        write_fixed(&mut bytes, ENEMY_NAMES_OFFSET, 11, "Slime", None);
        bytes[ENEMY_STATS_OFFSET..ENEMY_STATS_OFFSET + 2].copy_from_slice(&120u16.to_le_bytes());
        bytes[ENEMY_STATS_OFFSET + 2] = 3;
        bytes[ENEMY_STATS_OFFSET + 4] = 0x42; // Sleep + Poison immune
        bytes[ENEMY_STATS_OFFSET + 9] = 10;
        bytes[ENEMY_STATS_OFFSET + 10] = 4;
        bytes[ENEMY_STATS_OFFSET + 11] = 24;
        bytes[ENEMY_STATS_OFFSET + 12] = 9;
        bytes[ENEMY_STATS_OFFSET + 13] = 6;
        bytes[ENEMY_STATS_OFFSET + 14] = 11;
        bytes[ENEMY_STATS_OFFSET + 15] = 8;
        bytes[ENEMY_STATS_OFFSET + 16..ENEMY_STATS_OFFSET + 20]
            .copy_from_slice(&[0x02, 0x00, 0x08, 0x84]);
        bytes[ENEMY_REWARDS_OFFSET..ENEMY_REWARDS_OFFSET + 2].copy_from_slice(&25u16.to_le_bytes());
        bytes[ENEMY_REWARDS_OFFSET + 2..ENEMY_REWARDS_OFFSET + 4]
            .copy_from_slice(&40u16.to_le_bytes());
        bytes[ENEMY_REWARDS_OFFSET + 4] = 0xBD;
        bytes[ENEMY_REWARDS_OFFSET + 5] = 0x01;
        bytes[ENEMY_REWARDS_OFFSET + 6] = 2;

        // Shop 0.
        bytes[SHOP_PTRS_OFFSET..SHOP_PTRS_OFFSET + 2].copy_from_slice(&0x2C9Du16.to_le_bytes());
        bytes[0x0C_2C9D..0x0C_2CA0].copy_from_slice(&[0x01, 0xBD, 0x00]);

        RomImage::from_bytes(bytes).expect("synthetic rom")
    }

    #[test]
    fn extracts_characters_items_techs_enemies_and_shops_from_synthetic_rom() {
        let rom = build_synthetic_tables_rom();
        let dict = SubstringDictionary::default();

        let chars = extract_characters(&rom).expect("characters");
        assert_eq!(chars.len(), 7);
        let pc0 = &chars["pc_0"];
        assert_eq!(pc0.name, "Hero");
        assert_eq!(pc0.level, 1);
        assert_eq!(pc0.base_stats.hp, 70);
        assert_eq!(pc0.hit, 8);
        assert_eq!(pc0.evade, 8);
        assert_eq!(pc0.exp_to_next, vec![20, 40]);
        let growth = pc0.growth.as_ref().expect("pc_0 growth");
        assert_eq!(
            growth.hp_tiers,
            vec![
                LevelGrowthTier {
                    max_level: 10,
                    gain: 13,
                },
                LevelGrowthTier {
                    max_level: 99,
                    gain: 21,
                },
            ]
        );
        assert_eq!(growth.power_rate, 133);
        assert_eq!(growth.magic_rate, 50);
        assert_eq!(
            pc0.starting_equipment,
            vec!["item_124", "item_091", "item_001"]
        );
        assert_eq!(
            pc0.learnable_techs,
            vec![
                TechLearnEntry {
                    tech_id: "tech_002".to_string(),
                    tp_required: 10,
                },
                TechLearnEntry {
                    tech_id: "tech_003".to_string(),
                    tp_required: 10,
                },
                TechLearnEntry {
                    tech_id: "tech_004".to_string(),
                    tp_required: 55,
                },
            ]
        );
        let pc3 = &chars["pc_3"];
        assert_eq!(pc3.starting_techs, vec!["tech_025", "tech_026"]);
        assert_eq!(
            pc3.learnable_techs,
            vec![TechLearnEntry {
                tech_id: "tech_027".to_string(),
                tp_required: 5,
            }]
        );

        let items = extract_items(&rom, &dict).expect("items");
        assert_eq!(items.len(), 7);
        let weapon = &items["item_001"];
        assert_eq!(weapon.name, "Wood Blade");
        assert_eq!(weapon.kind, ItemKind::Weapon);
        assert_eq!(weapon.power, 3);
        assert_eq!(weapon.crit_rate, 10);
        assert_eq!(weapon.magic_bonus, 2);
        assert_eq!(weapon.equip_users, vec!["pc_0"]);
        assert_eq!(weapon.price, 100);
        assert_eq!(weapon.description, "Light blade");

        let armor = &items["item_091"];
        assert!(armor.equip_users.is_empty());

        let acc = &items["item_148"];
        assert_eq!(acc.kind, ItemKind::Accessory);
        assert_eq!(acc.power, 0);
        assert_eq!(acc.power_bonus, 10);
        assert_eq!(acc.defense_bonus, 10);

        let potion = &items["item_189"];
        assert_eq!(potion.kind, ItemKind::Consumable);
        assert_eq!(potion.power, 50);
        assert_eq!(potion.price, 10);
        assert!(!potion.targets_all_allies);

        let panacea = &items["item_198"];
        assert_eq!(panacea.cures_status.len(), 7);

        let revive_herb = &items["item_199"];
        assert!(revive_herb.revive);
        assert_eq!(revive_herb.power, 50);

        let party_elixir = &items["item_200"];
        assert!(party_elixir.targets_all_allies);
        assert_eq!(party_elixir.power, 999);
        assert_eq!(party_elixir.mp_restore, 99);

        let techs = extract_techs(&rom, &dict).expect("techs");
        assert_eq!(techs.len(), 116);
        let t1 = &techs["tech_001"];
        assert_eq!(t1.name, "Spin");
        assert_eq!(t1.kind, TechKind::Single);
        assert_eq!(t1.mp_cost, 2);
        assert_eq!(t1.power, 12);
        assert_eq!(t1.element, Element::Physical);
        assert!(!t1.is_magic);
        assert_eq!(t1.hit_count, 1);
        assert_eq!(t1.aoe, AoeGeometry::CasterRing { radius_px: 48 });

        let t2 = &techs["tech_002"];
        assert_eq!(t2.element, Element::Lightning);
        assert!(t2.is_magic);
        assert_eq!(t2.power, 14);

        let t6 = &techs["tech_006"];
        assert!(t6.revive);
        assert!(t6.is_heal);
        assert!(t6.targets_allies);
        assert_eq!(t6.power, 80);
        assert_eq!(t6.cures_status.len(), 7);

        let t7 = &techs["tech_007"];
        assert_eq!(t7.hit_count, 4);
        assert_eq!(t7.power, 29);

        let t9 = &techs["tech_009"];
        assert!(t9.is_heal);
        assert!(t9.targets_allies);
        assert_eq!(t9.power, 40);

        let t57 = &techs["tech_057"];
        assert_eq!(t57.kind, TechKind::Dual);
        assert_eq!(t57.participants, vec!["pc_0", "pc_1"]);
        assert_eq!(t57.mp_cost, 5);
        assert_eq!(t57.power, 26);
        assert_eq!(t57.element, Element::Lightning);
        assert!(t57.is_magic);
        assert_eq!(t57.aoe, AoeGeometry::AllScreen);

        let t102 = &techs["tech_102"];
        assert_eq!(t102.kind, TechKind::Triple);
        assert_eq!(t102.participants, vec!["pc_0", "pc_1", "pc_2"]);
        assert_eq!(t102.mp_cost, 9);

        let t112 = &techs["tech_112"];
        assert_eq!(t112.mp_cost, 0);

        let enemies = extract_enemies(&rom).expect("enemies");
        assert_eq!(enemies.len(), 1);
        let slime = &enemies["enemy_000"];
        assert_eq!(slime.name, "Slime");
        assert_eq!(slime.level, 3);
        assert_eq!(slime.stats.hp, 120);
        assert_eq!(slime.hit, 24);
        assert_eq!(slime.evade, 9);
        assert_eq!(slime.exp, 25);
        assert_eq!(slime.gold, 40);
        assert_eq!(slime.tech_points, 2);
        assert_eq!(slime.drop_item.as_deref(), Some("item_189"));
        assert_eq!(slime.charm_item.as_deref(), Some("item_001"));
        assert_eq!(
            slime.status_immunities,
            vec![StatusEffect::Sleep, StatusEffect::Poison]
        );
        assert_eq!(
            slime.elemental_affinities.get(&Element::Lightning).copied(),
            Some(ElementAffinity::Weak)
        );
        assert_eq!(
            slime.elemental_affinities.get(&Element::Shadow).copied(),
            Some(ElementAffinity::Immune)
        );
        assert_eq!(
            slime.elemental_affinities.get(&Element::Water).copied(),
            Some(ElementAffinity::Resist)
        );
        assert_eq!(
            slime.elemental_affinities.get(&Element::Fire).copied(),
            Some(ElementAffinity::Absorb)
        );
        assert_eq!(decode_element_affinity(0x04), ElementAffinity::Normal);

        let shops = extract_shops(&rom).expect("shops");
        assert_eq!(shops.len(), 1);
        let s0 = &shops["shop_00"];
        assert_eq!(s0.items, vec!["item_001", "item_189"]);
        assert_eq!(extract_vehicle_name(&rom).as_deref(), Some("Wing"));
    }

    fn wrap_lzss_literals_for_test(payload: &[u8]) -> Vec<u8> {
        let full_groups = payload.len() / 8;
        let rem = payload.len() % 8;
        let main_len = full_groups * 9;
        let mut out = Vec::with_capacity(2 + main_len + 4 + rem);
        out.extend_from_slice(&(main_len as u16).to_le_bytes());
        for g in 0..full_groups {
            out.push(0x00);
            out.extend_from_slice(&payload[g * 8..(g + 1) * 8]);
        }
        if rem > 0 {
            out.push(rem as u8);
            out.extend_from_slice(&[0x00, 0x00]);
            out.push(0x00);
            out.extend_from_slice(&payload[full_groups * 8..]);
        }
        out.push(0x00);
        out
    }

    #[test]
    fn extracts_all_seven_character_and_vehicle_names_from_lzss_initial_sram() {
        let mut bytes = vec![0u8; crate::rom::HIROM_4MB_SIZE];
        let mut sram = vec![0u8; INITIAL_SRAM_NAMES_OFFSET + 8 * INITIAL_SRAM_NAME_STRIDE];
        let expected = [
            "Alpha", "Bravo", "Clara", "Dante", "Elena", "Felix", "Grace",
        ];
        for (i, name) in expected.iter().enumerate() {
            write_fixed(
                &mut sram,
                INITIAL_SRAM_NAMES_OFFSET + i * INITIAL_SRAM_NAME_STRIDE,
                6,
                name,
                None,
            );
        }
        write_fixed(
            &mut sram,
            INITIAL_SRAM_NAMES_OFFSET + VEHICLE_NAME_SLOT * INITIAL_SRAM_NAME_STRIDE,
            6,
            "Skiff",
            None,
        );
        let lz = wrap_lzss_literals_for_test(&sram);
        bytes[INITIAL_SRAM_LZSS_OFFSET..INITIAL_SRAM_LZSS_OFFSET + lz.len()].copy_from_slice(&lz);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let chars = extract_characters(&rom).expect("extract_characters");
        for (i, name) in expected.iter().enumerate() {
            assert_eq!(chars[&format!("pc_{i}")].name, *name);
        }
        assert_eq!(extract_vehicle_name(&rom).as_deref(), Some("Skiff"));
    }
}
