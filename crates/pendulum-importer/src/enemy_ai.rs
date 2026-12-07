use std::collections::BTreeMap;

use pendulum_schema::{
    AoeGeometry, Element, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyDef,
    EnemyTargetPolicy, RecordEntry, RecordTable, StatusEffect,
};

use crate::export::ImportError;
use crate::rom::RomImage;

/// Bank `$0C` pointer table mapping `enemy_000..=enemy_255` to clean-room AI rule bytecode.
pub const ENEMY_AI_PTRS_OFFSET: usize = 0x0C_9600;
const ENEMY_AI_BANK_BASE: usize = 0x0C_0000;
const ENEMY_AI_DATA_MIN_PTR: usize = 0x9800;
const ENEMY_AI_MAX_BYTES: usize = 512;
const ENEMY_AI_MAX_RULES: usize = 16;
const RULE_BYTE_LEN: usize = 7;

/// Extracts enemy turn and counter AI scripts (`data/enemy_ai.json`) and links
/// [`EnemyDef::ai_script`] for every enemy with a valid AI rule block.
pub fn extract_enemy_ai(
    rom: &RomImage,
    enemies: &mut RecordTable<EnemyDef>,
) -> Result<RecordTable<EnemyAiDef>, ImportError> {
    let mut ai_records = BTreeMap::new();

    for (enemy_id, entry) in &mut enemies.0 {
        let RecordEntry::Value(enemy) = entry else {
            continue;
        };
        let Some(idx) = enemy_id
            .strip_prefix("enemy_")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        if idx >= 256 {
            continue;
        }

        let ptr16 = usize::from(rom.read_u16(ENEMY_AI_PTRS_OFFSET + idx * 2)?);
        if ptr16 < ENEMY_AI_DATA_MIN_PTR {
            continue;
        }

        let start = ENEMY_AI_BANK_BASE + ptr16;
        let avail = ENEMY_AI_MAX_BYTES.min(rom.bytes().len().saturating_sub(start));
        let bytes = rom.slice(start, avail)?;
        let Some(ai_def) = parse_enemy_ai_stream(bytes) else {
            continue;
        };

        let ai_id = format!("ai_enemy_{idx:03}");
        enemy.ai_script = Some(ai_id.clone());
        ai_records.insert(ai_id, RecordEntry::Value(ai_def));
    }

    Ok(RecordTable(ai_records))
}

fn parse_enemy_ai_stream(bytes: &[u8]) -> Option<EnemyAiDef> {
    let mut turn_rules = Vec::new();
    let mut counter_rules = Vec::new();
    let mut in_counters = false;
    let mut pos = 0usize;

    while pos < bytes.len() {
        let marker = bytes[pos];
        if marker == 0xFF {
            break;
        }
        if marker == 0xFE {
            if in_counters {
                break;
            }
            in_counters = true;
            pos += 1;
            continue;
        }

        if pos + RULE_BYTE_LEN > bytes.len() {
            break;
        }
        let Ok(chunk): Result<[u8; RULE_BYTE_LEN], _> = bytes[pos..pos + RULE_BYTE_LEN].try_into()
        else {
            break;
        };
        let Some(rule) = decode_ai_rule(chunk) else {
            break;
        };
        pos += RULE_BYTE_LEN;

        let dest = if in_counters {
            &mut counter_rules
        } else {
            &mut turn_rules
        };
        if dest.len() < ENEMY_AI_MAX_RULES {
            dest.push(rule);
        }
    }

    if turn_rules.is_empty() && counter_rules.is_empty() {
        None
    } else {
        Some(EnemyAiDef {
            turn_rules,
            counter_rules,
        })
    }
}

fn decode_ai_rule(
    [
        cond_op,
        cond_a,
        cond_b,
        cooldown,
        act_op,
        act_param,
        target_and_elem,
    ]: [u8; RULE_BYTE_LEN],
) -> Option<EnemyAiRule> {
    let condition = match cond_op {
        0x00 => EnemyAiCondition::Always,
        0x01 => EnemyAiCondition::HpBelowPct {
            pct: cond_a.clamp(1, 100),
        },
        0x02 => EnemyAiCondition::HpAtOrAbovePct {
            pct: cond_a.min(100),
        },
        0x03 => {
            let every = u16::from(cond_a.max(1));
            EnemyAiCondition::TurnModulo {
                every,
                offset: u16::from(cond_b) % every,
            }
        }
        0x04 => EnemyAiCondition::AliveAlliesLessThan {
            count: usize::from(cond_a.max(1)),
        },
        0x05 => EnemyAiCondition::MultipartPartsAlive {
            min: usize::from(cond_a.max(1)),
        },
        0x06 => EnemyAiCondition::MultipartPartsDead,
        0x07 => EnemyAiCondition::OnDamaged,
        0x08 => EnemyAiCondition::OnPhysicalHit,
        0x09 => EnemyAiCondition::OnElementHit {
            element: decode_ai_element(cond_a),
        },
        _ => return None,
    };

    let elem_nibble = target_and_elem >> 4;
    let target_nibble = target_and_elem & 0x0F;
    let action = match act_op {
        0x01 => EnemyAiAction::Attack {
            label: format!("Attack {act_param:02X}"),
            power_pct: u16::from(act_param).clamp(50, 250),
            element: decode_ai_element(elem_nibble),
            target: decode_ai_target(target_nibble),
            inflicts_status: Vec::new(),
        },
        0x02 => EnemyAiAction::Skill {
            label: format!("Tech {act_param:02X}"),
            power: u16::from(act_param.max(1)) * 4,
            element: decode_ai_element(elem_nibble),
            aoe: if target_nibble == 4 {
                AoeGeometry::AllScreen
            } else {
                AoeGeometry::Single
            },
            target: decode_ai_target(target_nibble),
            inflicts_status: Vec::new(),
        },
        0x03 => EnemyAiAction::Heal {
            label: format!("Mend {act_param:02X}"),
            power: u16::from(act_param.max(1)) * 8,
            target: if target_nibble == 5 {
                EnemyTargetPolicy::AllEnemies
            } else {
                EnemyTargetPolicy::SelfTarget
            },
        },
        0x04 => EnemyAiAction::Buff {
            label: format!("Guard {act_param:02X}"),
            statuses: vec![decode_ai_buff(act_param)],
            target: EnemyTargetPolicy::SelfTarget,
        },
        0x05 => EnemyAiAction::ReviveMultipartPart {
            label: format!("Restore {act_param:02X}"),
            hp_pct: act_param.clamp(1, 100),
        },
        _ => return None,
    };

    Some(EnemyAiRule {
        condition,
        action,
        cooldown_turns: u16::from(cooldown.min(10)),
    })
}

fn decode_ai_element(code: u8) -> Element {
    match code & 0x0F {
        1 => Element::Lightning,
        2 => Element::Water,
        3 => Element::Fire,
        4 => Element::Shadow,
        _ => Element::Physical,
    }
}

fn decode_ai_target(code: u8) -> EnemyTargetPolicy {
    match code & 0x0F {
        1 => EnemyTargetPolicy::LowestHp,
        2 => EnemyTargetPolicy::HighestHp,
        3 => EnemyTargetPolicy::SelfTarget,
        4 => EnemyTargetPolicy::AllParty,
        5 => EnemyTargetPolicy::AllEnemies,
        6 => EnemyTargetPolicy::DeadMultipartPart,
        _ => EnemyTargetPolicy::Rotating,
    }
}

fn decode_ai_buff(code: u8) -> StatusEffect {
    match code & 0x03 {
        1 => StatusEffect::Barrier,
        2 => StatusEffect::Haste,
        _ => StatusEffect::Protect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use pendulum_schema::CharacterStats;

    fn sample_enemy() -> EnemyDef {
        EnemyDef {
            name: "Sentinel".to_string(),
            sprite: "enemy_002".to_string(),
            level: 10,
            stats: CharacterStats {
                hp: 400,
                mp: 0,
                power: 20,
                speed: 12,
                magic: 15,
                defense: 12,
                magic_defense: 10,
            },
            exp: 80,
            gold: 120,
            tech_points: 5,
            drop_item: None,
            charm_item: None,
            elemental_affinities: BTreeMap::new(),
            status_immunities: Vec::new(),
            ai_script: None,
            multipart_group: None,
            multipart_role: Default::default(),
            protected_while_parts_alive: false,
            phase_transitions: Vec::new(),
        }
    }

    #[test]
    fn extracts_turn_and_counter_rules_and_links_enemy_scripts() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // enemy_002 pointer -> $0C:9800 (above ENEMY_AI_DATA_MIN_PTR).
        let ptr16: u16 = 0x9800;
        bytes[ENEMY_AI_PTRS_OFFSET + 4..ENEMY_AI_PTRS_OFFSET + 6]
            .copy_from_slice(&ptr16.to_le_bytes());
        // enemy_003 pointer -> $0C:1000 (below min ptr, ignored cleanly).
        bytes[ENEMY_AI_PTRS_OFFSET + 6..ENEMY_AI_PTRS_OFFSET + 8]
            .copy_from_slice(&0x1000u16.to_le_bytes());

        // Turn rules + 0xFE separator + Counter rules + 0xFF end.
        let stream = [
            // Turn rule 0: HpBelowPct(0 -> clamped 1), cooldown 2, Heal Self (param 5)
            0x01, 0, 0, 2, 0x03, 5, 0x03,
            // Turn rule 1: TurnModulo(every=3, offset=4 -> % 3 == 1), cooldown 0, AllParty Fire Skill
            0x03, 3, 4, 0, 0x02, 12, 0x34, 0xFE,
            // Counter rule 0: OnElementHit(Fire=3), cooldown 1, Buff Barrier (param 1)
            0x09, 3, 0, 1, 0x04, 1, 0x03, 0xFF,
        ];
        bytes[0x0C_9800..0x0C_9800 + stream.len()].copy_from_slice(&stream);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut enemies = RecordTable(BTreeMap::from([
            ("enemy_002".to_string(), RecordEntry::Value(sample_enemy())),
            ("enemy_003".to_string(), RecordEntry::Value(sample_enemy())),
        ]));

        let ai_table = extract_enemy_ai(&rom, &mut enemies).expect("extract ai");
        assert_eq!(ai_table.0.len(), 1);

        let RecordEntry::Value(e2) = &enemies.0["enemy_002"] else {
            panic!("enemy_002");
        };
        assert_eq!(e2.ai_script.as_deref(), Some("ai_enemy_002"));
        let RecordEntry::Value(e3) = &enemies.0["enemy_003"] else {
            panic!("enemy_003");
        };
        assert_eq!(e3.ai_script, None);

        let RecordEntry::Value(ai) = &ai_table.0["ai_enemy_002"] else {
            panic!("ai_enemy_002");
        };
        assert_eq!(ai.turn_rules.len(), 2);
        assert_eq!(
            ai.turn_rules[0].condition,
            EnemyAiCondition::HpBelowPct { pct: 1 }
        );
        assert_eq!(ai.turn_rules[0].cooldown_turns, 2);
        assert_eq!(
            ai.turn_rules[1].condition,
            EnemyAiCondition::TurnModulo {
                every: 3,
                offset: 1
            }
        );
        assert_eq!(
            ai.turn_rules[1].action,
            EnemyAiAction::Skill {
                label: "Tech 0C".to_string(),
                power: 48,
                element: Element::Fire,
                aoe: AoeGeometry::AllScreen,
                target: EnemyTargetPolicy::AllParty,
                inflicts_status: Vec::new(),
            }
        );
        assert_eq!(ai.counter_rules.len(), 1);
        assert_eq!(
            ai.counter_rules[0].condition,
            EnemyAiCondition::OnElementHit {
                element: Element::Fire
            }
        );
        assert_eq!(
            ai.counter_rules[0].action,
            EnemyAiAction::Buff {
                label: "Guard 01".to_string(),
                statuses: vec![StatusEffect::Barrier],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
    }
}
