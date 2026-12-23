//! Decoders for remaining Bank `$C0` event opcodes: actor solid/palette/speed/step,
//! object-active & button-poll branches (`0x27`, `0x28`, `0x2D`, `0x30..=0x44`),
//! variable-item/equip RPG ops (`0xC7`, `0xD5`), PPU/CGRAM color-math & inline WRAM copies
//! (`0x29`, `0x2E`, `0x2F`, `0x4E`, `0x88`, `0xF9`, `0xFA`, `0xFE`), and all `0xFF` sub-ops.

use crate::events::ops_decode::emit_branch_with_early_exit;
use crate::events::phase::{CondExpr, LeafStmt, StateKey, Stmt};
use crate::events_mem::{rom_global_var_name, rom_local_var_name};
use crate::events_ops::{ActorTarget, DecompileCtx, DecompileState};

/// Attempts to decode extended conditional branch opcodes (`0x27`, `0x28`, `0x2D`, `0x30`,
/// `0x31`, `0x34..=0x39`, `0x3B`, `0x3C`, `0x3F..=0x44`), returning the next bytecode cursor
/// when handled.
pub(crate) fn try_decode_ext_branch(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    ln: usize,
    end: usize,
    state: &mut DecompileState<'_>,
    out: &mut Vec<Stmt>,
) -> Option<usize> {
    let ev = ctx.ev;
    let op = ev[pos];
    let (cond, body_start, target) = match op {
        // $C0:662C (`0x27` actor active/loaded) & $C0:6655 (`0x28` actor near player).
        0x27 | 0x28 if ln >= 3 => {
            let target = pos + 2 + usize::from(ev[pos + 2]);
            if target < pos + 3 || target > end {
                return None;
            }
            let raw_obj = ev[pos + 1];
            let cond = if (raw_obj & 1) == 0 {
                let target_obj = usize::from(raw_obj >> 1);
                if target_obj < ctx.n_objs && ctx.is_spawned_actor(target_obj, state.root_obj_idx) {
                    let actor_id = format!("obj_{target_obj:02}");
                    Some(if op == 0x27 {
                        CondExpr::ActorActive { actor_id }
                    } else {
                        CondExpr::ActorNear { actor_id }
                    })
                } else {
                    None
                }
            } else {
                None
            };
            (cond, pos + 3, target)
        }
        // $C0:66A5..$C0:6778 — 2-byte button held/pressed/latched conditional jumps.
        0x2D | 0x30 | 0x31 | 0x34..=0x39 | 0x3B | 0x3C | 0x3F..=0x44 if ln >= 2 => {
            let target = pos + 1 + usize::from(ev[pos + 1]);
            if target < pos + 2 || target > end {
                return None;
            }
            let cond = decode_button_branch_cond(op);
            (Some(cond), pos + 2, target)
        }
        _ => return None,
    };

    let Some(cond) = cond else {
        // Unspawned object reference: skip the guarded span safely without invalid actor refs.
        return Some(target);
    };

    let next_pos = emit_branch_with_early_exit(ctx, cond, body_start, target, end, state, out);
    Some(next_pos)
}

const fn decode_button_branch_cond(op: u8) -> CondExpr {
    match op {
        0x2D => CondExpr::InputHeld { button: "any" },
        0x30 => CondExpr::InputHeld { button: "dash" },
        0x31 => CondExpr::InputHeld { button: "confirm" },
        0x34 | 0x3C | 0x3F => CondExpr::InputPressed { button: "confirm" },
        0x35 | 0x40 => CondExpr::InputPressed { button: "up" },
        0x36 | 0x41 => CondExpr::InputPressed { button: "cancel" },
        0x37 | 0x42 => CondExpr::InputPressed { button: "down" },
        0x38 | 0x43 => CondExpr::InputPressed { button: "left" },
        0x39 | 0x44 => CondExpr::InputPressed { button: "right" },
        _ => CondExpr::InputPressed { button: "dash" }, // 0x3B
    }
}

/// Emits Pendulum script statements for the remaining Bank `$C0` opcodes not handled by
/// `events_ops.rs` or `ops_decode.rs`.
pub(crate) fn emit_remaining_event_op(
    ctx: &DecompileCtx<'_>,
    pos: usize,
    ln: usize,
    op: u8,
    state: &DecompileState<'_>,
    out: &mut Vec<Stmt>,
) {
    let ev = ctx.ev;
    match op {
        // $C0:6240 (`0x08` collision off) & $C0:624B (`0x09` collision on).
        0x08 | 0x09 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let solid = op == 0x09;
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_solid(\"{obj_id}\", {solid})"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:3711 — assign OAM sprite palette slot (`0..=7`) on current actor.
        0x33 if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let slot = ev[pos + 1] & 0x07;
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_palette(\"{obj_id}\", {slot})"),
                    obj_id.to_string(),
                )));
            }
        }
        // $C0:4B58 — load actor movement speed from local variable `$7F:0200[arg*2]`.
        0x8A if ln >= 2 => {
            if let ActorTarget::Actor(obj_id) = state.actor_target {
                let var_idx = ev[pos + 1];
                let var_name = rom_local_var_name(var_idx);
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("set_actor_speed_var(\"{obj_id}\", \"{var_name}\")"),
                    vec![StateKey::RomLocal(var_idx)],
                    Vec::new(),
                    None,
                )));
            }
        }
        // $C0:5429 — step current actor relative to target object.
        0x8F if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
            let target_obj = usize::from(ev[pos + 1] >> 1);
            if let ActorTarget::Actor(obj_id) = state.actor_target
                && target_obj < ctx.n_objs
                && ctx.is_spawned_actor(target_obj, state.root_obj_idx)
            {
                let target_id = format!("obj_{target_obj:02}");
                let line = match state.move_speed_subpx {
                    Some(spd) => {
                        format!("move_actor_to_actor(\"{obj_id}\", \"{target_id}\", {spd})")
                    }
                    None => format!("move_actor_to_actor(\"{obj_id}\", \"{target_id}\")"),
                };
                out.push(Stmt::Leaf(LeafStmt::actor_move(line, obj_id.to_string())));
            }
        }
        // $C0:2FFD (`0xAF` sync step) & $C0:6788 (`0x47` frame-delay parameter).
        0xAF | 0x47 => {
            if !state.in_map_load_slot {
                let ticks = if op == 0x47 && ln >= 2 {
                    u16::from(ev[pos + 1]).clamp(1, 30)
                } else {
                    1
                };
                out.push(Stmt::Leaf(LeafStmt::wait(format!("wait({ticks})"), ticks)));
            }
        }
        // $C0:37C7 — grant item whose numeric ID is held in local variable `$7F:0200[arg*2]`.
        0xC7 if ln >= 2 => {
            let var_idx = ev[pos + 1];
            let var_name = rom_local_var_name(var_idx);
            out.push(Stmt::Leaf(LeafStmt::sync_state(
                format!("give_item_var(\"{var_name}\")"),
                vec![StateKey::RomLocal(var_idx)],
                Vec::new(),
                None,
            )));
        }
        // $C0:3A68 — directly equip `item_NNN` onto playable character `pc_N`.
        0xD5 if ln >= 3 && ev[pos + 1] < 7 => {
            let char_id = format!("pc_{}", ev[pos + 1]);
            let item_raw = ev[pos + 2];
            let item_id = format!("item_{item_raw:03}");
            if ctx.has_character(&char_id) && ctx.has_item(&item_id) {
                out.push(Stmt::Leaf(LeafStmt::sync_state(
                    format!("equip_item(\"{char_id}\", \"{item_id}\")"),
                    vec![StateKey::Party],
                    vec![StateKey::Party, StateKey::Item(item_raw)],
                    None,
                )));
            }
        }
        // $C0:6846 — inline WRAM block copy (`dst_lo, dst_hi, dst_bank, len_lo, len_hi, data...`).
        0x4E if ln >= 6 => {
            let dst_off = usize::from(u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]));
            let dst_bank = ev[pos + 3];
            let data_len = usize::from(u16::from_le_bytes([ev[pos + 4], ev[pos + 5]]))
                .saturating_sub(2)
                .min(ln.saturating_sub(6));
            if dst_bank == 0x7F && dst_off < 0x0200 {
                for i in 0..data_len {
                    let byte_off = dst_off + i;
                    if byte_off >= 0x0200 {
                        break;
                    }
                    let val = ev[pos + 6 + i];
                    let var_name = rom_global_var_name((byte_off & 0xFF) as u8, byte_off >= 0x100);
                    out.push(Stmt::Leaf(LeafStmt::sync_state(
                        format!("set_var(\"{var_name}\", {val})"),
                        Vec::new(),
                        vec![StateKey::RomGlobalByte(byte_off as u16)],
                        None,
                    )));
                }
            }
        }
        // $C0:4892 (`0x88` CGRAM/palette flash/fade), $C0:4A4E (`0x2E` color-math blend),
        // $C0:3F12 (`0x2F` color-math intensity), $C0:3F26 (`0xFE` 18B inline flash/beam),
        // $C0:3E84 (`0x29`), $C0:3E6E (`0xF9`), $C0:3E75 (`0xFA`) brightness/layer cues.
        0x88 | 0x2E | 0x2F | 0xFE | 0x29 | 0xF9 | 0xFA => {
            emit_ppu_color_effect_op(ev, pos, ln, op, state, out);
        }
        // $C0:3FAF — Mode 7 / special screen / ending / scroll sub-opcodes (`0xFF <subop>`).
        0xFF if ln >= 2 => emit_special_ff_op(ev[pos + 1], state, out),
        _ => {}
    }
}

fn emit_ppu_color_effect_op(
    ev: &[u8],
    pos: usize,
    ln: usize,
    op: u8,
    state: &DecompileState<'_>,
    out: &mut Vec<Stmt>,
) {
    if state.in_map_load_slot {
        return;
    }
    match op {
        0x88 if ln >= 2 => {
            let mode = ev[pos + 1] & 0xF0;
            if matches!(mode, 0x40 | 0x50) && ln >= 5 {
                let (r, g, b) = decode_cgram_rgb_hint(ev[pos + 2]);
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    format!("fade_screen(40, 6, {r}, {g}, {b})"),
                    6,
                )));
                out.push(Stmt::Leaf(LeafStmt::visual_timed(
                    "fade_screen(0, 6)".to_string(),
                    6,
                )));
            }
        }
        0x2E if ln >= 6 && matches!(ev[pos + 1] & 0xF0, 0x40 | 0x50) => {
            let (r, g, b) = decode_cgram_rgb_hint(ev[pos + 2]);
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                format!("fade_screen(35, 6, {r}, {g}, {b})"),
                6,
            )));
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "fade_screen(0, 6)".to_string(),
                6,
            )));
        }
        0xFE if ln >= 18 => {
            let (r, g, b) = decode_cgram_rgb_hint(ev[pos + 2]);
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                format!("fade_screen(50, 8, {r}, {g}, {b})"),
                8,
            )));
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "fade_screen(0, 8)".to_string(),
                8,
            )));
        }
        _ => {}
    }
}

const fn decode_cgram_rgb_hint(col: u8) -> (u8, u8, u8) {
    let r = if (col & 0x20) != 0 { 255 } else { 0 };
    let g = if (col & 0x40) != 0 { 255 } else { 0 };
    let b = if (col & 0x80) != 0 { 255 } else { 0 };
    if r == 0 && g == 0 && b == 0 {
        (255, 255, 255)
    } else {
        (r, g, b)
    }
}

fn emit_special_ff_op(sub: u8, state: &DecompileState<'_>, out: &mut Vec<Stmt>) {
    match sub {
        // Time Gate / vortex Mode 7 tunnels (`$FD:FFE5..$FD:FFF1`).
        0x80..=0x83 => {
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "portal_effect(45)".to_string(),
                45,
            )));
        }
        // Ending & credits roll triggers (`loc_431`, `loc_433`, `loc_479`, `loc_082`).
        0x00 | 0x02 | 0x60 | 0x9F => {
            out.push(Stmt::Leaf(LeafStmt::barrier(
                "trigger_ending()".to_string(),
                Vec::new(),
                Vec::new(),
            )));
        }
        // Mode 7 / window scroll start (`0x90`, `0x97`) & sync (`0x91..=0x96`, `0x98..=0x9E`).
        0x90 | 0x97 if !state.in_map_load_slot => {
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "fade_screen(30, 8, 255, 255, 255)".to_string(),
                8,
            )));
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "fade_screen(0, 8)".to_string(),
                8,
            )));
        }
        0x91..=0x96 | 0x98..=0x9E if !state.in_map_load_slot => {
            out.push(Stmt::Leaf(LeafStmt::wait("wait(4)".to_string(), 4)));
        }
        // Mode 7 / Epoch / special cinematic scenes (`$C3:0000` sub-routines).
        0x07 | 0x09 | 0x23..=0x2F | 0x61 | 0x63 if !state.in_map_load_slot => {
            out.push(Stmt::Leaf(LeafStmt::visual_timed(
                "portal_effect(30)".to_string(),
                30,
            )));
        }
        _ => {}
    }
}
