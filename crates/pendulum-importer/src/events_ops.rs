use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{DialogueEntry, MapSpawn, SpawnAnchor};

use crate::audio::SONG_COUNT;
use crate::campaign::OVERWORLD_MAP_COUNT;
use crate::events_mem::{
    decode_branch_opcode, decode_memory_mutation_op, emit_conditional_block, op_len,
    split_then_else_branch,
};
use crate::maps::{OVERWORLD_LOC_BASE, decode_exit_facing};

pub(crate) const OBJ_SLOT_TABLE_BYTES: usize = 32;
pub(super) const MAX_INLINED_CALLS_PER_HANDLER: usize = 32;
pub(crate) const MAX_BRANCH_DEPTH: usize = 8;
const MAX_CALL_DEPTH: usize = 3;
pub(crate) const SNAP_MOVE_SPEED_SUBPX: u16 = 256;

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

/// Destination geometry used to resolve `0xDC..=0xE2` event warp tile coordinates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WarpTargetInfo {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) tx0: usize,
    pub(crate) ty0: usize,
    pub(crate) is_overworld: bool,
}

pub(crate) struct DecompileCtx<'a> {
    pub(crate) map_id: &'a str,
    pub(crate) ev: &'a [u8],
    pub(crate) bounds: LocInfo,
    pub(crate) n_objs: usize,
    pub(crate) fn_starts: &'a [usize],
    pub(crate) pc_objs: &'a BTreeSet<usize>,
    pub(crate) pc_obj_by_char: &'a BTreeMap<usize, usize>,
    pub(crate) guaranteed_actors: &'a BTreeSet<usize>,
    pub(crate) map_enemies: &'a [String],
    pub(crate) field_candidates: Option<&'a str>,
    pub(crate) valid_dialogue: &'a BTreeMap<&'a str, &'a DialogueEntry>,
    pub(crate) warp_targets: &'a BTreeMap<String, WarpTargetInfo>,
    pub(crate) valid_items: Option<&'a BTreeSet<String>>,
    pub(crate) valid_shops: Option<&'a BTreeSet<String>>,
    pub(crate) valid_enemies: Option<&'a BTreeSet<String>>,
    pub(crate) valid_characters: Option<&'a BTreeSet<String>>,
}

impl DecompileCtx<'_> {
    fn is_spawned_actor(&self, obj_idx: usize, root_obj_idx: Option<usize>) -> bool {
        self.guaranteed_actors.contains(&obj_idx) || root_obj_idx == Some(obj_idx)
    }

    pub(crate) fn has_item(&self, item_id: &str) -> bool {
        self.valid_items.is_none_or(|items| items.contains(item_id))
    }

    fn has_shop(&self, shop_id: &str) -> bool {
        self.valid_shops.is_none_or(|shops| shops.contains(shop_id))
    }

    fn has_enemy(&self, enemy_id: &str) -> bool {
        self.valid_enemies
            .is_none_or(|enemies| enemies.contains(enemy_id))
    }

    pub(crate) fn has_character(&self, char_id: &str) -> bool {
        self.valid_characters
            .is_none_or(|chars| chars.contains(char_id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActorTarget<'a> {
    Actor(&'a str),
    Player,
    None,
}

pub(crate) struct DecompileState<'a> {
    pub(crate) root_obj_idx: Option<usize>,
    pub(crate) actor_target: ActorTarget<'a>,
    pub(crate) str_table: Option<u32>,
    pub(crate) indent_depth: usize,
    pub(crate) branch_depth: usize,
    /// An explicit scroll must hold on every incoming path.
    pub(crate) scrolled: bool,
    pub(crate) call_depth: usize,
    pub(crate) remaining_calls: &'a mut usize,
    pub(crate) call_stack: &'a mut BTreeSet<(usize, usize)>,
    pub(crate) referenced_flags: &'a mut BTreeSet<String>,
    pub(crate) extra_spawns: &'a mut BTreeMap<String, BTreeMap<String, MapSpawn>>,
    pub(crate) current_actor_enemy: Option<&'a str>,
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

pub(crate) fn decode_dir_byte(b: u8) -> &'static str {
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
    decompile_slice_with_stop(ctx, start, end, state).0
}

pub(super) fn decompile_slice_with_stop(
    ctx: &DecompileCtx<'_>,
    start: usize,
    end: usize,
    state: &mut DecompileState<'_>,
) -> (Vec<String>, usize) {
    if state.indent_depth >= MAX_BRANCH_DEPTH || start >= end {
        return (Vec::new(), start);
    }

    let ev = ctx.ev;
    let indent = "  ".repeat(state.indent_depth + 1);
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if matches!(op, 0x00 | 0x11) && state.branch_depth == 0 {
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
            } else if matches!(cmd, 0x18..=0x1A) {
                out.push(format!("{indent}play_sfx(\"sfx_{arg1:02x}\")"));
            }
            pos += ln;
            continue;
        }

        if let Some(stmt) = decode_memory_mutation_op(ev, pos, ln, &indent, state.referenced_flags)
        {
            out.push(stmt);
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
                inline_object_call(ctx, target_obj, target_slot, None, state, &mut out);
            }
            0x05..=0x07
                if ln >= 3
                    && (ev[pos + 1] & 1) == 0
                    && state.call_depth < MAX_CALL_DEPTH
                    && *state.remaining_calls > 0 =>
            {
                let pc_idx = usize::from(ev[pos + 1] >> 1);
                let target_slot = usize::from(ev[pos + 2] & 0x0F);
                if let Some(&target_obj) = ctx.pc_obj_by_char.get(&pc_idx) {
                    inline_object_call(
                        ctx,
                        target_obj,
                        target_slot,
                        Some(ActorTarget::Player),
                        state,
                        &mut out,
                    );
                }
            }
            0x0A if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                let target_obj = usize::from(ev[pos + 1] >> 1);
                if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                    out.push(format!(
                        "{indent}set_actor_visible(\"obj_{target_obj:02}\", false)"
                    ));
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
                state.scrolled = false;
                out.push(format!("{indent}camera_reset(30)"));
            }
            0xE7 if ln >= 3 => {
                state.scrolled = false;
                // $C0:3E30 doubles the operands into eight-pixel scroll units.
                // $C0:91AC waits for the top-left scroll to reach that origin.
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    state.scrolled = true;
                    out.push(format!("{indent}camera_scroll({tx}, {ty}, 30)"));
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
                let encounter =
                    format!("enc_{}_{:02x}_{:02x}", ctx.map_id, ev[pos + 1], ev[pos + 2]);
                if let Some(args) = ctx.field_candidates.filter(|_| state.scrolled) {
                    // $C1:845A calls $FD:AAB0 to rebuild the removal byte
                    // from eight per-slot marks. Only victory is verified.
                    let removed = crate::events_mem::rom_global_var_name(0xee, true);
                    out.push(format!(
                        r#"{indent}start_field_battle("{encounter}", {args}, removed_slots="{removed}")"#
                    ));
                } else {
                    // Retain the map approximation for unresolved loads and cameras.
                    let mut enemies: Vec<&str> = Vec::new();
                    if let Some(actor_enemy) = state.current_actor_enemy
                        && ctx.has_enemy(actor_enemy)
                    {
                        enemies.push(actor_enemy);
                    }
                    for map_enemy in ctx.map_enemies {
                        if enemies.len() >= 4 {
                            break;
                        }
                        if ctx.has_enemy(map_enemy) && !enemies.contains(&map_enemy.as_str()) {
                            enemies.push(map_enemy.as_str());
                        }
                    }
                    if !enemies.is_empty() {
                        let quoted: Vec<String> =
                            enemies.into_iter().map(|id| format!(r#""{id}""#)).collect();
                        out.push(format!(
                            r#"{indent}start_battle("{encounter}", {})"#,
                            quoted.join(", ")
                        ));
                    }
                }
                state.scrolled = false;
            }
            0xD9 if ln >= 7 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    out.push(format!("{indent}move_player({tx}, {ty})"));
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
                if let Some(&info) = ctx.warp_targets.get(&target_map) {
                    if matches!(op, 0xDC | 0xDD) {
                        out.push(format!("{indent}portal_effect(45)"));
                    }
                    let spawn_id = if info.width > 0 && info.height > 0 {
                        let dst_x = usize::from(ev[pos + 3]);
                        let dst_y = usize::from(ev[pos + 4]);
                        let (spawn_x, spawn_y) = if info.is_overworld {
                            (
                                dst_x.min(usize::from(info.width - 1)) as u16,
                                dst_y.min(usize::from(info.height - 1)) as u16,
                            )
                        } else {
                            (
                                (dst_x.saturating_sub(info.tx0) * 2)
                                    .min(usize::from(info.width - 1))
                                    as u16,
                                (dst_y.saturating_sub(info.ty0) * 2)
                                    .min(usize::from(info.height - 1))
                                    as u16,
                            )
                        };
                        let facing = decode_exit_facing(dst_word);
                        let sid = format!("ev_{spawn_x}_{spawn_y}_{facing}");
                        state
                            .extra_spawns
                            .entry(target_map.clone())
                            .or_default()
                            .entry(sid.clone())
                            .or_insert_with(|| MapSpawn {
                                anchor: SpawnAnchor::Center,
                                id: sid.clone(),
                                tile_x: spawn_x,
                                tile_y: spawn_y,
                                facing: facing.to_string(),
                            });
                        sid
                    } else {
                        "default".to_string()
                    };
                    out.push(format!("{indent}warp(\"{target_map}\", \"{spawn_id}\")"));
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
            0x12..=0x16 | 0x18 | 0x1A => {
                if let Some(br) = decode_branch_opcode(ev, pos, ln, end, state.referenced_flags) {
                    if let Some(cond) = br.cond_expr {
                        let (then_lines, else_lines, next_pos) = decompile_two_way_branch(
                            ctx,
                            br.body_start,
                            br.target,
                            end,
                            state,
                            state.indent_depth + 1,
                        );
                        emit_conditional_block(&mut out, &indent, &cond, then_lines, else_lines);
                        pos = next_pos;
                    } else {
                        pos = split_then_else_branch(ev, br.body_start, br.target, end).2;
                    }
                    continue;
                }
            }
            _ => {}
        }

        pos += ln;
    }

    (out, pos)
}

fn inline_object_call(
    ctx: &DecompileCtx<'_>,
    target_obj: usize,
    target_slot: usize,
    target_override: Option<ActorTarget<'_>>,
    state: &mut DecompileState<'_>,
    out: &mut Vec<String>,
) {
    let ev = ctx.ev;
    if target_obj >= ctx.n_objs || target_slot == 0 {
        return;
    }
    let f_init = obj_slot(ev, target_obj, 0);
    let f_target = obj_slot(ev, target_obj, target_slot);
    if f_target == f_init {
        return;
    }
    let Some((c_start, c_end)) = fn_range(ev, ctx.fn_starts, f_target) else {
        return;
    };
    let call_key = (target_obj, c_start);
    if !state.call_stack.insert(call_key) {
        return;
    }
    *state.remaining_calls -= 1;
    let callee_actor_id = format!("obj_{target_obj:02}");
    let callee_target = target_override.unwrap_or_else(|| {
        if ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
            ActorTarget::Actor(&callee_actor_id)
        } else if ctx.pc_objs.contains(&target_obj) {
            ActorTarget::Player
        } else {
            ActorTarget::None
        }
    });
    let mut callee_state = DecompileState {
        root_obj_idx: state.root_obj_idx,
        actor_target: callee_target,
        str_table: state.str_table,
        indent_depth: state.indent_depth,
        branch_depth: 0,
        scrolled: state.scrolled,
        call_depth: state.call_depth + 1,
        remaining_calls: &mut *state.remaining_calls,
        call_stack: &mut *state.call_stack,
        referenced_flags: &mut *state.referenced_flags,
        extra_spawns: &mut *state.extra_spawns,
        current_actor_enemy: state.current_actor_enemy,
    };
    out.extend(decompile_slice(ctx, c_start, c_end, &mut callee_state));
    state.scrolled &= callee_state.scrolled;
    state.call_stack.remove(&call_key);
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
        indent_depth: child_indent_depth,
        branch_depth: state.branch_depth + depth_delta,
        scrolled: state.scrolled,
        call_depth: state.call_depth,
        remaining_calls: &mut *state.remaining_calls,
        call_stack: &mut *state.call_stack,
        referenced_flags: &mut *state.referenced_flags,
        extra_spawns: &mut *state.extra_spawns,
        current_actor_enemy: state.current_actor_enemy,
    };
    let then_lines = decompile_slice(ctx, branch_start, then_end, &mut then_state);
    let then_table = then_state.str_table;
    let then_scrolled = then_state.scrolled;

    let else_lines = if let Some((es, ee)) = else_range {
        let mut else_state = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            str_table: state.str_table,
            indent_depth: child_indent_depth,
            branch_depth: state.branch_depth + depth_delta,
            scrolled: state.scrolled,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            referenced_flags: &mut *state.referenced_flags,
            extra_spawns: &mut *state.extra_spawns,
            current_actor_enemy: state.current_actor_enemy,
        };
        let lines = decompile_slice(ctx, es, ee, &mut else_state);
        state.scrolled &= else_state.scrolled;
        lines
    } else {
        Vec::new()
    };
    state.scrolled &= then_scrolled;
    state.str_table = then_table;
    (then_lines, else_lines, next_pos)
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
