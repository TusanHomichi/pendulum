use std::collections::{BTreeMap, BTreeSet};

use pendulum_schema::{DialogueEntry, MapSpawn};

use crate::audio::SONG_COUNT;
use crate::events::copies::TileCopySink;
use crate::events::ops_decode::{
    decode_color_fade_stmt, emit_battle_op, emit_branch_with_early_exit, emit_choice_op,
    emit_extended_event_op, emit_warp_op,
};
use crate::events::phase::{CondExpr, LeafStmt, StateKey, Stmt, push_conditional_stmt};
use crate::events_mem::{
    decode_branch_opcode, decode_memory_mutation_stmt, is_local_memory_mutation_op, op_len,
    rom_local_var_name, split_then_else_branch,
};

pub(crate) const OBJ_SLOT_TABLE_BYTES: usize = 32;
pub(super) const MAX_INLINED_CALLS_PER_HANDLER: usize = 128;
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
    pub(crate) has_l3: bool,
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
    pub(crate) fn is_spawned_actor(&self, obj_idx: usize, root_obj_idx: Option<usize>) -> bool {
        self.guaranteed_actors.contains(&obj_idx) || root_obj_idx == Some(obj_idx)
    }

    pub(crate) fn has_item(&self, item_id: &str) -> bool {
        self.valid_items.is_none_or(|items| items.contains(item_id))
    }

    fn has_shop(&self, shop_id: &str) -> bool {
        self.valid_shops.is_none_or(|shops| shops.contains(shop_id))
    }

    pub(crate) fn has_enemy(&self, enemy_id: &str) -> bool {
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
    pub(crate) move_speed_subpx: Option<u16>,
    pub(crate) str_table: Option<u32>,
    pub(crate) indent_depth: usize,
    pub(crate) branch_depth: usize,
    /// An explicit scroll must hold on every incoming path.
    pub(crate) scrolled: bool,
    /// Set once `0x19` populates `$7F0A80,X` so subsequent `0x1A` branches decode cleanly.
    pub(crate) has_switch_reg: bool,
    pub(crate) call_depth: usize,
    pub(crate) remaining_calls: &'a mut usize,
    pub(crate) call_stack: &'a mut BTreeSet<(usize, usize)>,
    pub(crate) extra_spawns: Option<&'a mut BTreeMap<String, BTreeMap<String, MapSpawn>>>,
    pub(crate) current_actor_enemy: Option<&'a str>,
    /// True while decompiling `obj_00` slot 1 (`$C0:595C` map-load hook) so only
    /// synchronous tile-copy commands, their branches/helpers, and local scratch
    /// variables are emitted.
    pub(crate) in_map_load_slot: bool,
    pub(crate) copies: TileCopySink<'a>,
}

fn emit_set_visible(out: &mut Vec<Stmt>, target: ActorTarget<'_>, visible: bool) {
    if let ActorTarget::Actor(obj_id) = target {
        out.push(Stmt::Leaf(LeafStmt::actor_sync(
            format!("set_actor_visible(\"{obj_id}\", {visible})"),
            obj_id.to_string(),
        )));
    }
}

fn emit_face(out: &mut Vec<Stmt>, target: ActorTarget<'_>, dir: &str) {
    match target {
        ActorTarget::Actor(obj_id) => {
            out.push(Stmt::Leaf(LeafStmt::actor_sync(
                format!("face_actor(\"{obj_id}\", \"{dir}\")"),
                obj_id.to_string(),
            )));
        }
        ActorTarget::Player => {
            out.push(Stmt::Leaf(LeafStmt::player_sync(format!(
                "face_player(\"{dir}\")"
            ))));
        }
        ActorTarget::None => {}
    }
}

fn emit_move(
    out: &mut Vec<Stmt>,
    target: ActorTarget<'_>,
    tx: u16,
    ty: u16,
    speed_subpx: Option<u16>,
) {
    match (target, speed_subpx) {
        (ActorTarget::Actor(obj_id), Some(speed)) => {
            out.push(Stmt::Leaf(LeafStmt::actor_move(
                format!("move_actor(\"{obj_id}\", {tx}, {ty}, {speed})"),
                obj_id.to_string(),
            )));
        }
        (ActorTarget::Actor(obj_id), None) => {
            out.push(Stmt::Leaf(LeafStmt::actor_move(
                format!("move_actor(\"{obj_id}\", {tx}, {ty})"),
                obj_id.to_string(),
            )));
        }
        (ActorTarget::Player, Some(speed)) => {
            out.push(Stmt::Leaf(LeafStmt::player_move(format!(
                "move_player({tx}, {ty}, {speed})"
            ))));
        }
        (ActorTarget::Player, None) => {
            out.push(Stmt::Leaf(LeafStmt::player_move(format!(
                "move_player({tx}, {ty})"
            ))));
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
) -> Vec<Stmt> {
    decompile_slice_with_stop(ctx, start, end, state).0
}

pub(super) fn decompile_slice_with_stop(
    ctx: &DecompileCtx<'_>,
    start: usize,
    end: usize,
    state: &mut DecompileState<'_>,
) -> (Vec<Stmt>, usize) {
    if state.indent_depth >= MAX_BRANCH_DEPTH || start >= end {
        if start < end {
            state.copies.synced.clear();
        }
        return (Vec::new(), start);
    }

    let ev = ctx.ev;
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if matches!(op, 0x00 | 0x11 | 0xB2) && state.branch_depth == 0 {
            break;
        }

        if !state.in_map_load_slot && op == 0xB8 && ln >= 4 && (0xC0..=0xFF).contains(&ev[pos + 3])
        {
            let addr = u32::from(ev[pos + 1])
                | (u32::from(ev[pos + 2]) << 8)
                | (u32::from(ev[pos + 3]) << 16);
            state.str_table = Some(addr);
            pos += ln;
            continue;
        }

        if !state.in_map_load_slot && op == 0xEA && ln >= 2 {
            let song = ev[pos + 1];
            let line = if song == 0xFF {
                "stop_music()".to_string()
            } else {
                format!("play_music(\"track_{song:02x}\")")
            };
            out.push(Stmt::Leaf(LeafStmt::music(line)));
            pos += ln;
            continue;
        }

        if !state.in_map_load_slot && op == 0xEC && ln >= 4 {
            let cmd = ev[pos + 1];
            let arg1 = ev[pos + 2];
            if cmd == 0x10
                || (matches!(cmd, 0x11 | 0x14) && (arg1 == 0xFF || usize::from(arg1) < SONG_COUNT))
            {
                let line = if arg1 == 0xFF {
                    "stop_music()".to_string()
                } else {
                    format!("play_music(\"track_{arg1:02x}\")")
                };
                out.push(Stmt::Leaf(LeafStmt::music(line)));
            } else if matches!(cmd, 0x18..=0x1A) {
                out.push(Stmt::Leaf(LeafStmt::sfx(format!(
                    "play_sfx(\"sfx_{arg1:02x}\")"
                ))));
            }
            pos += ln;
            continue;
        }

        if (!state.in_map_load_slot || is_local_memory_mutation_op(op))
            && let Some(leaf) = decode_memory_mutation_stmt(ev, pos, ln)
        {
            out.push(Stmt::Leaf(leaf));
            pos += ln;
            continue;
        }

        if let Some(next_pos) =
            crate::events::ops_ext::try_decode_ext_branch(ctx, pos, ln, end, state, &mut out)
        {
            pos = next_pos;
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
                } else {
                    state.copies.synced.clear();
                }
            }
            0x02..=0x07 => {
                state.copies.synced.clear();
            }
            0xE4 | 0xE5 => {
                pos += state.copies.emit(ctx, pos, ln, end, &mut out);
                continue;
            }
            0xCC if ln >= 4 => {
                let amount = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                let target = pos + 3 + usize::from(ev[pos + 3]);
                if target >= pos + 4 && target <= end {
                    let (then_stmts, else_stmts, next_pos) = decompile_two_way_branch(
                        ctx,
                        pos + 4,
                        target,
                        end,
                        state,
                        state.indent_depth + 1,
                    );
                    push_conditional_stmt(
                        &mut out,
                        CondExpr::HasGold { amount },
                        then_stmts,
                        else_stmts,
                    );
                    pos = next_pos;
                    continue;
                }
            }
            0xCF if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let raw_id = ev[pos + 1];
                let item_id = format!("item_{raw_id:03}");
                if target >= pos + 3 && target <= end {
                    if raw_id > 0 && ctx.has_item(&item_id) {
                        let (then_stmts, else_stmts, next_pos) = decompile_two_way_branch(
                            ctx,
                            pos + 3,
                            target,
                            end,
                            state,
                            state.indent_depth + 1,
                        );
                        push_conditional_stmt(
                            &mut out,
                            CondExpr::HasItem { item_id, raw_id },
                            then_stmts,
                            else_stmts,
                        );
                        pos = next_pos;
                    } else {
                        state.copies.synced.clear();
                        pos = split_then_else_branch(ev, pos + 3, target, end).2;
                    }
                    continue;
                }
            }
            0xD2 | 0xD7 if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let char_id = format!("pc_{}", ev[pos + 1]);
                if target >= pos + 3 && target <= end {
                    if ev[pos + 1] < 7 && ctx.has_character(&char_id) {
                        let (then_stmts, else_stmts, next_pos) = decompile_two_way_branch(
                            ctx,
                            pos + 3,
                            target,
                            end,
                            state,
                            state.indent_depth + 1,
                        );
                        push_conditional_stmt(
                            &mut out,
                            CondExpr::InParty { char_id },
                            then_stmts,
                            else_stmts,
                        );
                        pos = next_pos;
                    } else {
                        state.copies.synced.clear();
                        pos = split_then_else_branch(ev, pos + 3, target, end).2;
                    }
                    continue;
                }
            }
            0x19 if ln >= 2 => {
                let src_idx = ev[pos + 1];
                let src = rom_local_var_name(src_idx);
                state.has_switch_reg = true;
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("copy_var(\"rom_7f0a80\", \"{src}\")"),
                    vec![StateKey::RomLocal(src_idx)],
                    vec![StateKey::RomGlobalByte(0x0A80)],
                    None,
                )));
            }
            0x1C if ln >= 3 => {
                let high = (ev[pos + 2] & 0x01) != 0;
                let off = crate::events_mem::rom_global_offset(ev[pos + 1], high);
                let src = crate::events_mem::rom_global_var_name(ev[pos + 1], high);
                state.has_switch_reg = true;
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("copy_var(\"rom_7f0a80\", \"{src}\")"),
                    vec![StateKey::RomGlobalByte(off)],
                    vec![StateKey::RomGlobalByte(0x0A80)],
                    None,
                )));
            }
            0x12..=0x16 | 0x18 | 0x1A => {
                if let Some(br) = decode_branch_opcode(ev, pos, ln, end) {
                    let cond = if op == 0x1A && state.has_switch_reg {
                        Some(CondExpr::Var {
                            name: "rom_7f0a80".to_string(),
                            key: StateKey::RomGlobalByte(0x0A80),
                            op: "==",
                            value: u16::from(ev[pos + 1]),
                        })
                    } else {
                        br.cond
                    };
                    if let Some(cond) = cond {
                        pos = emit_branch_with_early_exit(
                            ctx,
                            cond,
                            br.body_start,
                            br.target,
                            end,
                            state,
                            &mut out,
                        );
                    } else {
                        state.copies.synced.clear();
                        pos = split_then_else_branch(ev, br.body_start, br.target, end).2;
                    }
                    continue;
                }
            }
            _ if state.in_map_load_slot => {
                if !matches!(op, 0x00 | 0x11) {
                    state.copies.audit.record_obj00_slot1_skipped_op(op);
                }
            }
            0x0A if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                let target_obj = usize::from(ev[pos + 1] >> 1);
                if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                    let actor_id = format!("obj_{target_obj:02}");
                    out.push(Stmt::Leaf(LeafStmt::actor_sync(
                        format!("set_actor_visible(\"{actor_id}\", false)"),
                        actor_id,
                    )));
                }
            }
            0xBB | 0xC1 | 0xC2 if ln >= 2 => {
                if let Some(tbl) = state.str_table {
                    let key = format!("dlg.{tbl:06x}.{:03}", ev[pos + 1]);
                    if ctx.valid_dialogue.contains_key(key.as_str()) {
                        out.push(Stmt::Leaf(LeafStmt::barrier(
                            format!("say(\"{key}\")"),
                            Vec::new(),
                            Vec::new(),
                        )));
                    }
                }
            }
            0xC0 | 0xC3 | 0xC4 if ln >= 3 => {
                if let Some(next_pos) = emit_choice_op(ctx, pos, ln, end, state, &mut out) {
                    pos = next_pos;
                    continue;
                }
            }
            0x84 if ln >= 2 => {
                if let ActorTarget::Actor(obj_id) = state.actor_target {
                    let solid = !matches!(ev[pos + 1], 0x00 | 0x08 | 0x09);
                    out.push(Stmt::Leaf(LeafStmt::actor_sync(
                        format!("set_actor_solid(\"{obj_id}\", {solid})"),
                        obj_id.to_string(),
                    )));
                }
            }
            0x89 if ln >= 2 => {
                let speed = (u16::from(ev[pos + 1].max(1)) * 12).clamp(12, 128);
                state.move_speed_subpx = Some(speed);
            }
            0xCA if ln >= 2 && ev[pos + 1] > 0 => {
                let raw_id = ev[pos + 1];
                let item_id = format!("item_{raw_id:03}");
                if ctx.has_item(&item_id) {
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("give_item(\"{item_id}\", 1)"),
                        vec![StateKey::Item(raw_id)],
                        vec![StateKey::Item(raw_id)],
                        None,
                    )));
                }
            }
            0xCB if ln >= 2 && ev[pos + 1] > 0 => {
                let raw_id = ev[pos + 1];
                let item_id = format!("item_{raw_id:03}");
                if ctx.has_item(&item_id) {
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("take_item(\"{item_id}\", 1)"),
                        vec![StateKey::Item(raw_id)],
                        vec![StateKey::Item(raw_id)],
                        None,
                    )));
                }
            }
            0xC9 if ln >= 3 && ev[pos + 1] > 0 => {
                let raw_id = ev[pos + 1];
                let dst_idx = ev[pos + 2];
                let item_id = format!("item_{raw_id:03}");
                if ctx.has_item(&item_id) {
                    let dst = rom_local_var_name(dst_idx);
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("count_item(\"{item_id}\", \"{dst}\")"),
                        vec![StateKey::Item(raw_id)],
                        vec![StateKey::RomLocal(dst_idx)],
                        None,
                    )));
                }
            }
            0xCD | 0xCE if ln >= 3 => {
                let amount = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                if amount > 0 {
                    let cmd = if op == 0xCD { "give_gold" } else { "take_gold" };
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("{cmd}({amount})"),
                        vec![StateKey::Gold],
                        vec![StateKey::Gold],
                        None,
                    )));
                }
            }
            0xC8 if ln >= 2 => {
                // Retail US v1.0 special-screen dispatch:
                // 0x00 = party switch, 0x40/0x41 = save menu,
                // 0x80..=0xBF = shop (arg & 0x3F),
                // 0xC0..=0xC6 = rename PC 0..6, 0xC7 = rename vehicle.
                let arg = ev[pos + 1];
                match arg {
                    0x00 => {
                        out.push(Stmt::Leaf(LeafStmt::barrier(
                            "open_party_switch()".to_string(),
                            vec![StateKey::Party],
                            vec![StateKey::Party],
                        )));
                    }
                    0x40 | 0x41 => {
                        out.push(Stmt::Leaf(LeafStmt::barrier(
                            "open_save_menu()".to_string(),
                            Vec::new(),
                            Vec::new(),
                        )));
                    }
                    0x80..=0xBF => {
                        let shop_id = format!("shop_{:02}", arg & 0x3F);
                        if ctx.has_shop(&shop_id) {
                            out.push(Stmt::Leaf(LeafStmt::barrier(
                                format!("open_shop(\"{shop_id}\")"),
                                vec![StateKey::Gold],
                                vec![StateKey::Gold],
                            )));
                        }
                    }
                    0xC0..=0xC6 => {
                        let char_id = format!("pc_{}", arg - 0xC0);
                        if ctx.has_character(&char_id) {
                            out.push(Stmt::Leaf(LeafStmt::barrier(
                                format!("rename_character(\"{char_id}\")"),
                                Vec::new(),
                                Vec::new(),
                            )));
                        }
                    }
                    0xC7 => {
                        out.push(Stmt::Leaf(LeafStmt::barrier(
                            "rename_vehicle()".to_string(),
                            Vec::new(),
                            Vec::new(),
                        )));
                    }
                    _ => {}
                }
            }
            0xE8 if ln >= 2 => {
                out.push(Stmt::Leaf(LeafStmt::sfx(format!(
                    "play_sfx(\"sfx_{:02x}\")",
                    ev[pos + 1]
                ))));
            }
            0x7C | 0x7D if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                let target_obj = usize::from(ev[pos + 1] >> 1);
                if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                    let visible = op == 0x7C;
                    let actor_id = format!("obj_{target_obj:02}");
                    out.push(Stmt::Leaf(LeafStmt::actor_sync(
                        format!("set_actor_visible(\"{actor_id}\", {visible})"),
                        actor_id,
                    )));
                }
            }
            0x90 | 0x91 => {
                emit_set_visible(&mut out, state.actor_target, op == 0x90);
            }
            0xF0 if ln >= 2 => {
                let ticks = (u16::from(ev[pos + 1]) * 4).clamp(8, 60);
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    format!("fade_screen(100, {ticks})"),
                    ticks,
                )));
            }
            0xF1 if ln >= 2 && ev[pos + 1] == 0x00 => {
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    "fade_screen(0, 15)".to_string(),
                    15,
                )));
            }
            0xF1 if ln >= 3 && (ev[pos + 1] & 0xE0) != 0 => {
                out.push(decode_color_fade_stmt(ev[pos + 1], ev[pos + 2]));
            }
            0xF2 => {
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    "fade_screen(0, 15)".to_string(),
                    15,
                )));
            }
            0xF4 if ln >= 2 => {
                let line = if ev[pos + 1] != 0 {
                    "screen_shake(3, 30)".to_string()
                } else {
                    "screen_shake(0, 0)".to_string()
                };
                out.push(Stmt::Leaf(LeafStmt::screen_shake(line)));
            }
            0xF8 => {
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    "heal_party()".to_string(),
                    Vec::new(),
                    Vec::new(),
                    None,
                )));
            }
            0x0F | 0x17 | 0x1B | 0x1D => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                emit_face(&mut out, state.actor_target, dir);
            }
            0xA6 if ln >= 2 => {
                emit_face(&mut out, state.actor_target, decode_dir_byte(ev[pos + 1]));
            }
            0xA7 if ln >= 2 => {
                out.push(Stmt::Leaf(LeafStmt::player_sync(format!(
                    "face_player(\"{}\")",
                    decode_dir_byte(ev[pos + 1])
                ))));
            }
            0x8B if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(
                        &mut out,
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
                        state.actor_target,
                        tx,
                        ty,
                        Some(SNAP_MOVE_SPEED_SUBPX),
                    );
                }
            }
            0x96 | 0xA0 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(&mut out, state.actor_target, tx, ty, state.move_speed_subpx);
                }
            }
            0x97 if ln >= 3 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(
                        &mut out,
                        ActorTarget::Player,
                        tx,
                        ty,
                        state.move_speed_subpx,
                    );
                }
            }
            0xE6 if ln >= 5 => {
                state.scrolled = false;
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    "camera_reset(30)".to_string(),
                    30,
                )));
            }
            0xE7 if ln >= 3 => {
                state.scrolled = false;
                // $C0:3E30 doubles the operands into eight-pixel scroll units.
                // $C0:91AC waits for the top-left scroll to reach that origin.
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    state.scrolled = true;
                    out.push(Stmt::Leaf(LeafStmt::visual_timed(
                        format!("camera_scroll({tx}, {ty}, 30)"),
                        30,
                    )));
                }
            }
            0xAD | 0xB5 | 0xB6 if ln >= 2 => {
                let cap = if op == 0xAD { 240 } else { 120 };
                let ticks = u16::from(ev[pos + 1]).clamp(1, cap);
                out.push(Stmt::Leaf(LeafStmt::wait(format!("wait({ticks})"), ticks)));
            }
            // $C0:38BE (`0xD0` add to roster) & $C0:3919/`$C2:8C79` (`0xD3` add to active party).
            0xD0 | 0xD3 if ln >= 2 && ev[pos + 1] < 7 => {
                let char_id = format!("pc_{}", ev[pos + 1]);
                if ctx.has_character(&char_id) {
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("add_party(\"{char_id}\")"),
                        vec![StateKey::Party],
                        vec![StateKey::Party],
                        None,
                    )));
                }
            }
            // $C0:38D3 (`0xD1`), $C0:394E (`0xD4`), $C0:3A07 (`0xD6`) remove PC from active party.
            0xD1 | 0xD4 | 0xD6 if ln >= 2 && ev[pos + 1] < 7 => {
                let char_id = format!("pc_{}", ev[pos + 1]);
                if ctx.has_character(&char_id) {
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("remove_party(\"{char_id}\")"),
                        vec![StateKey::Party],
                        vec![StateKey::Party],
                        None,
                    )));
                }
            }
            // Party-PC load opcodes on a spawned hybrid NPC actor hand off to the party follower.
            0x57 | 0x5C | 0x62 | 0x68 | 0x6A | 0x6C | 0x6D | 0x80 => {
                emit_set_visible(&mut out, state.actor_target, false);
            }
            0xD8 if ln >= 3 => {
                emit_battle_op(ctx, pos, state, &mut out);
            }
            0xD9 if ln >= 7 => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    emit_move(
                        &mut out,
                        ActorTarget::Player,
                        tx,
                        ty,
                        state.move_speed_subpx,
                    );
                }
            }
            0xDA => {
                out.push(Stmt::Leaf(LeafStmt::player_sync(
                    "regroup_party()".to_string(),
                )));
            }
            0xDC..=0xE2 if ln >= 5 => {
                state.copies.synced.clear();
                emit_warp_op(ctx, pos, op, state, &mut out);
            }
            _ => {
                emit_extended_event_op(ctx, pos, ln, op, state, &mut out);
            }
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
    out: &mut Vec<Stmt>,
) {
    let ev = ctx.ev;
    if target_obj >= ctx.n_objs || target_slot == 0 {
        state.copies.synced.clear();
        return;
    }
    let f_init = obj_slot(ev, target_obj, 0);
    let f_target = obj_slot(ev, target_obj, target_slot);
    if f_target == f_init {
        state.copies.synced.clear();
        return;
    }
    let Some((c_start, c_end)) = fn_range(ev, ctx.fn_starts, f_target) else {
        state.copies.synced.clear();
        return;
    };
    let call_key = (target_obj, c_start);
    if !state.call_stack.insert(call_key) {
        state.copies.synced.clear();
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
        move_speed_subpx: None,
        str_table: state.str_table,
        indent_depth: state.indent_depth,
        branch_depth: 0,
        scrolled: state.scrolled,
        has_switch_reg: state.has_switch_reg,
        call_depth: state.call_depth + 1,
        remaining_calls: &mut *state.remaining_calls,
        call_stack: &mut *state.call_stack,
        extra_spawns: state.extra_spawns.as_deref_mut(),
        current_actor_enemy: state.current_actor_enemy,
        in_map_load_slot: state.in_map_load_slot,
        copies: state.copies.branch(),
    };
    out.extend(decompile_slice(ctx, c_start, c_end, &mut callee_state));
    state.scrolled &= callee_state.scrolled;
    state.copies.synced = callee_state.copies.synced;
    state.call_stack.remove(&call_key);
}

fn sanitize_script_string(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
        .replace('"', "'")
        .trim()
        .to_string()
}

pub(crate) fn sanitize_choice_label(raw: &str) -> String {
    sanitize_script_string(raw)
}

pub(crate) fn decompile_two_way_branch(
    ctx: &DecompileCtx<'_>,
    branch_start: usize,
    target: usize,
    end: usize,
    state: &mut DecompileState<'_>,
    child_indent_depth: usize,
) -> (Vec<Stmt>, Vec<Stmt>, usize) {
    let depth_delta = child_indent_depth.saturating_sub(state.indent_depth);
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, branch_start, target, end);
    let mut then_state = DecompileState {
        root_obj_idx: state.root_obj_idx,
        actor_target: state.actor_target,
        move_speed_subpx: state.move_speed_subpx,
        str_table: state.str_table,
        indent_depth: child_indent_depth,
        branch_depth: state.branch_depth + depth_delta,
        scrolled: state.scrolled,
        has_switch_reg: state.has_switch_reg,
        call_depth: state.call_depth,
        remaining_calls: &mut *state.remaining_calls,
        call_stack: &mut *state.call_stack,
        extra_spawns: state.extra_spawns.as_deref_mut(),
        current_actor_enemy: state.current_actor_enemy,
        in_map_load_slot: state.in_map_load_slot,
        copies: state.copies.branch(),
    };
    let then_stmts = decompile_slice(ctx, branch_start, then_end, &mut then_state);
    let then_table = then_state.str_table;
    let then_scrolled = then_state.scrolled;
    let then_synced = then_state.copies.synced;

    let else_stmts = if let Some((es, ee)) = else_range {
        let mut else_state = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            move_speed_subpx: state.move_speed_subpx,
            str_table: state.str_table,
            indent_depth: child_indent_depth,
            branch_depth: state.branch_depth + depth_delta,
            scrolled: state.scrolled,
            has_switch_reg: state.has_switch_reg,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            extra_spawns: state.extra_spawns.as_deref_mut(),
            current_actor_enemy: state.current_actor_enemy,
            in_map_load_slot: state.in_map_load_slot,
            copies: state.copies.branch(),
        };
        let stmts = decompile_slice(ctx, es, ee, &mut else_state);
        state.scrolled &= else_state.scrolled;
        state.copies.synced = then_synced.intersect(&else_state.copies.synced);
        stmts
    } else {
        state.copies.synced = state.copies.synced.intersect(&then_synced);
        Vec::new()
    };
    state.scrolled &= then_scrolled;
    state.str_table = then_table;
    (then_stmts, else_stmts, next_pos)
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
