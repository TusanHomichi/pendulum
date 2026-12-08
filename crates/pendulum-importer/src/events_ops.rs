use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::DialogueEntry;

use crate::audio::SONG_COUNT;
use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::maps::OVERWORLD_LOC_BASE;

pub(super) const OBJ_SLOT_TABLE_BYTES: usize = 32;
pub(super) const MAX_INLINED_CALLS_PER_HANDLER: usize = 32;
const MAX_BRANCH_DEPTH: usize = 8;
const MAX_CALL_DEPTH: usize = 3;
const SNAP_MOVE_SPEED_SUBPX: u16 = 256;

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
    pub(super) n_objs: usize,
    pub(super) fn_starts: &'a [usize],
    pub(super) pc_objs: &'a BTreeSet<usize>,
    pub(super) guaranteed_actors: &'a BTreeSet<usize>,
    pub(super) valid_dialogue: &'a BTreeMap<&'a str, &'a DialogueEntry>,
    pub(super) valid_maps: &'a BTreeSet<String>,
    pub(super) valid_items: Option<&'a BTreeSet<String>>,
    pub(super) valid_shops: Option<&'a BTreeSet<String>>,
    pub(super) valid_enemies: Option<&'a BTreeSet<String>>,
    pub(super) valid_characters: Option<&'a BTreeSet<String>>,
}

impl DecompileCtx<'_> {
    fn is_spawned_actor(&self, obj_idx: usize, root_obj_idx: usize) -> bool {
        self.guaranteed_actors.contains(&obj_idx) || obj_idx == root_obj_idx
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActorTarget<'a> {
    Actor(&'a str),
    Player,
    None,
}

pub(super) struct DecompileState<'a> {
    pub(super) root_obj_idx: usize,
    pub(super) actor_target: ActorTarget<'a>,
    pub(super) str_table: Option<u32>,
    pub(super) is_init_only: bool,
    pub(super) indent_depth: usize,
    pub(super) branch_depth: usize,
    pub(super) call_depth: usize,
    pub(super) remaining_calls: &'a mut usize,
    pub(super) call_stack: &'a mut BTreeSet<(usize, usize)>,
    pub(super) referenced_flags: &'a mut BTreeSet<String>,
}

fn emit_set_visible(out: &mut Vec<String>, indent: &str, target: ActorTarget<'_>, visible: bool) {
    if let ActorTarget::Actor(obj_id) = target {
        out.push(format!(
            "{indent}set_actor_visible(\"{obj_id}\", {visible})"
        ));
    }
}

fn emit_face(out: &mut Vec<String>, indent: &str, target: ActorTarget<'_>, dir: &str) {
    match target {
        ActorTarget::Actor(obj_id) => {
            out.push(format!("{indent}face_actor(\"{obj_id}\", \"{dir}\")"));
        }
        ActorTarget::Player => out.push(format!("{indent}face_player(\"{dir}\")")),
        ActorTarget::None => {}
    }
}

fn emit_move(
    out: &mut Vec<String>,
    indent: &str,
    target: ActorTarget<'_>,
    tx: u16,
    ty: u16,
    speed_subpx: Option<u16>,
) {
    match (target, speed_subpx) {
        (ActorTarget::Actor(obj_id), Some(speed)) => {
            out.push(format!(
                "{indent}move_actor(\"{obj_id}\", {tx}, {ty}, {speed})"
            ));
        }
        (ActorTarget::Actor(obj_id), None) => {
            out.push(format!("{indent}move_actor(\"{obj_id}\", {tx}, {ty})"));
        }
        (ActorTarget::Player, Some(speed)) => {
            out.push(format!("{indent}move_player({tx}, {ty}, {speed})"));
        }
        (ActorTarget::Player, None) => {
            out.push(format!("{indent}move_player({tx}, {ty})"));
        }
        (ActorTarget::None, _) => {}
    }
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
    if state.indent_depth >= MAX_BRANCH_DEPTH || start >= end {
        return Vec::new();
    }

    let ev = ctx.ev;
    let indent = "  ".repeat(state.indent_depth + 1);
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if op == 0x00 && state.branch_depth == 0 {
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
            if cmd == 0x10
                || (matches!(cmd, 0x11 | 0x14) && (arg1 == 0xFF || usize::from(arg1) < SONG_COUNT))
            {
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

        match op {
            0x02..=0x04
                if ln >= 3
                    && (ev[pos + 1] & 1) == 0
                    && state.call_depth < MAX_CALL_DEPTH
                    && *state.remaining_calls > 0 =>
            {
                let target_obj = usize::from(ev[pos + 1] >> 1);
                let target_slot = usize::from(ev[pos + 2] & 0x0F);
                if target_obj < ctx.n_objs && target_slot >= 1 {
                    let f_init = obj_slot(ev, target_obj, 0);
                    let f_target = obj_slot(ev, target_obj, target_slot);
                    if f_target != f_init
                        && let Some((c_start, c_end)) = fn_range(ev, ctx.fn_starts, f_target)
                    {
                        let call_key = (target_obj, c_start);
                        if state.call_stack.insert(call_key) {
                            *state.remaining_calls -= 1;
                            let callee_actor_id = format!("obj_{target_obj:02}");
                            let callee_target =
                                if ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                                    ActorTarget::Actor(&callee_actor_id)
                                } else if ctx.pc_objs.contains(&target_obj) {
                                    ActorTarget::Player
                                } else {
                                    ActorTarget::None
                                };
                            let mut callee_state = DecompileState {
                                root_obj_idx: state.root_obj_idx,
                                actor_target: callee_target,
                                str_table: state.str_table,
                                is_init_only: false,
                                indent_depth: state.indent_depth,
                                branch_depth: 0,
                                call_depth: state.call_depth + 1,
                                remaining_calls: &mut *state.remaining_calls,
                                call_stack: &mut *state.call_stack,
                                referenced_flags: &mut *state.referenced_flags,
                            };
                            out.extend(decompile_slice(ctx, c_start, c_end, &mut callee_state));
                            state.call_stack.remove(&call_key);
                        }
                    }
                }
            }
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
                        if next + 5 <= end
                            && ev[next] == 0x12
                            && state.indent_depth + 2 < MAX_BRANCH_DEPTH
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
                                        state.indent_depth + 2,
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
                                    let inner_indent = "  ".repeat(state.indent_depth + 2);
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
            0x7C | 0x7D if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                let target_obj = usize::from(ev[pos + 1] >> 1);
                if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                    let visible = op == 0x7C;
                    out.push(format!(
                        "{indent}set_actor_visible(\"obj_{target_obj:02}\", {visible})"
                    ));
                }
            }
            0x90 | 0x91 => {
                emit_set_visible(&mut out, &indent, state.actor_target, op == 0x90);
            }
            0xF0 if ln >= 2 => {
                let ticks = (u16::from(ev[pos + 1]) * 4).clamp(8, 60);
                out.push(format!("{indent}fade_screen(100, {ticks})"));
            }
            0xF1 if ln >= 2 && ev[pos + 1] == 0x00 => {
                out.push(format!("{indent}fade_screen(0, 15)"));
            }
            0xF1 if ln >= 3 && (ev[pos + 1] & 0xE0) != 0 => {
                let col = ev[pos + 1];
                let param = ev[pos + 2];
                let alpha_pct = ((u16::from(col & 0x1F) * 100) / 31).min(100) as u8;
                let ticks = (u16::from(param & 0x7F).max(1) * 4).clamp(4, 60);
                if alpha_pct == 0 {
                    out.push(format!("{indent}fade_screen(0, {ticks})"));
                } else if (param & 0x80) != 0 {
                    out.push(format!(
                        "{indent}fade_screen({alpha_pct}, {ticks}, 0, 0, 0)"
                    ));
                } else {
                    let r = if (col & 0x20) != 0 { 255 } else { 0 };
                    let g = if (col & 0x40) != 0 { 255 } else { 0 };
                    let b = if (col & 0x80) != 0 { 255 } else { 0 };
                    out.push(format!(
                        "{indent}fade_screen({alpha_pct}, {ticks}, {r}, {g}, {b})"
                    ));
                }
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
                emit_face(&mut out, &indent, state.actor_target, dir);
            }
            0xA6 if ln >= 2 => {
                emit_face(
                    &mut out,
                    &indent,
                    state.actor_target,
                    decode_dir_byte(ev[pos + 1]),
                );
            }
            0xA7 if ln >= 2 => {
                out.push(format!(
                    "{indent}face_player(\"{}\")",
                    decode_dir_byte(ev[pos + 1])
                ));
            }
            0x8B if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(
                        &mut out,
                        &indent,
                        state.actor_target,
                        tx,
                        ty,
                        Some(SNAP_MOVE_SPEED_SUBPX),
                    );
                }
            }
            0x8D if ln >= 5 => {
                if let Some((tx, ty)) =
                    ctx.bounds
                        .fixed8_to_tile(ev[pos + 1], ev[pos + 2], ev[pos + 3], ev[pos + 4])
                {
                    emit_move(
                        &mut out,
                        &indent,
                        state.actor_target,
                        tx,
                        ty,
                        Some(SNAP_MOVE_SPEED_SUBPX),
                    );
                }
            }
            0x92 | 0x96 | 0xA0 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(&mut out, &indent, state.actor_target, tx, ty, None);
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
                            state.indent_depth + 1,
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
                            state.indent_depth + 1,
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
                            state.indent_depth + 1,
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
    child_indent_depth: usize,
) -> (Vec<String>, Vec<String>, usize) {
    let depth_delta = child_indent_depth.saturating_sub(state.indent_depth);
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, branch_start, target, end);
    let mut then_state = DecompileState {
        root_obj_idx: state.root_obj_idx,
        actor_target: state.actor_target,
        str_table: state.str_table,
        is_init_only: false,
        indent_depth: child_indent_depth,
        branch_depth: state.branch_depth + depth_delta,
        call_depth: state.call_depth,
        remaining_calls: &mut *state.remaining_calls,
        call_stack: &mut *state.call_stack,
        referenced_flags: &mut *state.referenced_flags,
    };
    let then_lines = decompile_slice(ctx, branch_start, then_end, &mut then_state);
    let then_table = then_state.str_table;

    let else_lines = if let Some((es, ee)) = else_range {
        let mut else_state = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            str_table: state.str_table,
            is_init_only: false,
            indent_depth: child_indent_depth,
            branch_depth: state.branch_depth + depth_delta,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            referenced_flags: &mut *state.referenced_flags,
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

pub(super) fn obj_slot(ev: &[u8], obj_idx: usize, slot: usize) -> usize {
    let off = 1 + obj_idx * OBJ_SLOT_TABLE_BYTES + slot * 2;
    if off + 2 > ev.len() {
        return 0;
    }
    1 + usize::from(u16::from_le_bytes([ev[off], ev[off + 1]]))
}

pub(super) fn fn_range(ev: &[u8], fn_starts: &[usize], start: usize) -> Option<(usize, usize)> {
    let idx = fn_starts.binary_search(&start).ok()?;
    let end = fn_starts.get(idx + 1).copied().unwrap_or(ev.len());
    (start < end).then_some((start, end))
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
