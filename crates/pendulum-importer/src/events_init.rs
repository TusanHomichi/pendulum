use std::collections::BTreeSet;

use crate::events_mem::{
    decode_branch_opcode, emit_conditional_block, op_len, split_then_else_branch,
};
use crate::events_ops::{
    DecompileCtx, DecompileState, MAX_BRANCH_DEPTH, SNAP_MOVE_SPEED_SUBPX, decode_dir_byte,
};

/// Decompiles conditional spawn-visibility, initial facing, and conditional positioning
/// from a spawned actor's `init` handler (slot `0`) into `handler init("<map_id>")` statements.
pub(crate) fn decompile_actor_init_setup(
    ctx: &DecompileCtx<'_>,
    obj_idx: usize,
    actor_id: &str,
    start: usize,
    end: usize,
    referenced_flags: &mut BTreeSet<String>,
) -> Vec<String> {
    let ev = ctx.ev;
    let first_spawn_pos = find_first_spawn_pos(ev, start, end);
    let mut dummy_calls = 0usize;
    let mut dummy_stack = BTreeSet::new();
    let mut extra_spawns = std::collections::BTreeMap::new();
    let mut state = DecompileState {
        root_obj_idx: Some(obj_idx),
        actor_target: crate::events_ops::ActorTarget::Actor(actor_id),
        str_table: None,
        indent_depth: 0,
        branch_depth: 0,
        scrolled: false,
        call_depth: 0,
        remaining_calls: &mut dummy_calls,
        call_stack: &mut dummy_stack,
        referenced_flags,
        extra_spawns: &mut extra_spawns,
        current_actor_enemy: None,
    };
    decompile_actor_init_slice(
        ctx,
        obj_idx,
        actor_id,
        start,
        end,
        first_spawn_pos,
        &mut state,
    )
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

#[allow(clippy::too_many_arguments)]
fn decompile_actor_init_slice(
    ctx: &DecompileCtx<'_>,
    obj_idx: usize,
    actor_id: &str,
    start: usize,
    end: usize,
    first_spawn_pos: Option<usize>,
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

        if op == 0x00 {
            if state.branch_depth == 0 {
                break;
            }
            if first_spawn_pos.is_some_and(|sp| pos < sp) {
                out.push(format!("{indent}set_actor_visible(\"{actor_id}\", false)"));
            }
            break;
        }
        if op == 0x11 && state.branch_depth == 0 {
            break;
        }

        match op {
            0x0A if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                if usize::from(ev[pos + 1] >> 1) == obj_idx {
                    out.push(format!("{indent}set_actor_visible(\"{actor_id}\", false)"));
                }
            }
            0x7C | 0x7D if ln >= 2 && (ev[pos + 1] & 1) == 0 => {
                if usize::from(ev[pos + 1] >> 1) == obj_idx {
                    let visible = op == 0x7C;
                    out.push(format!(
                        "{indent}set_actor_visible(\"{actor_id}\", {visible})"
                    ));
                }
            }
            0x90 | 0x91 => {
                let visible = op == 0x90;
                out.push(format!(
                    "{indent}set_actor_visible(\"{actor_id}\", {visible})"
                ));
            }
            0x0F | 0x17 | 0x1B | 0x1D => {
                let dir = match op {
                    0x0F => "up",
                    0x17 => "down",
                    0x1B => "left",
                    _ => "right",
                };
                out.push(format!("{indent}face_actor(\"{actor_id}\", \"{dir}\")"));
            }
            0xA6 if ln >= 2 => {
                let dir = decode_dir_byte(ev[pos + 1]);
                out.push(format!("{indent}face_actor(\"{actor_id}\", \"{dir}\")"));
            }
            0x8B if ln >= 3 && state.branch_depth > 0 => {
                if first_spawn_pos != Some(pos)
                    && let Some((tx, ty)) = ctx.bounds.metatile_to_tile(ev[pos + 1], ev[pos + 2])
                {
                    out.push(format!(
                        "{indent}move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"
                    ));
                }
            }
            0x8D if ln >= 5 && state.branch_depth > 0 => {
                if first_spawn_pos != Some(pos)
                    && let Some((tx, ty)) = ctx.bounds.fixed8_to_tile(
                        ev[pos + 1],
                        ev[pos + 2],
                        ev[pos + 3],
                        ev[pos + 4],
                    )
                {
                    out.push(format!(
                        "{indent}move_actor(\"{actor_id}\", {tx}, {ty}, {SNAP_MOVE_SPEED_SUBPX})"
                    ));
                }
            }
            0xCF if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let item_id = format!("item_{:03}", ev[pos + 1]);
                if target >= pos + 3 && target <= end {
                    let cond = (ev[pos + 1] > 0 && ctx.has_item(&item_id))
                        .then(|| format!("has_item(\"{item_id}\")"));
                    pos = handle_init_branch(
                        ctx,
                        obj_idx,
                        actor_id,
                        pos + 3,
                        target,
                        end,
                        cond,
                        first_spawn_pos,
                        state,
                        &indent,
                        &mut out,
                    );
                    continue;
                }
            }
            0xD2 if ln >= 3 => {
                let target = pos + 2 + usize::from(ev[pos + 2]);
                let char_id = format!("pc_{}", ev[pos + 1]);
                if target >= pos + 3 && target <= end {
                    let cond = (ev[pos + 1] < 7 && ctx.has_character(&char_id))
                        .then(|| format!("in_party(\"{char_id}\")"));
                    pos = handle_init_branch(
                        ctx,
                        obj_idx,
                        actor_id,
                        pos + 3,
                        target,
                        end,
                        cond,
                        first_spawn_pos,
                        state,
                        &indent,
                        &mut out,
                    );
                    continue;
                }
            }
            0x12..=0x16 | 0x18 | 0x1A => {
                if let Some(br) = decode_branch_opcode(ev, pos, ln, end, state.referenced_flags) {
                    pos = handle_init_branch(
                        ctx,
                        obj_idx,
                        actor_id,
                        br.body_start,
                        br.target,
                        end,
                        br.cond_expr,
                        first_spawn_pos,
                        state,
                        &indent,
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

#[allow(clippy::too_many_arguments)]
fn handle_init_branch(
    ctx: &DecompileCtx<'_>,
    obj_idx: usize,
    actor_id: &str,
    body_start: usize,
    target: usize,
    end: usize,
    cond_expr: Option<String>,
    first_spawn_pos: Option<usize>,
    state: &mut DecompileState<'_>,
    indent: &str,
    out: &mut Vec<String>,
) -> usize {
    let (then_end, else_range, next_pos) = split_then_else_branch(ctx.ev, body_start, target, end);
    let Some(cond) = cond_expr else {
        return next_pos;
    };

    let then_has_spawn = slice_contains_spawn(ctx.ev, body_start, then_end);
    let else_has_spawn = else_range.is_some_and(|(es, ee)| slice_contains_spawn(ctx.ev, es, ee));
    let spawn_outside_branch = first_spawn_pos.is_some_and(|sp| sp < body_start || sp >= next_pos);
    let child_indent = "  ".repeat(state.indent_depth + 2);

    let mut then_lines = {
        let mut child = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            str_table: state.str_table,
            indent_depth: state.indent_depth + 1,
            branch_depth: state.branch_depth + 1,
            scrolled: false,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            referenced_flags: &mut *state.referenced_flags,
            extra_spawns: &mut *state.extra_spawns,
            current_actor_enemy: state.current_actor_enemy,
        };
        decompile_actor_init_slice(
            ctx,
            obj_idx,
            actor_id,
            body_start,
            then_end,
            first_spawn_pos,
            &mut child,
        )
    };

    let mut else_lines = if let Some((es, ee)) = else_range {
        let mut child = DecompileState {
            root_obj_idx: state.root_obj_idx,
            actor_target: state.actor_target,
            str_table: state.str_table,
            indent_depth: state.indent_depth + 1,
            branch_depth: state.branch_depth + 1,
            scrolled: false,
            call_depth: state.call_depth,
            remaining_calls: &mut *state.remaining_calls,
            call_stack: &mut *state.call_stack,
            referenced_flags: &mut *state.referenced_flags,
            extra_spawns: &mut *state.extra_spawns,
            current_actor_enemy: state.current_actor_enemy,
        };
        decompile_actor_init_slice(ctx, obj_idx, actor_id, es, ee, first_spawn_pos, &mut child)
    } else {
        Vec::new()
    };

    // If the actor only spawns inside one branch (and not unconditionally outside), hide it in the other branch.
    if !spawn_outside_branch {
        if then_has_spawn && !else_has_spawn && else_lines.is_empty() {
            else_lines.push(format!(
                "{child_indent}set_actor_visible(\"{actor_id}\", false)"
            ));
        } else if else_has_spawn && !then_has_spawn && then_lines.is_empty() {
            then_lines.push(format!(
                "{child_indent}set_actor_visible(\"{actor_id}\", false)"
            ));
        }
    }

    emit_conditional_block(out, indent, &cond, then_lines, else_lines);
    next_pos
}
