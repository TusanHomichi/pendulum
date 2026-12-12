use std::collections::BTreeSet;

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
     1, 1, 3, 1, 2, 2, 3, 3, 3, 3, 3, 1, 3, 2, 2, 2, // 90..9F
     3, 3, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, // A0..AF
     1, 1, 1, 1, 1, 2, 2, 3, 4, 1, 1, 2, 1, 1, 1, 1, // B0..BF
     3, 2, 2, 3, 3, 1, 1, 2, 2, 2, 2, 2, 3, 3, 1, 3, // C0..CF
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

/// Emits a structured `if` / `else` block, inverting the condition if only `else` is non-empty.
pub(crate) fn emit_conditional_block(
    out: &mut Vec<String>,
    indent: &str,
    cond_expr: &str,
    then_lines: Vec<String>,
    else_lines: Vec<String>,
) {
    match (then_lines.is_empty(), else_lines.is_empty()) {
        (false, false) => {
            out.push(format!("{indent}if {cond_expr} {{"));
            out.extend(then_lines);
            out.push(format!("{indent}}} else {{"));
            out.extend(else_lines);
            out.push(format!("{indent}}}"));
        }
        (false, true) => {
            out.push(format!("{indent}if {cond_expr} {{"));
            out.extend(then_lines);
            out.push(format!("{indent}}}"));
        }
        (true, false) => {
            let flipped = if let Some(inner) = cond_expr.strip_prefix("not ") {
                inner.to_string()
            } else {
                format!("not {cond_expr}")
            };
            out.push(format!("{indent}if {flipped} {{"));
            out.extend(else_lines);
            out.push(format!("{indent}}}"));
        }
        (true, true) => {}
    }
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

/// Formats a persistent bank `$7F` byte variable (`$7F0000..$7F01FF`).
pub(crate) fn rom_global_var_name(var_lo: u8, high_bank: bool) -> String {
    let off = if high_bank { 0x0100 } else { 0x0000 } | usize::from(var_lo);
    format!("rom_7f{off:04x}")
}

/// Formats a local script RAM variable slot (`$7F0200` indexed by script byte `local_idx`).
pub(crate) fn rom_local_var_name(local_idx: u8) -> String {
    format!("rom_7f02_{local_idx:02x}")
}

/// Formats a single-bit flag written by `0x65`/`0x66`.
pub(crate) fn rom_set_flag_name(b1: u8, b2: u8) -> String {
    let off = (usize::from(b1 & 0x80) << 1) | usize::from(b2);
    let bit = b1 & 0x07;
    format!("rom_7f{off:04x}_b{bit}")
}

/// Formats a single-bit flag tested by `0x16` (`op == 0x06` with power-of-two mask).
pub(crate) fn rom_test_flag_name(var_lo: u8, mask: u8, op_flags: u8) -> String {
    let high = if (op_flags & 0x80) != 0 {
        0x0100
    } else {
        0x0000
    };
    let off = high | usize::from(var_lo);
    let bit = mask.trailing_zeros();
    format!("rom_7f{off:04x}_b{bit}")
}

/// Result of decoding a conditional-jump event opcode (`0x12..=0x16`, `0x18`, `0x1A`).
pub(crate) struct DecodedBranch {
    pub(crate) body_start: usize,
    pub(crate) target: usize,
    /// `Some(expr)` when modeled in `.script`; `None` when the guarded branch must be skipped cleanly.
    pub(crate) cond_expr: Option<String>,
}

/// Decodes memory/storyline conditional-jump opcodes (`0x12..=0x16`, `0x18`, `0x1A`).
pub(crate) fn decode_branch_opcode(
    ev: &[u8],
    pos: usize,
    ln: usize,
    end: usize,
    referenced_flags: &mut BTreeSet<String>,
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
                    cond_expr: Some(format!("var(\"rom_7f0000\", \"<\", {storyline_val})")),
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
                    cond_expr: None,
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
                let cond_expr = decode_cmp_op(cmp_raw).map(|sym| {
                    let var = rom_local_var_name(local_idx);
                    format!("var(\"{var}\", \"{sym}\", {imm8})")
                });
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond_expr,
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
                let cond_expr = decode_cmp_op(cmp_raw).map(|sym| {
                    let var = rom_local_var_name(local_idx);
                    format!("var(\"{var}\", \"{sym}\", {imm16})")
                });
                Some(DecodedBranch {
                    body_start: pos + 6,
                    target,
                    cond_expr,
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
                let cond_expr = decode_cmp_op(cmp_raw).map(|sym| {
                    let lhs = rom_local_var_name(lhs_idx);
                    let rhs = rom_local_var_name(rhs_idx);
                    format!("var_cmp(\"{lhs}\", \"{sym}\", \"{rhs}\")")
                });
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond_expr,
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
                let cond_expr = if (op_flags & 0x7F) == 0x06 && imm8.is_power_of_two() {
                    let flag_name = rom_test_flag_name(var_lo, imm8, op_flags);
                    referenced_flags.insert(flag_name.clone());
                    Some(format!("flag(\"{flag_name}\")"))
                } else {
                    decode_cmp_op(op_flags).map(|sym| {
                        let var = rom_global_var_name(var_lo, (op_flags & 0x80) != 0);
                        format!("var(\"{var}\", \"{sym}\", {imm8})")
                    })
                };
                Some(DecodedBranch {
                    body_start: pos + 5,
                    target,
                    cond_expr,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Decodes memory/storyline mutation opcodes into Pendulum `.script` statements.
pub(crate) fn decode_memory_mutation_op(
    ev: &[u8],
    pos: usize,
    ln: usize,
    indent: &str,
    referenced_flags: &mut BTreeSet<String>,
) -> Option<String> {
    let op = ev[pos];
    match op {
        0x5A if ln >= 2 => Some(format!("{indent}set_var(\"rom_7f0000\", {})", ev[pos + 1])),
        0x48 if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let src = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let dst = rom_local_var_name(ev[pos + 4]);
            Some(format!("{indent}copy_var(\"{dst}\", \"{src}\")"))
        }
        0x4A if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let dst = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            Some(format!("{indent}set_var(\"{dst}\", {})", ev[pos + 4]))
        }
        0x4C if ln >= 5 && ev[pos + 3] == 0x7F && ev[pos + 2] <= 1 => {
            let dst = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let src = rom_local_var_name(ev[pos + 4]);
            Some(format!("{indent}copy_var(\"{dst}\", \"{src}\")"))
        }
        0x4F if ln >= 3 => {
            let dst = rom_local_var_name(ev[pos + 2]);
            Some(format!("{indent}set_var(\"{dst}\", {})", ev[pos + 1]))
        }
        0x50 if ln >= 4 => {
            let val = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
            let dst = rom_local_var_name(ev[pos + 3]);
            Some(format!("{indent}set_var(\"{dst}\", {val})"))
        }
        0x51 if ln >= 3 => {
            let src = rom_local_var_name(ev[pos + 1]);
            let dst = rom_local_var_name(ev[pos + 2]);
            Some(format!("{indent}copy_var(\"{dst}\", \"{src}\")"))
        }
        0x53 if ln >= 4 && ev[pos + 2] <= 1 => {
            let src = rom_global_var_name(ev[pos + 1], ev[pos + 2] != 0);
            let dst = rom_local_var_name(ev[pos + 3]);
            Some(format!("{indent}copy_var(\"{dst}\", \"{src}\")"))
        }
        0x56 if ln >= 4 && ev[pos + 3] <= 1 => {
            let dst = rom_global_var_name(ev[pos + 2], ev[pos + 3] != 0);
            Some(format!("{indent}set_var(\"{dst}\", {})", ev[pos + 1]))
        }
        0x58 if ln >= 4 && ev[pos + 3] <= 1 => {
            let src = rom_local_var_name(ev[pos + 1]);
            let dst = rom_global_var_name(ev[pos + 2], ev[pos + 3] != 0);
            Some(format!("{indent}copy_var(\"{dst}\", \"{src}\")"))
        }
        0x5B if ln >= 3 => {
            let dst = rom_local_var_name(ev[pos + 2]);
            Some(format!("{indent}add_var(\"{dst}\", {})", ev[pos + 1]))
        }
        0x5F if ln >= 3 => {
            let dst = rom_local_var_name(ev[pos + 2]);
            Some(format!("{indent}sub_var(\"{dst}\", {})", ev[pos + 1]))
        }
        0x60 if ln >= 4 => {
            let delta = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
            let dst = rom_local_var_name(ev[pos + 3]);
            Some(format!("{indent}sub_var(\"{dst}\", {delta})"))
        }
        0x63 | 0x64 if ln >= 3 => {
            let mask = 1u16 << (ev[pos + 1] & 0x07);
            let dst = rom_local_var_name(ev[pos + 2]);
            let cmd = if op == 0x63 { "set_bits" } else { "clear_bits" };
            Some(format!("{indent}{cmd}(\"{dst}\", {mask})"))
        }
        0x65 | 0x66 if ln >= 3 => {
            let flag_name = rom_set_flag_name(ev[pos + 1], ev[pos + 2]);
            let val = op == 0x65;
            referenced_flags.insert(flag_name.clone());
            Some(format!("{indent}set_flag(\"{flag_name}\", {val})"))
        }
        0x71 if ln >= 2 => {
            let dst = rom_local_var_name(ev[pos + 1]);
            Some(format!("{indent}add_var(\"{dst}\", 1)"))
        }
        0x73 if ln >= 2 => {
            let dst = rom_local_var_name(ev[pos + 1]);
            Some(format!("{indent}sub_var(\"{dst}\", 1)"))
        }
        0x75 if ln >= 2 => {
            let dst = rom_local_var_name(ev[pos + 1]);
            Some(format!("{indent}set_var(\"{dst}\", 1)"))
        }
        0x77 if ln >= 2 => {
            let dst = rom_local_var_name(ev[pos + 1]);
            Some(format!("{indent}set_var(\"{dst}\", 0)"))
        }
        _ => None,
    }
}
