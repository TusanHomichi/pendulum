use std::collections::BTreeMap;

use pendulum_schema::{
    AoeGeometry, CharacterDef, CharacterStats, Element, ElementAffinity, EnemyDef, ItemDef,
    ItemKind, MultipartRole, RecordEntry, RecordTable, ShopDef, TechDef, TechKind, TechLearnEntry,
};

use crate::export::ImportError;
use crate::rom::RomImage;
use crate::text::{SubstringDictionary, decode_compressed_inline, decode_fixed_name};

const CHAR_STATS_OFFSET: usize = 0x0C_0000;
const CHAR_STATS_STRIDE: usize = 0x50;
const CHAR_COUNT: usize = 7;
const CHAR_NAMES_OFFSET: usize = 0x1B_006E;
const CHAR_NAMES_STRIDE: usize = 7;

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

const TECH_COUNT: usize = 116;
const TECH_NAMES_OFFSET: usize = 0x0C_15C4;
const TECH_TARGETING_OFFSET: usize = 0x0C_1ACB;
const TECH_CONTROL_OFFSET: usize = 0x0C_1BEB;
const TECH_EFFECT_OFFSET: usize = 0x0C_213F;
const TECH_EFFECT_COUNT: usize = 85;
const TECH_MP_OFFSET: usize = 0x0C_253B;
const TECH_TP_OFFSET: usize = 0x0C_261A;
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

/// Extracts the 7 playable characters (`pc_0`..`pc_6`) and their starting stats/equipment.
pub fn extract_characters(rom: &RomImage) -> Result<RecordTable<CharacterDef>, ImportError> {
    let mut records = BTreeMap::new();

    for i in 0..CHAR_COUNT {
        let base = CHAR_STATS_OFFSET + i * CHAR_STATS_STRIDE;
        let c = rom.slice(base, CHAR_STATS_STRIDE)?;
        let name_raw = rom.slice(CHAR_NAMES_OFFSET + i * CHAR_NAMES_STRIDE, 6)?;
        let decoded_name = decode_fixed_name(name_raw, false);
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

        let mut learnable_techs = Vec::new();
        for slot in 1..8 {
            let tp_required = rom.read_u16(TECH_TP_OFFSET + (i * 8 + slot) * 2)?;
            if tp_required > 0 {
                learnable_techs.push(TechLearnEntry {
                    tech_id: format!("tech_{:03}", i * 8 + slot + 1),
                    tp_required,
                });
            }
        }

        records.insert(
            format!("pc_{i}"),
            RecordEntry::Value(CharacterDef {
                name,
                sprite: format!("pc_{i}"),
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
                starting_techs: vec![format!("tech_{:03}", i * 8 + 1)],
                learnable_techs,
                starting_equipment,
            }),
        );
    }

    Ok(RecordTable(records))
}

/// Extracts all non-empty items (`item_001`..`item_241`) with categories, stats, prices, and descriptions.
pub fn extract_items(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<RecordTable<ItemDef>, ImportError> {
    let mut records = BTreeMap::new();

    for idx in 1..ITEM_COUNT {
        let raw_name = rom.slice(ITEM_NAMES_OFFSET + idx * 11, 11)?;
        let name = decode_fixed_name(raw_name, true);
        if name.is_empty() {
            continue;
        }

        let (kind, power, price) = match idx {
            0x01..=0x5A => (
                ItemKind::Weapon,
                u16::from(rom.read_u8(WEAPON_STATS_OFFSET + idx * 5)?),
                u32::from(rom.read_u16(EQUIP_PRICE_OFFSET + idx * 6 + 1)?),
            ),
            0x5B..=0x7B => (
                ItemKind::Armor,
                u16::from(rom.read_u8(ARMOR_STATS_OFFSET + (idx - 0x5B) * 3)?),
                u32::from(rom.read_u16(EQUIP_PRICE_OFFSET + idx * 6 + 1)?),
            ),
            0x7C..=0x93 => (
                ItemKind::Helm,
                u16::from(rom.read_u8(ARMOR_STATS_OFFSET + (idx - 0x5B) * 3)?),
                u32::from(rom.read_u16(EQUIP_PRICE_OFFSET + idx * 6 + 1)?),
            ),
            0x94..=0xBC => (
                ItemKind::Accessory,
                u16::from(rom.read_u8(ACCESSORY_STATS_OFFSET + (idx - 0x94) * 4 + 1)?),
                u32::from(rom.read_u16(ACCESSORY_PRICE_OFFSET + (idx - 0x94) * 4 + 1)?),
            ),
            0xBD..=0xD6 => {
                let rec = rom.slice(CONSUMABLE_STATS_OFFSET + (idx - 0xBD) * 4, 4)?;
                let power = u16::from(rec[2]) * u16::from(rec[3]);
                let price =
                    u32::from(rom.read_u16(CONSUMABLE_PRICE_OFFSET + (idx - 0xBD) * 3 + 1)?);
                (ItemKind::Consumable, power, price)
            }
            _ => (
                ItemKind::KeyItem,
                0,
                u32::from(rom.read_u16(CONSUMABLE_PRICE_OFFSET + (idx - 0xBD) * 3 + 1)?),
            ),
        };

        let description = read_bank_0c_compressed(rom, dict, ITEM_DESC_PTRS_OFFSET + idx * 2)?;

        records.insert(
            format!("item_{idx:03}"),
            RecordEntry::Value(ItemDef {
                name,
                kind,
                price,
                power,
                description,
                ..ItemDef::default()
            }),
        );
    }

    Ok(RecordTable(records))
}

/// Extracts all 116 player single, dual, and triple techs (`tech_001`..`tech_116`).
pub fn extract_techs(
    rom: &RomImage,
    dict: &SubstringDictionary,
) -> Result<RecordTable<TechDef>, ImportError> {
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
        let eff_idx = usize::from(ctrl[5] & 0x7F);
        let power = if eff_idx < TECH_EFFECT_COUNT {
            u16::from(rom.read_u8(TECH_EFFECT_OFFSET + eff_idx * 12 + 9)?)
        } else {
            0
        };

        let targeting = rom.slice(TECH_TARGETING_OFFSET + idx * 2, 2)?;
        let aoe = decode_aoe_geometry(targeting[0], targeting[1]);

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
            RecordEntry::Value(TechDef {
                name,
                kind,
                mp_cost,
                power,
                aoe,
                participants,
                required_techs,
                participant_mp_costs,
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description,
                is_heal: false,
                targets_allies: false,
            }),
        );
    }

    Ok(RecordTable(records))
}

/// Extracts all non-empty enemy records (`enemy_000`..`enemy_255`) and drop/charm links.
pub fn extract_enemies(rom: &RomImage) -> Result<RecordTable<EnemyDef>, ImportError> {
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
        let id = format!("enemy_{idx:03}");

        records.insert(
            id.clone(),
            RecordEntry::Value(EnemyDef {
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
                exp: u32::from(u16::from_le_bytes([rewards[0], rewards[1]])),
                gold: u32::from(u16::from_le_bytes([rewards[2], rewards[3]])),
                tech_points: u16::from(rewards[6]),
                drop_item,
                charm_item,
                elemental_affinities,
                status_immunities: Vec::new(),
                ai_script: None,
                multipart_group: None,
                multipart_role: MultipartRole::Standard,
                protected_while_parts_alive: false,
                phase_transitions: Vec::new(),
            }),
        );
    }

    Ok(RecordTable(records))
}

/// Extracts all non-empty shop inventories (`shop_00`..`shop_23`).
pub fn extract_shops(rom: &RomImage) -> Result<RecordTable<ShopDef>, ImportError> {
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
            RecordEntry::Value(ShopDef {
                name: format!("Shop {idx:02}"),
                items,
            }),
        );
    }

    Ok(RecordTable(records))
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

pub(crate) fn decode_element_affinity(raw: u8) -> ElementAffinity {
    match raw {
        0xFF => ElementAffinity::Immune,
        r if (r & 0x80) != 0 => ElementAffinity::Absorb,
        1..=0x0F => ElementAffinity::Weak,
        0x20..=0x7F => ElementAffinity::Resist,
        _ => ElementAffinity::Normal,
    }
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
        0x08 => AoeGeometry::AllScreen,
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

        // Character 0 stats & name.
        let pc0 = CHAR_STATS_OFFSET;
        bytes[pc0 + 3..pc0 + 5].copy_from_slice(&70u16.to_le_bytes());
        bytes[pc0 + 7..pc0 + 9].copy_from_slice(&8u16.to_le_bytes());
        bytes[pc0 + 11] = 5;
        bytes[pc0 + 12] = 8;
        bytes[pc0 + 13] = 12;
        bytes[pc0 + 14] = 5;
        bytes[pc0 + 17] = 2;
        bytes[pc0 + 18] = 1;
        bytes[pc0 + 39] = 0x7C;
        bytes[pc0 + 40] = 0x5B;
        bytes[pc0 + 41] = 0x01;
        write_fixed(&mut bytes, CHAR_NAMES_OFFSET, 6, "Hero", None);

        // Item 1 (Weapon), 0x5B (Armor), 0xBD (Consumable).
        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 11,
            11,
            "Wood Blade",
            Some(0x20),
        );
        bytes[WEAPON_STATS_OFFSET + 5] = 3;
        bytes[EQUIP_PRICE_OFFSET + 6 + 1..EQUIP_PRICE_OFFSET + 6 + 3]
            .copy_from_slice(&100u16.to_le_bytes());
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

        write_fixed(
            &mut bytes,
            ITEM_NAMES_OFFSET + 0xBD * 11,
            11,
            "Potion",
            Some(0xFF),
        );
        bytes[CONSUMABLE_STATS_OFFSET..CONSUMABLE_STATS_OFFSET + 4]
            .copy_from_slice(&[128, 128, 1, 50]);
        bytes[CONSUMABLE_PRICE_OFFSET + 1..CONSUMABLE_PRICE_OFFSET + 3]
            .copy_from_slice(&10u16.to_le_bytes());

        // Single tech 1 (pc_0), single tech 9 (pc_1), dual tech 57 (pc_0+pc_1), triple tech 102 & 112 (sentinel).
        write_fixed(&mut bytes, TECH_NAMES_OFFSET + 11, 11, "Spin", Some(0x2F));
        bytes[TECH_MP_OFFSET + 1] = 2;
        bytes[TECH_CONTROL_OFFSET + 11 + 5] = 1;
        bytes[TECH_EFFECT_OFFSET + 12 + 9] = 12;
        bytes[TECH_TARGETING_OFFSET + 2] = 0x12; // CasterRing
        bytes[TECH_TARGETING_OFFSET + 3] = 3;

        bytes[TECH_MP_OFFSET + 9] = 3; // pc_1 slot 1
        bytes[TECH_TP_OFFSET + 2..TECH_TP_OFFSET + 4].copy_from_slice(&10u16.to_le_bytes());
        bytes[TECH_TP_OFFSET + 4..TECH_TP_OFFSET + 6].copy_from_slice(&45u16.to_le_bytes());

        // Dual tech 57 -> group 0 (mask 0xC0 = pc_0 + pc_1), slots [1, 1, 255] => mp = 2 + 3 = 5.
        write_fixed(
            &mut bytes,
            TECH_NAMES_OFFSET + 57 * 11,
            11,
            "AuraSpin",
            Some(0x2F),
        );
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

        // Enemy 0.
        write_fixed(&mut bytes, ENEMY_NAMES_OFFSET, 11, "Slime", None);
        bytes[ENEMY_STATS_OFFSET..ENEMY_STATS_OFFSET + 2].copy_from_slice(&120u16.to_le_bytes());
        bytes[ENEMY_STATS_OFFSET + 2] = 3;
        bytes[ENEMY_STATS_OFFSET + 9] = 10;
        bytes[ENEMY_STATS_OFFSET + 10] = 4;
        bytes[ENEMY_STATS_OFFSET + 13] = 6;
        bytes[ENEMY_STATS_OFFSET + 14] = 11;
        bytes[ENEMY_STATS_OFFSET + 15] = 8;
        bytes[ENEMY_STATS_OFFSET + 16..ENEMY_STATS_OFFSET + 20]
            .copy_from_slice(&[0x05, 0xFF, 0x28, 0x80]);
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
        assert_eq!(chars.0.len(), 7);
        let RecordEntry::Value(pc0) = &chars.0["pc_0"] else {
            panic!("expected pc_0");
        };
        assert_eq!(pc0.name, "Hero");
        assert_eq!(pc0.level, 1);
        assert_eq!(pc0.base_stats.hp, 70);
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
                    tp_required: 45,
                },
            ]
        );

        let items = extract_items(&rom, &dict).expect("items");
        assert_eq!(items.0.len(), 3);
        let RecordEntry::Value(weapon) = &items.0["item_001"] else {
            panic!("expected item_001");
        };
        assert_eq!(weapon.name, "Wood Blade");
        assert_eq!(weapon.kind, ItemKind::Weapon);
        assert_eq!(weapon.power, 3);
        assert_eq!(weapon.price, 100);
        assert_eq!(weapon.description, "Light blade");

        let RecordEntry::Value(potion) = &items.0["item_189"] else {
            panic!("expected item_189");
        };
        assert_eq!(potion.kind, ItemKind::Consumable);
        assert_eq!(potion.power, 50);
        assert_eq!(potion.price, 10);

        let techs = extract_techs(&rom, &dict).expect("techs");
        assert_eq!(techs.0.len(), 116);
        let RecordEntry::Value(t1) = &techs.0["tech_001"] else {
            panic!("expected tech_001");
        };
        assert_eq!(t1.name, "Spin");
        assert_eq!(t1.kind, TechKind::Single);
        assert_eq!(t1.mp_cost, 2);
        assert_eq!(t1.power, 12);
        assert_eq!(t1.aoe, AoeGeometry::CasterRing { radius_px: 48 });

        let RecordEntry::Value(t57) = &techs.0["tech_057"] else {
            panic!("expected tech_057");
        };
        assert_eq!(t57.kind, TechKind::Dual);
        assert_eq!(t57.participants, vec!["pc_0", "pc_1"]);
        assert_eq!(t57.mp_cost, 5);
        assert_eq!(t57.aoe, AoeGeometry::AllScreen);

        let RecordEntry::Value(t102) = &techs.0["tech_102"] else {
            panic!("expected tech_102");
        };
        assert_eq!(t102.kind, TechKind::Triple);
        assert_eq!(t102.participants, vec!["pc_0", "pc_1", "pc_2"]);
        assert_eq!(t102.mp_cost, 9);

        let RecordEntry::Value(t112) = &techs.0["tech_112"] else {
            panic!("expected tech_112");
        };
        assert_eq!(t112.mp_cost, 0);

        let enemies = extract_enemies(&rom).expect("enemies");
        assert_eq!(enemies.0.len(), 1);
        let RecordEntry::Value(slime) = &enemies.0["enemy_000"] else {
            panic!("expected enemy_000");
        };
        assert_eq!(slime.name, "Slime");
        assert_eq!(slime.level, 3);
        assert_eq!(slime.stats.hp, 120);
        assert_eq!(slime.exp, 25);
        assert_eq!(slime.gold, 40);
        assert_eq!(slime.tech_points, 2);
        assert_eq!(slime.drop_item.as_deref(), Some("item_189"));
        assert_eq!(slime.charm_item.as_deref(), Some("item_001"));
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

        let shops = extract_shops(&rom).expect("shops");
        assert_eq!(shops.0.len(), 1);
        let RecordEntry::Value(s0) = &shops.0["shop_00"] else {
            panic!("expected shop_00");
        };
        assert_eq!(s0.items, vec!["item_001", "item_189"]);
    }
}
