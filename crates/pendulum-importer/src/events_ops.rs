use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::DialogueEntry;

use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::maps::OVERWORLD_LOC_BASE;

const MAX_BRANCH_DEPTH: usize = 8;

/// Base instruction lengths (`1..=18`) for all 256 SNES location-event opcodes.
#[rustfmt::skip]
const OPCODE_BASE_LENS: [u8; 256] = [
//   0  1  2  3  4  5  6  7  8  9  A  B  C  D  E  F
     1, 1, 3, 3, 3, 3, 3, 3, 1, 1, 2, 2, 2, 2, 2, 1, // 00..0F
     2, 2, 5, 5, 5, 5, 5, 1, 3, 2, 3, 1, 3, 1, 2, 2, // 10..1F
     2, 4, 4, 3, 3, 2, 2, 3, 3, 2, 1, 1, 3, 2, 2, 3, // 20..2F
     1, 2, 1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, // 30..3F
     1, 1, 1, 1, 1, 1, 1, 1, 5, 5, 5, 6, 5, 5, 6, 3, // 40..4F
     4, 3, 3, 4, 4, 2, 4, 1, 4, 4, 2, 3, 1, 3, 3, 3, // 50..5F
     3, 3, 1, 3, 3, 3, 3, 3, 1, 3, 1, 3, 1, 1, 3, 3, // 60..6F
     1, 2, 2, 2, 1, 2, 2, 2, 1, 1, 4, 5, 2, 2, 1, 2, // 70..7F
     2, 2, 2, 3, 2, 1, 1, 2, 2, 2, 2, 3, 3, 5, 2, 2, // 80..8F
     1, 1, 3, 1, 2, 2, 3, 3, 3, 3, 3, 1, 3, 2, 2, 2, // 90..9F
     3, 3, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, // A0..AF
     1, 1, 1, 1, 1, 2, 2, 3, 4, 1, 1, 2, 1, 1, 1, 1, // B0..BF
     3, 2, 2, 3, 3, 1, 1, 2, 2, 2, 2, 1, 3, 3, 1, 3, // C0..CF
     2, 2, 3, 2, 2, 3, 2, 3, 3, 7, 1, 1, 5, 5, 5, 5, // D0..DF
     5, 5, 5, 2, 8, 8, 5, 3, 2, 1, 2, 3, 4, 1, 1, 1, // E0..EF
     2, 3, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 18, 2, // F0..FF
];

#[derive(Debug, Clone, Copy)]
pub(super) struct LocInfo {
    pub(super) ev_id: usize,
    pub(super) x0: usize,
    pub(super) y0: usize,
    pub(super) x1: usize,
    pub(super) y1: usize,
    pub(super) width: usize,
    pub(super) height: usize,
}

impl LocInfo {
    pub(super) fn clamp_to_map(&mut self, width: u16, height: u16) {
        self.width = usize::from(width);
        self.height = usize::from(height);
        if self.width > 0 {
            self.x1 = self.x1.min(self.x0.saturating_add((self.width - 1) / 2));
        }
        if self.height > 0 {
            self.y1 = self.y1.min(self.y0.saturating_add((self.height - 1) / 2));
        }
    }

    pub(super) fn metatile_to_tile(&self, mx: u8, my: u8) -> Option<(u16, u16)> {
        let mx = usize::from(mx);
        let my = usize::from(my);
        if (self.x0..=self.x1).contains(&mx) && (self.y0..=self.y1).contains(&my) {
            let tx = (mx - self.x0) * 2;
            let ty = (my - self.y0) * 2;
            if tx < self.width && ty < self.height {
                return Some((tx as u16, ty as u16));
            }
        }
        None
    }

    pub(super) fn fixed8_to_tile(
        &self,
        x_lo: u8,
        x_hi: u8,
        y_lo: u8,
        y_hi: u8,
    ) -> Option<(u16, u16)> {
        let hx = usize::from(x_hi);
        let hy = usize::from(y_hi);
        if (self.x0..=self.x1).contains(&hx) && (self.y0..=self.y1).contains(&hy) {
            let tx = (hx - self.x0) * 2 + usize::from(x_lo >= 0x80);
            let ty = (hy - self.y0) * 2 + usize::from(y_lo >= 0x80);
            if tx < self.width && ty < self.height {
                return Some((tx as u16, ty as u16));
            }
        }
        None
    }
}

pub(super) struct DecompileCtx<'a> {
    pub(super) ev: &'a [u8],
    pub(super) bounds: LocInfo,
    pub(super) valid_dialogue: &'a BTreeMap<&'a str, &'a DialogueEntry>,
    pub(super) valid_maps: &'a BTreeSet<String>,
    pub(super) valid_items: Option<&'a BTreeSet<String>>,
    pub(super) valid_shops: Option<&'a BTreeSet<String>>,
    pub(super) valid_enemies: Option<&'a BTreeSet<String>>,
    pub(super) valid_characters: Option<&'a BTreeSet<String>>,
}

impl DecompileCtx<'_> {
    fn has_item(&self, item_id: &str) -> bool {
        self.valid_items.is_none_or(|items| items.contains(item_id))
    }

    fn has_shop(&self, shop_id: &str) -> bool {
        self.valid_shops.is_none_or(|shops| shops.contains(shop_id))
    }

    fn has_enemy(&self, enemy_id: &str) -> bool {
        self.valid_enemies
            .is_none_or(|enemies| enemies.contains(enemy_id))
    }

    fn has_character(&self, char_id: &str) -> bool {
        self.valid_characters
            .is_none_or(|chars| chars.contains(char_id))
    }
}

pub(super) struct DecompileState<'a> {
    pub(super) obj_id: &'a str,
    pub(super) str_table: Option<u32>,
    pub(super) is_init_only: bool,
    pub(super) depth: usize,
    pub(super) referenced_flags: &'a mut BTreeSet<String>,
}

fn decode_dir_byte(b: u8) -> &'static str {
    match b & 0x03 {
        0 => "up",
        1 => "down",
        2 => "left",
        _ => "right",
    }
}

pub(super) fn decompile_slice(
    ctx: &DecompileCtx<'_>,
    start: usize,
    end: usize,
    state: &mut DecompileState<'_>,
) -> Vec<String> {
    if state.depth >= MAX_BRANCH_DEPTH || start >= end {
        return Vec::new();
    }

    let ev = ctx.ev;
    let indent = "  ".repeat(state.depth + 1);
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if op == 0x00 && state.depth == 0 {
            break;
        }

        if op == 0xB8 && ln >= 4 && (0xC0..=0xFF).contains(&ev[pos + 3]) {
            let addr = u32::from(ev[pos + 1])
                | (u32::from(ev[pos + 2]) << 8)
                | (u32::from(ev[pos + 3]) << 16);
            state.str_table = Some(addr);
            pos += ln;
            continue;
        }

        if op == 0xEA && ln >= 2 {
            let song = ev[pos + 1];
            if song == 0xFF {
                out.push(format!("{indent}stop_music()"));
            } else {
                out.push(format!("{indent}play_music(\"track_{song:02x}\")"));
            }
            pos += ln;
            continue;
        }

        if op == 0xEC && ln >= 4 {
            let cmd = ev[pos + 1];
            let arg1 = ev[pos + 2];
            if cmd == 0x10 {
                if arg1 == 0xFF {
                    out.push(format!("{indent}stop_music()"));
                } else {
                    out.push(format!("{indent}play_music(\"track_{arg1:02x}\")"));
                }
            } else if !state.is_init_only && matches!(cmd, 0x18..=0x1A) {
                out.push(format!("{indent}play_sfx(\"sfx_{arg1:02x}\")"));
            }
            pos += ln;
            continue;
        }

        if state.is_init_only {
            pos += ln;
            continue;
        }

        let obj_id = state.obj_id;
        match op {
            0xBB | 0xC1 | 0xC2 if ln >= 2 => {
                if let Some(tbl) = state.str_table {
                    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
                    if ctx.valid_dialogue.contains_key(key.as_str()) {
                        out.push(format!("{indent}say(\"{key}\")"));
                    }
                }
            }
            0xC0 | 0xC3 | 0xC4 if ln >= 3 => {
                if let Some(tbl) = state.str_table {
                    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
                    if let Some(&entry) = ctx.valid_dialogue.get(key.as_str()) {
                        let (opt0, opt1) = extract_choice_labels(entry, ev[pos + 2]);
                        let next = pos + ln;
                        if next + 5 <= end && ev[next] == 0x12 && state.depth + 2 < MAX_BRANCH_DEPTH
                        {
                            let val = ev[next + 2];
                            let cmp_op = ev[next + 3] & 0x7F;
                            let target = next + 4 + usize::from(ev[next + 4]);
                            if (cmp_op == 0x00 || cmp_op == 0x01)
                                && val <= 1
                                && target >= next + 5
                                && target <= end
                            {
                                let (then_lines, else_lines, after_branch) =
                                    decompile_two_way_branch(
                                        ctx,
                                        next + 5,
                                        target,
                                        end,
                                        state,
                                        state.depth + 2,
                                    );
                                if then_lines.is_empty() && else_lines.is_empty() {
                                    out.push(format!("{indent}say(\"{key}\")"));
                                } else {
                                    let then_is_opt0 = (val == 0 && cmp_op == 0x00)
                                        || (val == 1 && cmp_op == 0x01);
                                    let (opt0_lines, opt1_lines) = if then_is_opt0 {
                                        (then_lines, else_lines)
                                    } else {
                                        (else_lines, then_lines)
                                    };
                                    let inner_indent = "  ".repeat(state.depth + 2);
                                    out.push(format!("{indent}choice(\"{key}\") {{"));
                                    out.push(format!("{inner_indent}option(\"{opt0}\") {{"));
                                    out.extend(opt0_lines);
                                    out.push(format!("{inner_indent}}}"));
                                    out.push(format!("{inner_indent}option(\"{opt1}\") {{"));
                                    out.extend(opt1_lines);
                                    out.push(format!("{inner_indent}}}"));
                                    out.push(format!("{indent}}}"));
                                }
                                pos = after_branch;
                                continue;
                            }
                        }
                        out.push(format!("{indent}say(\"{key}\")"));
                    }
                }
            }
            0x65 | 0x66 if ln >= 3 => {
                let flag_name = rom_set_flag_name(ev[pos + 1], ev[pos + 2]);
                let val = op == 0x65;
                state.referenced_flags.insert(flag_name.clone());
                out.push(format!("{indent}set_flag(\"{flag_name}\", {val})"));
            }
            0xCA if ln >= 2 && ev[pos + 1] > 0 => {
                let item_id = format!("item_{:03}", ev[pos + 1]);
                if ctx.has_item(&item_id) {
                    out.push(format!("{indent}give_item(\"{item_id}\", 1)"));
                }
            }
            0xC9 if ln >= 2 && ev[pos + 1] > 0 => {
                let item_id = format!("item_{:03}", ev[pos + 1]);
                if ctx.has_item(&item_id) {
                    out.push(format!("{indent}take_item(\"{item_id}\", 1)"));
                }
            }
            0xCD | 0xCC if ln >= 3 => {
                let amount = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                if amount > 0 {
                    let cmd = if op == 0xCD { "give_gold" } else { "take_gold" };
                    out.push(format!("{indent}{cmd}({amount})"));
                }
            }
            0xC8 if ln >= 2 => {
                let shop_id = format!("shop_{:02}", ev[pos + 1]);
                if ctx.has_shop(&shop_id) {
                    out.push(format!("{indent}open_shop(\"{shop_id}\")"));
                }
            }
            0xE8 if ln >= 2 => {
                out.push(format!("{indent}play_sfx(\"sfx_{:02x}\")", ev[pos + 1]));
            }
            0x90 | 0x91 => {
                let visible = op == 0x90;
                out.push(format!(
                    "{indent}set_actor_visible(\"{obj_id}\", {visible})"
                ));
            }
            0xF0 if ln >= 2 => {
                let ticks = (u16::from(ev[pos + 1]) * 4).clamp(8, 60);
                out.push(format!("{indent}fade_screen(100, {ticks})"));
            }
            0xF2 => {
                out.push(format!("{indent}fade_screen(0, 15)"));
            }
            0xF4 if ln >= 2 => {
                if ev[pos + 1] != 0 {
                    out.push(format!("{indent}screen_shake(3, 30)"));
                } else {
                    out.push(format!("{indent}screen_shake(0, 0)"));
                }
            }
            0xF8 => {
                out.push(format!("{indent}heal_party()"));
            }
            0x0F | 0x17 | 0x1B | 0x1D => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                out.push(format!("{indent}face_actor(\"{obj_id}\", \"{dir}\")"));
            }
            0xA6 if ln >= 2 => {
                out.push(format!(
                    "{indent}face_actor(\"{obj_id}\", \"{}\")",
                    decode_dir_byte(ev[pos + 1])
                ));
            }
            0xA7 if ln >= 2 => {
                out.push(format!(
                    "{indent}face_player(\"{}\")",
                    decode_dir_byte(ev[pos + 1])
                ));
            }
            0x92 | 0x96 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}move_actor(\"{obj_id}\", {tx}, {ty})"));
                }
            }
            0x97 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}move_player({tx}, {ty})"));
                }
            }
            0xE6 if ln >= 5 => {
                out.push(format!("{indent}camera_reset(30)"));
            }
            0xE7 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}camera_pan({tx}, {ty}, 30)"));
                }
            }
            0xAD | 0xB5 | 0xB6 if ln >= 2 => {
                let cap = if op == 0xAD { 240 } else { 120 };
                let ticks = u16::from(ev[pos + 1]).clamp(1, cap);
                out.push(format!("{indent}wait({ticks})"));
            }
            0xD0 | 0xD4 if ln >= 2 && ev[pos + 1] < 7 => {
                let char_id = format!("pc_{}", ev[pos + 1]);
                if ctx.has_character(&char_id) {
                    out.push(format!("{indent}add_party(\"{char_id}\")"));
                }
            }
            0xD1 | 0xD6 if ln >= 2 && ev[pos + 1] < 7 => {
                let char_id = format!("pc_{}", ev[pos + 1]);
                if ctx.has_character(&char_id) {
                    out.push(format!("{indent}remove_party(\"{char_id}\")"));
                }
            }
            0xD3 if ln >= 2 && ev[pos + 1] < 7 => {
                let char_id = format!("pc_{}", ev[pos + 1]);
                if ctx.has_character(&char_id) {
                    out.push(format!("{indent}set_party_leader(\"{char_id}\")"));
                }
            }
            0xD8 if ln >= 3 => {
                let enemy_id = format!("enemy_{:03}", ev[pos + 1]);
                if ctx.has_enemy(&enemy_id) {
                    out.push(format!(
                        "{indent}start_battle(\"enc_{:02x}_{:02x}\", \"{enemy_id}\")",
                        ev[pos + 1],
                        ev[pos + 2]
                    ));
                }
            }
            0xDC..=0xE2 if ln >= 5 => {
                let dst_word = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                let target_loc = usize::from(dst_word & 0x01FF);
                let target_map = if (OVERWORLD_LOC_BASE..OVERWORLD_LOC_BASE + OVERWORLD_MAP_COUNT)
                    .contains(&target_loc)
                {
                    format!("ow_{:02}", target_loc - OVERWORLD_LOC_BASE)
                } else {
                    format!("loc_{target_loc:03}")
                };
                if ctx.valid_maps.contains(&target_map) {
                    if matches!(op, 0xDC | 0xDD) {
                        out.push(format!("{indent}portal_effect(45)"));
                    }
                    out.push(format!("{indent}warp(\"{target_map}\", \"default\")"));
                }
            }
            0xCF if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let item_id = format!("item_{:03}", ev[pos + 1]);
                if target >= pos + 3 && target <= end {
                    if ev[pos + 1] > 0 && ctx.has_item(&item_id) {
                        let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                            ctx,
                            pos + 3,
                            target,
                            end,
                            state,
                            state.depth + 1,
                        );
                        emit_conditional_block(
                            &mut out,
                            &indent,
                            &format!("has_item(\"{item_id}\")"),
                            then_lines,
                            else_lines,
                        );
                        pos = next_pos;
                    } else {
                        pos = split_then_else_branch(ev, pos + 3, target, end).2;
                    }
                    continue;
                }
            }
            0xD2 if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let char_id = format!("pc_{}", ev[pos + 1]);
                if target >= pos + 3 && target <= end {
                    if ev[pos + 1] < 7 && ctx.has_character(&char_id) {
                        let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                            ctx,
                            pos + 3,
                            target,
                            end,
                            state,
                            state.depth + 1,
                        );
                        emit_conditional_block(
                            &mut out,
                            &indent,
                            &format!("in_party(\"{char_id}\")"),
                            then_lines,
                            else_lines,
                        );
                        pos = next_pos;
                    } else {
                        pos = split_then_else_branch(ev, pos + 3, target, end).2;
                    }
                    continue;
                }
            }
            0x15 | 0x16 if ln >= 5 => {
                let var_lo = ev[pos + 1];
                let mask = ev[pos + 2];
                let op_flags = ev[pos + 3];
                let rel = usize::from(ev[pos + 4]);
                let target = pos + 4 + rel;

                if target >= pos + 5 && target <= end {
                    if (op_flags & 0x7F) == 0x06 && mask.is_power_of_two() {
                        let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                            ctx,
                            pos + 5,
                            target,
                            end,
                            state,
                            state.depth + 1,
                        );
                        let flag_name = rom_test_flag_name(var_lo, mask, op_flags);
                        state.referenced_flags.insert(flag_name.clone());
                        let cond = if op == 0x15 {
                            format!("not flag(\"{flag_name}\")")
                        } else {
                            format!("flag(\"{flag_name}\")")
                        };
                        emit_conditional_block(&mut out, &indent, &cond, then_lines, else_lines);
                        pos = next_pos;
                    } else {
                        pos = split_then_else_branch(ev, pos + 5, target, end).2;
                    }
                    continue;
                }
            }
            _ => {}
        }

        pos += ln;
    }

    out
}

fn sanitize_script_string(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
        .replace('"', "'")
        .trim()
        .to_string()
}

fn extract_choice_labels(entry: &DialogueEntry, line_spec: u8) -> (String, String) {
    let first = usize::from((line_spec >> 2) & 0x03);
    let last = usize::from(line_spec & 0x03);
    if first < last && last < entry.lines.len() {
        let a = sanitize_script_string(&entry.lines[first]);
        let b = sanitize_script_string(&entry.lines[first + 1]);
        (
            if a.is_empty() { "Yes".to_string() } else { a },
            if b.is_empty() { "No".to_string() } else { b },
        )
    } else {
        ("Yes".to_string(), "No".to_string())
    }
}

fn decompile_two_way_branch(
    ctx: &DecompileCtx<'_>,
    branch_start: usize,
    target: usize,
    end: usize,
    state: &mut DecompileState<'_>,
    child_depth: usize,
) -> (Vec<String>, Vec<String>, usize) {
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, branch_start, target, end);
    let mut then_state = DecompileState {
        obj_id: state.obj_id,
        str_table: state.str_table,
        is_init_only: false,
        depth: child_depth,
        referenced_flags: state.referenced_flags,
    };
    let then_lines = decompile_slice(ctx, branch_start, then_end, &mut then_state);
    let then_table = then_state.str_table;

    let else_lines = if let Some((es, ee)) = else_range {
        let mut else_state = DecompileState {
            obj_id: state.obj_id,
            str_table: state.str_table,
            is_init_only: false,
            depth: child_depth,
            referenced_flags: state.referenced_flags,
        };
        decompile_slice(ctx, es, ee, &mut else_state)
    } else {
        Vec::new()
    };
    state.str_table = then_table;
    (then_lines, else_lines, next_pos)
}

fn emit_conditional_block(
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

fn split_then_else_branch(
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

pub(super) fn rom_set_flag_name(b1: u8, b2: u8) -> String {
    let off = (usize::from(b1 & 0x80) << 1) | usize::from(b2);
    let bit = b1 & 0x07;
    format!("rom_7f{off:04x}_b{bit}")
}

pub(super) fn rom_test_flag_name(var_lo: u8, mask: u8, op_flags: u8) -> String {
    let high = if (op_flags & 0x80) != 0 {
        0x0100
    } else {
        0x0000
    };
    let off = high | usize::from(var_lo);
    let bit = mask.trailing_zeros();
    format!("rom_7f{off:04x}_b{bit}")
}

pub(super) fn op_len(ev: &[u8], pos: usize, end: usize) -> usize {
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
        other => usize::from(OPCODE_BASE_LENS[usize::from(other)]),
    };
    len.min(rem).max(1)
}
