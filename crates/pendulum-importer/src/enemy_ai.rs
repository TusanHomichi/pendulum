use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{
    AoeGeometry, Element, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule, EnemyDef,
    EnemyStatChange, EnemyStatKind, EnemyStatOp, EnemyTargetPolicy, StatusEffect,
};

use crate::export::ImportError;
use crate::rom::RomImage;
use crate::tables::{decode_element_affinity, decode_element_flags, decode_status_mask};

/// Bank `$0C` pointer table mapping `enemy_000..=enemy_255` to retail AI bytecode.
pub const ENEMY_AI_PTRS_OFFSET: usize = 0x0C_8B08;
const ENEMY_AI_BANK_BASE: usize = 0x0C_0000;
const ENEMY_AI_BANK_END: usize = 0x0D_0000;
const ENEMY_AI_DATA_MIN_PTR: usize = 0x8D08;
const ENEMY_AI_MAX_BYTES: usize = 1024;
const ENEMY_AI_MAX_RULES: usize = 16;

/// Bank `$0C` enemy tech control headers (`251` × 11 bytes for `tech_id = 5..=255`, indexed by `tech_id - 5`).
pub const ENEMY_TECH_CTRL_OFFSET: usize = 0x0C_7000;
const ENEMY_TECH_CTRL_STRIDE: usize = 11;
/// Bank `$0C` low-index enemy attack/tech control headers (`tech_id = 0..=4`).
pub const ENEMY_TECH_CTRL_LOW_OFFSET: usize = 0x0C_88C9;
/// Bank `$0C` enemy tech effect headers (`256` × 12 bytes, indexed by `tech_id`).
pub const ENEMY_TECH_EFFECT_OFFSET: usize = 0x0C_7AC9;
const ENEMY_TECH_EFFECT_STRIDE: usize = 12;
/// Bank `$0C` enemy tech targeting headers (`256` × 2 bytes, indexed by `tech_id`).
pub const ENEMY_TECH_TARGETING_OFFSET: usize = 0x0C_86C9;
const ENEMY_TECH_TARGETING_STRIDE: usize = 2;

const MAX_RAND4_DEPTH: usize = 4;

/// Extracts enemy turn and counter AI scripts (`data/enemy_ai.json`) and links
/// [`EnemyDef::ai_script`] for every enemy with a valid retail Bank `$0C` AI script.
pub fn extract_enemy_ai(
    rom: &RomImage,
    enemies: &mut BTreeMap<String, EnemyDef>,
) -> Result<BTreeMap<String, EnemyAiDef>, ImportError> {
    let mut sorted_ptrs = Vec::with_capacity(256);
    for idx in 0..256 {
        let ptr16 = usize::from(rom.read_u16(ENEMY_AI_PTRS_OFFSET + idx * 2)?);
        if ptr16 >= ENEMY_AI_DATA_MIN_PTR {
            sorted_ptrs.push(ptr16);
        }
    }
    sorted_ptrs.sort_unstable();
    sorted_ptrs.dedup();

    let known_enemies: BTreeSet<String> = enemies.keys().cloned().collect();
    let mut ai_records = BTreeMap::new();

    for (enemy_id, enemy) in enemies.iter_mut() {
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

        let next_idx = sorted_ptrs.partition_point(|&p| p <= ptr16);
        let next_cap = sorted_ptrs
            .get(next_idx)
            .map_or(ENEMY_AI_MAX_BYTES, |&next| next - ptr16)
            .min(ENEMY_AI_MAX_BYTES);

        let start = ENEMY_AI_BANK_BASE + ptr16;
        let avail = next_cap
            .min(ENEMY_AI_BANK_END.saturating_sub(start))
            .min(rom.bytes().len().saturating_sub(start));
        let bytes = rom.slice(start, avail)?;
        let Some(ai_def) = parse_enemy_ai_stream(rom, bytes, &known_enemies) else {
            continue;
        };

        let ai_id = format!("ai_enemy_{idx:03}");
        enemy.ai_script = Some(ai_id.clone());
        ai_records.insert(ai_id, ai_def);
    }

    Ok(ai_records)
}

fn parse_enemy_ai_stream(
    rom: &RomImage,
    bytes: &[u8],
    known_enemies: &BTreeSet<String>,
) -> Option<EnemyAiDef> {
    let mut turn_rules = Vec::new();
    let mut counter_rules = Vec::new();

    let mut section = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() && section < 2 {
        if bytes[pos] == 0xFF {
            pos += 1;
            section += 1;
            continue;
        }

        let cond_start = pos;
        let mut cond_end = None;
        while pos < bytes.len() {
            match bytes[pos] {
                0xFE => {
                    cond_end = Some(pos);
                    pos += 1;
                    break;
                }
                0xFF => {
                    pos += 1;
                    section += 1;
                    break;
                }
                _ => {
                    if pos + 4 > bytes.len() {
                        pos = bytes.len();
                        break;
                    }
                    pos += 4;
                }
            }
        }
        let Some(cond_end) = cond_end else {
            continue;
        };
        let cond_bytes = &bytes[cond_start..cond_end];
        if cond_bytes.is_empty() {
            continue;
        }

        let (next_pos, mut actions) = decode_action_stream(rom, bytes, pos, known_enemies);
        pos = next_pos;

        let Some(condition) = decode_condition_block(cond_bytes, section == 1, known_enemies)
        else {
            continue;
        };
        if actions.is_empty() {
            continue;
        }

        if section == 0 {
            if turn_rules.len() >= ENEMY_AI_MAX_RULES {
                continue;
            }
            if actions.len() == 1 || actions.iter().all(|a| a == &actions[0]) {
                turn_rules.push(EnemyAiRule {
                    condition,
                    action: actions[0].clone(),
                    cooldown_turns: 0,
                });
            } else if matches!(condition, EnemyAiCondition::Always) {
                let slots = actions
                    .len()
                    .min(ENEMY_AI_MAX_RULES.saturating_sub(turn_rules.len()));
                if slots == 1 {
                    turn_rules.push(EnemyAiRule {
                        condition: EnemyAiCondition::Always,
                        action: actions[0].clone(),
                        cooldown_turns: 0,
                    });
                } else {
                    for (offset, action) in actions.into_iter().take(slots).enumerate() {
                        turn_rules.push(EnemyAiRule {
                            condition: EnemyAiCondition::TurnModulo {
                                every: slots as u16,
                                offset: offset as u16,
                            },
                            action,
                            cooldown_turns: 0,
                        });
                    }
                }
            } else {
                let remaining = ENEMY_AI_MAX_RULES.saturating_sub(turn_rules.len());
                if remaining > 0 {
                    turn_rules.push(EnemyAiRule {
                        condition,
                        action: EnemyAiAction::Cycle { steps: actions },
                        cooldown_turns: 0,
                    });
                }
            }
        } else if counter_rules.len() < ENEMY_AI_MAX_RULES {
            let action = if actions.len() == 1 || actions.iter().all(|a| a == &actions[0]) {
                actions.swap_remove(0)
            } else {
                EnemyAiAction::Cycle { steps: actions }
            };
            counter_rules.push(EnemyAiRule {
                condition,
                action,
                cooldown_turns: 0,
            });
        }
    }

    turn_rules.truncate(ENEMY_AI_MAX_RULES);
    counter_rules.truncate(ENEMY_AI_MAX_RULES);

    if turn_rules.is_empty() && counter_rules.is_empty() {
        None
    } else {
        Some(EnemyAiDef {
            turn_rules,
            counter_rules,
        })
    }
}

fn decode_condition_block(
    cond_bytes: &[u8],
    in_counters: bool,
    known_enemies: &BTreeSet<String>,
) -> Option<EnemyAiCondition> {
    let (clauses, _) = cond_bytes.as_chunks::<4>();
    let mut modeled: Vec<EnemyAiCondition> = Vec::with_capacity(clauses.len());

    for &chunk in clauses {
        let cond = decode_condition_clause(chunk, in_counters, known_enemies)?;
        if !modeled.contains(&cond) {
            modeled.push(cond);
        }
    }

    if modeled.len() > 1 {
        if in_counters {
            if modeled
                .iter()
                .any(|c| !matches!(c, EnemyAiCondition::OnDamaged))
            {
                modeled.retain(|c| !matches!(c, EnemyAiCondition::OnDamaged));
            }
        } else {
            modeled.retain(|c| !matches!(c, EnemyAiCondition::Always));
        }
    }

    match modeled.len() {
        0 => None,
        1 => Some(modeled.swap_remove(0)),
        _ => Some(EnemyAiCondition::AllOf {
            conditions: modeled,
        }),
    }
}

fn decode_condition_clause(
    [op, p1, p2, p3]: [u8; 4],
    in_counters: bool,
    known_enemies: &BTreeSet<String>,
) -> Option<EnemyAiCondition> {
    match op {
        0x00 => Some(if in_counters {
            EnemyAiCondition::OnDamaged
        } else {
            EnemyAiCondition::Always
        }),
        0x01 => Some(EnemyAiCondition::HpBelowPct { pct: 50 }),
        // $C1:8F11 — status bit test on party (`p1 == 0`) or enemies (`p1 != 0`), byte `$5E4A + p2`.
        0x02 if p2 == 1 => {
            let statuses = decode_status_mask(p3);
            (statuses.len() == 1).then(|| EnemyAiCondition::StatusActive {
                on_enemies: p1 != 0,
                status: statuses[0],
            })
        }
        // $C1:8F87 — target selector `p1` matches enemy species `p2`.
        0x03 => {
            let target = decode_ally_target(p1)?;
            let enemy_id = format!("enemy_{p2:03}");
            known_enemies
                .contains(&enemy_id)
                .then_some(EnemyAiCondition::AllyTargetIs { target, enemy_id })
        }
        0x04 => {
            let enemy_id = format!("enemy_{p2:03}");
            if !known_enemies.contains(&enemy_id) {
                return None;
            }
            Some(if p3 != 0 {
                EnemyAiCondition::EnemyPresent { enemy_id }
            } else {
                EnemyAiCondition::EnemyAbsent { enemy_id }
            })
        }
        0x05 => Some(EnemyAiCondition::AliveAlliesLessThan {
            count: usize::from(p1).saturating_add(1).max(1),
        }),
        // $C1:9082 — explicit per-enemy AI counter (`$B320,X`, mutated by action `0x0D`).
        0x07 => match p2 {
            0x00 => Some(EnemyAiCondition::AiCounterAtLeast {
                count: u16::from(p1),
            }),
            0x01 => Some(EnemyAiCondition::AiCounterAtMost {
                count: u16::from(p1),
            }),
            _ => None,
        },
        0x08 => {
            let hp = u32::from(u16::from_le_bytes([p2, p3]));
            (hp > 0).then_some(EnemyAiCondition::HpBelow { hp })
        }
        // $C1:9130 — target `p1` stat `p2` strictly below `p3`.
        0x09 => Some(EnemyAiCondition::StatBelow {
            target: decode_cond_target(p1)?,
            stat: decode_stat_kind(p2)?,
            value: u16::from(p3),
        }),
        // $C1:91F9 — target `p1` stat `p2` strictly above `p3`.
        0x0B => Some(EnemyAiCondition::StatAbove {
            target: decode_cond_target(p1)?,
            stat: decode_stat_kind(p2)?,
            value: u16::from(p3),
        }),
        0x11 => Some(EnemyAiCondition::OnMagicHit),
        0x12 => match (p1, p2) {
            (0x00, 0x01) => Some(EnemyAiCondition::OnPhysicalHit),
            (0x00, 0x02) => Some(EnemyAiCondition::OnMagicHit),
            (0x00, 3..=116) | (0x01, 1..=116) => Some(EnemyAiCondition::OnTechHit {
                tech_id: format!("tech_{p2:03}"),
            }),
            _ => None,
        },
        // $C1:94D2 — `$B19E & 0x10 == ((p1 & 1) << 4)`. Bit 4 clear (`p1 == 0`) is a PC hit;
        // bit 4 set (`p1 == 1`) is an enemy-to-enemy signal tech (left unmodeled to avoid false counters).
        0x13 if p1 == 0 && p3 == 0 => Some(EnemyAiCondition::OnDamaged),
        0x15 => {
            if (p1 & 0x80) != 0 {
                Some(EnemyAiCondition::OnElementHit {
                    element: Element::Lightning,
                })
            } else if (p1 & 0x40) != 0 {
                Some(EnemyAiCondition::OnElementHit {
                    element: Element::Shadow,
                })
            } else if (p1 & 0x20) != 0 {
                Some(EnemyAiCondition::OnElementHit {
                    element: Element::Water,
                })
            } else if (p1 & 0x10) != 0 {
                Some(EnemyAiCondition::OnElementHit {
                    element: Element::Fire,
                })
            } else if (p1 & 0x04) != 0 {
                Some(EnemyAiCondition::OnPhysicalHit)
            } else if (p1 & 0x02) != 0 {
                Some(EnemyAiCondition::OnMagicHit)
            } else {
                None
            }
        }
        // $C1:95DA — `rand_byte % 0x64 (100) < p1`.
        0x17 => {
            if p1 >= 100 {
                Some(if in_counters {
                    EnemyAiCondition::OnDamaged
                } else {
                    EnemyAiCondition::Always
                })
            } else {
                Some(EnemyAiCondition::ChancePct { pct: p1 })
            }
        }
        // $C1:95FA (shared by `0x18` and `0x23..=0x27`) — target `p2` stat `p3` equals `p1`.
        0x18 | 0x23..=0x27 => Some(EnemyAiCondition::StatEquals {
            target: decode_cond_target(p2)?,
            stat: decode_stat_kind(p3)?,
            value: u16::from(p1),
        }),
        // $C1:9656 — check whether all living enemies match species `p1` (or any differs when `p3 != 0`).
        0x1A => {
            let enemy_id = format!("enemy_{p1:03}");
            if !known_enemies.contains(&enemy_id) {
                return None;
            }
            if p3 != 0 {
                Some(EnemyAiCondition::AnyEnemyNotOfKind {
                    enemy_id,
                    exclude_self: p2 != 0,
                })
            } else if p2 == 0 {
                Some(EnemyAiCondition::AllEnemiesOfKind { enemy_id })
            } else {
                None
            }
        }
        // $C1:96A5 — alive party members `< p1 + 1`.
        0x1B => Some(EnemyAiCondition::AlivePartyLessThan {
            count: usize::from(p1).saturating_add(1).max(1),
        }),
        0x20 => Some(EnemyAiCondition::OnDefeated),
        _ => None,
    }
}

fn decode_action_stream(
    rom: &RomImage,
    bytes: &[u8],
    start: usize,
    known_enemies: &BTreeSet<String>,
) -> (usize, Vec<EnemyAiAction>) {
    let mut actions = Vec::new();
    let mut pos = start;
    while pos < bytes.len() {
        match bytes[pos] {
            0xFE => {
                pos += 1;
                break;
            }
            0xFF => {
                // Leave the section terminator for the outer stream loop.
                break;
            }
            _ => {
                let Some((next_pos, maybe_action)) =
                    parse_one_action_cmd(rom, bytes, pos, known_enemies, 0)
                else {
                    pos = bytes.len();
                    break;
                };
                if let Some(action) = maybe_action {
                    actions.push(action);
                }
                pos = next_pos;
            }
        }
    }
    (pos, actions)
}

fn parse_one_action_cmd(
    rom: &RomImage,
    buf: &[u8],
    pos: usize,
    known_enemies: &BTreeSet<String>,
    depth: usize,
) -> Option<(usize, Option<EnemyAiAction>)> {
    let &op = buf.get(pos)?;
    if op == 0x04 {
        if depth >= MAX_RAND4_DEPTH {
            return None;
        }
        let mut cursor = pos + 1;
        let mut branches = Vec::with_capacity(4);
        let mut all_modeled = true;
        for _ in 0..4 {
            let (next_cursor, maybe_branch) =
                parse_one_action_cmd(rom, buf, cursor, known_enemies, depth + 1)?;
            cursor = next_cursor;
            if let Some(branch) = maybe_branch {
                branches.push(branch);
            } else {
                all_modeled = false;
            }
        }
        let action = if all_modeled {
            if branches.len() == 1
                || (branches.len() > 1 && branches.iter().all(|a| a == &branches[0]))
            {
                Some(branches.swap_remove(0))
            } else if branches.len() > 1 {
                Some(EnemyAiAction::RandomChoice { choices: branches })
            } else {
                None
            }
        } else {
            None
        };
        return Some((cursor, action));
    }

    let len = action_cmd_len(op)?;
    let cmd = buf.get(pos..pos + len)?;
    let action = match op {
        0x00 => Some(EnemyAiAction::Wait {
            label: "Wait".to_string(),
        }),
        0x01 => {
            let atk_slot = cmd[1];
            let target = decode_party_target(cmd[2]);
            Some(EnemyAiAction::Attack {
                label: format!("Attack {atk_slot:02X}"),
                power_pct: if atk_slot == 0 { 100 } else { 115 },
                element: Element::Physical,
                target,
                inflicts_status: Vec::new(),
            })
        }
        0x02 => Some(decode_enemy_tech_action(rom, cmd[1], cmd[2])),
        // $C1:9B8D — swap/transform into enemy form `cmd[1]` (`cmd[3] == 0` preserves HP, non-zero resets HP).
        0x07 => {
            let enemy_id = format!("enemy_{:03}", cmd[1]);
            known_enemies
                .contains(&enemy_id)
                .then(|| EnemyAiAction::Transform {
                    label: format!("Shift {:02X}", cmd[1]),
                    enemy_id,
                    reset_hp: cmd[3] != 0,
                })
        }
        0x0A => Some(EnemyAiAction::Flee {
            label: "Flee".to_string(),
        }),
        0x10 => decode_revive_ally_action(cmd[1], cmd[2]),
        0x0B => {
            if cmd[3] == 0 {
                decode_stat_modify_action(
                    &cmd[1..3],
                    EnemyStatOp::Set,
                    EnemyTargetPolicy::SelfTarget,
                    "Stat Shift",
                )
            } else {
                None
            }
        }
        0x0C => {
            let (op, mag, label) = if (cmd[2] & 0x80) != 0 {
                (EnemyStatOp::Sub, cmd[2] & 0x7F, "Stat Drop")
            } else {
                (EnemyStatOp::Add, cmd[2], "Stat Boost")
            };
            decode_stat_modify_action(&[cmd[1], mag], op, EnemyTargetPolicy::SelfTarget, label)
        }
        // $C1:9DCE — mutate per-enemy AI counter `$B320,X` (bit `0x40` reset, bit `0x04` increment).
        0x0D => {
            let flags = cmd[1];
            if (flags & 0x40) != 0 {
                Some(EnemyAiAction::AdjustAiCounter {
                    label: "Reset Counter".to_string(),
                    delta: 0,
                    reset: true,
                })
            } else if (flags & 0x04) != 0 {
                Some(EnemyAiAction::AdjustAiCounter {
                    label: "Charge".to_string(),
                    delta: 1,
                    reset: false,
                })
            } else {
                None
            }
        }
        // $C1:9E63 — display battle message `cmd[1]` (if non-zero) and end turn.
        0x0F => Some(EnemyAiAction::Wait {
            label: if cmd[1] == 0 {
                "Wait".to_string()
            } else {
                format!("Message {:02X}", cmd[1])
            },
        }),
        0x11 => decode_stat_modify_action(
            &cmd[1..9],
            EnemyStatOp::Set,
            EnemyTargetPolicy::SelfTarget,
            "Stat Shift",
        ),
        // $C1:A188 / $C1:A3D1 — 4-pair signed stat delta (bit 7 set => Sub `val & 0x7F`, clear => Add `val`).
        0x14 => decode_signed_stat_modify_action(&cmd[1..9], EnemyTargetPolicy::SelfTarget),
        0x16 => decode_revive_ally_action(cmd[1], cmd[2]).map(|revive| {
            let changes = decode_stat_changes(&cmd[3..11], EnemyStatOp::Set);
            if changes.is_empty() {
                revive
            } else {
                EnemyAiAction::Sequence {
                    steps: vec![
                        revive,
                        EnemyAiAction::ModifyStats {
                            label: format!("Shift {:02X}", cmd[2]),
                            changes,
                            target: EnemyTargetPolicy::SelfTarget,
                        },
                    ],
                    min_alive_allies: 0,
                }
            }
        }),
        0x12 => Some(decode_tech_with_stat_shifts(
            rom,
            cmd[1],
            cmd[2],
            &cmd[5..15],
            0,
        )),
        0x15 => {
            let min_alive_allies = if cmd[5] != 0 || cmd[6] != 0 { 2 } else { 0 };
            Some(decode_tech_with_stat_shifts(
                rom,
                cmd[1],
                cmd[2],
                &cmd[7..15],
                min_alive_allies,
            ))
        }
        _ => None,
    };

    Some((pos + len, action))
}

/// Verified Bank `$FD:BA4A` AI action command lengths.
const fn action_cmd_len(op: u8) -> Option<usize> {
    match op {
        0x00 | 0x01 | 0x03 | 0x05 | 0x06 | 0x07 | 0x08 | 0x0C | 0x10 => Some(4),
        0x02 => Some(6),
        0x09 | 0x0E | 0x0F => Some(2),
        0x0A | 0x0D | 0x13 => Some(3),
        0x0B => Some(5),
        0x11 | 0x14 => Some(10),
        0x12 | 0x15 => Some(16),
        0x16 => Some(12),
        _ => None,
    }
}

fn read_fixed_bytes<const N: usize>(rom: &RomImage, offset: usize) -> [u8; N] {
    rom.slice(offset, N)
        .ok()
        .and_then(|sl| sl.try_into().ok())
        .unwrap_or([0u8; N])
}

fn decode_enemy_tech_action(rom: &RomImage, tech_id: u8, ai_target: u8) -> EnemyAiAction {
    let tid = usize::from(tech_id);
    let ctrl_off = if tech_id >= 5 {
        ENEMY_TECH_CTRL_OFFSET + (tid - 5) * ENEMY_TECH_CTRL_STRIDE
    } else {
        ENEMY_TECH_CTRL_LOW_OFFSET + tid * ENEMY_TECH_CTRL_STRIDE
    };
    let ctrl: [u8; ENEMY_TECH_CTRL_STRIDE] = read_fixed_bytes(rom, ctrl_off);
    let eff: [u8; ENEMY_TECH_EFFECT_STRIDE] = read_fixed_bytes(
        rom,
        ENEMY_TECH_EFFECT_OFFSET + tid * ENEMY_TECH_EFFECT_STRIDE,
    );
    let tgt: [u8; ENEMY_TECH_TARGETING_STRIDE] = read_fixed_bytes(
        rom,
        ENEMY_TECH_TARGETING_OFFSET + tid * ENEMY_TECH_TARGETING_STRIDE,
    );

    let has_meta = ctrl[0] == 0xFF || ctrl[3] != 0 || eff.iter().any(|&b| b != 0) || tgt[0] != 0;
    let element = decode_element_flags(ctrl[3]);

    let is_ally_support = if has_meta {
        (ctrl[3] & 0x08) != 0 || matches!(tgt[0], 0x00..=0x02)
    } else {
        matches!(ai_target, 0x00 | 0x02 | 0x03)
    };

    if is_ally_support {
        let target = if has_meta {
            match tgt[0] {
                0x00 => EnemyTargetPolicy::SelfTarget,
                0x02 => EnemyTargetPolicy::AllEnemies,
                _ => decode_ally_target(ai_target).unwrap_or(if matches!(ai_target, 0x00..=0x02) {
                    EnemyTargetPolicy::AllEnemies
                } else {
                    EnemyTargetPolicy::LowestHp
                }),
            }
        } else {
            decode_ally_target(ai_target).unwrap_or(EnemyTargetPolicy::AllEnemies)
        };

        if (has_meta && eff[0] == 0x03) || (!has_meta && ai_target == 0x03) {
            return EnemyAiAction::Heal {
                label: format!("Mend {tech_id:02X}"),
                power: (u16::from(eff[9].max(3)) * 12).clamp(24, 300),
                target,
            };
        }
        return EnemyAiAction::Buff {
            label: format!("Guard {tech_id:02X}"),
            statuses: vec![decode_ai_buff(eff[2] | tech_id)],
            target,
        };
    }

    let radius_px = u16::from(tgt[1].max(1)) * 16;
    let aoe = match tgt[0] {
        0x08 => AoeGeometry::AllScreen,
        0x0B | 0x0C | 0x11 | 0x1B => AoeGeometry::Line {
            width_px: radius_px,
        },
        0x12 => AoeGeometry::CasterRing { radius_px },
        0x0D | 0x0F | 0x13 | 0x32 => AoeGeometry::Circle { radius_px },
        _ => AoeGeometry::Single,
    };
    let target = if matches!(aoe, AoeGeometry::AllScreen) {
        EnemyTargetPolicy::AllParty
    } else {
        decode_party_target(ai_target)
    };
    let power = (u16::from(eff[9].max(3)) * 3).clamp(9, 180);

    let inflicts_status = if has_meta && eff[1] > 0 && eff[2] != 0 {
        decode_status_mask(eff[2])
    } else {
        Vec::new()
    };

    EnemyAiAction::Skill {
        label: format!("Tech {tech_id:02X}"),
        power,
        element,
        aoe,
        target,
        inflicts_status,
    }
}

/// Decodes Bank `$C1:B8BB` target selector codes for offensive actions against the party.
const fn decode_party_target(code: u8) -> EnemyTargetPolicy {
    match code {
        0x01 => EnemyTargetPolicy::AllParty,
        0x04 => EnemyTargetPolicy::LastAttacker,
        0x05 => EnemyTargetPolicy::RandomParty,
        0x06 => EnemyTargetPolicy::NearestParty,
        0x07 => EnemyTargetPolicy::FarthestParty,
        0x08 => EnemyTargetPolicy::LowestHp,
        0x37 => EnemyTargetPolicy::HighestHp,
        _ => EnemyTargetPolicy::Rotating,
    }
}

/// Decodes Bank `$C1:B8BB` enemy-side target selectors used by condition `0x03`.
const fn decode_ally_target(code: u8) -> Option<EnemyTargetPolicy> {
    match code {
        0x03 => Some(EnemyTargetPolicy::SelfTarget),
        0x15 => Some(EnemyTargetPolicy::OtherAllies),
        0x16 => Some(EnemyTargetPolicy::AllEnemies),
        0x17 => Some(EnemyTargetPolicy::NearestAlly),
        0x18 => Some(EnemyTargetPolicy::FarthestAlly),
        _ => None,
    }
}

/// Decodes Bank `$C1:B8BB` combatant target selectors used by stat conditions (`0x09`, `0x0B`, `0x18`).
const fn decode_cond_target(code: u8) -> Option<EnemyTargetPolicy> {
    match code {
        0x01 => Some(EnemyTargetPolicy::AllParty),
        0x03 => Some(EnemyTargetPolicy::SelfTarget),
        0x04 => Some(EnemyTargetPolicy::LastAttacker),
        0x05 => Some(EnemyTargetPolicy::RandomParty),
        0x06 => Some(EnemyTargetPolicy::NearestParty),
        0x07 => Some(EnemyTargetPolicy::FarthestParty),
        0x08 => Some(EnemyTargetPolicy::LowestHp),
        0x15 => Some(EnemyTargetPolicy::OtherAllies),
        0x16 => Some(EnemyTargetPolicy::AllEnemies),
        0x17 => Some(EnemyTargetPolicy::NearestAlly),
        0x18 => Some(EnemyTargetPolicy::FarthestAlly),
        0x37 => Some(EnemyTargetPolicy::HighestHp),
        _ => None,
    }
}

/// Maps Bank `$7E:5E2D` combatant stat offsets (`+0x37..=+0x3E`) to [`EnemyStatKind`].
const fn decode_stat_kind(stat_off: u8) -> Option<EnemyStatKind> {
    match stat_off {
        0x37 => Some(EnemyStatKind::Stamina),
        0x38 => Some(EnemyStatKind::Speed),
        0x39 => Some(EnemyStatKind::Magic),
        0x3A => Some(EnemyStatKind::Hit),
        0x3B => Some(EnemyStatKind::Evade),
        0x3C => Some(EnemyStatKind::MagicDefense),
        0x3D => Some(EnemyStatKind::Power),
        0x3E => Some(EnemyStatKind::Defense),
        _ => None,
    }
}

fn decode_revive_ally_action(hp_mode: u8, tech_id: u8) -> Option<EnemyAiAction> {
    let (hp_pct, fixed_hp) = match hp_mode {
        0 => (100, None),
        1 => (50, None),
        2 => (25, None),
        3 => (1, Some(1)),
        _ => return None,
    };
    Some(EnemyAiAction::ReviveAlly {
        label: format!("Revive {tech_id:02X}"),
        hp_pct,
        fixed_hp,
        revive_all: true,
    })
}

fn stat_change_same_target(a: &EnemyStatChange, b: &EnemyStatChange) -> bool {
    match (a, b) {
        (EnemyStatChange::Stamina { .. }, EnemyStatChange::Stamina { .. })
        | (EnemyStatChange::Power { .. }, EnemyStatChange::Power { .. })
        | (EnemyStatChange::Speed { .. }, EnemyStatChange::Speed { .. })
        | (EnemyStatChange::Magic { .. }, EnemyStatChange::Magic { .. })
        | (EnemyStatChange::Hit { .. }, EnemyStatChange::Hit { .. })
        | (EnemyStatChange::Evade { .. }, EnemyStatChange::Evade { .. })
        | (EnemyStatChange::Defense { .. }, EnemyStatChange::Defense { .. })
        | (EnemyStatChange::MagicDefense { .. }, EnemyStatChange::MagicDefense { .. }) => true,
        (
            EnemyStatChange::ElementAffinity { element: ea, .. },
            EnemyStatChange::ElementAffinity { element: eb, .. },
        ) => ea == eb,
        _ => false,
    }
}

fn decode_single_stat_change(stat_off: u8, op: EnemyStatOp, val: u8) -> Option<EnemyStatChange> {
    let value = u16::from(val);
    match stat_off {
        0x37 => Some(EnemyStatChange::Stamina { op, value }),
        0x38 => Some(EnemyStatChange::Speed { op, value }),
        0x39 => Some(EnemyStatChange::Magic { op, value }),
        0x3A => Some(EnemyStatChange::Hit { op, value }),
        0x3B => Some(EnemyStatChange::Evade { op, value }),
        0x3C => Some(EnemyStatChange::MagicDefense { op, value }),
        0x3D => Some(EnemyStatChange::Power { op, value }),
        0x3E => Some(EnemyStatChange::Defense { op, value }),
        0x3F if op == EnemyStatOp::Set => Some(EnemyStatChange::ElementAffinity {
            element: Element::Lightning,
            affinity: decode_element_affinity(val),
        }),
        0x40 if op == EnemyStatOp::Set => Some(EnemyStatChange::ElementAffinity {
            element: Element::Shadow,
            affinity: decode_element_affinity(val),
        }),
        0x41 if op == EnemyStatOp::Set => Some(EnemyStatChange::ElementAffinity {
            element: Element::Water,
            affinity: decode_element_affinity(val),
        }),
        0x42 if op == EnemyStatOp::Set => Some(EnemyStatChange::ElementAffinity {
            element: Element::Fire,
            affinity: decode_element_affinity(val),
        }),
        _ => None,
    }
}

fn decode_stat_changes(stat_pairs: &[u8], op: EnemyStatOp) -> Vec<EnemyStatChange> {
    let mut changes = Vec::new();
    let (pairs, _) = stat_pairs.as_chunks::<2>();
    for &[stat_off, val] in pairs {
        if op != EnemyStatOp::Set && val == 0 {
            continue;
        }
        let Some(change) = decode_single_stat_change(stat_off, op, val) else {
            continue;
        };
        if op == EnemyStatOp::Set
            && let Some(existing) = changes
                .iter_mut()
                .find(|c| stat_change_same_target(c, &change))
        {
            *existing = change;
        } else {
            changes.push(change);
        }
    }
    changes
}

fn decode_signed_stat_modify_action(
    stat_pairs: &[u8],
    target: EnemyTargetPolicy,
) -> Option<EnemyAiAction> {
    let mut changes = Vec::new();
    let mut has_add = false;
    let mut has_sub = false;
    let (pairs, _) = stat_pairs.as_chunks::<2>();
    for &[stat_off, raw] in pairs {
        let (op, mag) = if (raw & 0x80) != 0 {
            (EnemyStatOp::Sub, raw & 0x7F)
        } else {
            (EnemyStatOp::Add, raw)
        };
        if mag == 0 {
            continue;
        }
        if let Some(change) = decode_single_stat_change(stat_off, op, mag) {
            if op == EnemyStatOp::Sub {
                has_sub = true;
            } else {
                has_add = true;
            }
            changes.push(change);
        }
    }
    if changes.is_empty() {
        return None;
    }
    let label = match (has_add, has_sub) {
        (true, false) => "Stat Boost",
        (false, true) => "Stat Drop",
        _ => "Stat Shift",
    };
    Some(EnemyAiAction::ModifyStats {
        label: label.to_string(),
        changes,
        target,
    })
}

fn decode_stat_modify_action(
    stat_pairs: &[u8],
    op: EnemyStatOp,
    target: EnemyTargetPolicy,
    label: &str,
) -> Option<EnemyAiAction> {
    let changes = decode_stat_changes(stat_pairs, op);
    (!changes.is_empty()).then(|| EnemyAiAction::ModifyStats {
        label: label.to_string(),
        changes,
        target,
    })
}

fn decode_tech_with_stat_shifts(
    rom: &RomImage,
    tech_id: u8,
    ai_target: u8,
    stat_pairs: &[u8],
    min_alive_allies: usize,
) -> EnemyAiAction {
    let tech = decode_enemy_tech_action(rom, tech_id, ai_target);
    let changes = decode_stat_changes(stat_pairs, EnemyStatOp::Set);
    if changes.is_empty() && min_alive_allies == 0 {
        return tech;
    }
    let mut steps = vec![tech];
    if !changes.is_empty() {
        steps.push(EnemyAiAction::ModifyStats {
            label: format!("Shift {tech_id:02X}"),
            changes,
            target: if min_alive_allies > 0 {
                EnemyTargetPolicy::AllEnemies
            } else {
                EnemyTargetPolicy::SelfTarget
            },
        });
    }
    EnemyAiAction::Sequence {
        steps,
        min_alive_allies,
    }
}

const fn decode_ai_buff(code: u8) -> StatusEffect {
    match code & 0x03 {
        1 => StatusEffect::Barrier,
        2 => StatusEffect::Haste,
        _ => StatusEffect::Protect,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rom::HIROM_4MB_SIZE;
    use pendulum_schema::{CharacterStats, ElementAffinity};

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
            stamina: 0,
            hit: 0,
            evade: 0,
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
            can_flee: true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_synthetic_enemy_tech(
        bytes: &mut [u8],
        tech_id: u8,
        ctrl3: u8,
        eff0: u8,
        eff1: u8,
        eff2: u8,
        eff9: u8,
        tgt0: u8,
    ) {
        assert!(tech_id >= 5);
        let ctrl_off = ENEMY_TECH_CTRL_OFFSET + usize::from(tech_id - 5) * ENEMY_TECH_CTRL_STRIDE;
        bytes[ctrl_off] = 0xFF;
        bytes[ctrl_off + 2] = 0x40;
        bytes[ctrl_off + 3] = ctrl3;
        bytes[ctrl_off + 5] = tech_id;

        let eff_off = ENEMY_TECH_EFFECT_OFFSET + usize::from(tech_id) * ENEMY_TECH_EFFECT_STRIDE;
        bytes[eff_off] = eff0;
        bytes[eff_off + 1] = eff1;
        bytes[eff_off + 2] = eff2;
        bytes[eff_off + 9] = eff9;

        let tgt_off =
            ENEMY_TECH_TARGETING_OFFSET + usize::from(tech_id) * ENEMY_TECH_TARGETING_STRIDE;
        bytes[tgt_off] = tgt0;
    }

    #[test]
    fn extracts_retail_bank0c_turn_and_counter_rules_and_links_enemy_scripts() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // enemy_002 -> $0C:8E00, enemy_003 -> $0C:1000 (below min ptr), enemy_004 -> $0C:8F00 (idle-only).
        bytes[ENEMY_AI_PTRS_OFFSET + 4..ENEMY_AI_PTRS_OFFSET + 6]
            .copy_from_slice(&0x8E00u16.to_le_bytes());
        bytes[ENEMY_AI_PTRS_OFFSET + 6..ENEMY_AI_PTRS_OFFSET + 8]
            .copy_from_slice(&0x1000u16.to_le_bytes());
        bytes[ENEMY_AI_PTRS_OFFSET + 8..ENEMY_AI_PTRS_OFFSET + 10]
            .copy_from_slice(&0x8F00u16.to_le_bytes());

        // Tech 0x7F: support self-heal (ctrl3=0x0C -> bit 0x08, eff0=0x03, eff9=5 -> power 60, tgt=Self).
        write_synthetic_enemy_tech(&mut bytes, 0x7F, 0x0C, 0x03, 0, 0, 5, 0x00);
        // Tech 0x10: AllScreen Fire attack inflicting Poison (eff9=12 -> power 36, tgt=0x08).
        write_synthetic_enemy_tech(&mut bytes, 0x10, 0x12, 0x03, 0x64, 0x40, 12, 0x08);

        let stream_002 = [
            // Section 0 (Turn):
            // Rule 0: HpBelowPct(50) -> Heal Self (Tech 0x7F)
            0x01, 0x03, 0x00, 0x00, 0xFE, //
            0x02, 0x7F, 0x03, 0x00, 0x00, 0x00, 0xFE, //
            // Rule 1: AliveAlliesLessThan(2) -> AllParty Fire + Poison Skill (Tech 0x10)
            0x05, 0x01, 0x00, 0x00, 0xFE, //
            0x02, 0x10, 0x05, 0x00, 0x00, 0x00, 0xFE, //
            // Rule 2: Always -> idle 0x00 (ignored) + Attack 00 + Tech 10 (cycles TurnModulo every 2)
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x00, 0x00, 0x06, 0x04, //
            0x01, 0x00, 0x06, 0x01, //
            0x02, 0x10, 0x05, 0x00, 0x00, 0x00, 0xFE, //
            0xFF, //
            // Section 1 (Counter):
            // Counter 0: OnElementHit(Lightning=0x80) -> Defense Set 0x7F via 0x0B stat 0x3E
            0x15, 0x80, 0x00, 0x00, 0xFE, //
            0x0B, 0x3E, 0x7F, 0x00, 0x00, 0xFE, //
            // Counter 1: OnPhysicalHit(0x04) -> Attack 01 (115%)
            0x15, 0x04, 0x00, 0x00, 0xFE, //
            0x01, 0x01, 0x06, 0x00, 0xFE, //
            // Counter 2: Always + idle 0x00 only (produces no counter rule)
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x00, 0x00, 0x06, 0x00, 0xFE, //
            0xFF,
        ];
        bytes[0x0C_8E00..0x0C_8E00 + stream_002.len()].copy_from_slice(&stream_002);

        let stream_004 = [
            0x00, 0x00, 0x00, 0x00, 0xFE, 0x00, 0x00, 0x06, 0x00, 0xFE, 0xFF, //
            0x00, 0x00, 0x00, 0x00, 0xFE, 0x00, 0x00, 0x06, 0x00, 0xFE, 0xFF, //
        ];
        bytes[0x0C_8F00..0x0C_8F00 + stream_004.len()].copy_from_slice(&stream_004);

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut enemies = BTreeMap::from([
            ("enemy_002".to_string(), sample_enemy()),
            ("enemy_003".to_string(), sample_enemy()),
            ("enemy_004".to_string(), sample_enemy()),
        ]);

        let ai_table = extract_enemy_ai(&rom, &mut enemies).expect("extract ai");
        assert_eq!(ai_table.len(), 2);

        let e2 = &enemies["enemy_002"];
        assert_eq!(e2.ai_script.as_deref(), Some("ai_enemy_002"));
        let e3 = &enemies["enemy_003"];
        assert_eq!(e3.ai_script, None);
        let e4 = &enemies["enemy_004"];
        assert_eq!(e4.ai_script.as_deref(), Some("ai_enemy_004"));
        let ai4 = &ai_table["ai_enemy_004"];
        assert_eq!(ai4.turn_rules.len(), 1);
        assert_eq!(ai4.turn_rules[0].condition, EnemyAiCondition::Always);
        assert_eq!(
            ai4.turn_rules[0].action,
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );
        assert_eq!(ai4.counter_rules.len(), 1);
        assert_eq!(ai4.counter_rules[0].condition, EnemyAiCondition::OnDamaged);
        assert_eq!(
            ai4.counter_rules[0].action,
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );

        let ai = &ai_table["ai_enemy_002"];
        assert_eq!(ai.turn_rules.len(), 5);
        assert_eq!(
            ai.turn_rules[0].condition,
            EnemyAiCondition::HpBelowPct { pct: 50 }
        );
        assert_eq!(
            ai.turn_rules[0].action,
            EnemyAiAction::Heal {
                label: "Mend 7F".to_string(),
                power: 60,
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai.turn_rules[1].condition,
            EnemyAiCondition::AliveAlliesLessThan { count: 2 }
        );
        assert_eq!(
            ai.turn_rules[1].action,
            EnemyAiAction::Skill {
                label: "Tech 10".to_string(),
                power: 36,
                element: Element::Fire,
                aoe: AoeGeometry::AllScreen,
                target: EnemyTargetPolicy::AllParty,
                inflicts_status: vec![StatusEffect::Poison],
            }
        );
        assert_eq!(
            ai.turn_rules[2].condition,
            EnemyAiCondition::TurnModulo {
                every: 3,
                offset: 0,
            }
        );
        assert_eq!(
            ai.turn_rules[2].action,
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );
        assert_eq!(
            ai.turn_rules[3].condition,
            EnemyAiCondition::TurnModulo {
                every: 3,
                offset: 1,
            }
        );
        assert_eq!(
            ai.turn_rules[3].action,
            EnemyAiAction::Attack {
                label: "Attack 00".to_string(),
                power_pct: 100,
                element: Element::Physical,
                target: EnemyTargetPolicy::NearestParty,
                inflicts_status: Vec::new(),
            }
        );
        assert_eq!(
            ai.turn_rules[4].condition,
            EnemyAiCondition::TurnModulo {
                every: 3,
                offset: 2,
            }
        );
        assert_eq!(ai.turn_rules[4].action, ai.turn_rules[1].action);

        assert_eq!(ai.counter_rules.len(), 3);
        assert_eq!(
            ai.counter_rules[0].condition,
            EnemyAiCondition::OnElementHit {
                element: Element::Lightning,
            }
        );
        assert_eq!(
            ai.counter_rules[0].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Shift".to_string(),
                changes: vec![EnemyStatChange::Defense {
                    op: EnemyStatOp::Set,
                    value: 0x7F,
                }],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai.counter_rules[1].condition,
            EnemyAiCondition::OnPhysicalHit
        );
        assert_eq!(
            ai.counter_rules[1].action,
            EnemyAiAction::Attack {
                label: "Attack 01".to_string(),
                power_pct: 115,
                element: Element::Physical,
                target: EnemyTargetPolicy::NearestParty,
                inflicts_status: Vec::new(),
            }
        );
        assert_eq!(ai.counter_rules[2].condition, EnemyAiCondition::OnDamaged);
        assert_eq!(
            ai.counter_rules[2].action,
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );
    }

    #[test]
    fn decodes_rand4_extended_opcodes_hp_absolute_and_edge_terminators() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Tech 0x20: Water Single target
        write_synthetic_enemy_tech(&mut bytes, 0x20, 0x22, 0x03, 0, 0, 8, 0x07);
        // Tech 0x21: Shadow AllScreen
        write_synthetic_enemy_tech(&mut bytes, 0x21, 0x42, 0x03, 0, 0, 15, 0x08);
        // Tech 0x22: Single-PC tech targeted via AI selector 0x01 (All PCs) and 0x08 (Lowest HP)
        write_synthetic_enemy_tech(&mut bytes, 0x22, 0x12, 0x03, 0, 0, 10, 0x07);

        let stream_005 = vec![
            // Turn Rule 0: cond 0x08 HP < 250 (25% of 1000) -> 0x04 rand4 block preserved as RandomChoice
            0x08, 0x03, 0xFA, 0x00, 0xFE, //
            0x04, //
            0x01, 0x00, 0x08, 0x00, // Attack 00 -> 0x08 (LowestHp)
            0x00, 0x00, 0x06, 0x00, // idle (ignored)
            0x02, 0x20, 0x01, 0x00, 0x00, 0x00, // Tech 20 -> 0x01 (AllParty)
            0x12, 0x21, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,    // 16-byte Tech 21
            0xFE, //
            // Turn Rule 1: cond 0x17 prob 0x32 (50/100 => ChancePct 50) -> 0x16 (12-byte revive 0x7A mode 0 + 4-stat Set at cmd[3..11])
            0x17, 0x32, 0x00, 0x00, 0xFE, //
            0x16, 0x00, 0x7A, 0x3E, 0x7F, 0x3C, 0x32, 0x39, 0x1E, 0x38, 0x0C, 0x00, 0xFE, //
            0xFF, //
            // Counter Rule 0: OnElementHit(Fire=0x10) -> Attack 02 (0x04 LastAttacker), intentionally no trailing 0xFE/0xFF!
            0x15, 0x10, 0x00, 0x00, 0xFE, //
            0x01, 0x02, 0x04, 0x00, //
        ];

        let ptr_005 = 0x9000usize;
        let ptr_006 = ptr_005 + stream_005.len();
        bytes[0x0C_0000 + ptr_005..0x0C_0000 + ptr_006].copy_from_slice(&stream_005);

        // Next script starts right at ptr_006, verifying pointer-table upper bound prevents bleed.
        let stream_006 = [
            // Turn Rule 0: cond 0x17 prob 0x64 (full 100 => Always) with Attack 00 (missing 0xFE before 0xFF)
            0x17, 0x64, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, //
            0xFF, //
            // Counter Rule 0: multi-clause OnElementHit(Lightning) AND unsupported 0x0C -> must be skipped (never broadened!)
            0x15, 0x80, 0x00, 0x00, //
            0x0C, 0x06, 0x00, 0x00, 0xFE, //
            0x0C, 0x3E, 0x20, 0x9F, 0xFE, //
            // Counter Rule 1: multi-clause HpBelowPct(50) AND OnElementHit(Shadow) -> AllOf
            0x01, 0x03, 0x00, 0x00, //
            0x15, 0x40, 0x00, 0x00, 0xFE, //
            0x02, 0x22, 0x08, 0x00, 0x00, 0x00, 0xFE, //
            // Counter Rule 2: 0x11 OnMagicHit -> Wait (preserves magic counter & Wait blocking)
            0x11, 0x00, 0x00, 0x00, 0xFE, //
            0x00, 0x00, 0x06, 0x00, 0xFE, //
            // Counter Rule 3: 0x12 (0x01, 0x72) -> OnTechHit { tech_id: "tech_114" }
            0x12, 0x01, 0x72, 0x00, 0xFE, //
            0x01, 0x01, 0x06, 0x00, 0xFE, //
            // Counter Rule 4: 0x12 (0x01, 0xB1) -> out-of-range tech (> 116) skipped cleanly
            0x12, 0x01, 0xB1, 0x00, 0xFE, //
            0x01, 0x02, 0x06, 0x00, 0xFE, //
            // Counter Rule 5: 0x12 (0x00, 0x02) -> OnMagicHit & 0x15 (0x02) -> OnMagicHit tested via 0x15(0x02)
            0x15, 0x02, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, 0xFE, //
            0xFF,
        ];
        bytes[0x0C_0000 + ptr_006..0x0C_0000 + ptr_006 + stream_006.len()]
            .copy_from_slice(&stream_006);

        let ptr_007 = ptr_006 + stream_006.len();
        let stream_007 = [
            // Turn Rule 0: Always -> Rand4 (must remain RandomChoice, NOT TurnModulo cycle)
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x04, //
            0x01, 0x00, 0x05, 0x00, // Attack 00 -> 0x05 (Rotating)
            0x01, 0x01, 0x08, 0x00, // Attack 01 -> 0x08 (LowestHp)
            0x02, 0x22, 0x01, 0x00, 0x00, 0x00, // Tech 22 -> 0x01 (AllParty)
            0x01, 0x00, 0x06, 0x00, // Attack 00 -> 0x06 (Rotating)
            0xFE, //
            // Turn Rule 1: cond 0x17 prob 0x00 -> ChancePct { pct: 0 }
            0x17, 0x00, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, 0xFE, //
            // Turn Rule 2: cond 0x01 HP<50% -> 0x12 Tech 22 + stat shifts (0x3E Barrier, 0x3C Protect)
            0x01, 0x03, 0x00, 0x00, 0xFE, //
            0x12, 0x22, 0x05, 0x00, 0x00, //
            0x3E, 0x7F, 0x3C, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 3: cond 0x05 allies -> 0x15 partner (0x12, 0x06) + Tech 20 + shifts (0x39 Protect, 0x3E Barrier)
            0x05, 0x02, 0x00, 0x00, 0xFE, //
            0x15, 0x20, 0x08, 0x00, 0x00, //
            0x12, 0x06, 0x39, 0x14, 0x3E, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 4: cond 0x04 EnemyPresent (enemy_058, p3=1) AND cond 0x07 AiCounterAtLeast(2) -> AllOf
            0x04, 0x00, 0x3A, 0x01, //
            0x07, 0x02, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, 0xFE, //
            // Turn Rule 5: unsupported standalone cond 0x18 on non-stat offset 0x29 (skipped cleanly, never broadened)
            0x18, 0x3D, 0x04, 0x29, 0xFE, //
            0x01, 0x01, 0x06, 0x00, 0xFE, //
            // Turn Rule 6: cond 0x04 referencing missing enemy_099 (skipped cleanly instead of dangling ref)
            0x04, 0x00, 0x63, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, 0xFE, //
            0xFF, //
            // Section 1: preserves exact retail rule order: Counter 0 (OnDamaged), Counter 1 (OnDefeated), Counter 2 (0x12 0,2 -> OnMagicHit), Counter 3 (0x12 0,1 -> OnPhysicalHit)
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, 0xFE, //
            0x20, 0x00, 0x00, 0x00, 0xFE, //
            0x02, 0x22, 0x01, 0x00, 0x00, 0x00, 0xFE, //
            0x12, 0x00, 0x02, 0x00, 0xFE, //
            0x01, 0x01, 0x06, 0x00, 0xFE, //
            0x12, 0x00, 0x01, 0x00, 0xFE, //
            0x01, 0x02, 0x06, 0x00, 0xFE, //
            0xFF,
        ];
        bytes[0x0C_0000 + ptr_007..0x0C_0000 + ptr_007 + stream_007.len()]
            .copy_from_slice(&stream_007);

        bytes[ENEMY_AI_PTRS_OFFSET + 10..ENEMY_AI_PTRS_OFFSET + 12]
            .copy_from_slice(&(ptr_005 as u16).to_le_bytes());
        bytes[ENEMY_AI_PTRS_OFFSET + 12..ENEMY_AI_PTRS_OFFSET + 14]
            .copy_from_slice(&(ptr_006 as u16).to_le_bytes());
        bytes[ENEMY_AI_PTRS_OFFSET + 14..ENEMY_AI_PTRS_OFFSET + 16]
            .copy_from_slice(&(ptr_007 as u16).to_le_bytes());

        let mut e5 = sample_enemy();
        e5.stats.hp = 1001;
        let mut e6 = sample_enemy();
        e6.stats.hp = 500;
        let e7 = sample_enemy();
        let e58 = sample_enemy();

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut enemies = BTreeMap::from([
            ("enemy_005".to_string(), e5),
            ("enemy_006".to_string(), e6),
            ("enemy_007".to_string(), e7),
            ("enemy_058".to_string(), e58),
        ]);

        let ai_table = extract_enemy_ai(&rom, &mut enemies).expect("extract ai");
        let ai5 = &ai_table["ai_enemy_005"];
        assert_eq!(ai5.turn_rules.len(), 2);
        assert_eq!(
            ai5.turn_rules[0].condition,
            EnemyAiCondition::HpBelow { hp: 250 }
        );
        assert_eq!(ai5.turn_rules[0].cooldown_turns, 0);
        let EnemyAiAction::RandomChoice { choices } = &ai5.turn_rules[0].action else {
            panic!("expected RandomChoice for Rand4 opcode 0x04");
        };
        assert_eq!(choices.len(), 4);
        assert_eq!(
            choices[0],
            EnemyAiAction::Attack {
                label: "Attack 00".to_string(),
                power_pct: 100,
                element: Element::Physical,
                target: EnemyTargetPolicy::LowestHp,
                inflicts_status: Vec::new(),
            }
        );
        assert_eq!(
            choices[1],
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );
        assert!(matches!(
            &choices[2],
            EnemyAiAction::Skill {
                element: Element::Water,
                power: 24,
                target: EnemyTargetPolicy::AllParty,
                ..
            }
        ));
        assert!(matches!(
            &choices[3],
            EnemyAiAction::Skill {
                element: Element::Shadow,
                power: 45,
                aoe: AoeGeometry::AllScreen,
                target: EnemyTargetPolicy::AllParty,
                ..
            }
        ));
        assert_eq!(
            ai5.turn_rules[1].condition,
            EnemyAiCondition::ChancePct { pct: 50 }
        );
        assert_eq!(
            ai5.turn_rules[1].action,
            EnemyAiAction::Sequence {
                steps: vec![
                    EnemyAiAction::ReviveAlly {
                        label: "Revive 7A".to_string(),
                        hp_pct: 100,
                        fixed_hp: None,
                        revive_all: true,
                    },
                    EnemyAiAction::ModifyStats {
                        label: "Shift 7A".to_string(),
                        changes: vec![
                            EnemyStatChange::Defense {
                                op: EnemyStatOp::Set,
                                value: 127,
                            },
                            EnemyStatChange::MagicDefense {
                                op: EnemyStatOp::Set,
                                value: 50,
                            },
                            EnemyStatChange::Magic {
                                op: EnemyStatOp::Set,
                                value: 30,
                            },
                            EnemyStatChange::Speed {
                                op: EnemyStatOp::Set,
                                value: 12,
                            },
                        ],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                ],
                min_alive_allies: 0,
            }
        );

        assert_eq!(ai5.counter_rules.len(), 1);
        assert_eq!(
            ai5.counter_rules[0].condition,
            EnemyAiCondition::OnElementHit {
                element: Element::Fire,
            }
        );
        assert_eq!(
            ai5.counter_rules[0].action,
            EnemyAiAction::Attack {
                label: "Attack 02".to_string(),
                power_pct: 115,
                element: Element::Physical,
                target: EnemyTargetPolicy::LastAttacker,
                inflicts_status: Vec::new(),
            }
        );

        let ai6 = &ai_table["ai_enemy_006"];
        assert_eq!(ai6.turn_rules.len(), 1);
        assert_eq!(ai6.turn_rules[0].condition, EnemyAiCondition::Always);
        // Unsupported multi-clause counter (0x15 + 0x0B) is skipped rather than broadened.
        assert_eq!(ai6.counter_rules.len(), 4);
        assert_eq!(
            ai6.counter_rules[0].condition,
            EnemyAiCondition::AllOf {
                conditions: vec![
                    EnemyAiCondition::HpBelowPct { pct: 50 },
                    EnemyAiCondition::OnElementHit {
                        element: Element::Shadow,
                    },
                ],
            }
        );
        assert_eq!(ai6.counter_rules[0].cooldown_turns, 0);
        assert!(matches!(
            &ai6.counter_rules[0].action,
            EnemyAiAction::Skill {
                target: EnemyTargetPolicy::LowestHp,
                ..
            }
        ));
        assert_eq!(ai6.counter_rules[1].condition, EnemyAiCondition::OnMagicHit);
        assert_eq!(
            ai6.counter_rules[1].action,
            EnemyAiAction::Wait {
                label: "Wait".to_string(),
            }
        );
        assert_eq!(
            ai6.counter_rules[2].condition,
            EnemyAiCondition::OnTechHit {
                tech_id: "tech_114".to_string(),
            }
        );
        assert_eq!(ai6.counter_rules[3].condition, EnemyAiCondition::OnMagicHit);

        let ai7 = &ai_table["ai_enemy_007"];
        assert_eq!(ai7.turn_rules.len(), 5);
        assert_eq!(ai7.turn_rules[0].condition, EnemyAiCondition::Always);
        assert!(matches!(
            &ai7.turn_rules[0].action,
            EnemyAiAction::RandomChoice { choices } if choices.len() == 4
        ));
        assert_eq!(
            ai7.turn_rules[1].condition,
            EnemyAiCondition::ChancePct { pct: 0 }
        );
        assert_eq!(
            ai7.turn_rules[2].action,
            EnemyAiAction::Sequence {
                steps: vec![
                    EnemyAiAction::Skill {
                        label: "Tech 22".to_string(),
                        power: 30,
                        element: Element::Fire,
                        aoe: AoeGeometry::Single,
                        target: EnemyTargetPolicy::RandomParty,
                        inflicts_status: Vec::new(),
                    },
                    EnemyAiAction::ModifyStats {
                        label: "Shift 22".to_string(),
                        changes: vec![
                            EnemyStatChange::Defense {
                                op: EnemyStatOp::Set,
                                value: 127,
                            },
                            EnemyStatChange::MagicDefense {
                                op: EnemyStatOp::Set,
                                value: 50,
                            },
                        ],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                ],
                min_alive_allies: 0,
            }
        );
        assert_eq!(
            ai7.turn_rules[3].action,
            EnemyAiAction::Sequence {
                steps: vec![
                    EnemyAiAction::Skill {
                        label: "Tech 20".to_string(),
                        power: 24,
                        element: Element::Water,
                        aoe: AoeGeometry::Single,
                        target: EnemyTargetPolicy::LowestHp,
                        inflicts_status: Vec::new(),
                    },
                    EnemyAiAction::ModifyStats {
                        label: "Shift 20".to_string(),
                        changes: vec![
                            EnemyStatChange::Magic {
                                op: EnemyStatOp::Set,
                                value: 20,
                            },
                            EnemyStatChange::Defense {
                                op: EnemyStatOp::Set,
                                value: 24,
                            },
                        ],
                        target: EnemyTargetPolicy::AllEnemies,
                    },
                ],
                min_alive_allies: 2,
            }
        );
        assert_eq!(
            ai7.turn_rules[4].condition,
            EnemyAiCondition::AllOf {
                conditions: vec![
                    EnemyAiCondition::EnemyPresent {
                        enemy_id: "enemy_058".to_string(),
                    },
                    EnemyAiCondition::AiCounterAtLeast { count: 2 },
                ],
            }
        );
        assert_eq!(ai7.counter_rules.len(), 4);
        assert_eq!(ai7.counter_rules[0].condition, EnemyAiCondition::OnDamaged);
        assert_eq!(ai7.counter_rules[1].condition, EnemyAiCondition::OnDefeated);
        assert_eq!(ai7.counter_rules[2].condition, EnemyAiCondition::OnMagicHit);
        assert_eq!(
            ai7.counter_rules[3].condition,
            EnemyAiCondition::OnPhysicalHit
        );
    }

    #[test]
    fn decodes_revive_ally_multi_stat_ops_affinities_and_skips_unmodeled_actions() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];
        write_synthetic_enemy_tech(&mut bytes, 0x24, 0x12, 0x03, 0, 0, 10, 0x07);

        let stream_008 = [
            // Turn Rule 0: cond 0x05 allies<3 -> 0x0F battle message wait + 0x10 support revive (0xAA) => Cycle
            0x05, 0x02, 0x00, 0x00, 0xFE, //
            0x0F, 0x51, //
            0x10, 0x01, 0xAA, 0x00, //
            0xFE, //
            // Turn Rule 1: cond 0x01 -> 0x11 multi-stat Set (0x3B Evade=1, 0x3E overwritten 150->127, 0x3C=50)
            0x01, 0x03, 0x00, 0x00, 0xFE, //
            0x11, 0x3B, 0x01, 0x3E, 0x96, 0x3E, 0x7F, 0x3C, 0x32, 0x63, //
            0xFE, //
            // Turn Rule 2: Always -> 0x14 4-pair signed Add/Sub (0x3D+10, 0x37+0 skipped, 0x3D+5 kept, 0x39+8)
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x14, 0x3D, 0x0A, 0x37, 0x00, 0x3D, 0x05, 0x39, 0x08, 0x00, //
            0xFE, //
            // Turn Rule 3: Always -> unmodeled 3-byte 0x13 (ATB delta) + 2-byte 0x09 + unknown 0x0B(0x00) => skipped cleanly
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x13, 0x03, 0x08, //
            0x09, 0x01, //
            0x0B, 0x00, 0x05, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 4: Always -> Rand4 with one unmodeled child (0x13 ATB delta) -> skipped cleanly
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x04, //
            0x01, 0x00, 0x05, 0x00, //
            0x13, 0x03, 0x02, //
            0x01, 0x00, 0x05, 0x00, //
            0x01, 0x01, 0x05, 0x00, //
            0xFE, //
            // Turn Rule 5: cond 0x01 -> Cycle across 0x10 HP modes 0 (100%), 2 (25%), 3 (1 HP), plus mode 4 skipped
            0x01, 0x03, 0x00, 0x00, 0xFE, //
            0x10, 0x00, 0xAC, 0x00, //
            0x10, 0x02, 0xAD, 0x00, //
            0x10, 0x03, 0xAE, 0x00, //
            0x10, 0x04, 0xAF, 0x00, //
            0xFE, //
            // Turn Rule 6: Always -> 0x0B with nonzero bitwise-OR mode (cmd[3]=0x01) -> skipped cleanly
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x0B, 0x3E, 0x04, 0x01, 0x00, //
            0xFE, //
            // Turn Rule 7: cond 0x05 -> 0x0A standalone flee
            0x05, 0x02, 0x00, 0x00, 0xFE, //
            0x0A, 0x93, 0x48, //
            0xFE, //
            // Turn Rule 8: Always -> 0x16 mode 1 (50% revive) + stat shift
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x16, 0x01, 0x7B, 0x3E, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 9: Always -> 0x16 mode 2 (25% revive) with no combat stats -> standalone ReviveAlly
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x16, 0x02, 0x7C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 10: Always -> 0x16 unsupported mode 4 -> skipped cleanly
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x16, 0x04, 0x7D, 0x3E, 0x7F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            0xFF, //
            // Counter Rule 0: OnElementHit(Water=0x20) -> 0x14 multi-stat Sub (bit 7 set: 0x3E-100, 0x3E-20, 0x37-0, 0x3C-30)
            0x15, 0x20, 0x00, 0x00, 0xFE, //
            0x14, 0x3E, 0xE4, 0x3E, 0x94, 0x37, 0x80, 0x3C, 0x9E, 0x3E, //
            0xFE, //
            // Counter Rule 1: OnElementHit(Fire=0x10) -> 0x12 Tech 24 + 4 elemental affinity Set shifts + Power
            0x15, 0x10, 0x00, 0x00, 0xFE, //
            0x12, 0x24, 0x05, 0x00, 0x00, //
            0x3F, 0x84, 0x40, 0x03, 0x41, 0x04, 0x42, 0x40, 0x3D, 0x55, 0x00, //
            0xFE, //
            // Counter Rule 2: OnPhysicalHit -> 0x0C single-stat Add (Magic +20)
            0x15, 0x04, 0x00, 0x00, 0xFE, //
            0x0C, 0x39, 0x14, 0x9B, //
            0xFE, //
            // Counter Rule 3: OnMagicHit -> 0x0C with bit 7 subtract bit (0x85 -> Defense -5) & zero mag (0x80 -> skipped)
            0x11, 0x00, 0x00, 0x00, 0xFE, //
            0x0C, 0x3E, 0x85, 0x9B, //
            0x0C, 0x3E, 0x80, 0x9B, //
            0xFE, //
            // Counter Rule 4: OnDamaged -> multi-command counter block preserved as Cycle
            0x00, 0x00, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x06, 0x00, //
            0x01, 0x01, 0x06, 0x00, //
            0xFE, //
            0xFF,
        ];
        bytes[0x0C_9100..0x0C_9100 + stream_008.len()].copy_from_slice(&stream_008);
        bytes[ENEMY_AI_PTRS_OFFSET + 16..ENEMY_AI_PTRS_OFFSET + 18]
            .copy_from_slice(&0x9100u16.to_le_bytes());

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut enemies = BTreeMap::from([("enemy_008".to_string(), sample_enemy())]);
        let ai_table = extract_enemy_ai(&rom, &mut enemies).expect("extract ai");
        let ai8 = &ai_table["ai_enemy_008"];

        assert_eq!(ai8.turn_rules.len(), 7);
        assert_eq!(
            ai8.turn_rules[0].action,
            EnemyAiAction::Cycle {
                steps: vec![
                    EnemyAiAction::Wait {
                        label: "Message 51".to_string(),
                    },
                    EnemyAiAction::ReviveAlly {
                        label: "Revive AA".to_string(),
                        hp_pct: 50,
                        fixed_hp: None,
                        revive_all: true,
                    },
                ],
            }
        );
        assert_eq!(
            ai8.turn_rules[1].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Shift".to_string(),
                changes: vec![
                    EnemyStatChange::Evade {
                        op: EnemyStatOp::Set,
                        value: 1,
                    },
                    EnemyStatChange::Defense {
                        op: EnemyStatOp::Set,
                        value: 127,
                    },
                    EnemyStatChange::MagicDefense {
                        op: EnemyStatOp::Set,
                        value: 50,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai8.turn_rules[2].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Boost".to_string(),
                changes: vec![
                    EnemyStatChange::Power {
                        op: EnemyStatOp::Add,
                        value: 10,
                    },
                    EnemyStatChange::Power {
                        op: EnemyStatOp::Add,
                        value: 5,
                    },
                    EnemyStatChange::Magic {
                        op: EnemyStatOp::Add,
                        value: 8,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );

        assert_eq!(
            ai8.turn_rules[3].action,
            EnemyAiAction::Cycle {
                steps: vec![
                    EnemyAiAction::ReviveAlly {
                        label: "Revive AC".to_string(),
                        hp_pct: 100,
                        fixed_hp: None,
                        revive_all: true,
                    },
                    EnemyAiAction::ReviveAlly {
                        label: "Revive AD".to_string(),
                        hp_pct: 25,
                        fixed_hp: None,
                        revive_all: true,
                    },
                    EnemyAiAction::ReviveAlly {
                        label: "Revive AE".to_string(),
                        hp_pct: 1,
                        fixed_hp: Some(1),
                        revive_all: true,
                    },
                ],
            }
        );
        assert_eq!(
            ai8.turn_rules[4].action,
            EnemyAiAction::Flee {
                label: "Flee".to_string(),
            }
        );
        assert_eq!(
            ai8.turn_rules[5].action,
            EnemyAiAction::Sequence {
                steps: vec![
                    EnemyAiAction::ReviveAlly {
                        label: "Revive 7B".to_string(),
                        hp_pct: 50,
                        fixed_hp: None,
                        revive_all: true,
                    },
                    EnemyAiAction::ModifyStats {
                        label: "Shift 7B".to_string(),
                        changes: vec![EnemyStatChange::Defense {
                            op: EnemyStatOp::Set,
                            value: 100,
                        }],
                        target: EnemyTargetPolicy::SelfTarget,
                    },
                ],
                min_alive_allies: 0,
            }
        );
        assert_eq!(
            ai8.turn_rules[6].action,
            EnemyAiAction::ReviveAlly {
                label: "Revive 7C".to_string(),
                hp_pct: 25,
                fixed_hp: None,
                revive_all: true,
            }
        );

        assert_eq!(ai8.counter_rules.len(), 5);
        assert_eq!(
            ai8.counter_rules[0].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Drop".to_string(),
                changes: vec![
                    EnemyStatChange::Defense {
                        op: EnemyStatOp::Sub,
                        value: 100,
                    },
                    EnemyStatChange::Defense {
                        op: EnemyStatOp::Sub,
                        value: 20,
                    },
                    EnemyStatChange::MagicDefense {
                        op: EnemyStatOp::Sub,
                        value: 30,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        let EnemyAiAction::Sequence { steps, .. } = &ai8.counter_rules[1].action else {
            panic!("expected Sequence for 0x12 affinity shift");
        };
        assert_eq!(
            steps.get(1),
            Some(&EnemyAiAction::ModifyStats {
                label: "Shift 24".to_string(),
                changes: vec![
                    EnemyStatChange::ElementAffinity {
                        element: Element::Lightning,
                        affinity: ElementAffinity::Absorb,
                    },
                    EnemyStatChange::ElementAffinity {
                        element: Element::Shadow,
                        affinity: ElementAffinity::Weak,
                    },
                    EnemyStatChange::ElementAffinity {
                        element: Element::Water,
                        affinity: ElementAffinity::Normal,
                    },
                    EnemyStatChange::ElementAffinity {
                        element: Element::Fire,
                        affinity: ElementAffinity::Resist,
                    },
                    EnemyStatChange::Power {
                        op: EnemyStatOp::Set,
                        value: 0x55,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            })
        );
        assert_eq!(
            ai8.counter_rules[2].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Boost".to_string(),
                changes: vec![EnemyStatChange::Magic {
                    op: EnemyStatOp::Add,
                    value: 20,
                }],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai8.counter_rules[3].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Drop".to_string(),
                changes: vec![EnemyStatChange::Defense {
                    op: EnemyStatOp::Sub,
                    value: 5,
                }],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai8.counter_rules[4].action,
            EnemyAiAction::Cycle {
                steps: vec![
                    EnemyAiAction::Attack {
                        label: "Attack 00".to_string(),
                        power_pct: 100,
                        element: Element::Physical,
                        target: EnemyTargetPolicy::NearestParty,
                        inflicts_status: Vec::new(),
                    },
                    EnemyAiAction::Attack {
                        label: "Attack 01".to_string(),
                        power_pct: 115,
                        element: Element::Physical,
                        target: EnemyTargetPolicy::NearestParty,
                        inflicts_status: Vec::new(),
                    },
                ],
            }
        );
    }

    #[test]
    fn decodes_cartridge_verified_ai_counters_stat_predicates_transforms_and_targets() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];
        // Tech 0x25: single-target ally support heal delegating target selection to AI byte (tgt0 = 0x01).
        write_synthetic_enemy_tech(&mut bytes, 0x25, 0x0C, 0x03, 0, 0, 6, 0x01);

        // Enemy 0x09 exercises all newly verified Bank $C1 conditions, actions, stat offsets,
        // target selectors, and true $FD:BA4A lengths (0x09 = 2B, 0x13 = 3B).
        let stream_009 = [
            // Turn Rule 0: cond 0x18 (self Stamina == 10) -> 0x0D Charge + 0x07 Transform(enemy_010, reset_hp=false)
            0x18, 0x0A, 0x03, 0x37, 0xFE, //
            0x0D, 0x04, 0x00, //
            0x07, 0x0A, 0x7D, 0x00, //
            0xFE, //
            // Turn Rule 1: cond 0x23 (shared $C1:95FA StatEquals: self Stamina == 1) -> 0x0D Reset Counter
            0x23, 0x01, 0x03, 0x37, 0xFE, //
            0x0D, 0x40, 0x18, //
            0xFE, //
            // Turn Rule 2: cond 0x09 (self Evade < 90) AND cond 0x0B (NearestAlly Defense > 192) -> 0x0F Message 00 ("Wait") + 0x01 Attack(FarthestParty=0x07)
            0x09, 0x03, 0x3B, 0x5A, //
            0x0B, 0x17, 0x3E, 0xC0, 0xFE, //
            0x0F, 0x00, //
            0x01, 0x00, 0x07, 0x00, //
            0xFE, //
            // Turn Rule 3: cond 0x02 (enemy Sleep) -> 0x01 Attack(HighestHp=0x37)
            0x02, 0x01, 0x01, 0x02, 0xFE, //
            0x01, 0x00, 0x37, 0x00, //
            0xFE, //
            // Turn Rule 4: cond 0x03 (NearestAlly is enemy_010) -> 0x07 Transform(enemy_010, reset_hp=true)
            0x03, 0x17, 0x0A, 0x00, 0xFE, //
            0x07, 0x0A, 0x7D, 0x01, //
            0xFE, //
            // Turn Rule 5: cond 0x1A (AllEnemiesOfKind enemy_009) -> 0x13 (3B unmodeled) + 0x09 (2B unmodeled) + 0x01 Attack(RandomParty=0x05)
            0x1A, 0x09, 0x00, 0x00, 0xFE, //
            0x13, 0x03, 0x08, //
            0x09, 0x01, //
            0x01, 0x00, 0x05, 0x00, //
            0xFE, //
            // Turn Rule 6: cond 0x1B (AlivePartyLessThan 2) -> 0x14 mixed signed (Stamina+10, Hit-5)
            0x1B, 0x01, 0x00, 0x00, 0xFE, //
            0x14, 0x37, 0x0A, 0x3A, 0x85, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 7: cond 0x17 (p1 = 0x20 = 32% direct out of 100) -> 0x0B Set Stamina=99
            0x17, 0x20, 0x00, 0x00, 0xFE, //
            0x0B, 0x37, 0x63, 0x00, 0x00, //
            0xFE, //
            // Turn Rule 8: cond 0x07 (p2=1 => AiCounterAtMost 2) -> 0x07 missing enemy_099 (skipped)
            0x07, 0x02, 0x01, 0x00, 0xFE, //
            0x07, 0x63, 0x7D, 0x00, //
            0xFE, //
            // Turn Rule 9: cond 0x07 (p2=1 => AiCounterAtMost 2) -> 0x01 Attack(LastAttacker=0x04)
            0x07, 0x02, 0x01, 0x00, 0xFE, //
            0x01, 0x00, 0x04, 0x00, //
            0xFE, //
            // Turn Rule 10: boundary-aware 0xFE/0xFF operands (cond 0x18 value=0xFF, action 0x04 Rand4 containing 0x14 with -126=0xFE and -127=0xFF, plus 0x02 support heal -> NearestAlly=0x17)
            0x18, 0xFF, 0x03, 0x3E, 0xFE, //
            0x04, //
            0x14, 0x3E, 0xFE, 0x3C, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0x02, 0x25, 0x17, 0x00, 0x00, 0x00, //
            0x01, 0x00, 0x04, 0x00, //
            0x01, 0x01, 0x05, 0x00, //
            0xFE, //
            0xFF, //
            // Counter Rule 0: cond 0x13 (p1=1 enemy-to-enemy signal tech) -> skipped cleanly
            0x13, 0x01, 0x00, 0x00, 0xFE, //
            0x01, 0x00, 0x04, 0x00, 0xFE, //
            // Counter Rule 1: cond 0x13 (p1=0 PC hit) -> OnDamaged + Charge
            0x13, 0x00, 0x00, 0x00, 0xFE, //
            0x0D, 0x04, 0x00, 0xFE, //
            0xFF,
        ];
        bytes[0x0C_9300..0x0C_9300 + stream_009.len()].copy_from_slice(&stream_009);
        bytes[ENEMY_AI_PTRS_OFFSET + 18..ENEMY_AI_PTRS_OFFSET + 20]
            .copy_from_slice(&0x9300u16.to_le_bytes());

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let mut enemies = BTreeMap::from([
            ("enemy_009".to_string(), sample_enemy()),
            ("enemy_010".to_string(), sample_enemy()),
        ]);
        let ai_table = extract_enemy_ai(&rom, &mut enemies).expect("extract ai");
        let ai9 = &ai_table["ai_enemy_009"];

        assert_eq!(ai9.turn_rules.len(), 10);
        assert_eq!(
            ai9.turn_rules[0].condition,
            EnemyAiCondition::StatEquals {
                target: EnemyTargetPolicy::SelfTarget,
                stat: EnemyStatKind::Stamina,
                value: 10,
            }
        );
        assert_eq!(
            ai9.turn_rules[0].action,
            EnemyAiAction::Cycle {
                steps: vec![
                    EnemyAiAction::AdjustAiCounter {
                        label: "Charge".to_string(),
                        delta: 1,
                        reset: false,
                    },
                    EnemyAiAction::Transform {
                        label: "Shift 0A".to_string(),
                        enemy_id: "enemy_010".to_string(),
                        reset_hp: false,
                    },
                ],
            }
        );
        assert_eq!(
            ai9.turn_rules[1].condition,
            EnemyAiCondition::StatEquals {
                target: EnemyTargetPolicy::SelfTarget,
                stat: EnemyStatKind::Stamina,
                value: 1,
            }
        );
        assert_eq!(
            ai9.turn_rules[1].action,
            EnemyAiAction::AdjustAiCounter {
                label: "Reset Counter".to_string(),
                delta: 0,
                reset: true,
            }
        );
        assert_eq!(
            ai9.turn_rules[2].condition,
            EnemyAiCondition::AllOf {
                conditions: vec![
                    EnemyAiCondition::StatBelow {
                        target: EnemyTargetPolicy::SelfTarget,
                        stat: EnemyStatKind::Evade,
                        value: 90,
                    },
                    EnemyAiCondition::StatAbove {
                        target: EnemyTargetPolicy::NearestAlly,
                        stat: EnemyStatKind::Defense,
                        value: 192,
                    },
                ],
            }
        );
        assert_eq!(
            ai9.turn_rules[2].action,
            EnemyAiAction::Cycle {
                steps: vec![
                    EnemyAiAction::Wait {
                        label: "Wait".to_string(),
                    },
                    EnemyAiAction::Attack {
                        label: "Attack 00".to_string(),
                        power_pct: 100,
                        element: Element::Physical,
                        target: EnemyTargetPolicy::FarthestParty,
                        inflicts_status: Vec::new(),
                    },
                ],
            }
        );
        assert_eq!(
            ai9.turn_rules[3].condition,
            EnemyAiCondition::StatusActive {
                on_enemies: true,
                status: StatusEffect::Sleep,
            }
        );
        assert!(matches!(
            &ai9.turn_rules[3].action,
            EnemyAiAction::Attack {
                target: EnemyTargetPolicy::HighestHp,
                ..
            }
        ));
        assert_eq!(
            ai9.turn_rules[4].condition,
            EnemyAiCondition::AllyTargetIs {
                target: EnemyTargetPolicy::NearestAlly,
                enemy_id: "enemy_010".to_string(),
            }
        );
        assert_eq!(
            ai9.turn_rules[4].action,
            EnemyAiAction::Transform {
                label: "Shift 0A".to_string(),
                enemy_id: "enemy_010".to_string(),
                reset_hp: true,
            }
        );
        assert_eq!(
            ai9.turn_rules[5].condition,
            EnemyAiCondition::AllEnemiesOfKind {
                enemy_id: "enemy_009".to_string(),
            }
        );
        assert!(matches!(
            &ai9.turn_rules[5].action,
            EnemyAiAction::Attack {
                target: EnemyTargetPolicy::RandomParty,
                ..
            }
        ));
        assert_eq!(
            ai9.turn_rules[6].condition,
            EnemyAiCondition::AlivePartyLessThan { count: 2 }
        );
        assert_eq!(
            ai9.turn_rules[6].action,
            EnemyAiAction::ModifyStats {
                label: "Stat Shift".to_string(),
                changes: vec![
                    EnemyStatChange::Stamina {
                        op: EnemyStatOp::Add,
                        value: 10,
                    },
                    EnemyStatChange::Hit {
                        op: EnemyStatOp::Sub,
                        value: 5,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            ai9.turn_rules[7].condition,
            EnemyAiCondition::ChancePct { pct: 32 }
        );
        assert_eq!(
            ai9.turn_rules[8].condition,
            EnemyAiCondition::AiCounterAtMost { count: 2 }
        );
        assert!(matches!(
            &ai9.turn_rules[8].action,
            EnemyAiAction::Attack {
                target: EnemyTargetPolicy::LastAttacker,
                ..
            }
        ));
        assert_eq!(
            ai9.turn_rules[9].condition,
            EnemyAiCondition::StatEquals {
                target: EnemyTargetPolicy::SelfTarget,
                stat: EnemyStatKind::Defense,
                value: 255,
            }
        );
        let EnemyAiAction::RandomChoice { choices } = &ai9.turn_rules[9].action else {
            panic!(
                "expected RandomChoice containing 0xFE/0xFF operands and NearestAlly support heal"
            );
        };
        assert_eq!(choices.len(), 4);
        assert_eq!(
            choices[0],
            EnemyAiAction::ModifyStats {
                label: "Stat Drop".to_string(),
                changes: vec![
                    EnemyStatChange::Defense {
                        op: EnemyStatOp::Sub,
                        value: 126,
                    },
                    EnemyStatChange::MagicDefense {
                        op: EnemyStatOp::Sub,
                        value: 127,
                    },
                ],
                target: EnemyTargetPolicy::SelfTarget,
            }
        );
        assert_eq!(
            choices[1],
            EnemyAiAction::Heal {
                label: "Mend 25".to_string(),
                power: 72,
                target: EnemyTargetPolicy::NearestAlly,
            }
        );
        assert_eq!(ai9.counter_rules.len(), 1);
        assert_eq!(ai9.counter_rules[0].condition, EnemyAiCondition::OnDamaged);
        assert_eq!(
            ai9.counter_rules[0].action,
            EnemyAiAction::AdjustAiCounter {
                label: "Charge".to_string(),
                delta: 1,
                reset: false,
            }
        );
    }
}
