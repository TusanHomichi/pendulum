use std::collections::BTreeSet;

use crate::events::phase::{CondExpr, LeafStmt, StateKey};

/// Base instruction lengths (`1..=18`) for all 256 SNES location-event opcodes.
#[rustfmt::skip]
const OPCODE_BASE_LENS: [u8; 256] = [
//   0  1  2  3  4  5  6  7  8  9  A  B  C  D  E  F
     1, 1, 3, 3, 3, 3, 3, 3, 1, 1, 2, 2, 2, 2, 2, 1, // 00..0F
     2, 2, 5, 6, 5, 5, 5, 1, 3, 2, 3, 1, 3, 1, 2, 2, // 10..1F
     2, 4, 4, 3, 3, 2, 2, 3, 3, 2, 1, 1, 3, 2, 2, 3, // 20..2F
     1, 2, 1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, // 30..3F
     1, 1, 1, 1, 1, 1, 1, 1, 5, 5, 5, 6, 5, 5, 6, 3, // 40..4F
     4, 3, 3, 4, 4, 2, 4, 1, 4, 4, 2, 3, 1, 3, 3, 3, // 50..5F
     4, 3, 1, 3, 3, 3, 3, 3, 1, 3, 1, 3, 1, 1, 3, 3, // 60..6F
     1, 2, 2, 2, 1, 2, 2, 2, 1, 1, 4, 5, 2, 2, 1, 2, // 70..7F
     2, 2, 2, 3, 2, 1, 1, 2, 2, 2, 2, 3, 3, 5, 2, 2, // 80..8F
     1, 1, 3, 1, 2, 2, 3, 3, 3, 3, 4, 1, 3, 2, 2, 2, // 90..9F
     3, 3, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, // A0..AF
     1, 1, 1, 1, 1, 2, 2, 3, 4, 1, 1, 2, 1, 1, 1, 1, // B0..BF
     3, 2, 2, 3, 3, 1, 1, 2, 2, 3, 2, 2, 4, 3, 3, 3, // C0..CF
     2, 2, 3, 2, 2, 3, 2, 3, 3, 7, 1, 1, 5, 5, 5, 5, // D0..DF
     5, 5, 5, 2, 8, 8, 5, 3, 2, 1, 2, 3, 4, 1, 1, 1, // E0..EF
     2, 3, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 18, 2, // F0..FF
];

/// Returns the byte length of the event instruction at `ev[pos..end]`.
pub(crate) fn op_len(ev: &[u8], pos: usize, end: usize) -> usize {
    let rem = end.saturating_sub(pos);
    if rem == 0 {
        return 1;
    }
    let op = ev[pos];
    let len = match op {
        0x2E => {
            if rem < 2 {
                1
            } else {
                let mode = ev[pos + 1] & 0xF0;
                if mode == 0x40 || mode == 0x50 {
                    6
                } else if mode == 0x80 && rem >= 5 {
                    3 + usize::from(u16::from_le_bytes([ev[pos + 3], ev[pos + 4]]))
                } else {
                    2
                }
            }
        }
        0x88 => {
            if rem < 2 {
                1
            } else {
                let b1 = ev[pos + 1];
                let mode = b1 & 0xF0;
                if b1 == 0x20 || b1 == 0x30 {
                    4
                } else if mode == 0x40 || mode == 0x50 {
                    5
                } else if mode == 0x80 && rem >= 4 {
                    2 + usize::from(u16::from_le_bytes([ev[pos + 2], ev[pos + 3]]))
                } else {
                    2
                }
            }
        }
        0x4E => {
            if rem >= 6 {
                4 + usize::from(u16::from_le_bytes([ev[pos + 4], ev[pos + 5]]))
            } else {
                6
            }
        }
        0xFF => {
            if rem >= 2 && matches!(ev[pos + 1], 0x90 | 0x97) {
                5
            } else {
                2
            }
        }
        0xF1 => {
            if rem >= 2 && ev[pos + 1] == 0x00 {
                2
            } else {
                3
            }
        }
        other => usize::from(OPCODE_BASE_LENS[usize::from(other)]),
    };
    len.min(rem).max(1)
}

/// Splits a forward conditional jump span `[then_start..target]` into `(then_end, else_range, next_pos)`.
pub(crate) fn split_then_else_branch(
    ev: &[u8],
    then_start: usize,
    target: usize,
    end: usize,
) -> (usize, Option<(usize, usize)>, usize) {
    let mut cursor = then_start;
    let mut last_jump: Option<(usize, usize)> = None;
    while cursor < target {
        let op = ev[cursor];
        let ln = op_len(ev, cursor, target).min(target - cursor).max(1);
        if cursor + ln == target && op == 0x10 && ln == 2 {
            let else_end = cursor + 1 + usize::from(ev[cursor + 1]);
            if else_end > target && else_end <= end {
                last_jump = Some((cursor, else_end));
            }
        }
        cursor += ln;
    }

    match last_jump {
        Some((jump_pos, else_end)) => (jump_pos, Some((target, else_end)), else_end),
        None => (target, None, target),
    }
}

/// US v1 event comparisons at $C0:6467 (byte) and $C0:6477 (word).
/// The first variable is the left operand. Clear carry runs the guarded body.
pub(crate) const fn decode_cmp_op(raw: u8) -> Option<&'static str> {
    match raw & 0x7F {
        0x00 => Some("=="),
        0x01 => Some("!="),
        0x02 => Some(">"),
        0x03 => Some("<"),
        0x04 => Some(">="),
        0x05 => Some("<="),
        0x06 => Some("&"),
        0x07 => Some("|"),
        _ => None,
    }
}

/// Returns the bank `$7F` byte offset (`0x0000..=0x01FF`) for `(var_lo, high_bank)`.
pub(crate) const fn rom_global_offset(var_lo: u8, high_bank: bool) -> u16 {
    (if high_bank { 0x0100 } else { 0x0000 }) | (var_lo as u16)
}

/// Formats a persistent bank `$7F` byte variable (`$7F0000..$7F01FF`).
pub(crate) fn rom_global_var_name(var_lo: u8, high_bank: bool) -> String {
    let off = rom_global_offset(var_lo, high_bank);
    format!("rom_7f{off:04x}")
}

/// Formats a local script RAM variable slot (`$7F0200` indexed by script byte `local_idx`).
pub(crate) fn rom_local_var_name(local_idx: u8) -> String {
    format!("rom_7f02_{local_idx:02x}")
}

/// Decodes `(offset_in_7f, bit_index)` for `0x65`/`0x66` flag mutations.
pub(crate) const fn rom_flag_offset_bit(b1: u8, b2: u8) -> (u16, u8) {
    let off = (((b1 & 0x80) as u16) << 1) | (b2 as u16);
    let bit = b1 & 0x07;
    (off, bit)
}

/// Formats a single-bit flag written by `0x65`/`0x66`.
pub(crate) fn rom_set_flag_name(b1: u8, b2: u8) -> String {
    let (off, bit) = rom_flag_offset_bit(b1, b2);
    format!("rom_7f{off:04x}_b{bit}")
}

/// Formats a single-bit flag tested by `0x16` (`op == 0x06` with power-of-two mask).
pub(crate) fn rom_test_flag_name(var_lo: u8, mask: u8, op_flags: u8) -> String {
    let off = rom_global_offset(var_lo, (op_flags & 0x80) != 0);
    let bit = mask.trailing_zeros();
    format!("rom_7f{off:04x}_b{bit}")
}

/// Result of decoding a conditional-jump event opcode (`0x12..=0x16`, `0x18`, `0x1A`).
pub(crate) struct DecodedBranch {
    pub(crate) body_start: usize,
    pub(crate) target: usize,
    /// `Some(cond)` when modeled in `.script`; `None` when the guarded branch must be skipped cleanly.
    pub(crate) cond: Option<CondExpr>,
}

/// Decodes memory/storyline conditional-jump opcodes (`0x12..=0x16`, `0x18`, `0x1A`).
pub(crate) fn decode_branch_opcode(
    ev: &[u8],
    pos: usize,
    ln: usize,
    end: usize,
) -> Option<DecodedBranch> {
    let op = ev[pos];
    match op {
        0x18 if ln >= 3 => {
            let storyline_val = ev[pos + 1];
            let target = pos + 2 + usize::from(ev[pos + 2]);
            if target >= pos + 3 && target <= end {
                Some(DecodedBranch {
                    body_start: pos + 3,
                    target,
                    cond: Some(CondExpr::Var {
                        name: "rom_7f0000".to_string(),
                        key: StateKey::RomGlobalByte(0x0000),
                        op: "<",
                        value: u16::from(storyline_val),
                    }),
                })
            } else {
                None
            }
        }
        0x1A if ln >= 3 => {
            let target = pos + 2 + usize::from(ev[pos + 2]);
            if target >= pos + 3 && target <= end {
                Some(DecodedBranch {
                    body_start: pos + 3,
                    target,
                    cond: None,
                })
            } else {
                None
            }
        }
        0x12 if ln >= 5 => {
            let local_idx = ev[pos + 1];
            let imm8 = ev[pos + 2];
            let cmp_raw = ev[pos + 3];
            let target = pos + 4 + usize::from(ev[pos + 4]);
            if target >= pos + 5 && target <= end {
                let cond = decode_cmp_op(cmp_raw).map(|sym| CondExpr::Var {
                    name: rom_local_var_name(local_idx),
                    key: StateKey::RomLocal(local_idx),
                    op: sym,
                    value: u16::from(imm8),
                });
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond,
                })
            } else {
                None
            }
        }
        0x13 if ln >= 6 => {
            let local_idx = ev[pos + 1];
            let imm16 = u16::from_le_bytes([ev[pos + 2], ev[pos + 3]]);
            let cmp_raw = ev[pos + 4];
            let target = pos + 5 + usize::from(ev[pos + 5]);
            if target >= pos + 6 && target <= end {
                let cond = decode_cmp_op(cmp_raw).map(|sym| CondExpr::Var {
                    name: rom_local_var_name(local_idx),
                    key: StateKey::RomLocal(local_idx),
                    op: sym,
                    value: imm16,
                });
                Some(DecodedBranch {
                    body_start: pos + 6,
                    target,
                    cond,
                })
            } else {
                None
            }
        }
        0x14 | 0x15 if ln >= 5 => {
            let lhs_idx = ev[pos + 1];
            let rhs_idx = ev[pos + 2];
            let cmp_raw = ev[pos + 3];
            let target = pos + 4 + usize::from(ev[pos + 4]);
            if target >= pos + 5 && target <= end {
                let cond = decode_cmp_op(cmp_raw).map(|sym| CondExpr::VarCmp {
                    lhs_name: rom_local_var_name(lhs_idx),
                    lhs_key: StateKey::RomLocal(lhs_idx),
                    op: sym,
                    rhs_name: rom_local_var_name(rhs_idx),
                    rhs_key: StateKey::RomLocal(rhs_idx),
                });
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond,
                })
            } else {
                None
            }
        }
        0x16 if ln >= 5 => {
            let var_lo = ev[pos + 1];
            let imm8 = ev[pos + 2];
            let op_flags = ev[pos + 3];
            let target = pos + 4 + usize::from(ev[pos + 4]);
            if target >= pos + 5 && target <= end {
                let high_bank = (op_flags & 0x80) != 0;
                let off = rom_global_offset(var_lo, high_bank);
                let cond = if (op_flags & 0x7F) == 0x06 && imm8.is_power_of_two() {
                    let flag_name = rom_test_flag_name(var_lo, imm8, op_flags);
                    let bit = imm8.trailing_zeros() as u8;
                    Some(CondExpr::Flag {
                        name: flag_name,
                        key: StateKey::RomGlobalBit(off, bit),
                    })
                } else {
                    decode_cmp_op(op_flags).map(|sym| CondExpr::Var {
                        name: rom_global_var_name(var_lo, high_bank),
                        key: StateKey::RomGlobalByte(off),
                        op: sym,
                        value: u16::from(imm8),
                    })
                };
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Returns whether `op` only mutates scratch local event RAM (`$7F:0200`) without touching
/// persistent global story variables or flags.
pub(crate) const fn is_local_memory_mutation_op(op: u8) -> bool {
    matches!(
        op,
        0x20 | 0x48
            | 0x49
            | 0x4F
            | 0x50
            | 0x51
            | 0x52
            | 0x53
            | 0x54
            | 0x55
            | 0x5B
            | 0x5D
            | 0x5E
            | 0x5F
            | 0x60
            | 0x61
            | 0x63
            | 0x64
            | 0x67
            | 0x69
            | 0x6B
            | 0x6F
            | 0x71
            | 0x72
            | 0x73
            | 0x75
            | 0x76
            | 0x77
    )
}

/// Decodes memory/storyline mutation opcodes into typed synchronous state statements.
pub(crate) fn decode_memory_mutation_stmt(ev: &[u8], pos: usize, ln: usize) -> Option<LeafStmt> {
    let op = ev[pos];
    match op {
        0x20 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("random_var(\"{dst}\")"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x5A if ln >= 2 => Some(LeafStmt::sync_state(
            format!("set_var(\"rom_7f0000\", {})", ev[pos + 1]),
            Vec::new(),
            vec![StateKey::RomGlobalByte(0x0000)],
            None,
        )),
        0x48 | 0x49 if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let src_off = rom_global_offset(ev[pos + 1], ev[pos + 2] != 0);
            let src = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let dst_idx = ev[pos + 4];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomGlobalByte(src_off)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x4A if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let dst_off = rom_global_offset(ev[pos + 1], ev[pos + 2] != 0);
            let dst = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", {})", ev[pos + 4]),
                Vec::new(),
                vec![StateKey::RomGlobalByte(dst_off)],
                None,
            ))
        }
        0x4B if ln >= 6 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let dst_off = rom_global_offset(ev[pos + 1], ev[pos + 2] != 0);
            let dst = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let val = u16::from_le_bytes([ev[pos + 4], ev[pos + 5]]);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", {val})"),
                Vec::new(),
                vec![StateKey::RomGlobalByte(dst_off)],
                None,
            ))
        }
        0x4C | 0x4D if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let dst_off = rom_global_offset(ev[pos + 1], ev[pos + 2] != 0);
            let dst = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let src_idx = ev[pos + 4];
            let src = rom_local_var_name(src_idx);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomLocal(src_idx)],
                vec![StateKey::RomGlobalByte(dst_off)],
                None,
            ))
        }
        0x4F if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", {})", ev[pos + 1]),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x50 if ln >= 4 => {
            let val = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
            let dst_idx = ev[pos + 3];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", {val})"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x51 | 0x52 if ln >= 3 => {
            let src_idx = ev[pos + 1];
            let dst_idx = ev[pos + 2];
            let src = rom_local_var_name(src_idx);
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomLocal(src_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x53 | 0x54 if ln >= 4 && ev[pos + 2] <= 1 => {
            let src_off = rom_global_offset(ev[pos + 1], ev[pos + 2] != 0);
            let src = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let dst_idx = ev[pos + 3];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomGlobalByte(src_off)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x55 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"rom_7f0000\")"),
                vec![StateKey::RomGlobalByte(0x0000)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x56 if ln >= 4 && ev[pos + 3] <= 1 => {
            let dst_off = rom_global_offset(ev[pos + 2], ev[pos + 3] != 0);
            let dst = rom_global_var_name(ev[pos + 2], ev[pos + 3] != 0);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", {})", ev[pos + 1]),
                Vec::new(),
                vec![StateKey::RomGlobalByte(dst_off)],
                None,
            ))
        }
        0x58 | 0x59 if ln >= 4 && ev[pos + 3] <= 1 => {
            let src_idx = ev[pos + 1];
            let dst_off = rom_global_offset(ev[pos + 2], ev[pos + 3] != 0);
            let src = rom_local_var_name(src_idx);
            let dst = rom_global_var_name(ev[pos + 2], ev[pos + 3] != 0);
            Some(LeafStmt::sync_state(
                format!("copy_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomLocal(src_idx)],
                vec![StateKey::RomGlobalByte(dst_off)],
                None,
            ))
        }
        0x5B if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("add_var(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x5D | 0x5E if ln >= 3 => {
            let src_idx = ev[pos + 1];
            let dst_idx = ev[pos + 2];
            let src = rom_local_var_name(src_idx);
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("add_var_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomLocal(src_idx), StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x5F if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("sub_var(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x60 if ln >= 4 => {
            let delta = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
            let dst_idx = ev[pos + 3];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("sub_var(\"{dst}\", {delta})"),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x61 if ln >= 3 => {
            let src_idx = ev[pos + 1];
            let dst_idx = ev[pos + 2];
            let src = rom_local_var_name(src_idx);
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("sub_var_var(\"{dst}\", \"{src}\")"),
                vec![StateKey::RomLocal(src_idx), StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x63 | 0x64 if ln >= 3 => {
            let mask = 1u16 << (ev[pos + 1] & 0x07);
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            let cmd = if op == 0x63 { "set_bits" } else { "clear_bits" };
            Some(LeafStmt::sync_state(
                format!("{cmd}(\"{dst}\", {mask})"),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x65 | 0x66 if ln >= 3 => {
            let (off, bit) = rom_flag_offset_bit(ev[pos + 1], ev[pos + 2]);
            let flag_name = rom_set_flag_name(ev[pos + 1], ev[pos + 2]);
            let val = op == 0x65;
            Some(LeafStmt::sync_state(
                format!("set_flag(\"{flag_name}\", {val})"),
                Vec::new(),
                vec![StateKey::RomGlobalBit(off, bit)],
                Some(flag_name),
            ))
        }
        0x67 if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("and_var(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x69 if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("set_bits(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x6B if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("xor_var(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x6F if ln >= 3 => {
            let dst_idx = ev[pos + 2];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("shr_var(\"{dst}\", {})", ev[pos + 1]),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x71 | 0x72 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("add_var(\"{dst}\", 1)"),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x73 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("sub_var(\"{dst}\", 1)"),
                vec![StateKey::RomLocal(dst_idx)],
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x75 | 0x76 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", 1)"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        0x77 if ln >= 2 => {
            let dst_idx = ev[pos + 1];
            let dst = rom_local_var_name(dst_idx);
            Some(LeafStmt::sync_state(
                format!("set_var(\"{dst}\", 0)"),
                Vec::new(),
                vec![StateKey::RomLocal(dst_idx)],
                None,
            ))
        }
        _ => None,
    }
}

/// Decodes memory/storyline mutation opcodes into indented Pendulum `.script` lines.
pub(crate) fn decode_memory_mutation_op(
    ev: &[u8],
    pos: usize,
    ln: usize,
    indent: &str,
    referenced_flags: &mut BTreeSet<String>,
) -> Option<String> {
    let leaf = decode_memory_mutation_stmt(ev, pos, ln)?;
    if let Some(flag) = &leaf.referenced_flag {
        referenced_flags.insert(flag.clone());
    }
    Some(format!("{indent}{}", leaf.line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_extended_word_math_bitwise_and_rng_memory_opcodes() {
        let cases: &[(&[u8], &str)] = &[
            (&[0x20, 0x04], r#"random_var("rom_7f02_04")"#),
            (
                &[0x49, 0x20, 0x01, 0x7F, 0x08],
                r#"copy_var("rom_7f02_08", "rom_7f0120")"#,
            ),
            (
                &[0x4B, 0x20, 0x01, 0x7F, 0x34, 0x12],
                r#"set_var("rom_7f0120", 4660)"#,
            ),
            (
                &[0x4D, 0x20, 0x01, 0x7F, 0x08],
                r#"copy_var("rom_7f0120", "rom_7f02_08")"#,
            ),
            (
                &[0x52, 0x02, 0x04],
                r#"copy_var("rom_7f02_04", "rom_7f02_02")"#,
            ),
            (
                &[0x54, 0x10, 0x00, 0x06],
                r#"copy_var("rom_7f02_06", "rom_7f0010")"#,
            ),
            (&[0x55, 0x0A], r#"copy_var("rom_7f02_0a", "rom_7f0000")"#),
            (
                &[0x59, 0x06, 0x10, 0x01],
                r#"copy_var("rom_7f0110", "rom_7f02_06")"#,
            ),
            (
                &[0x5D, 0x02, 0x04],
                r#"add_var_var("rom_7f02_04", "rom_7f02_02")"#,
            ),
            (
                &[0x5E, 0x02, 0x04],
                r#"add_var_var("rom_7f02_04", "rom_7f02_02")"#,
            ),
            (
                &[0x61, 0x02, 0x04],
                r#"sub_var_var("rom_7f02_04", "rom_7f02_02")"#,
            ),
            (&[0x67, 0x0F, 0x04], r#"and_var("rom_7f02_04", 15)"#),
            (&[0x69, 0x80, 0x04], r#"set_bits("rom_7f02_04", 128)"#),
            (&[0x6B, 0x03, 0x04], r#"xor_var("rom_7f02_04", 3)"#),
            (&[0x6F, 0x02, 0x04], r#"shr_var("rom_7f02_04", 2)"#),
            (&[0x72, 0x04], r#"add_var("rom_7f02_04", 1)"#),
            (&[0x76, 0x04], r#"set_var("rom_7f02_04", 1)"#),
        ];

        for (bytes, expected) in cases {
            let leaf = decode_memory_mutation_stmt(bytes, 0, bytes.len())
                .unwrap_or_else(|| panic!("expected decode for opcode 0x{:02X}", bytes[0]));
            assert_eq!(leaf.line, *expected, "opcode 0x{:02X}", bytes[0]);
        }
    }
}
