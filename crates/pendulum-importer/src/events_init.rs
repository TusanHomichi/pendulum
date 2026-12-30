use std::collections::BTreeSet;

use crate::events::copies::TileCopySink;
use crate::events::phase::{CondExpr, LeafStmt, StateKey, Stmt, push_conditional_stmt};
use crate::events_mem::{
    decode_branch_opcode, decode_memory_mutation_stmt, op_len, split_then_else_branch,
};
use crate::events_ops::{
    DecompileCtx, LocInfo, MAX_BRANCH_DEPTH, SNAP_MOVE_SPEED_SUBPX, decode_dir_byte,
};

#[derive(Debug, Default)]
pub(crate) struct InitProbe {
    pub(crate) is_pc: bool,
    pub(crate) pc_id: Option<usize>,
    /// Out-of-party PC sprite loaded via `0x81 <pc_id>` (`$C0:4476`), which spawns as a map NPC.
    pub(crate) npc_pc_id: Option<usize>,
    pub(crate) npc_id: Option<usize>,
    pub(crate) enemy_id: Option<usize>,
    pub(crate) enemy_slot: Option<u8>,
    pub(crate) pos: Option<(u16, u16)>,
    pub(crate) solid: Option<bool>,
}

pub(crate) fn probe_object_init(ev: &[u8], start: usize, end: usize, bounds: LocInfo) -> InitProbe {
    let mut probe = InitProbe::default();
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        match op {
            0x57 => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(0);
            }
            0x5C => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(1);
            }
            0x62 => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(2);
            }
            0x68 => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(3);
            }
            0x6A => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(4);
            }
            0x6C => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(5);
            }
            0x6D => {
                probe.is_pc = true;
                probe.pc_id.get_or_insert(6);
            }
            0x80 => {
                probe.is_pc = true;
                if ln >= 2 && ev[pos + 1] < 7 {
                    probe.pc_id.get_or_insert(usize::from(ev[pos + 1]));
                }
            }
            0x81 if ln >= 2 && ev[pos + 1] < 7 && probe.npc_pc_id.is_none() => {
                probe.npc_pc_id = Some(usize::from(ev[pos + 1]));
            }
            0x82 if ln >= 2 && probe.npc_id.is_none() => {
                probe.npc_id = Some(usize::from(ev[pos + 1]));
            }
            0x83 => {
                if ln >= 3 && probe.enemy_id.is_none() {
                    probe.enemy_id = Some(usize::from(ev[pos + 1]));
                    probe.enemy_slot = Some(ev[pos + 2]);
                } else {
                    probe.enemy_slot = None;
                }
            }
            0x8B if ln >= 3 && probe.pos.is_none() => {
                probe.pos = bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]);
            }
            0x8D if ln >= 5 && probe.pos.is_none() => {
                probe.pos =
                    bounds.fixed8_to_tile(ev[pos + 1], ev[pos + 2], ev[pos + 3], ev[pos + 4]);
            }
            0x84 if ln >= 2 => {
                probe.solid = Some(!matches!(ev[pos + 1], 0x00 | 0x08 | 0x09));
            }
            _ => {}
        }
        pos += ln;
    }
    probe
}

/// Scans every handler slice in `ev` and collects local `$7F:0200` variable slots written by
/// memory mutations or coordinate/facing/item-count queries (used to distinguish genuine
/// multi-object coroutine handshake spin-waits from unwritten local-var guards).
pub(crate) fn collect_written_local_vars(ev: &[u8], fn_starts: &[usize]) -> BTreeSet<u8> {
    let mut written = BTreeSet::new();
    for (i, &start) in fn_starts.iter().enumerate() {
        let end = fn_starts.get(i + 1).copied().unwrap_or(ev.len());
        let mut pos = start;
        while pos < end {
            let op = ev[pos];
            let ln = op_len(ev, pos, end).min(end - pos).max(1);
            if let Some(leaf) = decode_memory_mutation_stmt(ev, pos, ln) {
                for key in leaf.writes {
                    if let StateKey::RomLocal(slot) = key {
                        written.insert(slot);
                    }
                }
            } else {
                match op {
                    0x21 | 0x22 if ln >= 4 => {
                        written.insert(ev[pos + 2]);
                        written.insert(ev[pos + 3]);
                    }
                    0x23 | 0x24 | 0xC9 if ln >= 3 => {
                        written.insert(ev[pos + 2]);
                    }
                    0x7F if ln >= 2 => {
                        written.insert(ev[pos + 1]);
                    }
                    _ => {}
                }
            }
            pos += ln;
        }
    }
    written
}

struct ActorInitTarget<'a> {
    obj_idx: usize,
    actor_id: &'a str,
    first_spawn_pos: Option<usize>,
    conditional_sprite: bool,
}

/// Returns `true` when an actor's slot-0 `init` only loads a sprite (`0x81`/`0x82`/`0x83`)
/// inside a conditional branch while an alternate branch positions the actor (`0x8B`/`0x8D`)
/// without loading any sprite (e.g., `loc_002` `obj_11` bed trigger vs dark-room overlay).
pub(crate) fn init_has_spriteless_path(ev: &[u8], start: usize, end: usize) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x00 | 0x11) {
            break;
        }
        if matches!(op, 0x81..=0x83) {
            return false;
        }
        let branch_span = match op {
            0xCC if ln >= 4 => {
                let target = pos + 3 + usize::from(ev[pos + 3]);
                (target >= pos + 4 && target <= end).then_some((pos + 4, target))
            }
            0xCF | 0xD2 if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                (target >= pos + 3 && target <= end).then_some((pos + 3, target))
            }
            0x12..=0x16 | 0x18 | 0x1A => {
                decode_branch_opcode(ev, pos, ln, end).map(|br| (br.body_start, br.target))
            }
            _ => None,
        };
        if let Some((body_start, target)) = branch_span {
            let (then_end, else_range, after_branch) =
                split_then_else_branch(ev, body_start, target, end);
            if let Some((else_start, else_end)) = else_range {
                let then_sprite = slice_contains_sprite_load(ev, body_start, then_end);
                let else_sprite = slice_contains_sprite_load(ev, else_start, else_end);
                let then_pos = slice_contains_pos(ev, body_start, then_end);
                let else_pos = slice_contains_pos(ev, else_start, else_end);
                if (then_sprite && !else_sprite && else_pos)
                    || (else_sprite && !then_sprite && then_pos)
                {
                    return true;
                }
            }
            pos = after_branch;
            continue;
        }
        pos += ln;
    }
    false
}

fn slice_contains_sprite_load(ev: &[u8], start: usize, end: usize) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x81..=0x83) {
            return true;
        }
        pos += ln;
    }
    false
}

fn slice_contains_pos(ev: &[u8], start: usize, end: usize) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x8B | 0x8D) {
            return true;
        }
        pos += ln;
    }
    false
}

/// Decompiles conditional spawn-visibility, initial facing, conditional positioning, and
/// tile-copy setup from a spawned actor's `init` handler (slot `0`) into typed
/// `handler init("<map_id>")` statements.
pub(crate) fn decompile_actor_init_setup(
    ctx: &DecompileCtx<'_>,
    obj_idx: usize,
    actor_id: &str,
    start: usize,
    end: usize,
    conditional_sprite: bool,
    mut tile_copy: TileCopySink<'_>,
) -> Vec<Stmt> {
    let target = ActorInitTarget {
        obj_idx,
        actor_id,
        first_spawn_pos: find_first_spawn_pos(ctx.ev, start, end),
        conditional_sprite,
    };
    let (mut stmts, stop_pos) =
        decompile_actor_init_slice(ctx, &target, start, end, 0, &mut tile_copy);
    if stop_pos < end && ctx.ev[stop_pos] == 0x00 {
        let mut post_start = stop_pos + 1;
        while post_start < end && ctx.ev[post_start] == 0x00 {
            post_start += 1;
        }
        if post_start < end && slice_contains_op(ctx.ev, post_start, end, 0x90) {
            stmts.extend(decompile_actor_post_reveal(
                ctx, actor_id, post_start, end, 0, &mut false,
            ));
        }
    }
    stmts
}

fn slice_contains_op(ev: &[u8], start: usize, end: usize, needle: u8) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == needle {
            return true;
        }
        pos += ln;
    }
    false
}

fn find_first_spawn_pos(ev: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x81 | 0x82 | 0x83 | 0x8B | 0x8D) {
            return Some(pos);
        }
        pos += ln;
    }
    None
}

fn slice_contains_spawn(ev: &[u8], start: usize, end: usize) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x81 | 0x82 | 0x83 | 0x8B | 0x8D) {
            return true;
        }
        pos += ln;
    }
    false
}

fn decompile_actor_init_slice(
    ctx: &DecompileCtx<'_>,
    target: &ActorInitTarget<'_>,
    start: usize,
    end: usize,
    branch_depth: usize,
    tile_copy: &mut TileCopySink<'_>,
) -> (Vec<Stmt>, usize) {
    if branch_depth >= MAX_BRANCH_DEPTH || start >= end {
        if start < end {
            tile_copy.synced.clear();
        }
        return (Vec::new(), start);
    }

    let ev = ctx.ev;
    let actor_id = target.actor_id;
    let mut out = Vec::new();
    let mut pos = start;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);

        if op == 0x00 {
            if branch_depth == 0 {
                break;
            }
            if target.first_spawn_pos.is_some_and(|sp| pos < sp) {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_visible(\"{actor_id}\", false)"),
                    actor_id.to_string(),
                )));
            }
            break;
        }
        if op == 0x11 && branch_depth == 0 {
            break;
        }

        match op {
            0x0A if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                if usize::from(ev[pos + 1] >> 1) == target.obj_idx {
                    out.push(Stmt::Leaf(LeafStmt::actor_sync(
                        format!("set_actor_visible(\"{actor_id}\", false)"),
                        actor_id.to_string(),
                    )));
                }
            }
            0x7C | 0x7D if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                if usize::from(ev[pos + 1] >> 1) == target.obj_idx {
                    let visible = op == 0x7C;
                    out.push(Stmt::Leaf(LeafStmt::actor_sync(
                        format!("set_actor_visible(\"{actor_id}\", {visible})"),
                        actor_id.to_string(),
                    )));
                }
            }
            0x90 | 0x91 => {
                let visible = op == 0x90;
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_visible(\"{actor_id}\", {visible})"),
                    actor_id.to_string(),
                )));
            }
            // Party-PC load opcodes on a hybrid NPC actor hand off to the party follower.
            0x57 | 0x5C | 0x62 | 0x68 | 0x6A | 0x6C | 0x6D | 0x80 => {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_visible(\"{actor_id}\", false)"),
                    actor_id.to_string(),
                )));
            }
            0x0F | 0x17 | 0x1B | 0x1D => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor(\"{actor_id}\", \"{dir}\")"),
                    actor_id.to_string(),
                )));
            }
            0xA6 if ln >= 2 => {
                let dir = decode_dir_byte(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor(\"{actor_id}\", \"{dir}\")"),
                    actor_id.to_string(),
                )));
            }
            // $C0:4C74 — initial actor sprite priority (`0x8E <prio>`).
            0x8E if ln >= 2 => {
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_priority(\"{actor_id}\", {})", ev[pos + 1]),
                    actor_id.to_string(),
                )));
            }
            0x81 if ln >= 2 && branch_depth > 0 && target.conditional_sprite && ev[pos + 1] < 7 => {
                let pc_id = usize::from(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_sprite(\"{actor_id}\", \"pc_{pc_id}\")"),
                    actor_id.to_string(),
                )));
            }
            0x82 if ln >= 2 && branch_depth > 0 && target.conditional_sprite => {
                let npc_id = usize::from(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_sprite(\"{actor_id}\", \"npc_{npc_id:03}\")"),
                    actor_id.to_string(),
                )));
            }
            0x83 if ln >= 3 && branch_depth > 0 && target.conditional_sprite => {
                let enemy_id = usize::from(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_sprite(\"{actor_id}\", \"enemy_{enemy_id:03}\")"),
                    actor_id.to_string(),
                )));
            }
            0x8B if ln >= 3 && branch_depth > 0 => {
                if target.first_spawn_pos != Some(pos)
                    && let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2])
                {
                    out.push(Stmt::Leaf(LeafStmt::actor_move(
                        format!("move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"),
                        actor_id.to_string(),
                    )));
                }
            }
            0x8D if ln >= 5 && branch_depth > 0 => {
                if target.first_spawn_pos != Some(pos)
                    && let Some((tx, ty)) = ctx.bounds.fixed8_to_tile(
                        ev[pos + 1],
                        ev[pos + 2],
                        ev[pos + 3],
                        ev[pos + 4],
                    )
                {
                    out.push(Stmt::Leaf(LeafStmt::actor_move(
                        format!("move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"),
                        actor_id.to_string(),
                    )));
                }
            }
            0xE4 | 0xE5 => {
                pos += tile_copy.emit(ctx, pos, ln, end, &mut out);
                continue;
            }
            0xCC if ln >= 4 => {
                let amount = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                let target_pos = pos + 3 + usize::from(ev[pos + 3]);
                if target_pos >= pos + 4 && target_pos <= end {
                    pos = handle_init_branch(
                        ctx,
                        target,
                        (pos + 4, target_pos, end),
                        Some(CondExpr::HasGold { amount }),
                        branch_depth,
                        tile_copy,
                        &mut out,
                    );
                    continue;
                }
            }
            0xCF if ln >= 3 => {
                let target_pos = pos + 2 + usize::from(ev[pos + 2]);
                let raw_id = ev[pos + 1];
                let item_id = format!("item_{raw_id:03}");
                if target_pos >= pos + 3 && target_pos <= end {
                    let cond = (raw_id > 0 && ctx.has_item(&item_id))
                        .then_some(CondExpr::HasItem { item_id, raw_id });
                    pos = handle_init_branch(
                        ctx,
                        target,
                        (pos + 3, target_pos, end),
                        cond,
                        branch_depth,
                        tile_copy,
                        &mut out,
                    );
                    continue;
                }
            }
            0xD2 if ln >= 3 => {
                let target_pos = pos + 2 + usize::from(ev[pos + 2]);
                let char_id = format!("pc_{}", ev[pos + 1]);
                if target_pos >= pos + 3 && target_pos <= end {
                    let cond = (ev[pos + 1] < 7 && ctx.has_character(&char_id))
                        .then_some(CondExpr::InParty { char_id });
                    pos = handle_init_branch(
                        ctx,
                        target,
                        (pos + 3, target_pos, end),
                        cond,
                        branch_depth,
                        tile_copy,
                        &mut out,
                    );
                    continue;
                }
            }
            0x12..=0x16 | 0x18 | 0x1A => {
                if let Some(br) = decode_branch_opcode(ev, pos, ln, end) {
                    pos = handle_init_branch(
                        ctx,
                        target,
                        (br.body_start, br.target, end),
                        br.cond,
                        branch_depth,
                        tile_copy,
                        &mut out,
                    );
                    continue;
                }
            }
            0x02..=0x07 | 0xDC..=0xE2 => tile_copy.synced.clear(),
            _ => {}
        }

        pos += ln;
    }

    (out, pos)
}

/// Decompiles conditional `0x90` (show) + initial stage positioning from an actor's post-`0x00`
/// loop block so actors hidden before `0x00` and conditionally revealed at map start appear.
fn decompile_actor_post_reveal(
    ctx: &DecompileCtx<'_>,
    actor_id: &str,
    start: usize,
    end: usize,
    branch_depth: usize,
    revealed: &mut bool,
) -> Vec<Stmt> {
    if branch_depth >= MAX_BRANCH_DEPTH || start >= end {
        return Vec::new();
    }
    let ev = ctx.ev;
    let mut out = Vec::new();
    let mut pos = start;
    let mut moved_once = false;

    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x00 | 0x11 | 0xB0 | 0xB2) {
            break;
        }
        match op {
            0x90 => {
                *revealed = true;
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("set_actor_visible(\"{actor_id}\", true)"),
                    actor_id.to_string(),
                )));
            }
            0x8B | 0x96 if ln >= 3 && *revealed && !moved_once => {
                if let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2]) {
                    moved_once = true;
                    out.push(Stmt::Leaf(LeafStmt::actor_move(
                        format!("move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"),
                        actor_id.to_string(),
                    )));
                }
            }
            0x8D if ln >= 5 && *revealed && !moved_once => {
                if let Some((tx, ty)) =
                    ctx.bounds
                        .fixed8_to_tile(ev[pos + 1], ev[pos + 2], ev[pos + 3], ev[pos + 4])
                {
                    moved_once = true;
                    out.push(Stmt::Leaf(LeafStmt::actor_move(
                        format!("move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"),
                        actor_id.to_string(),
                    )));
                }
            }
            0x0F | 0x17 | 0x1B | 0x1D if *revealed => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor(\"{actor_id}\", \"{dir}\")"),
                    actor_id.to_string(),
                )));
            }
            0xA6 if ln >= 2 && *revealed => {
                let dir = decode_dir_byte(ev[pos + 1]);
                out.push(Stmt::Leaf(LeafStmt::actor_sync(
                    format!("face_actor(\"{actor_id}\", \"{dir}\")"),
                    actor_id.to_string(),
                )));
            }
            0xCC if ln >= 4 => {
                let amount = u16::from_le_bytes([ev[pos + 1], ev[pos + 2]]);
                let target_pos = pos + 3 + usize::from(ev[pos + 3]);
                if target_pos >= pos + 4 && target_pos <= end {
                    pos = handle_post_reveal_branch(
                        ctx,
                        actor_id,
                        (pos + 4, target_pos, end),
                        Some(CondExpr::HasGold { amount }),
                        branch_depth,
                        *revealed,
                        &mut out,
                    );
                    continue;
                }
            }
            0xCF if ln >= 3 => {
                let target_pos = pos + 2 + usize::from(ev[pos + 2]);
                let raw_id = ev[pos + 1];
                let item_id = format!("item_{raw_id:03}");
                if target_pos >= pos + 3 && target_pos <= end {
                    let cond = (raw_id > 0 && ctx.has_item(&item_id))
                        .then_some(CondExpr::HasItem { item_id, raw_id });
                    pos = handle_post_reveal_branch(
                        ctx,
                        actor_id,
                        (pos + 3, target_pos, end),
                        cond,
                        branch_depth,
                        *revealed,
                        &mut out,
                    );
                    continue;
                }
            }
            0xD2 if ln >= 3 => {
                let target_pos = pos + 2 + usize::from(ev[pos + 2]);
                let char_id = format!("pc_{}", ev[pos + 1]);
                if target_pos >= pos + 3 && target_pos <= end {
                    let cond = (ev[pos + 1] < 7 && ctx.has_character(&char_id))
                        .then_some(CondExpr::InParty { char_id });
                    pos = handle_post_reveal_branch(
                        ctx,
                        actor_id,
                        (pos + 3, target_pos, end),
                        cond,
                        branch_depth,
                        *revealed,
                        &mut out,
                    );
                    continue;
                }
            }
            0x12..=0x16 | 0x18 | 0x1A => {
                if let Some(br) = decode_branch_opcode(ev, pos, ln, end) {
                    pos = handle_post_reveal_branch(
                        ctx,
                        actor_id,
                        (br.body_start, br.target, end),
                        br.cond,
                        branch_depth,
                        *revealed,
                        &mut out,
                    );
                    continue;
                }
            }
            _ => {}
        }
        pos += ln;
    }

    out
}

fn handle_post_reveal_branch(
    ctx: &DecompileCtx<'_>,
    actor_id: &str,
    span: (usize, usize, usize),
    cond: Option<CondExpr>,
    branch_depth: usize,
    revealed_in: bool,
    out: &mut Vec<Stmt>,
) -> usize {
    let (body_start, jump_target, end) = span;
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, body_start, jump_target, end);
    let Some(cond) = cond else {
        return next_pos;
    };
    let mut then_rev = revealed_in;
    let then_stmts = decompile_actor_post_reveal(
        ctx,
        actor_id,
        body_start,
        then_end,
        branch_depth + 1,
        &mut then_rev,
    );
    let else_stmts = if let Some((es, ee)) = else_range {
        let mut else_rev = revealed_in;
        decompile_actor_post_reveal(ctx, actor_id, es, ee, branch_depth + 1, &mut else_rev)
    } else {
        Vec::new()
    };
    if !then_stmts.is_empty() || !else_stmts.is_empty() {
        push_conditional_stmt(out, cond, then_stmts, else_stmts);
    }
    next_pos
}

fn handle_init_branch(
    ctx: &DecompileCtx<'_>,
    target: &ActorInitTarget<'_>,
    span: (usize, usize, usize),
    cond: Option<CondExpr>,
    branch_depth: usize,
    tile_copy: &mut TileCopySink<'_>,
    out: &mut Vec<Stmt>,
) -> usize {
    let (body_start, jump_target, end) = span;
    let (then_end, else_range, next_pos) =
        split_then_else_branch(ctx.ev, body_start, jump_target, end);
    let Some(cond) = cond else {
        tile_copy.synced.clear();
        return next_pos;
    };

    let then_has_spawn = slice_contains_spawn(ctx.ev, body_start, then_end);
    let else_has_spawn = else_range.is_some_and(|(es, ee)| slice_contains_spawn(ctx.ev, es, ee));
    let spawn_outside_branch = target
        .first_spawn_pos
        .is_some_and(|sp| sp < body_start || sp >= next_pos);

    let mut then_sink = tile_copy.branch();
    let (mut then_stmts, _) = decompile_actor_init_slice(
        ctx,
        target,
        body_start,
        then_end,
        branch_depth + 1,
        &mut then_sink,
    );

    let then_sync = then_sink.synced;
    let mut else_stmts = if let Some((es, ee)) = else_range {
        let mut else_sink = tile_copy.branch();
        let (stmts, _) =
            decompile_actor_init_slice(ctx, target, es, ee, branch_depth + 1, &mut else_sink);
        tile_copy.synced = then_sync.intersect(&else_sink.synced);
        stmts
    } else {
        tile_copy.synced = tile_copy.synced.intersect(&then_sync);
        Vec::new()
    };

    // If the actor only spawns inside one branch (and not unconditionally outside), hide it in the other branch.
    if !spawn_outside_branch {
        let hide_stmt = || {
            Stmt::Leaf(LeafStmt::actor_sync(
                format!("set_actor_visible(\"{}\", false)", target.actor_id),
                target.actor_id.to_string(),
            ))
        };
        if then_has_spawn && !else_has_spawn && else_stmts.is_empty() {
            else_stmts.push(hide_stmt());
        } else if else_has_spawn && !then_has_spawn && then_stmts.is_empty() {
            then_stmts.push(hide_stmt());
        }
    }

    push_conditional_stmt(out, cond, then_stmts, else_stmts);
    next_pos
}
