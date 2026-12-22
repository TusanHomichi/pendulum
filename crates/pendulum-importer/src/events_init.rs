use crate::events::copies::TileCopySink;
use crate::events::phase::{CondExpr, LeafStmt, Stmt, push_conditional_stmt};
use crate::events_mem::{decode_branch_opcode, op_len, split_then_else_branch};
use crate::events_ops::{DecompileCtx, MAX_BRANCH_DEPTH, SNAP_MOVE_SPEED_SUBPX, decode_dir_byte};

struct ActorInitTarget<'a> {
    obj_idx: usize,
    actor_id: &'a str,
    first_spawn_pos: Option<usize>,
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
    mut tile_copy: TileCopySink<'_>,
) -> Vec<Stmt> {
    let target = ActorInitTarget {
        obj_idx,
        actor_id,
        first_spawn_pos: find_first_spawn_pos(ctx.ev, start, end),
    };
    decompile_actor_init_slice(ctx, &target, start, end, 0, &mut tile_copy)
}

fn find_first_spawn_pos(ev: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x82 | 0x83 | 0x8B | 0x8D) {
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
        if matches!(op, 0x82 | 0x83 | 0x8B | 0x8D) {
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
) -> Vec<Stmt> {
    if branch_depth >= MAX_BRANCH_DEPTH || start >= end {
        if start < end {
            tile_copy.synced.clear();
        }
        return Vec::new();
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

    out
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
    let mut then_stmts = decompile_actor_init_slice(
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
        let stmts =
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
