use std::collections::{BTreeSet, VecDeque};

use pendulum_schema::MapDef;

use crate::events::phase::CondExpr;
use crate::events_mem::{decode_branch_opcode, op_len, split_then_else_branch};
use crate::events_ops::{LocInfo, fn_range, obj_slot};

/// Coordinate-polling trigger extracted from a non-`obj_00` object's post-`0x00` loop
/// (e.g., End of Time warp pillars in `loc_464`, doorway triggers in `loc_474`, and
/// single-axis corridor triggers with a post-flashback `init` follow-up like `loc_120` `obj_17`).
#[derive(Debug, Clone)]
pub(crate) struct CoordPollTrigger {
    pub(crate) tile_x: u16,
    pub(crate) tile_y: u16,
    /// Inclusive 8px tile `(min_x, max_x)` and `(min_y, max_y)` predicate bounds when known.
    pub(crate) x_bounds: (Option<u16>, Option<u16>),
    pub(crate) y_bounds: (Option<u16>, Option<u16>),
    pub(crate) pre_conds: Vec<CondExpr>,
    pub(crate) body_start: usize,
    pub(crate) body_end: usize,
    /// Optional sibling `then` branch that runs directly on map entry (without coord polling)
    /// when a return flag is already set (e.g., `loc_120` `obj_17` after `loc_108` flashback).
    pub(crate) init_followup: Option<(Vec<CondExpr>, usize, usize)>,
}

/// If `(tx, ty)` lies on a solid collision cell (e.g., Giant's Claw `loc_197` Rust Tyrano's
/// skull at `(14, 62)` where `< 32` stops inside the solid boss silhouette), snaps to the
/// closest reachable walkable tile within radius 6, preferring tiles inside `(x_bounds, y_bounds)`
/// and never crossing solid walls into an unreachable room when `map.spawns` are present.
pub(crate) fn snap_to_nearest_walkable(
    map: &MapDef,
    tx: u16,
    ty: u16,
    x_bounds: (Option<u16>, Option<u16>),
    y_bounds: (Option<u16>, Option<u16>),
) -> (u16, u16) {
    let w = usize::from(map.width);
    let h = usize::from(map.height);
    if w == 0 || h == 0 {
        return (tx, ty);
    }
    let is_free = |x: i32, y: i32| -> bool {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            return false;
        }
        !map.collision
            .get((y as usize) * w + (x as usize))
            .copied()
            .unwrap_or(true)
    };
    let reachable: Option<Vec<bool>> = if map.spawns.is_empty() {
        None
    } else {
        let mut vis = vec![false; w * h];
        let mut q = VecDeque::new();
        for sp in &map.spawns {
            let sx = i32::from(sp.tile_x);
            let sy = i32::from(sp.tile_y);
            if is_free(sx, sy) {
                let idx = (sy as usize) * w + (sx as usize);
                if !vis[idx] {
                    vis[idx] = true;
                    q.push_back((sx, sy));
                }
            }
        }
        if q.is_empty() {
            None
        } else {
            while let Some((cx, cy)) = q.pop_front() {
                for (dx, dy) in [(0, 1), (0, -1), (-1, 0), (1, 0)] {
                    let nx = cx + dx;
                    let ny = cy + dy;
                    if is_free(nx, ny) {
                        let idx = (ny as usize) * w + (nx as usize);
                        if !vis[idx] {
                            vis[idx] = true;
                            q.push_back((nx, ny));
                        }
                    }
                }
            }
            Some(vis)
        }
    };
    let is_valid = |x: i32, y: i32| -> bool {
        if !is_free(x, y) {
            return false;
        }
        reachable
            .as_ref()
            .is_none_or(|vis| vis[(y as usize) * w + (x as usize)])
    };
    let in_bounds = |x: i32, y: i32| -> bool {
        let ux = x as u16;
        let uy = y as u16;
        x_bounds.0.is_none_or(|lo| ux >= lo)
            && x_bounds.1.is_none_or(|hi| ux <= hi)
            && y_bounds.0.is_none_or(|lo| uy >= lo)
            && y_bounds.1.is_none_or(|hi| uy <= hi)
    };
    let ix = i32::from(tx);
    let iy = i32::from(ty);
    if is_valid(ix, iy) {
        return (tx, ty);
    }
    let has_bounds = x_bounds.0.is_some()
        || x_bounds.1.is_some()
        || y_bounds.0.is_some()
        || y_bounds.1.is_some();
    for require_bounds in [true, false] {
        if require_bounds && !has_bounds {
            continue;
        }
        for radius in 1..=6i32 {
            // Check cardinal directions first (south, north, west, east) before diagonals.
            for (dx, dy) in [(0, radius), (0, -radius), (-radius, 0), (radius, 0)] {
                let (nx, ny) = (ix + dx, iy + dy);
                if is_valid(nx, ny) && (!require_bounds || in_bounds(nx, ny)) {
                    return (nx as u16, ny as u16);
                }
            }
            for dy in -radius..=radius {
                let rem = radius - dy.abs();
                if rem == 0 {
                    continue;
                }
                for dx in [-rem, rem] {
                    let (nx, ny) = (ix + dx, iy + dy);
                    if is_valid(nx, ny) && (!require_bounds || in_bounds(nx, ny)) {
                        return (nx as u16, ny as u16);
                    }
                }
            }
        }
    }
    (tx, ty)
}

/// Scans `[start..end]` for a `0x22 0x00 <vx> <vy>` (`get_player_pos`) poll and returns
/// the local variable indices holding the player's metatile `(x, y)` coordinates.
pub(crate) fn detect_slice_player_coord_vars(
    ev: &[u8],
    start: usize,
    end: usize,
) -> Option<(u8, u8)> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0x22 && ln >= 4 && ev[pos + 1] == 0x00 {
            return Some((ev[pos + 2], ev[pos + 3]));
        }
        pos += ln;
    }
    None
}

/// Scans `obj_00` slot 0 for a `0x22 0x00 <vx> <vy>` (`get_player_pos`) poll and returns
/// the local variable indices holding the player's metatile `(x, y)` coordinates.
pub(crate) fn detect_player_coord_vars(ev: &[u8], fn_starts: &[usize]) -> Option<(u8, u8)> {
    let f0 = obj_slot(ev, 0, 0);
    let (start, end) = fn_range(ev, fn_starts, f0)?;
    detect_slice_player_coord_vars(ev, start, end)
}

/// Returns `(vx, vy)` when `obj_00` slot 0 continuously polls `0x22 0x00 <vx> <vy>`
/// (`get_player_pos`) inside its post-`0x00` background coroutine loop (`0x11` back-edge
/// enclosing the `0x22` instruction).
pub(crate) fn detect_polled_player_coord_vars(ev: &[u8], fn_starts: &[usize]) -> Option<(u8, u8)> {
    let f0 = obj_slot(ev, 0, 0);
    let (start, end) = fn_range(ev, fn_starts, f0)?;
    let post_start = find_post_init_start(ev, start, end)?;
    let mut pos = post_start;
    let mut coord_hit: Option<(usize, u8, u8)> = None;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0x22 && ln >= 4 && ev[pos + 1] == 0x00 && coord_hit.is_none() {
            coord_hit = Some((pos, ev[pos + 2], ev[pos + 3]));
        } else if op == 0x11
            && ln >= 2
            && let Some((coord_pos, vx, vy)) = coord_hit
            && let Some(loop_target) = (pos + 1).checked_sub(usize::from(ev[pos + 1]))
            && loop_target <= coord_pos
        {
            return Some((vx, vy));
        }
        pos += ln;
    }
    None
}

/// Finds the first top-level `0x00` in `[start..end]` and returns the byte offset right after
/// any consecutive `0x00` bytes.
pub(crate) fn find_post_init_start(ev: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0x00 {
            let mut post = pos + 1;
            while post < end && ev[post] == 0x00 {
                post += 1;
            }
            return (post < end).then_some(post);
        }
        pos += ln;
    }
    None
}

/// Returns `true` when `[start..end]` is a single unconditional exit/loop instruction
/// (`0x00`, `0xB2`, or `0x11 <back>`) with no preceding side-effect statements.
fn is_pure_exit_op(ev: &[u8], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let op = ev[start];
    let ln = op_len(ev, start, end).min(end - start).max(1);
    matches!(op, 0x00 | 0xB2 | 0x11) && start + ln == end
}

/// Returns `true` when `[start..end]` unconditionally exits the current handler via `0x00`,
/// `0xB2`, or `0x11` (with no branching over it), enabling early-return `if not cond` folding.
pub(crate) fn is_early_exit_slice(ev: &[u8], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if matches!(op, 0x00 | 0xB2 | 0x11) {
            pos += ln;
            return pos == end;
        }
        // Any conditional jump or unconditional jump inside the short slice makes it non-trivial.
        if matches!(
            op,
            0x10 | 0x12..=0x16 | 0x18 | 0x1A | 0xCC | 0xCF | 0xD2 | 0xD7
        ) {
            return false;
        }
        pos += ln;
    }
    false
}

/// Returns `true` when `[body_start..end]` is a pure backward spin-wait body ending in `0x11`
/// jumping back to `[branch_pos.saturating_sub(8)..=branch_pos]` (with only optional timing or
/// color-pulse opcodes before the loop-back jump and no `0x00`/`0xB2`).
pub(crate) fn is_backward_spin_wait_slice(
    ev: &[u8],
    branch_pos: usize,
    body_start: usize,
    end: usize,
) -> bool {
    if body_start >= end {
        return false;
    }
    let mut pos = body_start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0x11 {
            if pos + ln != end || ln < 2 {
                return false;
            }
            let back = usize::from(ev[pos + 1]);
            let Some(loop_target) = (pos + 1).checked_sub(back) else {
                return false;
            };
            return loop_target <= branch_pos && branch_pos - loop_target <= 8;
        }
        if !matches!(
            op,
            0x2E | 0x47
                | 0x88
                | 0xAD
                | 0xAF
                | 0xB1
                | 0xB5
                | 0xB6
                | 0xB9
                | 0xBA
                | 0xBC
                | 0xBD
                | 0xFE
        ) {
            return false;
        }
        pos += ln;
    }
    false
}

/// Returns `true` if `obj_00`'s post-`0x00` block starts with a startup cutscene guard or
/// forced cutscene (`0xE3 0x00` explore-off).
pub(crate) fn is_obj0_post_cutscene(ev: &[u8], post_start: usize, end: usize) -> bool {
    let mut pos = post_start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0xB8 && ln >= 4 {
            pos += ln;
            continue;
        }
        if op == 0x87 && ln >= 2 {
            pos += ln;
            continue;
        }
        if matches!(op, 0x12..=0x16 | 0x18) {
            return true;
        }
        if op == 0xE3 && ln >= 2 && ev[pos + 1] == 0x00 {
            return true;
        }
        return false;
    }
    false
}

/// Returns `true` if a non-`obj_00` object's post-`0x00` block is a story-gated map-entry
/// cutscene or boss sequence (such as `loc_120` `obj_16`, `loc_122` `obj_23`/`obj_24`,
/// `loc_467` `obj_08`/`obj_10`, or `loc_475` `obj_08`), rather than an idle animation or
/// coordinate-polling loop.
///
/// When `require_battle` is `true` (used for spawned enemy objects like `loc_467` `obj_10`
/// and `loc_475` `obj_08`), the post-`0x00` block must contain a `0xD8` battle op.
pub(crate) fn is_controller_post_cutscene(
    ev: &[u8],
    post_start: usize,
    end: usize,
    coord_vars: Option<(u8, u8)>,
    require_battle: bool,
) -> bool {
    let mut pos = post_start;
    let mut starts_valid = false;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if (op == 0xB8 && ln >= 4) || (op == 0x87 && ln >= 2) {
            pos += ln;
            continue;
        }
        starts_valid = matches!(op, 0x16 | 0x18 | 0xCF | 0xD2)
            || (op == 0xE3 && ln >= 2 && ev[pos + 1] == 0x00);
        break;
    }
    if !starts_valid {
        return false;
    }

    // Reject coordinate-polling loops and require at least one genuine cutscene/battle/story op.
    let mut has_action = false;
    let mut has_battle = false;
    let mut scan = post_start;
    while scan < end {
        let op = ev[scan];
        let ln = op_len(ev, scan, end).min(end - scan).max(1);
        if op == 0x22 {
            return false;
        }
        if op == 0x12
            && ln >= 5
            && let Some((vx, vy)) = coord_vars
            && (ev[scan + 1] == vx || ev[scan + 1] == vy)
        {
            return false;
        }
        if op == 0xD8 {
            has_battle = true;
        }
        if matches!(
            op,
            0x5A | 0xBB | 0xC0..=0xC4 | 0xD8 | 0xDC..=0xE2 | 0xE3 | 0xFF
        ) {
            has_action = true;
        }
        scan += ln;
    }
    has_action && (!require_battle || has_battle)
}

/// Extracts one or more walk-on tile triggers from an object's post-`0x00` coordinate-polling
/// loop (such as End of Time warp pillars in `loc_464`, Lavos interior doorway in `loc_474`,
/// corridor cutscenes like `loc_120` `obj_17`, and boss ambushes like `loc_198` Yakra,
/// `loc_047` Heckran, `loc_230` R-Series, and `loc_135` Zombor).
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_coord_poll_triggers(
    ev: &[u8],
    post_start: usize,
    end: usize,
    bounds: LocInfo,
    obj0_coord_vars: Option<(u8, u8)>,
    fallback_pos: Option<(u16, u16)>,
    valid_items: Option<&BTreeSet<String>>,
    valid_characters: Option<&BTreeSet<String>>,
) -> Vec<CoordPollTrigger> {
    let Some(coord_vars) = detect_slice_player_coord_vars(ev, post_start, end).or(obj0_coord_vars)
    else {
        return Vec::new();
    };
    let mut results = Vec::new();
    let mut cursor = post_start;
    let mut steps = 0usize;
    while cursor < end && steps < 16 {
        steps += 1;
        let op = ev[cursor];
        let ln = op_len(ev, cursor, end).min(end - cursor).max(1);
        if (op == 0x87 && ln >= 2)
            || (op == 0xB8 && ln >= 4)
            || (op == 0x22 && ln >= 4 && ev[cursor + 1] == 0x00)
        {
            cursor += ln;
            continue;
        }
        if matches!(op, 0x00 | 0xB2 | 0x11) {
            break;
        }
        if let Some((trig, next_cursor)) = extract_one_coord_poll_trigger(
            ev,
            cursor,
            end,
            bounds,
            coord_vars,
            fallback_pos,
            valid_items,
            valid_characters,
        ) {
            results.push(trig);
            if next_cursor > cursor {
                cursor = next_cursor;
                continue;
            }
            break;
        }
        // Skip non-trigger branches (e.g., Attract Mode `0x16 0x57 0x04` demo wrapper in `loc_135`
        // or preceding local/flag branches before the boss coord check in `loc_230`/`loc_135`).
        if matches!(op, 0x12 | 0x16 | 0x18 | 0xCF | 0xD2)
            && let Some(br) = decode_branch_opcode(ev, cursor, ln, end)
            && br.target > cursor
            && br.target <= end
        {
            let (_, else_range, next_pos) =
                split_then_else_branch(ev, br.body_start, br.target, end);
            if let Some((es, ee)) = else_range
                && es > cursor
                && slice_tests_coord_var(ev, es, ee, coord_vars.0, coord_vars.1)
            {
                cursor = es;
                continue;
            }
            if next_pos > cursor {
                cursor = next_pos;
                continue;
            }
        }
        break;
    }
    results
}

#[allow(clippy::too_many_arguments)]
fn extract_one_coord_poll_trigger(
    ev: &[u8],
    post_start: usize,
    end: usize,
    bounds: LocInfo,
    coord_vars: (u8, u8),
    fallback_pos: Option<(u16, u16)>,
    valid_items: Option<&BTreeSet<String>>,
    valid_characters: Option<&BTreeSet<String>>,
) -> Option<(CoordPollTrigger, usize)> {
    let (vx, vy) = coord_vars;
    let mut pos = post_start;
    let mut pre_conds = Vec::new();
    let mut init_followup: Option<(Vec<CondExpr>, usize, usize)> = None;
    let mut found_x: Option<u8> = None;
    let mut found_y: Option<u8> = None;
    let mut x_max: Option<u8> = None;
    let mut y_max: Option<u8> = None;
    let mut body_end = end;
    let mut outer_next = end;

    // Walk leading guards and coordinate comparisons until we have the trigger bounds.
    for _ in 0..16 {
        if pos >= body_end {
            break;
        }
        let op = ev[pos];
        let ln = op_len(ev, pos, body_end).min(body_end - pos).max(1);

        if (op == 0x87 && ln >= 2)
            || (op == 0xB8 && ln >= 4)
            || (op == 0x22 && ln >= 4 && ev[pos + 1] == 0x00)
        {
            pos += ln;
            continue;
        }

        // Coordinate test against `vx` or `vy`.
        if op == 0x12 && ln >= 5 && (ev[pos + 1] == vx || ev[pos + 1] == vy) {
            let var_idx = ev[pos + 1];
            let imm = ev[pos + 2];
            let cmp = ev[pos + 3] & 0x7F;
            let target = pos + 4 + usize::from(ev[pos + 4]);
            if target < pos + 5 || target > end {
                return None;
            }
            let is_x = var_idx == vx;
            match cmp {
                0x00 => {
                    if is_x {
                        found_x = Some(imm);
                        x_max = Some(imm);
                    } else {
                        found_y = Some(imm);
                        y_max = Some(imm);
                    }
                }
                0x02 => {
                    let lo = imm.saturating_add(1);
                    if is_x {
                        found_x = Some(lo);
                    } else {
                        found_y = Some(lo);
                    }
                }
                0x03 => {
                    let hi = imm.saturating_sub(1);
                    if is_x {
                        x_max = Some(hi);
                    } else {
                        y_max = Some(hi);
                    }
                }
                0x04 => {
                    if is_x {
                        found_x = Some(imm);
                    } else {
                        found_y = Some(imm);
                    }
                }
                0x05 => {
                    if is_x {
                        x_max = Some(imm);
                    } else {
                        y_max = Some(imm);
                    }
                }
                _ => return None,
            }
            if outer_next == end {
                outer_next = target;
            }
            body_end = body_end.min(target);
            pos += ln;
            continue;
        }

        // Once both X and Y have been constrained, check if there is one more tight range bound
        // on the same axis, otherwise stop so the remaining span is the trigger body.
        if (found_x.is_some() || x_max.is_some()) && (found_y.is_some() || y_max.is_some()) {
            break;
        }

        // Leading busy-guard on a local var (`if local == 1 { 0x11 }` or `if local != 0 { 0x11 }`):
        // skip it when its `then` body is purely a loop-back / early exit.
        if op == 0x12 && ln >= 5 {
            let target = pos + 4 + usize::from(ev[pos + 4]);
            if target > pos + 5 && target <= end && is_early_exit_slice(ev, pos + 5, target) {
                pos = target;
                continue;
            }
            return None;
        }

        // Global story/flag/item/party pre-guard before the coordinate checks.
        if matches!(op, 0x16 | 0x18 | 0xCF | 0xD2) {
            let (body_start, target, cond) = match op {
                0x16 | 0x18 => {
                    let br = decode_branch_opcode(ev, pos, ln, end)?;
                    (br.body_start, br.target, br.cond?)
                }
                0xCF if ln >= 3 => {
                    let raw_id = ev[pos + 1];
                    let item_id = format!("item_{raw_id:03}");
                    if raw_id == 0 || valid_items.is_some_and(|s| !s.contains(&item_id)) {
                        return None;
                    }
                    let target = pos + 2 + usize::from(ev[pos + 2]);
                    (pos + 3, target, CondExpr::HasItem { item_id, raw_id })
                }
                0xD2 if ln >= 3 => {
                    let pc = ev[pos + 1];
                    let char_id = format!("pc_{pc}");
                    if pc >= 7 || valid_characters.is_some_and(|s| !s.contains(&char_id)) {
                        return None;
                    }
                    let target = pos + 2 + usize::from(ev[pos + 2]);
                    (pos + 3, target, CondExpr::InParty { char_id })
                }
                _ => return None,
            };
            if target < body_start || target > end {
                return None;
            }
            let (then_end, else_range, _) = split_then_else_branch(ev, body_start, target, end);
            if is_pure_exit_op(ev, body_start, then_end) {
                // `if cond { loop_back }` -> continue only when `not cond`.
                pre_conds.push(cond.invert());
                if let Some((es, ee)) = else_range {
                    pos = es;
                    body_end = body_end.min(ee);
                } else {
                    pos = target;
                }
                continue;
            }
            if let Some((es, ee)) = else_range {
                if is_pure_exit_op(ev, es, ee) {
                    // `if cond { <coord check + body> } else { 0xB2/0x11 }`.
                    pre_conds.push(cond);
                    if outer_next == end {
                        outer_next = ee;
                    }
                    body_end = body_end.min(then_end);
                    pos = body_start;
                    continue;
                }
                // `if cond { return_cutscene } else { <coord check + cutscene> }` (e.g., `loc_120` `obj_17`).
                if slice_tests_coord_var(ev, es, ee, vx, vy) {
                    if init_followup.is_none() && body_start < then_end {
                        let mut followup_conds = pre_conds.clone();
                        followup_conds.push(cond.clone());
                        init_followup = Some((followup_conds, body_start, then_end));
                    }
                    pre_conds.push(cond.invert());
                    if outer_next == end {
                        outer_next = ee;
                    }
                    pos = es;
                    body_end = body_end.min(ee);
                    continue;
                }
                return None;
            }
            // `if cond { <coord checks and body> }`.
            if outer_next == end {
                outer_next = target;
            }
            pre_conds.push(cond);
            body_end = body_end.min(target);
            pos = body_start;
            continue;
        }

        break;
    }

    // Handle inverted loop-exit jump (`if x < X { if y < Y { 0x10 <skip_loop> } } 0x11 <back>; <body>`)
    // used by Geno Dome Mother Brain (`loc_268` `obj_30`).
    if pos + 2 == body_end
        && ev[pos] == 0x10
        && let Some(jump_target) = (pos + 1).checked_add(usize::from(ev[pos + 1]))
        && jump_target > body_end
        && jump_target < end
        && is_pure_exit_op(ev, body_end, jump_target)
    {
        pos = jump_target;
        body_end = end;
        outer_next = end;
    }

    let body_hint_meta = find_body_player_metatile_hint(ev, pos, body_end);
    let resolve_axis = |lo: Option<u8>, hi: Option<u8>| -> Option<u8> {
        match (lo, hi) {
            (Some(a), Some(b)) if b >= a => (b - a <= 8).then_some(a + (b - a) / 2),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            _ => None,
        }
    };
    let eff_x = resolve_axis(found_x, x_max);
    let eff_y = resolve_axis(found_y, y_max);
    let (tile_x, tile_y) = match (eff_x, eff_y) {
        (Some(mx), Some(my)) => {
            let (mut tx, ty) = bounds.metatile_to_tile(mx, my)?;
            // For an NPC-backed two-sided `<` room box (`vx < X && vy < Y`, e.g. Geno Dome
            // Mother Brain `loc_268` `obj_30`), keep `y` on the doorway entry threshold `y_max`
            // while centering `x` on the NPC's own spawn so the trigger sits in the doorway
            // rather than the outer wall corner.
            if found_x.is_none()
                && x_max.is_some()
                && found_y.is_none()
                && y_max.is_some()
                && let Some((fx, _)) = fallback_pos
                && fx <= tx
            {
                tx = fx;
            }
            (tx, ty)
        }
        (Some(mx), None) => {
            let (tx, _) = bounds.metatile_to_tile(mx, bounds.y0 as u8)?;
            let ty = if let Some((_, fy)) = fallback_pos {
                fy
            } else if let Some((_, hy)) = body_hint_meta
                && let Some((_, ty)) = bounds.metatile_to_tile(mx, hy)
            {
                ty
            } else {
                (bounds.height / 2) as u16
            };
            (tx, ty)
        }
        (None, Some(my)) => {
            let (_, ty) = bounds.metatile_to_tile(bounds.x0 as u8, my)?;
            let tx = if let Some((fx, _)) = fallback_pos {
                fx
            } else if let Some((hx, _)) = body_hint_meta
                && let Some((tx, _)) = bounds.metatile_to_tile(hx, my)
            {
                tx
            } else {
                (bounds.width / 2) as u16
            };
            (tx, ty)
        }
        (None, None) => return None,
    };
    if pos >= body_end {
        return None;
    }

    // Require an actual interactive effect (warp, battle, choice, dialogue, or story change)
    // in the trigger body so pure ambient SFX/animation loops are never turned into triggers.
    let mut has_effect = false;
    let mut scan = pos;
    while scan < body_end {
        let op = ev[scan];
        let ln = op_len(ev, scan, body_end).min(body_end - scan).max(1);
        if matches!(
            op,
            0x5A | 0xBB | 0xC0..=0xC4 | 0xC8 | 0xD8 | 0xDC..=0xE2 | 0xFF
        ) {
            has_effect = true;
            break;
        }
        scan += ln;
    }
    if !has_effect {
        return None;
    }

    let x_bounds = (
        found_x.and_then(|mx| bounds.metatile_to_tile(mx, bounds.y0 as u8).map(|(x, _)| x)),
        x_max.and_then(|mx| {
            bounds
                .metatile_to_tile(mx, bounds.y0 as u8)
                .map(|(x, _)| x.saturating_add(1))
        }),
    );
    let y_bounds = (
        found_y.and_then(|my| bounds.metatile_to_tile(bounds.x0 as u8, my).map(|(_, y)| y)),
        y_max.and_then(|my| {
            bounds
                .metatile_to_tile(bounds.x0 as u8, my)
                .map(|(_, y)| y.saturating_add(1))
        }),
    );

    Some((
        CoordPollTrigger {
            tile_x,
            tile_y,
            x_bounds,
            y_bounds,
            pre_conds,
            body_start: pos,
            body_end,
            init_followup,
        },
        outer_next,
    ))
}

fn find_body_player_metatile_hint(ev: &[u8], start: usize, end: usize) -> Option<(u8, u8)> {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if (op == 0xD9 && ln >= 7) || (op == 0x97 && ln >= 3) {
            return Some((ev[pos + 1], ev[pos + 2]));
        }
        pos += ln;
    }
    None
}

fn slice_tests_coord_var(ev: &[u8], start: usize, end: usize, vx: u8, vy: u8) -> bool {
    let mut pos = start;
    while pos < end {
        let op = ev[pos];
        let ln = op_len(ev, pos, end).min(end - pos).max(1);
        if op == 0x12 && ln >= 5 && (ev[pos + 1] == vx || ev[pos + 1] == vy) {
            return true;
        }
        pos += ln;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bounds() -> LocInfo {
        LocInfo {
            ev_id: 0,
            x0: 0,
            y0: 2,
            x1: 63,
            y1: 56,
            width: 128,
            height: 110,
        }
    }

    #[test]
    fn recognizes_obj0_e3_cutscenes_and_story_controller_blocks() {
        let obj0_e3 = [0xE3, 0x00, 0xD8, 0x93, 0xE0, 0xFF, 0x9F];
        assert!(is_obj0_post_cutscene(&obj0_e3, 0, obj0_e3.len()));

        let story_ctrl = [0x18, 0x0F, 0x06, 0xE3, 0x00, 0x5A, 0x0F, 0xB2];
        assert!(is_controller_post_cutscene(
            &story_ctrl,
            0,
            story_ctrl.len(),
            Some((0x09, 0x0A)),
            false
        ));
        assert!(!is_controller_post_cutscene(
            &story_ctrl,
            0,
            story_ctrl.len(),
            Some((0x09, 0x0A)),
            true
        ));
    }

    #[test]
    fn extracts_pillar_and_dual_mode_corridor_coord_triggers() {
        let bounds = test_bounds();
        // End-of-Time pillar pattern: `if story < 77 { loop }`, `if px == 13 && py == 10 { warp }`.
        let pillar = [
            0x18, 0x4D, 0x03, 0x11, 0x04, // if story < 77 { loop }
            0x12, 0x09, 0x0D, 0x00, 0x0B, // if vx == 13
            0x12, 0x0A, 0x0A, 0x00, 0x06, // if vy == 10
            0xDD, 0xE3, 0x02, 0x18, 0x05, // warp
            0x11, 0x15, // loop
        ];
        let trigs = extract_coord_poll_triggers(
            &pillar,
            0,
            pillar.len(),
            bounds,
            Some((0x09, 0x0A)),
            None,
            None,
            None,
        );
        assert_eq!(trigs.len(), 1);
        let trig = &trigs[0];
        assert_eq!((trig.tile_x, trig.tile_y), (26, 16));
        assert_eq!(trig.pre_conds.len(), 1);
        assert!(trig.init_followup.is_none());

        // Dual-mode corridor trigger (`loc_120` `obj_17` pattern):
        // `if flag(a9_b0) { story=18; b2 } else { if vy == 11 { warp } }`
        let corridor = [
            0x16, 0xA9, 0x01, 0x06, 0x06, // if flag a9_b0 (target = 4 + 6 = 10)
            0x5A, 0x12, 0xB2, // then: set story=18; return
            0x10, 0x0B, // jump else_end = 8 + 1 + 11 = 20
            0x12, 0x0A, 0x0B, 0x00, 0x06, // else: if vy == 11 (target = 14 + 6 = 20)
            0xE0, 0x6C, 0x02, 0x00, 0x00, // warp loc_108
        ];
        let trigs = extract_coord_poll_triggers(
            &corridor,
            0,
            corridor.len(),
            bounds,
            Some((0x09, 0x0A)),
            Some((74, 18)),
            None,
            None,
        );
        assert_eq!(trigs.len(), 1);
        let trig = &trigs[0];
        assert_eq!((trig.tile_x, trig.tile_y), (74, 18));
        assert!(trig.init_followup.is_some());

        // Self-polling `<` boss ambush with `0xD9` player position hint (`loc_198` / `loc_047` pattern).
        let boss_ambush = [
            0x22, 0x00, 0x06, 0x07, // get_player_pos -> (vx=6, vy=7)
            0x12, 0x07, 0x0E, 0x03, 0x0B, // if vy < 14 -> body len 10
            0xD9, 0x07, 0x0D, 0x04, 0x0E, 0x0A, 0x0E, // move party to metatile (7, 13)
            0xD8, 0x92, 0x40, // start_battle
        ];
        let trigs = extract_coord_poll_triggers(
            &boss_ambush,
            0,
            boss_ambush.len(),
            bounds,
            None,
            None,
            None,
            None,
        );
        assert_eq!(trigs.len(), 1);
        assert_eq!((trigs[0].tile_x, trigs[0].tile_y), (14, 22));

        // Inverted loop-exit jump (`loc_268` Geno Dome Mother Brain `obj_30` pattern):
        // `if vx < 16 { if vy < 14 { goto body } } loop_back; body: move_player(10, 10) + battle`.
        let inverted_boss = [
            0x12, 0x07, 0x10, 0x03, 0x08, // if vx < 16 else +8 -> idx 12 (`11 0d`)
            0x12, 0x08, 0x0E, 0x03, 0x03, // if vy < 14 else +3 -> idx 12 (`11 0d`)
            0x10, 0x03, // jump over `11 0d` to idx 14 (`0xD9`)
            0x11, 0x0D, // loop back
            0xD9, 0x0A, 0x0A, 0x09, 0x0B, 0x0B, 0x0B, // move party to metatile (10, 10)
            0xD8, 0x82, 0xC0, // start_battle
        ];
        let trigs = extract_coord_poll_triggers(
            &inverted_boss,
            0,
            inverted_boss.len(),
            bounds,
            Some((0x07, 0x08)),
            Some((19, 19)),
            None,
            None,
        );
        assert_eq!(trigs.len(), 1);
        // X centered on NPC fallback_pos 19, Y on doorway threshold (14 - 1 = 13) -> tile 22.
        assert_eq!((trigs[0].tile_x, trigs[0].tile_y), (19, 22));
    }

    #[test]
    fn snaps_solid_trigger_to_nearest_walkable_floor_tile() {
        let mut collision = vec![false; 12 * 12];
        // Solid boss footprint spanning x=2..=7, y=2..=5; walkable floor starts at y=6.
        for y in 2..=5 {
            for x in 2..=7 {
                collision[y * 12 + x] = true;
            }
        }
        let map = MapDef {
            id: "loc_197".to_string(),
            name: "loc_197".to_string(),
            width: 12,
            height: 12,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: pendulum_schema::MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision,
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        // Already walkable stays put.
        assert_eq!(
            snap_to_nearest_walkable(&map, 4, 6, (None, None), (None, None)),
            (4, 6)
        );
        // Inside solid boss geometry at (4, 4) snaps to nearest cardinal walkable floor (4, 6).
        assert_eq!(
            snap_to_nearest_walkable(&map, 4, 4, (None, None), (None, None)),
            (4, 6)
        );
        // Closer to the top edge (4, 2) snaps to (4, 1) when unbounded, but prefers (4, 6) when
        // constrained by predicate bounds `y >= 4`.
        assert_eq!(
            snap_to_nearest_walkable(&map, 4, 2, (None, None), (None, None)),
            (4, 1)
        );
        assert_eq!(
            snap_to_nearest_walkable(&map, 4, 2, (None, None), (Some(4), None)),
            (4, 6)
        );
    }

    #[test]
    fn snap_refuses_to_cross_solid_wall_into_unreachable_room() {
        let mut collision = vec![false; 12 * 12];
        // Solid horizontal wall across y=4 splitting map into unreachable top room (y < 4)
        // and reachable bottom room (y >= 5) containing the player spawn.
        for x in 0..12 {
            collision[4 * 12 + x] = true;
            collision[5 * 12 + x] = true;
        }
        let map = MapDef {
            id: "wall_test".to_string(),
            name: "wall_test".to_string(),
            width: 12,
            height: 12,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: pendulum_schema::MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: Vec::new(),
            collision,
            spawns: vec![pendulum_schema::MapSpawn {
                anchor: pendulum_schema::SpawnAnchor::Center,
                id: "default".to_string(),
                tile_x: 6,
                tile_y: 8,
                facing: "up".to_string(),
            }],
            exits: Vec::new(),
            actors: Vec::new(),
        };
        // Trigger inside top wall row (6, 4) is 1 tile from unreachable (6, 3) and 2 tiles
        // from reachable (6, 6); reachability must snap to (6, 6) instead of crossing the wall.
        assert_eq!(
            snap_to_nearest_walkable(&map, 6, 4, (None, None), (None, None)),
            (6, 6)
        );
    }
}
